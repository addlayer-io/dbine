//! What a run changes: the statements the editor asks about before running
//! on a production connection (docs/script-execution.md). A driver answers
//! through [`crate::Session::script_changes`] with the allowlist its
//! read-only mode uses; when it gives no answer, the app uses
//! [`default_changes`], where anything it can't tell is a read asks.

use serde::{Deserialize, Serialize};

use crate::read_only;
use crate::sql::{
    name_tokens, statement_segments, ScriptDialect, ScriptStatement, StatementKind, TokenKind,
};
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
/// doesn't say. Client commands never; then, by language:
/// - SQL and CQL: the read-only guard ([`read_only::first_write_in`]) on each
///   statement of each unit that writes ([`statement_segments`]: a T-SQL
///   batch lists every statement that changes something), except transaction
///   control alone ([`changes_nothing`]), declarations and session options
///   ([`quiet_statement`]);
/// - DAX: any unit but a query (`EVALUATE`, `DEFINE`);
/// - any other language: every unit but transaction control alone, since
///   nothing here can tell a read.
pub fn default_changes(
    language: Language,
    dialect: &ScriptDialect,
    units: &[ScriptStatement],
) -> Vec<Change> {
    let mut out = Vec::new();
    for u in units
        .iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
    {
        let at = |keyword: String, s: usize, e: usize| Change {
            keyword,
            start: u.start + s,
            end: u.start + e,
            line: u.line
                + u.text.as_bytes()[..s]
                    .iter()
                    .filter(|&&c| c == b'\n')
                    .count() as u32,
        };
        match language {
            Language::Sql | Language::Cql => {
                // The write check first, on the whole unit.
                let Some(unit_write) = read_only::first_write_in(&u.text, dialect) else {
                    continue;
                };
                // Text the server could read another way: the unit asks whole.
                if unit_write == "CR" || unit_write.starts_with("U+") {
                    out.push(at(unit_write, 0, u.text.len()));
                    continue;
                }
                let (mut listed, mut explained) = (false, false);
                for (s, e) in statement_segments(&u.text, dialect) {
                    let stmt = &u.text[s..e];
                    let Some(kw) = read_only::first_write_in(stmt, dialect) else {
                        continue;
                    };
                    if changes_nothing(stmt, dialect) || quiet_statement(stmt, dialect) {
                        explained = true;
                        continue;
                    }
                    listed = true;
                    out.push(at(kw, s, e));
                }
                // A write no statement accounts for: the unit asks whole.
                if !listed && !explained {
                    out.push(at(unit_write, 0, u.text.len()));
                }
            }
            Language::Dax => {
                if let Some(kw) = read_only::dax_first_write(std::slice::from_ref(u)) {
                    out.push(at(kw, 0, u.text.len()));
                }
            }
            _ => {
                if !changes_nothing(&u.text, dialect) {
                    out.push(at(first_word(&u.text), 0, u.text.len()));
                }
            }
        }
    }
    out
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
    "distributed",
];

/// Words after which a transaction-control statement takes a name
/// (`COMMIT TRAN t1`, `ROLLBACK TO SAVEPOINT a`, `SAVEPOINT a`, `RELEASE a`).
const NAMED_AFTER: &[&str] = &["tran", "transaction", "savepoint", "to", "release"];

/// Statement words that never name a transaction or a savepoint: a batch's
/// next statement (`ROLLBACK\nSHUTDOWN`).
const NOT_A_NAME: &[&str] = &[
    "select",
    "insert",
    "update",
    "delete",
    "merge",
    "create",
    "alter",
    "drop",
    "truncate",
    "exec",
    "execute",
    "call",
    "declare",
    "set",
    "print",
    "grant",
    "revoke",
    "deny",
    "begin",
    "end",
    "commit",
    "rollback",
    "save",
    "if",
    "while",
    "return",
    "raiserror",
    "throw",
    "shutdown",
    "kill",
    "dbcc",
    "backup",
    "restore",
    "waitfor",
    "checkpoint",
    "reconfigure",
    "bulk",
    "use",
    "go",
];

/// Whether `stmt` is exactly one transaction-control statement (`COMMIT`,
/// `ROLLBACK [TO SAVEPOINT a]`, `BEGIN [TRAN]`, `START TRANSACTION`,
/// `SAVEPOINT a`…) or a SQL*Plus remark line (`PROMPT`, `REM`): it changes
/// nothing by itself, so a production run doesn't ask for it. Only words,
/// and at most a final `;`: a string, a call or a second statement (`BEGIN
/// TRAN\nEXEC('…')`, `COMMIT; DROP TABLE t`, `ROLLBACK\nSHUTDOWN`) isn't,
/// and neither is a block (`BEGIN … END`, `BEGIN BATCH`).
pub fn changes_nothing(stmt: &str, dialect: &ScriptDialect) -> bool {
    let toks = name_tokens(stmt, dialect);
    let Some(first) = toks.first() else {
        return false;
    };
    let first = first.text.to_lowercase();
    if matches!(first.as_str(), "prompt" | "rem" | "remark") {
        return toks[0].kind == TokenKind::Name && !stmt.trim().contains('\n');
    }
    let toks = match toks.split_last() {
        Some((last, rest)) if last.kind == TokenKind::Punct && last.text == ";" => rest,
        _ => &toks[..],
    };
    if toks.iter().any(|t| t.kind != TokenKind::Name) {
        return false;
    }
    let words: Vec<String> = toks.iter().map(|t| t.text.to_lowercase()).collect();
    let from = match first.as_str() {
        "start" if words.get(1).map(String::as_str) == Some("transaction") => 2,
        "commit" | "rollback" | "begin" | "end" | "savepoint" | "release" => 1,
        _ => return false,
    };
    words[from..].iter().enumerate().all(|(i, w)| {
        let at = from + i;
        TX_WORDS.contains(&w.as_str())
            || (at + 1 == words.len()
                && NAMED_AFTER.contains(&words[at - 1].as_str())
                && !NOT_A_NAME.contains(&w.as_str()))
    })
}

/// Statements that change no data or structure although the read-only
/// guard refuses them: declaring a variable or a cursor (`DECLARE @d date =
/// GETDATE()`), setting a session option (`SET NOCOUNT ON`, `SET
/// SERVEROUTPUT ON`, `SET search_path …`), control flow (`IF …`, `WHILE …`,
/// `ELSE`, `BEGIN TRY`), `PRINT`. Not when the rest of the statement hides a
/// write ([`read_only::hidden_write_in`]), nor a setting that outlives the
/// session (`SET GLOBAL`, `SET PERSIST`, `SET PASSWORD`, `SET DEFAULT
/// ROLE`), nor an Oracle `DECLARE … BEGIN … END` block.
fn quiet_statement(stmt: &str, dialect: &ScriptDialect) -> bool {
    let toks = name_tokens(stmt, dialect);
    let Some(first) = toks.first().filter(|t| t.kind == TokenKind::Name) else {
        return false;
    };
    let words: Vec<String> = toks
        .iter()
        .filter(|t| t.kind == TokenKind::Name)
        .map(|t| t.text.to_lowercase())
        .collect();
    let rest = &stmt[first.end..];
    let hides_write = || read_only::hidden_write_in(rest, dialect).is_some();
    match words[0].as_str() {
        "declare" => !dialect.plsql_blocks && !words.iter().any(|w| w == "begin") && !hides_write(),
        "set" => {
            !words.iter().any(|w| {
                matches!(
                    w.as_str(),
                    "global" | "persist" | "persist_only" | "password"
                )
            }) && !(words.get(1).is_some_and(|w| w == "default")
                && words.get(2).is_some_and(|w| w == "role"))
                && !hides_write()
        }
        "if" | "while" | "else" | "print" => !hides_write(),
        "begin" | "end" => {
            words.len() == 2
                && matches!(words[1].as_str(), "try" | "catch")
                && toks.iter().all(|t| t.kind == TokenKind::Name)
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

    fn kw(c: Vec<Change>) -> Vec<(String, u32)> {
        c.iter().map(|x| (x.keyword.clone(), x.line)).collect()
    }

    fn sql(d: &ScriptDialect, s: &str) -> Vec<(String, u32)> {
        kw(default_changes(Language::Sql, d, &split_script(s, d)))
    }

    /// A T-SQL batch is one unit: transaction control skips it only when
    /// it's alone, never a write next to it.
    #[test]
    fn transaction_control_next_to_a_write_still_asks() {
        let ms = ScriptDialect::for_hint("mssql");
        for (s, want) in [
            ("BEGIN TRAN\nEXEC('DELETE FROM dbo.Orders')", "EXEC"),
            ("COMMIT\nEXEC('DROP TABLE t')", "EXEC"),
            ("BEGIN TRANSACTION; EXECUTE('UPDATE t SET a=1')", "EXECUTE"),
            ("ROLLBACK\nSHUTDOWN", "SHUTDOWN"),
            ("COMMIT TRAN\nSHUTDOWN", "SHUTDOWN"),
        ] {
            assert!(!changes_nothing(s, &ms), "{s}");
            let c = sql(&ms, s);
            assert!(c.iter().any(|(k, _)| k == want), "{s}: {c:?}");
        }
    }

    /// Every statement of a batch that changes something is listed, not
    /// only the batch's first.
    #[test]
    fn every_change_of_a_batch_is_listed() {
        let ms = ScriptDialect::for_hint("mssql");
        let s = "UPDATE t SET a=1 WHERE id=1\nDROP TABLE u\nTRUNCATE TABLE v";
        let c = default_changes(Language::Sql, &ms, &split_script(s, &ms));
        assert_eq!(
            kw(c.clone()),
            [
                ("UPDATE".to_string(), 1),
                ("DROP".to_string(), 2),
                ("TRUNCATE".to_string(), 3)
            ]
        );
        assert_eq!(&s[c[1].start..c[1].end], "DROP TABLE u");
        assert_eq!(
            sql(&ms, "IF 1 = 1\nBEGIN\n  DROP TABLE t\nEND"),
            [("DROP".to_string(), 3)]
        );
        assert_eq!(
            sql(
                &ms,
                "BEGIN TRY\n  DELETE FROM t WHERE id = 1\nEND TRY\nBEGIN CATCH\nEND CATCH"
            ),
            [("DELETE".to_string(), 2)]
        );
    }

    /// Declaring a variable or setting a session option changes no data or
    /// structure; a setting that outlives the session, or a write hidden in
    /// one, does.
    #[test]
    fn declarations_and_session_options_are_not_changes() {
        let ms = ScriptDialect::for_hint("mssql");
        let my = ScriptDialect::for_hint("mysql");
        let ora = ScriptDialect::oracle();
        let none: Vec<(String, u32)> = Vec::new();
        assert_eq!(
            sql(
                &ms,
                "DECLARE @d date = GETDATE()\nSELECT * FROM t WHERE d > @d"
            ),
            none
        );
        assert_eq!(sql(&ms, "SET NOCOUNT ON\nSELECT * FROM t"), none);
        assert_eq!(sql(&my, "SELECT TRUNCATE(price, 2) FROM t"), none);
        assert_eq!(sql(&ora, "SET SERVEROUTPUT ON"), none);
        assert_eq!(sql(&ms, "SELECT * FROM t\nCOMMIT"), none);
        assert_eq!(
            sql(&ms, "SET NOCOUNT ON\nUPDATE t SET a = 1 WHERE id = 2"),
            [("UPDATE".to_string(), 2)]
        );
        assert_eq!(
            sql(&ms, "SET @n = NEXT VALUE FOR s"),
            [("SET".to_string(), 1)]
        );
        for s in [
            "SET GLOBAL read_only = 1",
            "SET PERSIST max_connections = 10",
            "SET PASSWORD FOR u = 'x'",
            "SET DEFAULT ROLE r TO u",
        ] {
            assert_eq!(sql(&my, s), [("SET".to_string(), 1)], "{s}");
        }
        // An Oracle block is code that runs, even when it starts with DECLARE.
        assert_eq!(
            sql(&ora, "DECLARE x NUMBER;\nBEGIN\n  DELETE FROM t;\nEND;\n/").is_empty(),
            false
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
