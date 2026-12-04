//! What a run changes: the statements the editor asks about before running
//! on a production connection (docs/script-execution.md). A driver answers
//! through [`crate::Session::script_changes`] with the allowlist its
//! read-only mode uses; when it gives no answer, the app uses
//! [`default_changes`], where anything it can't tell is a read asks.

use serde::{Deserialize, Serialize};

use crate::read_only;
use crate::sql::{name_tokens, ScriptDialect, ScriptStatement, StatementKind, TokenKind};
use crate::Language;

/// A statement of a run that changes data or structure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// What makes it a change, as the dialog shows it: the statement's verb
    /// (`INSERT`, `SET`, `DELETE /idx`…).
    pub keyword: String,
    /// Byte offsets of the statement in the text sent.
    pub start: usize,
    pub end: usize,
    /// 1-based line of `start`.
    pub line: u32,
}

impl Change {
    /// The statement at `text[start..end]`, its line counted in
    /// `text[..start]`.
    pub fn at(text: &str, keyword: impl Into<String>, start: usize, end: usize) -> Change {
        let line = 1 + text.as_bytes()[..start.min(text.len())]
            .iter()
            .filter(|&&c| c == b'\n')
            .count() as u32;
        Change {
            keyword: keyword.into(),
            start,
            end,
            line,
        }
    }
}

/// What a run of `units` (the driver's own split) changes when its session
/// doesn't say: client commands and transaction control
/// ([`changes_nothing`]) never; then, by language:
/// - SQL and CQL: the read-only guard on each unit
///   ([`read_only::first_write_in`]);
/// - DAX: any unit but a query (`EVALUATE`, `DEFINE`);
/// - any other language: every unit, since nothing here can tell a read.
pub fn default_changes(
    language: Language,
    dialect: &ScriptDialect,
    units: &[ScriptStatement],
) -> Vec<Change> {
    units
        .iter()
        .filter(|u| u.kind != StatementKind::ClientCommand && !changes_nothing(&u.text, dialect))
        .filter_map(|u| {
            let keyword = match language {
                Language::Sql | Language::Cql => read_only::first_write_in(&u.text, dialect)?,
                Language::Dax => read_only::dax_first_write(std::slice::from_ref(u))?,
                _ => first_word(&u.text),
            };
            Some(Change {
                keyword,
                start: u.start,
                end: u.end,
                line: u.line,
            })
        })
        .collect()
}

/// The words a transaction-control statement may have after its verb
/// (`COMMIT WORK`, `ROLLBACK TO SAVEPOINT a`, `START TRANSACTION READ ONLY`,
/// `BEGIN IMMEDIATE`…).
const TX_WORDS: &[&str] = &[
    "work",
    "tran",
    "transaction",
    "to",
    "savepoint",
    "and",
    "no",
    "chain",
    "release",
    "deferred",
    "immediate",
    "exclusive",
    "isolation",
    "level",
    "read",
    "write",
    "only",
    "committed",
    "uncommitted",
    "repeatable",
    "serializable",
    "with",
    "consistent",
    "snapshot",
    "deferrable",
    "not",
];

/// Whether `stmt` is only transaction control (`COMMIT`, `ROLLBACK [TO
/// SAVEPOINT a]`, `BEGIN [TRAN]`, `START TRANSACTION`, `SAVEPOINT a`…) or a
/// client's remark (`PROMPT`, `REM`): it changes nothing by itself, so a
/// production run doesn't ask for it. A block (`BEGIN … END`, T-SQL's
/// `BEGIN TRAN` followed by statements, CQL's `BEGIN BATCH`) isn't: its
/// other words are neither transaction words nor one name.
pub fn changes_nothing(stmt: &str, dialect: &ScriptDialect) -> bool {
    let words: Vec<String> = name_tokens(stmt, dialect)
        .into_iter()
        .filter(|t| t.kind == TokenKind::Name)
        .map(|t| t.text.to_lowercase())
        .collect();
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    match first.as_str() {
        "prompt" | "rem" | "remark" => true,
        "start" if rest.first().map(String::as_str) != Some("transaction") => false,
        "commit" | "rollback" | "begin" | "start" | "end" | "savepoint" | "release" => {
            rest.iter()
                .filter(|w| !TX_WORDS.contains(&w.as_str()))
                .count()
                <= 1
        }
        _ => false,
    }
}

/// A unit's first word in uppercase (letters, digits, `_`, `.`), or `…`.
fn first_word(text: &str) -> String {
    let t = text.trim_start();
    let end = t
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
        .unwrap_or(t.len());
    match &t[..end] {
        "" => "…".to_string(),
        w => w.to_uppercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::split_script;

    #[test]
    fn sql_changes_come_from_the_write_guard() {
        let d = ScriptDialect::postgres();
        let s = "select 1;\n-- delete from t\nselect 'drop table x';\ninsert into t values (1);\nwith d as (delete from t returning *) select * from d;\nselect nextval('s');\nselect my_func(1)";
        let c = default_changes(Language::Sql, &d, &split_script(s, &d));
        assert_eq!(
            c.iter()
                .map(|x| (x.keyword.as_str(), x.line))
                .collect::<Vec<_>>(),
            [("INSERT", 4), ("DELETE", 5), ("NEXTVAL", 6)]
        );
        assert_eq!(&s[c[0].start..c[0].end], "insert into t values (1)");
    }

    #[test]
    fn changes_nothing_is_only_transaction_control() {
        let g = ScriptDialect::generic();
        for s in [
            "COMMIT",
            "commit work",
            "COMMIT TRAN t1",
            "ROLLBACK",
            "rollback to savepoint a",
            "SAVEPOINT a",
            "RELEASE SAVEPOINT a",
            "BEGIN",
            "BEGIN TRAN",
            "begin transaction",
            "BEGIN IMMEDIATE",
            "START TRANSACTION",
            "start transaction read only",
            "END",
            "PROMPT Borrando",
            "REM nota",
        ] {
            assert!(changes_nothing(s, &g), "{s}");
        }
        for s in [
            "BEGIN BATCH INSERT INTO t (a) VALUES (1) APPLY BATCH",
            "BEGIN\n  DELETE FROM t;\nEND;",
            "BEGIN TRAN\nDELETE FROM t",
            "COMMIT; DROP TABLE t",
            "BEGIN TRY DELETE FROM t END TRY",
            "SET x = 1",
        ] {
            assert!(!changes_nothing(s, &g), "{s}");
        }
        let m = ScriptDialect::for_hint("mysql");
        let c = default_changes(
            Language::Sql,
            &m,
            &split_script(
                "START TRANSACTION;\nUPDATE t SET a = 1 WHERE id = 2;\nCOMMIT",
                &m,
            ),
        );
        assert_eq!(
            c.iter()
                .map(|x| (x.keyword.as_str(), x.line))
                .collect::<Vec<_>>(),
            [("UPDATE", 2)]
        );
    }

    #[test]
    fn other_languages_ask_unless_known_reads() {
        let g = ScriptDialect::generic();
        let kw = |c: Vec<Change>| {
            c.iter()
                .map(|x| (x.keyword.clone(), x.line))
                .collect::<Vec<_>>()
        };
        let dax = split_script("EVALUATE t\n;\nGRANT x", &g);
        assert_eq!(
            kw(default_changes(Language::Dax, &g, &dax)),
            [("GRANT".to_string(), 3)]
        );
        let redis = split_script("GET k;\nSET k v", &g);
        assert_eq!(
            kw(default_changes(Language::Redis, &g, &redis)),
            [("GET".to_string(), 1), ("SET".to_string(), 2)]
        ); // every unit asks
        assert_eq!(Change::at("a\nb\nc", "X", 4, 5).line, 3);
    }
}
