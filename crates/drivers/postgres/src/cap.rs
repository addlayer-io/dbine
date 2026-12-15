//! The editor's display cap: a read that stops at the first row past it
//! ([`QueryOutcome::stop_at_cap`](dbine_driver::QueryOutcome)) runs as a
//! server-side cursor, so the server produces and sends only `cap + 1`
//! rows, whatever the result's size:
//!
//! ```sql
//! BEGIN READ ONLY;                        -- autocommit
//! SET LOCAL cursor_tuple_fraction = 1;    -- the plan of a whole read
//! DECLARE dbine_cap NO SCROLL CURSOR FOR
//! <the statement>
//! ;
//! FETCH 5001 FROM dbine_cap;
//! CLOSE dbine_cap;
//! COMMIT
//! ```
//!
//! One simple query, one round trip; the cells come as text, exactly as a
//! plain run shows them. `cursor_tuple_fraction = 1` keeps the plan the
//! statement gets when it runs whole (a cursor's default, 0.1, prefers
//! fast-start plans): the first rows are the same rows, in the same order.
//!
//! Inside the user's open transaction there is no `BEGIN`/`COMMIT`: the
//! cursor runs under `SAVEPOINT dbine_cap`, released when it worked and
//! rolled back to when it failed or was cancelled, so the transaction is
//! never left aborted. `cursor_tuple_fraction` is read first and put back
//! after (`SET LOCAL` would outlive the savepoint's release).
//!
//! An error the wrapping causes (a statement a cursor doesn't take, a read
//! that writes after all and meets `READ ONLY`) runs the statement again
//! the plain way; an error of the statement itself is reported where it is
//! in the user's text.

use crate::script;
use crate::Variant;
use dbine_driver::Error;
use tokio_postgres::error::SqlState;
use tokio_postgres::Client;

/// The cursor's name, and the savepoint's.
pub(crate) const NAME: &str = "dbine_cap";

/// How a variant's cursor is declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cursor {
    /// It takes `NO SCROLL` (Materialize and RisingWave only know plain
    /// `CURSOR`, which is forward-only there anyway).
    pub no_scroll: bool,
    /// It has PostgreSQL's planner setting `cursor_tuple_fraction`.
    pub fraction: bool,
    /// It has savepoints: inside an open transaction the cursor runs under
    /// one. Without them, a read in an open transaction isn't capped.
    pub savepoint: bool,
    /// Its errors don't follow PostgreSQL's SQLSTATEs and positions
    /// (streaming engines, CrateDB): any error reruns the statement the
    /// plain way, which reports it as it always did.
    pub retry_any: bool,
}

impl Variant {
    /// The cursor that stops this variant's reads at the cap, or `None`
    /// when it reads whole results (each one checked against a live server:
    /// the variants without a test server stay as they were).
    pub(crate) fn cap_cursor(self) -> Option<Cursor> {
        const PG: Cursor = Cursor {
            no_scroll: true,
            fraction: true,
            savepoint: true,
            retry_any: false,
        };
        match self {
            // PostgreSQL itself, its managed services and distributions
            // (PostgreSQL's own executor), and the forks checked live.
            Variant::Postgres
            | Variant::AlloyDb
            | Variant::CloudSql
            | Variant::Aurora
            | Variant::Edb
            | Variant::Fujitsu
            | Variant::Timescale
            | Variant::Yugabyte
            | Variant::OpenGauss
            | Variant::Greengage
            | Variant::Greenplum => Some(PG),
            // "the configuration setting "cursor_tuple_fraction" is not
            // supported".
            Variant::Cockroach => Some(Cursor {
                fraction: false,
                ..PG
            }),
            Variant::CrateDb => Some(Cursor {
                fraction: false,
                savepoint: false,
                retry_any: true,
                ..PG
            }),
            // "Expected CURSOR, found NO".
            Variant::Materialize | Variant::RisingWave => Some(Cursor {
                no_scroll: false,
                fraction: false,
                savepoint: false,
                retry_any: true,
            }),
            // Redshift materializes a cursor's whole result on its leader
            // node, with a size limit; the rest have no test server.
            Variant::Redshift
            | Variant::Kingbase
            | Variant::Denodo
            | Variant::Cloudberry
            | Variant::Yellowbrick
            | Variant::H2 => None,
        }
    }
}

/// Verbs a cursor takes (`SHOW`, `EXPLAIN` read whole).
pub(crate) fn takes(verb: &str) -> bool {
    matches!(verb, "select" | "values" | "table")
}

/// The biggest cap a `FETCH` is asked for.
const MAX_CAP: usize = 1_000_000_000;

/// The text that runs `statement` as a capped cursor, and where things are
/// in it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Wrapped {
    pub text: String,
    /// Byte range of the statement in `text`.
    pub at: usize,
    pub len: usize,
    /// Index (among the statements of `text`) of the one whose rows are
    /// the result: the `FETCH`.
    pub fetch: usize,
    /// Index of the one that reads `cursor_tuple_fraction` (in an open
    /// transaction).
    pub setting: Option<usize>,
    pub in_tx: bool,
}

/// `statement` (one statement, no terminator) as a cursor that stops at
/// row `max_rows + 1`. `in_tx`: inside the user's open transaction.
pub(crate) fn wrap(c: Cursor, statement: &str, max_rows: usize, in_tx: bool) -> Option<Wrapped> {
    if max_rows >= MAX_CAP || (in_tx && !c.savepoint) {
        return None;
    }
    let body = statement.trim().trim_end_matches(';').trim_end();
    if body.is_empty() {
        return None;
    }
    let mut lead: Vec<String> = Vec::new();
    let mut setting = None;
    if in_tx {
        lead.push(format!("SAVEPOINT {NAME}"));
        if c.fraction {
            setting = Some(lead.len());
            lead.push("SELECT pg_catalog.current_setting('cursor_tuple_fraction')".into());
        }
    } else {
        lead.push("BEGIN READ ONLY".into());
    }
    if c.fraction {
        lead.push("SET LOCAL cursor_tuple_fraction = 1".into());
    }
    let declare = if c.no_scroll {
        format!("DECLARE {NAME} NO SCROLL CURSOR FOR\n")
    } else {
        format!("DECLARE {NAME} CURSOR FOR\n")
    };
    let mut text = String::new();
    for s in &lead {
        text.push_str(s);
        text.push_str(";\n");
    }
    text.push_str(&declare);
    let at = text.len();
    text.push_str(body);
    // On a line of its own: a line comment the statement ends with can't
    // swallow what follows.
    text.push_str(&format!(
        "\n;\nFETCH {} FROM {NAME};\nCLOSE {NAME}",
        max_rows + 1
    ));
    if !in_tx {
        text.push_str(";\nCOMMIT");
    }
    Some(Wrapped {
        text,
        at,
        len: body.len(),
        fetch: lead.len() + 1,
        setting,
        in_tx,
    })
}

/// What ends a capped run inside a transaction once it worked: the
/// planner setting back as it was, and the savepoint released.
pub(crate) fn release(old_fraction: Option<&str>) -> String {
    match old_fraction {
        Some(v) => format!(
            "SET LOCAL cursor_tuple_fraction = '{}';\nRELEASE SAVEPOINT {NAME}",
            v.replace('\'', "''")
        ),
        None => format!("RELEASE SAVEPOINT {NAME}"),
    }
}

/// What ends a capped run that failed: the read-only transaction rolled
/// back, or the user's transaction back to before the cursor (its setting
/// too), as it was.
pub(crate) fn undo(in_tx: bool) -> String {
    if in_tx {
        format!("ROLLBACK TO SAVEPOINT {NAME};\nRELEASE SAVEPOINT {NAME}")
    } else {
        "ROLLBACK".into()
    }
}

/// What to do with a capped run's error.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The wrapping caused it: run the statement the plain way (the error
    /// is what to report if the wrapping can't be undone).
    Plain(Error),
    /// The statement's own error (placed in the user's text), or a cancel.
    Report(Error),
}

/// SQLSTATEs the wrapping causes, not the statement: a read that writes
/// after all (a function) meeting `READ ONLY`, a statement a cursor doesn't
/// take (a data-modifying `WITH`, an engine's unsupported cursor), a user's
/// own cursor or savepoint with the same name.
const WRAPPING: &[SqlState] = &[
    SqlState::READ_ONLY_SQL_TRANSACTION,
    SqlState::FEATURE_NOT_SUPPORTED,
    SqlState::INVALID_CURSOR_DEFINITION,
    SqlState::DUPLICATE_CURSOR,
    SqlState::INVALID_CURSOR_NAME,
    SqlState::S_E_INVALID_SPECIFICATION,
];

/// `e`, from running `w`: the wrapping's, or the statement's (moved to
/// where the statement is in `sql`: it starts at byte `start`).
pub(crate) fn failure(
    e: tokio_postgres::Error,
    w: &Wrapped,
    c: Cursor,
    sql: &str,
    start: usize,
) -> Failure {
    let wrapping = e
        .as_db_error()
        .is_some_and(|db| WRAPPING.contains(db.code()));
    let mut se = match script::statement_error(e, &w.text) {
        Error::Statement(se) => se,
        // A cancel, a lost connection.
        other => return Failure::Report(other),
    };
    if se.fatal {
        return Failure::Report(Error::Statement(se));
    }
    let placed = se
        .offset
        .map(|o| (o >= w.at && o <= w.at + w.len).then(|| start + (o - w.at)));
    if wrapping || (c.retry_any && !w.in_tx) || placed == Some(None) {
        // Placed in the wrapping, or caused by it.
        se.offset = None;
        se.line = None;
        return Failure::Plain(Error::Statement(se));
    }
    if let Some(Some(o)) = placed {
        se.offset = Some(o);
        se.line = Some(line_of(sql, o));
    }
    Failure::Report(Error::Statement(se))
}

fn line_of(text: &str, offset: usize) -> u32 {
    text.as_bytes()[..offset.min(text.len())]
        .iter()
        .filter(|&&c| c == b'\n')
        .count() as u32
        + 1
}

/// Undoes a capped run that is dropped half-way (a timeout, the app gave
/// up after a cancel): `ROLLBACK` (or `ROLLBACK TO` the savepoint) queued
/// after what is in flight, without waiting, so the session is never left
/// inside the read-only transaction or an aborted one.
pub(crate) struct UndoOnDrop<'a> {
    client: Option<&'a Client>,
    in_tx: bool,
}

impl<'a> UndoOnDrop<'a> {
    pub(crate) fn new(client: &'a Client, in_tx: bool) -> Self {
        Self {
            client: Some(client),
            in_tx,
        }
    }

    pub(crate) fn disarm(mut self) {
        self.client = None;
    }
}

impl Drop for UndoOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(client) = self.client {
            // What tokio-postgres's own `Transaction` does when dropped.
            client.__private_api_rollback(self.in_tx.then_some(NAME));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pg() -> Cursor {
        Variant::Postgres.cap_cursor().unwrap()
    }

    #[test]
    fn autocommit_reads_run_in_a_read_only_transaction() {
        let w = wrap(pg(), "select * from t;  ", 5000, false).unwrap();
        assert_eq!(
            w.text,
            "BEGIN READ ONLY;\nSET LOCAL cursor_tuple_fraction = 1;\n\
             DECLARE dbine_cap NO SCROLL CURSOR FOR\nselect * from t\n;\n\
             FETCH 5001 FROM dbine_cap;\nCLOSE dbine_cap;\nCOMMIT"
        );
        assert_eq!(&w.text[w.at..w.at + w.len], "select * from t");
        // BEGIN, SET, DECLARE, FETCH.
        assert_eq!((w.fetch, w.setting), (3, None));
    }

    #[test]
    fn reads_in_a_transaction_run_under_a_savepoint() {
        let w = wrap(pg(), "select 1 -- the end", 10, true).unwrap();
        assert_eq!(
            w.text,
            "SAVEPOINT dbine_cap;\nSELECT pg_catalog.current_setting('cursor_tuple_fraction');\n\
             SET LOCAL cursor_tuple_fraction = 1;\nDECLARE dbine_cap NO SCROLL CURSOR FOR\n\
             select 1 -- the end\n;\nFETCH 11 FROM dbine_cap;\nCLOSE dbine_cap"
        );
        assert_eq!((w.fetch, w.setting), (4, Some(1)));
        assert_eq!(
            release(Some("0.1")),
            "SET LOCAL cursor_tuple_fraction = '0.1';\nRELEASE SAVEPOINT dbine_cap"
        );
        assert_eq!(
            undo(true),
            "ROLLBACK TO SAVEPOINT dbine_cap;\nRELEASE SAVEPOINT dbine_cap"
        );
        assert_eq!(undo(false), "ROLLBACK");
    }

    /// Each variant's own spelling: CockroachDB has no planner setting,
    /// Materialize and RisingWave no `NO SCROLL` nor savepoints.
    #[test]
    fn variants_declare_what_they_take() {
        let w = wrap(
            Variant::Cockroach.cap_cursor().unwrap(),
            "select 1",
            3,
            true,
        )
        .unwrap();
        assert!(!w.text.contains("cursor_tuple_fraction"), "{}", w.text);
        assert!(w.text.contains("NO SCROLL"));
        assert_eq!((w.fetch, w.setting), (2, None));
        let mz = Variant::Materialize.cap_cursor().unwrap();
        let w = wrap(mz, "select 1", 3, false).unwrap();
        assert!(
            w.text.contains("DECLARE dbine_cap CURSOR FOR\n"),
            "{}",
            w.text
        );
        assert_eq!(w.fetch, 2);
        // No savepoints: a read in an open transaction reads whole.
        assert_eq!(wrap(mz, "select 1", 3, true), None);
        for v in [Variant::Redshift, Variant::Denodo, Variant::H2] {
            assert_eq!(v.cap_cursor(), None, "{v:?}");
        }
        assert_eq!(wrap(pg(), "  ;", 3, false), None);
        assert_eq!(wrap(pg(), "select 1", MAX_CAP, false), None);
    }

    #[test]
    fn only_queries_take_a_cursor() {
        for v in ["select", "values", "table"] {
            assert!(takes(v));
        }
        for v in ["show", "explain", "insert", "update", "delete", "call", ""] {
            assert!(!takes(v), "{v}");
        }
    }

    #[test]
    fn errors_are_placed_in_the_users_text() {
        assert_eq!(line_of("a\nb\nc", 4), 3);
        assert_eq!(line_of("a", 99), 1);
    }
}
