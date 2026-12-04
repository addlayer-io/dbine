//! `--atomic`: which scripts it takes, and what an atomic run that ended in
//! a rollback really undid.
//!
//! Autocommit off only opens a transaction lazily, and an engine runs some
//! statements outside it (PostgreSQL's `CREATE DATABASE`, `VACUUM`…) or ends
//! it on its own (a `COMMIT` in the script; on MySQL, MariaDB and Oracle,
//! every structure statement). So a script that controls the transaction or
//! can't run inside one is refused before anything runs, and a statement is
//! reported rolled back only when nothing committed it: the session's own
//! transaction state after each unit says so where the engine reports it,
//! and the statement kinds where it doesn't.

use dbine_driver::sql::{name_tokens, ScriptDialect, ScriptStatement, StatementKind, TokenKind};
use dbine_driver::Driver;

/// The unquoted words of `text`, lowercase, in order (comments and strings
/// left out).
fn words(text: &str, d: &ScriptDialect) -> Vec<String> {
    name_tokens(text, d)
        .into_iter()
        .filter(|t| {
            t.kind == TokenKind::Name
                && !matches!(text.as_bytes().get(t.start), Some(b'"' | b'`' | b'['))
        })
        .map(|t| t.text.to_ascii_lowercase())
        .collect()
}

/// A routine, trigger or package definition: what its body says runs when
/// it's called, not now.
fn defines_code(head: &[String]) -> bool {
    let mut w = head.iter().map(String::as_str).skip_while(|w| {
        matches!(
            *w,
            "create" | "alter" | "or" | "replace" | "definer" | "editionable" | "noneditionable"
        )
    });
    matches!(
        w.next(),
        Some("procedure" | "function" | "trigger" | "package" | "type" | "proc" | "event")
    )
}

/// Statements that can't run inside a transaction, by their first words.
fn outside_transaction(w: &[&str]) -> Option<usize> {
    let n = match w {
        ["create" | "drop", "database" | "tablespace", ..] => 2,
        ["alter", "database" | "system", ..] => 2,
        ["vacuum", ..] => 1,
        ["cluster"] => 1,
        ["discard", "all", ..] => 2,
        ["create", "index", "concurrently", ..] => 3,
        ["create", "unique", "index", "concurrently", ..] => 4,
        ["drop", "index", "concurrently", ..] => 3,
        ["reindex", rest @ ..]
            if rest.contains(&"concurrently")
                || matches!(rest.first(), Some(&"database" | &"system")) =>
        {
            2.min(w.len())
        }
        ["create" | "alter" | "drop", "subscription", ..] => 2,
        ["create" | "alter" | "drop", "fulltext", "catalog", ..] => 3,
        ["create" | "drop", "fulltext", "index", ..] => 3,
        ["create" | "drop", "external", ..] => 2,
        ["backup" | "restore", ..] => 1,
        ["import" | "reconfigure" | "attach" | "detach", ..] => 1,
        ["set", "cluster", "setting", ..] => 3,
        _ => return None,
    };
    Some(n)
}

/// Transaction control at a statement's start, by its first words.
fn controls_transaction_at_start(w: &[&str]) -> Option<usize> {
    let n = match w {
        ["begin"] => 1,
        ["begin", "transaction" | "tran" | "work" | "distributed" | "isolation" | "deferred"
        | "immediate" | "exclusive", ..] => 2,
        ["start", "transaction", ..] => 2,
        ["end"] => 1,
        ["end", "transaction" | "work", ..] => 2,
        ["abort" | "xa", ..] => 1,
        ["lock" | "unlock", "tables", ..] => 2,
        ["set", "autocommit" | "implicit_transactions", ..] => 2,
        _ => return None,
    };
    Some(n)
}

/// Why `--atomic` can't run `sql` on `driver`, or `None`: a unit that
/// controls the transaction by itself (`BEGIN`, `COMMIT`, `ROLLBACK`,
/// `SAVEPOINT`…, anywhere in it, also inside a T-SQL batch or a PL/SQL
/// block), or one that can't run inside a transaction (`CREATE DATABASE`,
/// `VACUUM`, `ALTER SYSTEM`…).
pub(crate) fn refusal(driver: &dyn Driver, sql: &str) -> Option<String> {
    let d = driver.script_dialect();
    for unit in driver.split_script(sql) {
        if unit.kind == StatementKind::ClientCommand {
            continue;
        }
        let w = words(&unit.text, &d);
        let ws: Vec<&str> = w.iter().map(String::as_str).collect();
        let shown = |n: usize| ws[..n.min(ws.len())].join(" ").to_uppercase();
        let line = unit.line;
        if let Some(n) = controls_transaction_at_start(&ws) {
            return Some(control(line, &shown(n)));
        }
        if let Some(n) = outside_transaction(&ws) {
            return Some(format!(
                "--atomic no puede con este script: la línea {line} ({}) no se puede ejecutar dentro de una transacción",
                shown(n)
            ));
        }
        if defines_code(&w) {
            continue;
        }
        // Inside a unit too: a T-SQL batch or a PL/SQL block holds several
        // statements.
        for (i, word) in ws.iter().enumerate() {
            let next = ws.get(i + 1).copied();
            let hit = match *word {
                "commit" | "rollback" | "savepoint" => Some(word.to_uppercase()),
                "save" if matches!(next, Some("tran" | "transaction")) => {
                    Some(format!("SAVE {}", next.unwrap_or_default().to_uppercase()))
                }
                "begin"
                    if matches!(
                        next,
                        Some("tran" | "transaction" | "distributed" | "work" | "isolation")
                    ) =>
                {
                    Some(format!("BEGIN {}", next.unwrap_or_default().to_uppercase()))
                }
                "start" if next == Some("transaction") => Some("START TRANSACTION".into()),
                _ => None,
            };
            if let Some(what) = hit {
                return Some(control(line, &what));
            }
        }
        // Two words anywhere in a batch: a database can't be created or
        // dropped inside a transaction.
        if ws.windows(2).any(|p| {
            matches!(
                p,
                ["create" | "drop" | "alter", "database"]
                    | ["backup" | "restore", "database" | "log"]
            )
        }) {
            return Some(format!(
                "--atomic no puede con este script: la línea {line} (DATABASE) no se puede ejecutar dentro de una transacción"
            ));
        }
    }
    None
}

fn control(line: u32, what: &str) -> String {
    format!(
        "--atomic no puede con este script: la línea {line} ({what}) maneja la transacción por su cuenta"
    )
}

/// What a unit is, for what a rollback undoes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnitKind {
    /// Reads only.
    Read,
    /// Changes data: undone by a rollback.
    Dml,
    /// Structure, or a statement the engine commits before running (on an
    /// engine whose structure statements aren't transactional).
    Structure,
    /// Anything else (a `CALL`, an `EXEC`…): what it did isn't known.
    Other,
}

pub(crate) fn unit_kind(text: &str, d: &ScriptDialect) -> UnitKind {
    let w = words(text, d);
    let ws: Vec<&str> = w.iter().map(String::as_str).collect();
    match ws.as_slice() {
        ["select" | "show" | "explain" | "describe" | "desc" | "values" | "table", ..] => {
            UnitKind::Read
        }
        ["insert" | "update" | "delete" | "merge" | "upsert" | "replace" | "with", ..] => {
            UnitKind::Dml
        }
        ["set", "autocommit", ..] => UnitKind::Structure,
        ["create" | "alter" | "drop" | "truncate" | "rename" | "grant" | "revoke" | "comment"
        | "analyze" | "optimize" | "repair" | "flush" | "lock" | "unlock" | "start" | "begin"
        | "commit" | "rollback" | "install" | "uninstall" | "cache", ..] => UnitKind::Structure,
        _ => UnitKind::Other,
    }
}

/// What became of the units that ran, in an atomic run that ended in a
/// rollback.
pub(crate) struct Undo {
    kinds: Vec<UnitKind>,
    /// After each unit that ran: a transaction was still open (`None`: the
    /// session can't tell).
    in_transaction: Vec<Option<bool>>,
    /// The unit that failed (the last one that ran), or `kinds.len()` when
    /// the commit itself failed.
    failed_at: usize,
    /// The engine runs structure statements inside the transaction.
    ddl_too: bool,
}

/// A unit's changes after the rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Undone {
    /// Rolled back with the rest.
    Yes,
    /// Committed: it ran outside the transaction, or something after it
    /// committed it.
    No,
    /// Not known.
    Unsure,
}

impl Undo {
    pub(crate) fn new(
        units: &[ScriptStatement],
        d: &ScriptDialect,
        in_transaction: Vec<Option<bool>>,
        failed_at: Option<usize>,
        ddl_too: bool,
    ) -> Self {
        Undo {
            kinds: units.iter().map(|u| unit_kind(&u.text, d)).collect(),
            in_transaction,
            failed_at: failed_at.unwrap_or(units.len()),
            ddl_too,
        }
    }

    /// What became of unit `u`'s changes (a unit that ran, before the one
    /// that failed).
    pub(crate) fn of(&self, u: usize) -> Undone {
        let last = self.failed_at.min(self.kinds.len().saturating_sub(1));
        if self.kinds.is_empty() || u > last {
            return Undone::Unsure;
        }
        // The session's word first: idle after it, or after anything that
        // came later, means a commit.
        if (u..=last).any(|k| self.in_transaction.get(k).copied().flatten() == Some(false)) {
            return Undone::No;
        }
        if self.ddl_too {
            return Undone::Yes;
        }
        // Structure statements commit by themselves, and what came before
        // them; the one that failed too (MySQL and Oracle commit first).
        match self.kinds[u] {
            UnitKind::Structure => return Undone::No,
            UnitKind::Other => return Undone::Unsure,
            UnitKind::Read | UnitKind::Dml => {}
        }
        let mut unsure = false;
        for k in u + 1..=last {
            match self.kinds[k] {
                UnitKind::Structure => return Undone::No,
                UnitKind::Other => unsure = true,
                UnitKind::Read | UnitKind::Dml => {}
            }
        }
        if unsure {
            Undone::Unsure
        } else {
            Undone::Yes
        }
    }

    /// The whole script: everything it changed undone, some of it committed,
    /// or not known.
    pub(crate) fn overall(&self) -> Undone {
        let ran = self.failed_at.min(self.kinds.len());
        let mut out = Undone::Yes;
        for u in (0..ran).filter(|&u| self.kinds[u] != UnitKind::Read) {
            match self.of(u) {
                Undone::No => return Undone::No,
                Undone::Unsure => out = Undone::Unsure,
                Undone::Yes => {}
            }
        }
        // The failing unit itself, on an engine that commits structure
        // before running it.
        if !self.ddl_too
            && self.failed_at < self.kinds.len()
            && self.kinds[self.failed_at] == UnitKind::Structure
            && ran > 0
        {
            return Undone::No;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn driver(id: &str) -> &'static std::sync::Arc<dyn Driver> {
        dbine_drivers::find(id).unwrap()
    }

    fn refused(id: &str, sql: &str) -> Option<String> {
        refusal(driver(id).as_ref(), sql)
    }

    #[test]
    fn scripts_that_control_the_transaction_are_refused() {
        for (id, sql, what) in [
            (
                "postgres",
                "DROP TABLE a;\nCOMMIT;\nINSERT INTO b VALUES (1);",
                "línea 2 (COMMIT)",
            ),
            ("postgres", "BEGIN;\nDELETE FROM t;", "línea 1 (BEGIN)"),
            ("postgres", "UPDATE t SET a = 1;\nEND;", "(END)"),
            ("postgres", "SAVEPOINT s1;", "(SAVEPOINT)"),
            ("postgres", "ROLLBACK TO SAVEPOINT s1;", "(ROLLBACK)"),
            (
                "mysql",
                "START TRANSACTION;\nUPDATE t SET a = 1;",
                "(START TRANSACTION)",
            ),
            ("mysql", "LOCK TABLES t WRITE;", "(LOCK TABLES)"),
            ("mysql", "SET autocommit = 1;", "(SET AUTOCOMMIT)"),
            (
                "sqlserver",
                "BEGIN TRAN\nDELETE FROM t\nCOMMIT",
                "(BEGIN TRAN)",
            ),
            (
                "sqlserver",
                "DELETE FROM t\nSAVE TRANSACTION s\n",
                "(SAVE TRANSACTION)",
            ),
            (
                "sqlite",
                "BEGIN IMMEDIATE;\nDELETE FROM t;",
                "(BEGIN IMMEDIATE)",
            ),
            (
                "oracle",
                "BEGIN\n  DELETE FROM t;\n  COMMIT;\nEND;\n/",
                "(COMMIT)",
            ),
        ] {
            let e = refused(id, sql).unwrap_or_else(|| panic!("{id}: {sql}"));
            assert!(
                e.contains("--atomic") && e.contains(what),
                "{id} {sql}: {e}"
            );
            assert!(e.contains("maneja la transacción por su cuenta"), "{e}");
        }
    }

    #[test]
    fn statements_that_cant_run_in_a_transaction_are_refused() {
        for (id, sql, what) in [
            (
                "postgres",
                "DROP DATABASE old;\nDELETE FROM t;",
                "(DROP DATABASE)",
            ),
            ("postgres", "VACUUM t;", "(VACUUM)"),
            (
                "postgres",
                "CREATE INDEX CONCURRENTLY i ON t (a);",
                "(CREATE INDEX CONCURRENTLY)",
            ),
            (
                "postgres",
                "ALTER SYSTEM SET work_mem = '64MB';",
                "(ALTER SYSTEM)",
            ),
            (
                "sqlserver",
                "CREATE DATABASE nueva\nGO\nINSERT INTO t VALUES (1)",
                "(CREATE DATABASE)",
            ),
            ("sqlserver", "SELECT 1\nDROP DATABASE vieja", "(DATABASE)"),
            ("sqlite", "VACUUM;", "(VACUUM)"),
            ("sqlite", "ATTACH DATABASE 'x.db' AS x;", "(ATTACH)"),
        ] {
            let e = refused(id, sql).unwrap_or_else(|| panic!("{id}: {sql}"));
            assert!(
                e.contains(what) && e.contains("dentro de una transacción"),
                "{id} {sql}: {e}"
            );
        }
    }

    #[test]
    fn ordinary_scripts_run() {
        for (id, sql) in [
            (
                "postgres",
                "CREATE TABLE a (x int);\nINSERT INTO a VALUES (1);\nDELETE FROM a;",
            ),
            // Words in strings, comments, quoted names and routine bodies.
            (
                "postgres",
                "INSERT INTO log VALUES ('commit');\n-- rollback\nSELECT \"commit\" FROM t;",
            ),
            (
                "postgres",
                "CREATE FUNCTION f() RETURNS void AS $$ BEGIN COMMIT; END $$ LANGUAGE plpgsql;",
            ),
            (
                "sqlserver",
                "CREATE PROCEDURE p AS BEGIN UPDATE t SET a = 1; COMMIT; END",
            ),
            (
                "sqlserver",
                "BEGIN TRY\n  DELETE FROM t\nEND TRY\nBEGIN CATCH\n  SELECT 1\nEND CATCH",
            ),
            ("oracle", "BEGIN\n  DELETE FROM t;\nEND;\n/"),
            ("mysql", "UPDATE t SET a = 0;\nDROP TABLE x;"),
        ] {
            assert_eq!(refused(id, sql), None, "{id}: {sql}");
        }
    }

    fn units(id: &str, sql: &str) -> (Vec<ScriptStatement>, ScriptDialect) {
        let d = driver(id);
        (d.split_script(sql), d.script_dialect())
    }

    #[test]
    fn the_sessions_word_decides_where_it_has_one() {
        let (u, d) = units(
            "postgres",
            "DELETE FROM a;\nDELETE FROM b;\nINSERT INTO c VALUES (1);",
        );
        // Open after each, until the failure: everything undone.
        let undo = Undo::new(
            &u,
            &d,
            vec![Some(true), Some(true), Some(true)],
            Some(2),
            true,
        );
        assert_eq!(
            (undo.of(0), undo.of(1), undo.overall()),
            (Undone::Yes, Undone::Yes, Undone::Yes)
        );
        // Idle after the first: it ran outside the transaction, committed.
        let undo = Undo::new(
            &u,
            &d,
            vec![Some(false), Some(true), Some(true)],
            Some(2),
            true,
        );
        assert_eq!(
            (undo.of(0), undo.of(1), undo.overall()),
            (Undone::No, Undone::Yes, Undone::No)
        );
        // Idle after the failure: it committed everything before it.
        let undo = Undo::new(
            &u,
            &d,
            vec![Some(true), Some(true), Some(false)],
            Some(2),
            false,
        );
        assert_eq!((undo.of(0), undo.overall()), (Undone::No, Undone::No));
    }

    #[test]
    fn structure_statements_commit_where_they_arent_transactional() {
        let sql = "UPDATE t SET x = 0;\nDROP TABLE missing;";
        let (u, d) = units("mysql", sql);
        // MySQL commits before the DROP that fails.
        let undo = Undo::new(&u, &d, vec![None, None], Some(1), false);
        assert_eq!((undo.of(0), undo.overall()), (Undone::No, Undone::No));
        // Only data until the failure: undone.
        let (u, d) = units("mysql", "DELETE FROM t;\nINSERT INTO missing VALUES (1);");
        let undo = Undo::new(&u, &d, vec![None, None], Some(1), false);
        assert_eq!((undo.of(0), undo.overall()), (Undone::Yes, Undone::Yes));
        // A CALL in between: not known.
        let (u, d) = units(
            "mysql",
            "DELETE FROM t;\nCALL p();\nINSERT INTO missing VALUES (1);",
        );
        let undo = Undo::new(&u, &d, vec![None, None, None], Some(2), false);
        assert_eq!(
            (undo.of(0), undo.overall()),
            (Undone::Unsure, Undone::Unsure)
        );
        // A structure statement in between commits what came before it.
        let (u, d) = units(
            "mysql",
            "DELETE FROM a;\nCREATE TABLE z (x int);\nDELETE FROM b;\nINSERT INTO missing VALUES (1);",
        );
        let undo = Undo::new(&u, &d, vec![None; 4], Some(3), false);
        assert_eq!(
            (undo.of(0), undo.of(1), undo.of(2)),
            (Undone::No, Undone::No, Undone::Yes)
        );
        assert_eq!(undo.overall(), Undone::No);
    }

    #[test]
    fn unit_kinds() {
        let d = driver("mysql").script_dialect();
        for (sql, kind) in [
            ("SELECT 1", UnitKind::Read),
            ("with x as (select 1) delete from t", UnitKind::Dml),
            ("REPLACE INTO t VALUES (1)", UnitKind::Dml),
            ("TRUNCATE t", UnitKind::Structure),
            ("OPTIMIZE TABLE t", UnitKind::Structure),
            ("FLUSH TABLES", UnitKind::Structure),
            ("SET autocommit = 1", UnitKind::Structure),
            ("CALL p()", UnitKind::Other),
            ("SET @a = 1", UnitKind::Other),
        ] {
            assert_eq!(unit_kind(sql, &d), kind, "{sql}");
        }
    }
}
