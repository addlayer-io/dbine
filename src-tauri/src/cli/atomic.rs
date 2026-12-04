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

use dbine_driver::sql::{
    expose_versioned, name_tokens, BatchLine, ScriptDialect, ScriptStatement, StatementKind,
    TokenKind,
};
use dbine_driver::Driver;

/// The unquoted words of `text`, lowercase, in order (comments and strings
/// left out), with where each starts.
fn words_at(text: &str, d: &ScriptDialect) -> Vec<(String, usize)> {
    name_tokens(text, d)
        .into_iter()
        .filter(|t| {
            t.kind == TokenKind::Name
                && !matches!(text.as_bytes().get(t.start), Some(b'"' | b'`' | b'['))
        })
        .map(|t| (t.text.to_ascii_lowercase(), t.start))
        .collect()
}

fn words(text: &str, d: &ScriptDialect) -> Vec<String> {
    words_at(text, d).into_iter().map(|(w, _)| w).collect()
}

/// The line of byte `at` in a unit that starts on `line`.
fn line_at(unit: &ScriptStatement, at: usize) -> u32 {
    let before = unit.text.get(..at).unwrap_or(&unit.text);
    unit.line + before.matches('\n').count() as u32
}

/// `autocommit` (also `@@autocommit`, `@@session.autocommit`) or
/// `implicit_transactions`: the switches that end or skip the transaction.
fn switch_name(w: &str) -> Option<&'static str> {
    let w = w.trim_start_matches('@');
    let w = w.rsplit('.').next().unwrap_or(w);
    match w {
        "autocommit" => Some("AUTOCOMMIT"),
        "implicit_transactions" => Some("IMPLICIT_TRANSACTIONS"),
        _ => None,
    }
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
/// `SAVEPOINT`, `PREPARE TRANSACTION`, a switch of `autocommit` or
/// `IMPLICIT_TRANSACTIONS`…, anywhere in it, also inside a T-SQL batch or a
/// PL/SQL block), one that can't run inside a transaction (`CREATE
/// DATABASE`, `VACUUM`, `ALTER SYSTEM`…), or, on MySQL and MariaDB, a
/// versioned comment (`/*! … */`), code the server runs or skips by its
/// version. The script is read every way a session of the driver can read
/// it ([`Driver::script_dialects`]: MySQL's `sql_mode`, PostgreSQL's
/// `standard_conforming_strings`), since the run's session may be in any of
/// those modes: a `COMMIT` that only one of them reads outside a string
/// refuses the script.
pub(crate) fn refusal(driver: &dyn Driver, sql: &str) -> Option<String> {
    let default = driver.script_dialect();
    driver.script_dialects().into_iter().find_map(|d| {
        let units = if d == default {
            driver.split_script(sql)
        } else {
            dbine_driver::sql::split_script(sql, &d)
        };
        refusal_in(driver, &d, sql, units)
    })
}

/// [`refusal`] with one reading: `units` is `sql` split with `d`.
fn refusal_in(
    driver: &dyn Driver,
    d: &ScriptDialect,
    sql: &str,
    units: Vec<ScriptStatement>,
) -> Option<String> {
    if driver.info().dialect == "mysql" {
        // The first byte the markers turned into spaces (none when `/*!`
        // is only in a string or a comment of another kind).
        let open = expose_versioned(sql, d);
        if let Some(at) = sql.bytes().zip(open.bytes()).position(|(a, b)| a != b) {
            let line = 1 + sql[..at].matches('\n').count();
            return Some(format!(
                "--atomic no puede con este script: la línea {line} tiene un comentario /*! … */, código que el servidor ejecuta o salta según su versión"
            ));
        }
    }
    for unit in units {
        if unit.kind == StatementKind::ClientCommand {
            continue;
        }
        let wa = words_at(&unit.text, d);
        let w: Vec<String> = wa.iter().map(|(w, _)| w.clone()).collect();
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
        let mut set_seen = false;
        for (i, word) in ws.iter().enumerate() {
            let next = ws.get(i + 1).copied();
            set_seen |= *word == "set";
            let hit = match *word {
                "commit" | "rollback" | "savepoint" => Some(word.to_uppercase()),
                "prepare" if next == Some("transaction") => Some("PREPARE TRANSACTION".into()),
                // `SET SESSION autocommit = 1`, `SET @@autocommit = 1`, a
                // `SET IMPLICIT_TRANSACTIONS OFF` halfway through a batch.
                w if set_seen && switch_name(w).is_some() => switch_name(w).map(String::from),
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
                return Some(control(line_at(&unit, wa[i].1), &what));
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
    /// Runs code that can do anything, a commit too: a `CALL`, an `EXEC`
    /// (also inside a T-SQL batch), a PL/SQL anonymous block.
    Call,
    /// Anything else: what it did isn't known.
    Other,
}

/// The words a T-SQL statement starts with (a batch that starts with any
/// other calls a procedure).
const TSQL_STATEMENTS: &[&str] = &[
    "alter",
    "backup",
    "begin",
    "break",
    "bulk",
    "checkpoint",
    "close",
    "commit",
    "continue",
    "create",
    "dbcc",
    "deallocate",
    "declare",
    "delete",
    "deny",
    "disable",
    "drop",
    "enable",
    "end",
    "exec",
    "execute",
    "fetch",
    "get",
    "goto",
    "grant",
    "if",
    "insert",
    "kill",
    "merge",
    "move",
    "open",
    "print",
    "raiserror",
    "readtext",
    "receive",
    "reconfigure",
    "restore",
    "return",
    "revert",
    "revoke",
    "rollback",
    "save",
    "select",
    "send",
    "set",
    "setuser",
    "shutdown",
    "throw",
    "truncate",
    "update",
    "updatetext",
    "use",
    "waitfor",
    "while",
    "with",
    "writetext",
];

pub(crate) fn unit_kind(text: &str, d: &ScriptDialect) -> UnitKind {
    let w = words(text, d);
    let ws: Vec<&str> = w.iter().map(String::as_str).collect();
    if defines_code(&w) {
        return UnitKind::Structure;
    }
    // `EXECUTE AS`, `GRANT EXECUTE ON|TO` aren't calls.
    let runs = |i: usize| !matches!(ws.get(i + 1), Some(&("on" | "to" | "as")));
    match ws.as_slice() {
        ["call", ..] => return UnitKind::Call,
        ["exec" | "execute", ..] if runs(0) => return UnitKind::Call,
        ["begin" | "declare", ..] if d.batch == BatchLine::Slash => return UnitKind::Call,
        _ => {}
    }
    // A T-SQL batch holds several statements, and one that starts with a
    // name that isn't a statement's word calls that procedure (`sp_rename
    // 'a', 'b'`).
    if d.batch == BatchLine::Go
        && (ws
            .iter()
            .enumerate()
            .any(|(i, w)| matches!(*w, "exec" | "execute") && runs(i))
            || ws.first().is_some_and(|w| !TSQL_STATEMENTS.contains(w)))
    {
        return UnitKind::Call;
    }
    match ws.as_slice() {
        ["select" | "show" | "explain" | "describe" | "desc" | "values" | "table", ..] => {
            UnitKind::Read
        }
        ["insert" | "update" | "delete" | "merge" | "upsert" | "replace" | "with", ..] => {
            UnitKind::Dml
        }
        ["set", "autocommit", ..] => UnitKind::Structure,
        ["create" | "alter" | "drop" | "truncate" | "rename" | "grant" | "revoke" | "comment"
        | "analyze" | "optimize" | "repair" | "flush" | "lock" | "unlock" | "start" | "commit"
        | "rollback" | "install" | "uninstall" | "cache", ..] => UnitKind::Structure,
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
        let n = self.kinds.len();
        let last = self.failed_at.min(n.saturating_sub(1));
        if n == 0 || u > last {
            return Undone::Unsure;
        }
        let idle = |k: usize| self.in_transaction.get(k).copied().flatten() == Some(false);
        let call_in = |to: usize| (u..=to).any(|k| self.kinds[k] == UnitKind::Call);
        // The session's word first: idle after a unit that ran means a
        // commit, unless a procedure could have rolled back instead.
        if let Some(k) = (u..self.failed_at.min(n)).find(|&k| idle(k)) {
            return if call_in(k) {
                Undone::Unsure
            } else {
                Undone::No
            };
        }
        // Idle right after the unit that failed: the engine ended the
        // transaction (a deadlock, SQL Server's XACT_ABORT), or committed
        // before running it (MySQL's structure statements).
        let idle_at_failure = self.failed_at < n && idle(self.failed_at);
        if self.ddl_too {
            // A procedure can commit.
            return if call_in(last) || idle_at_failure {
                Undone::Unsure
            } else {
                Undone::Yes
            };
        }
        // Structure statements commit by themselves, and what came before
        // them; the one that failed too (MySQL and Oracle commit first).
        match self.kinds[u] {
            UnitKind::Structure => return Undone::No,
            UnitKind::Call | UnitKind::Other => return Undone::Unsure,
            UnitKind::Read | UnitKind::Dml => {}
        }
        let (mut unsure, mut call) = (idle_at_failure, false);
        for k in u + 1..=last {
            match self.kinds[k] {
                // After a call that may have rolled back: not known.
                UnitKind::Structure if call => return Undone::Unsure,
                UnitKind::Structure => return Undone::No,
                UnitKind::Call => (unsure, call) = (true, true),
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
        // Idle right after the failure: the engine may have rolled back or
        // committed, not known.
        let undo = Undo::new(
            &u,
            &d,
            vec![Some(true), Some(true), Some(false)],
            Some(2),
            false,
        );
        assert_eq!(
            (undo.of(0), undo.overall()),
            (Undone::Unsure, Undone::Unsure)
        );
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
            ("CALL p()", UnitKind::Call),
            ("SET @a = 1", UnitKind::Other),
        ] {
            assert_eq!(unit_kind(sql, &d), kind, "{sql}");
        }
        let t = driver("sqlserver").script_dialect();
        for (sql, kind) in [
            ("EXEC p", UnitKind::Call),
            ("DELETE FROM t\nEXECUTE p 1", UnitKind::Call),
            (
                "BEGIN TRY\n  SELECT 1\nEND TRY\nBEGIN CATCH\nEND CATCH",
                UnitKind::Other,
            ),
            ("GRANT EXECUTE ON p TO u", UnitKind::Structure),
            ("EXECUTE AS USER = 'u'", UnitKind::Other),
            ("CREATE PROCEDURE p AS EXEC q", UnitKind::Structure),
            ("sp_rename 'a', 'b'", UnitKind::Call),
            ("dbo.p 1", UnitKind::Call),
            ("UPDATE t SET a = 1", UnitKind::Dml),
        ] {
            assert_eq!(unit_kind(sql, &t), kind, "{sql}");
        }
        // PL/SQL anonymous blocks run anything, as a CALL.
        let o = driver("oracle").script_dialect();
        for sql in [
            "BEGIN\n  NULL;\nEND;",
            "DECLARE\n  n NUMBER;\nBEGIN\n  NULL;\nEND;",
        ] {
            assert_eq!(unit_kind(sql, &o), UnitKind::Call, "{sql}");
        }
    }

    #[test]
    fn transaction_switches_anywhere_are_refused() {
        for (id, sql, what) in [
            (
                "mysql",
                "UPDATE t SET a = 1;\nSET SESSION autocommit = 1;",
                "AUTOCOMMIT",
            ),
            ("mysql", "SET @@autocommit = 1;", "AUTOCOMMIT"),
            (
                "sqlserver",
                "DELETE FROM t\nSET IMPLICIT_TRANSACTIONS OFF\n",
                "IMPLICIT_TRANSACTIONS",
            ),
            (
                "postgres",
                "PREPARE TRANSACTION 'x';",
                "PREPARE TRANSACTION",
            ),
            ("postgres", "COMMIT PREPARED 'x';", "COMMIT"),
            ("postgres", "ROLLBACK PREPARED 'x';", "ROLLBACK"),
        ] {
            let e = refused(id, sql).unwrap_or_else(|| panic!("{id}: {sql}"));
            assert!(
                e.contains(what) && e.contains("maneja la transacción"),
                "{id} {sql}: {e}"
            );
        }
        // The line of the switch, inside a batch.
        let e = refused(
            "sqlserver",
            "DELETE FROM t\nSET IMPLICIT_TRANSACTIONS OFF\n",
        )
        .unwrap();
        assert!(e.contains("línea 2 (IMPLICIT_TRANSACTIONS)"), "{e}");
        // Reading it isn't switching it.
        assert_eq!(refused("mysql", "SELECT @@autocommit;"), None);
    }

    /// MySQL runs what's inside `/*! … */`: it can't be read beforehand.
    #[test]
    fn mysql_versioned_comments_are_refused() {
        let e = refused("mysql", "DELETE FROM t;\n/*!40101 SET autocommit = 1 */;").unwrap();
        assert!(e.contains("/*!"), "{e}");
        let e = refused("mysql", "/*!50003 CREATE TABLE x (a int) */;").unwrap();
        assert!(e.contains("/*!"), "{e}");
        // In a string it's text; elsewhere it's a comment.
        assert_eq!(refused("mysql", "INSERT INTO t VALUES ('/*! x */');"), None);
        let e = refused(
            "mysql",
            "DELETE FROM t;\n\n/*M!100101 SET autocommit = 1 */;",
        )
        .unwrap();
        assert!(e.contains("línea 3"), "{e}");
        assert_eq!(refused("postgres", "/*! nota */ DELETE FROM t;"), None);
    }

    /// The run's session may read strings in a runtime mode of its own: a
    /// `COMMIT` that any of the driver's modes reads outside a string
    /// refuses the script.
    #[test]
    fn a_commit_hidden_from_one_string_mode_is_refused() {
        // PostgreSQL with standard_conforming_strings off: `\'` escapes.
        let e = refused("postgres", "SELECT '\\''; COMMIT; -- '").unwrap();
        assert!(e.contains("COMMIT"), "{e}");
        // MySQL with NO_BACKSLASH_ESCAPES: `\` is a plain character.
        let e = refused("mysql", "SELECT 'a\\' ; COMMIT; # '").unwrap();
        assert!(e.contains("COMMIT"), "{e}");
        // A string every mode reads the same way stays text.
        assert_eq!(
            refused("postgres", "INSERT INTO t VALUES ('commit');"),
            None
        );
        assert_eq!(refused("mysql", "INSERT INTO t VALUES ('commit');"), None);
    }

    /// A procedure can commit: what ran up to a CALL or EXEC isn't known,
    /// also where structure statements roll back.
    #[test]
    fn a_call_makes_what_came_before_unknown() {
        let (u, d) = units(
            "postgres",
            "DELETE FROM a;\nCALL p();\nINSERT INTO missing VALUES (1);",
        );
        let undo = Undo::new(&u, &d, vec![Some(true); 3], Some(2), true);
        assert_eq!(
            (undo.of(0), undo.of(1), undo.overall()),
            (Undone::Unsure, Undone::Unsure, Undone::Unsure)
        );
        let (u, d) = units(
            "sqlserver",
            "DELETE FROM a\nGO\nEXEC p\nGO\nINSERT INTO missing VALUES (1)\nGO\n",
        );
        let undo = Undo::new(&u, &d, vec![Some(true); 3], Some(2), true);
        assert_eq!(undo.of(0), Undone::Unsure);
        // An Oracle block runs anything: like a CALL.
        let (u, d) = units(
            "oracle",
            "BEGIN\n  UPDATE t SET a = 1;\nEND;\n/\nINSERT INTO missing VALUES (1)\n/\n",
        );
        let undo = Undo::new(&u, &d, vec![None; 2], Some(1), false);
        assert_eq!(undo.of(0), Undone::Unsure);
    }

    /// The transaction gone right after the statement that failed (a
    /// deadlock, SQL Server's XACT_ABORT) isn't a commit: not known.
    #[test]
    fn idle_after_the_failure_is_not_known() {
        let (u, d) = units(
            "postgres",
            "DELETE FROM a;\nINSERT INTO missing VALUES (1);",
        );
        let undo = Undo::new(&u, &d, vec![Some(true), Some(false)], Some(1), true);
        assert_eq!(
            (undo.of(0), undo.overall()),
            (Undone::Unsure, Undone::Unsure)
        );
        let (u, d) = units("mysql", "DELETE FROM a;\nINSERT INTO missing VALUES (1);");
        let undo = Undo::new(&u, &d, vec![Some(true), Some(false)], Some(1), false);
        assert_eq!(undo.of(0), Undone::Unsure);
        // A structure statement that failed on MySQL committed first.
        let (u, d) = units("mysql", "DELETE FROM a;\nDROP TABLE missing;");
        let undo = Undo::new(&u, &d, vec![Some(true), Some(false)], Some(1), false);
        assert_eq!(undo.of(0), Undone::No);
    }

    /// Reads, then a structure statement that fails: nothing was written.
    #[test]
    fn a_failing_structure_statement_after_reads_undid_all() {
        let (u, d) = units("mysql", "SELECT 1;\nDROP TABLE missing;");
        let undo = Undo::new(&u, &d, vec![None, None], Some(1), false);
        assert_eq!(undo.overall(), Undone::Yes);
    }
}
