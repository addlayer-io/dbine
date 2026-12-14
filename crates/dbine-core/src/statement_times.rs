//! How long each statement took (`statement_times`), per connection and
//! database, and the estimate of its next run: the editor's "≈ 2 min" (#231).
//!
//! A statement is known by its [`crate::fingerprint`]s, never by its text:
//! the table holds no SQL. Local to the machine, like the history: not part
//! of a backup or of the sync.

use crate::fingerprint::{fingerprint, Fingerprint};
use crate::state::{db_err, now, StateStore};
use crate::Result;
use rusqlite::params;

/// The table and its indexes, created on open (older state files gain them
/// then).
pub(crate) const TABLE: &str = "CREATE TABLE IF NOT EXISTS statement_times (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    connection_id TEXT NOT NULL,
    database      TEXT NOT NULL,
    exact         TEXT NOT NULL,
    loose         TEXT NOT NULL,
    duration_ms   INTEGER NOT NULL,
    ok            INTEGER NOT NULL,
    at            TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS statement_times_by_exact ON statement_times(connection_id, database, exact);
CREATE INDEX IF NOT EXISTS statement_times_by_loose ON statement_times(connection_id, database, loose);";

/// Runs kept per statement (connection, database and exact fingerprint).
pub const KEPT_PER_STATEMENT: i64 = 20;

/// Rows kept in all (the oldest go first), whatever the statements.
const TIMES_MAX: i64 = 50_000;

/// Durations an estimate is the median of: the last successful ones.
const MEDIAN_OF: i64 = 20;

/// One statement that ended, to record.
#[derive(Debug, Clone, PartialEq)]
pub struct StatementTime {
    /// The statement as it ran (one unit of the script).
    pub sql: String,
    pub duration_ms: u64,
    /// It ended without an error.
    pub ok: bool,
}

/// Where a local estimate comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateSource {
    /// Past runs of this very statement on this connection and database.
    History,
    /// Past runs of the same statement with other values.
    Similar,
}

impl EstimateSource {
    /// Its name in the UI's `StatementEta.source`.
    pub fn as_str(self) -> &'static str {
        match self {
            EstimateSource::History => "history",
            EstimateSource::Similar => "similar",
        }
    }
}

/// A statement's estimated duration from what DBine recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEstimate {
    pub ms: u64,
    pub source: EstimateSource,
    /// How many durations the median is over.
    pub runs: u32,
}

/// The median of `v` (the mean of the middle two when even), `None` when
/// empty.
pub fn median(v: &mut [u64]) -> Option<u64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let m = v.len() / 2;
    Some(if v.len() % 2 == 1 {
        v[m]
    } else {
        // Without overflow, rounded half up.
        v[m - 1] / 2 + v[m] / 2 + (v[m - 1] % 2 + v[m] % 2).div_ceil(2)
    })
}

impl StateStore {
    /// Records the statements of one run that ended, on `connection_id` and
    /// `database`, in one transaction. Each statement keeps its last
    /// [`KEPT_PER_STATEMENT`] runs. Statements that are only comments are
    /// skipped. Not a change to sync: no `touch()`, no notification.
    pub fn record_statement_times(
        &self,
        connection_id: &str,
        database: &str,
        times: &[StatementTime],
    ) -> Result<()> {
        if !times.iter().any(|t| fingerprint(&t.sql).is_some()) {
            return Ok(());
        }
        let mut c = self.lock()?;
        let tx = c.transaction().map_err(db_err)?;
        write_statement_times(&tx, connection_id, database, times)?;
        tx.commit().map_err(db_err)
    }
}

/// Writes the statements of one run that ended inside the caller's
/// transaction (see [`StateStore::record_statement_times`]).
pub(crate) fn write_statement_times(
    tx: &rusqlite::Connection,
    connection_id: &str,
    database: &str,
    times: &[StatementTime],
) -> Result<()> {
    let rows: Vec<(Fingerprint, &StatementTime)> = times
        .iter()
        .filter_map(|t| fingerprint(&t.sql).map(|f| (f, t)))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let at = now();
    let mut last = 0;
    for (f, t) in &rows {
        tx.execute(
                "INSERT INTO statement_times (connection_id, database, exact, loose, duration_ms, ok, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    connection_id,
                    database,
                    f.exact,
                    f.loose,
                    t.duration_ms.min(i64::MAX as u64) as i64,
                    t.ok,
                    at
                ],
            )
            .map_err(db_err)?;
        last = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM statement_times
                  WHERE connection_id = ?1 AND database = ?2 AND exact = ?3
                    AND id NOT IN (SELECT id FROM statement_times
                                    WHERE connection_id = ?1 AND database = ?2 AND exact = ?3
                                    ORDER BY id DESC LIMIT ?4)",
            params![connection_id, database, f.exact, KEPT_PER_STATEMENT],
        )
        .map_err(db_err)?;
    }
    // Like the history: now and then, the oldest rows over the cap go.
    if last / 200 != (last - rows.len() as i64) / 200 {
        tx.execute(
            "DELETE FROM statement_times WHERE id <= ?1",
            [last - TIMES_MAX],
        )
        .map_err(db_err)?;
    }
    Ok(())
}

impl StateStore {
    /// The estimate of `sql` on `connection_id` and `database`: the median
    /// of the last successful runs of the same statement, else of the same
    /// statement with other values ([`EstimateSource::Similar`]). `None`
    /// when DBine never ran it there (or it is only comments).
    pub fn statement_estimate(
        &self,
        connection_id: &str,
        database: &str,
        sql: &str,
    ) -> Result<Option<LocalEstimate>> {
        let Some(f) = fingerprint(sql) else {
            return Ok(None);
        };
        let c = self.lock()?;
        for (column, key, source) in [
            ("exact", &f.exact, EstimateSource::History),
            ("loose", &f.loose, EstimateSource::Similar),
        ] {
            let mut st = c
                .prepare_cached(&format!(
                    "SELECT duration_ms FROM statement_times
                      WHERE connection_id = ?1 AND database = ?2 AND {column} = ?3 AND ok = 1
                      ORDER BY id DESC LIMIT ?4"
                ))
                .map_err(db_err)?;
            let mut durations: Vec<u64> = st
                .query_map(params![connection_id, database, key, MEDIAN_OF], |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(db_err)?
                .map(|r| r.map(|ms| ms.max(0) as u64))
                .collect::<rusqlite::Result<_>>()
                .map_err(db_err)?;
            if let Some(ms) = median(&mut durations) {
                return Ok(Some(LocalEstimate {
                    ms,
                    source,
                    runs: durations.len() as u32,
                }));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ran(sql: &str, ms: u64) -> StatementTime {
        StatementTime {
            sql: sql.into(),
            duration_ms: ms,
            ok: true,
        }
    }

    fn count(s: &StateStore, sql: &str) -> i64 {
        s.lock().unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn the_median_of_odd_and_even_counts() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [7]), Some(7));
        assert_eq!(median(&mut [9, 1, 5]), Some(5));
        assert_eq!(median(&mut [4, 1, 3, 2]), Some(3), "2.5 rounds up");
        assert_eq!(median(&mut [10, 20]), Some(15));
        assert_eq!(median(&mut [u64::MAX, u64::MAX]), Some(u64::MAX));
    }

    #[test]
    fn the_estimate_is_the_median_of_the_same_statements_successful_runs() {
        let s = StateStore::open_in_memory().unwrap();
        assert_eq!(s.statement_estimate("c", "db", "SELECT 1").unwrap(), None);
        s.record_statement_times(
            "c",
            "db",
            &[
                ran("SELECT * FROM t WHERE id = 1", 100),
                ran("SELECT  *  FROM t WHERE id = 1;", 300),
                ran("-- again\nSELECT * FROM t WHERE id = 1", 200),
                StatementTime {
                    sql: "SELECT * FROM t WHERE id = 1".into(),
                    duration_ms: 90_000,
                    ok: false,
                },
            ],
        )
        .unwrap();
        let e = s
            .statement_estimate("c", "db", "select * FROM t WHERE id = 1")
            .unwrap();
        assert_eq!(e, None, "case is part of the statement");
        let e = s
            .statement_estimate("c", "db", "SELECT * FROM t WHERE id = 1 ;")
            .unwrap()
            .unwrap();
        assert_eq!(
            e,
            LocalEstimate {
                ms: 200,
                source: EstimateSource::History,
                runs: 3
            },
            "the failed run doesn't count"
        );
        // Another connection or database knows nothing of it.
        assert_eq!(
            s.statement_estimate("c", "otra", "SELECT * FROM t WHERE id = 1")
                .unwrap(),
            None
        );
        assert_eq!(
            s.statement_estimate("c2", "db", "SELECT * FROM t WHERE id = 1")
                .unwrap(),
            None
        );
    }

    #[test]
    fn other_values_give_a_similar_estimate() {
        let s = StateStore::open_in_memory().unwrap();
        s.record_statement_times(
            "c",
            "db",
            &[
                ran("SELECT * FROM t WHERE id IN (1, 2)", 1_000),
                ran("SELECT * FROM t WHERE id IN (3)", 3_000),
                ran("SELECT * FROM t WHERE id IN (4, 5, 6)", 2_000),
            ],
        )
        .unwrap();
        let e = s
            .statement_estimate("c", "db", "SELECT * FROM t WHERE id IN (7, 8, 9, 10)")
            .unwrap()
            .unwrap();
        assert_eq!(
            e,
            LocalEstimate {
                ms: 2_000,
                source: EstimateSource::Similar,
                runs: 3
            }
        );
        // The exact statement wins once it has run.
        s.record_statement_times(
            "c",
            "db",
            &[ran("SELECT * FROM t WHERE id IN (7, 8, 9, 10)", 50)],
        )
        .unwrap();
        let e = s
            .statement_estimate("c", "db", "SELECT * FROM t WHERE id IN (7, 8, 9, 10)")
            .unwrap()
            .unwrap();
        assert_eq!((e.ms, e.source, e.runs), (50, EstimateSource::History, 1));
        // Only failures: nothing to go by.
        s.record_statement_times(
            "c",
            "db",
            &[StatementTime {
                sql: "DROP TABLE x".into(),
                duration_ms: 5,
                ok: false,
            }],
        )
        .unwrap();
        assert_eq!(
            s.statement_estimate("c", "db", "DROP TABLE x").unwrap(),
            None
        );
    }

    #[test]
    fn each_statement_keeps_its_last_runs() {
        let s = StateStore::open_in_memory().unwrap();
        let runs: Vec<StatementTime> = (1..=30).map(|i| ran("SELECT 1", i)).collect();
        s.record_statement_times("c", "db", &runs).unwrap();
        s.record_statement_times("c", "db", &[ran("SELECT 2", 7)])
            .unwrap();
        assert_eq!(
            count(
                &s,
                "SELECT COUNT(*) FROM statement_times WHERE duration_ms <= 30 AND duration_ms <> 7"
            ),
            KEPT_PER_STATEMENT
        );
        assert_eq!(
            count(
                &s,
                "SELECT MIN(duration_ms) FROM statement_times WHERE duration_ms > 7"
            ),
            11
        );
        assert_eq!(count(&s, "SELECT COUNT(*) FROM statement_times"), 21);
        // The median of the 20 kept: 11..=30.
        let e = s
            .statement_estimate("c", "db", "SELECT 1")
            .unwrap()
            .unwrap();
        assert_eq!((e.ms, e.runs), (21, 20));
        // Comments alone aren't a statement.
        s.record_statement_times("c", "db", &[ran("-- nada", 1)])
            .unwrap();
        assert_eq!(count(&s, "SELECT COUNT(*) FROM statement_times"), 21);
    }

    #[test]
    fn the_table_holds_no_sql() {
        let s = StateStore::open_in_memory().unwrap();
        s.record_statement_times("c", "db", &[ran("SELECT 'secreto'", 1)])
            .unwrap();
        let (exact, loose): (String, String) = s
            .lock()
            .unwrap()
            .query_row("SELECT exact, loose FROM statement_times", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert!(!exact.contains("secreto") && !loose.contains("secreto"));
        assert_eq!((exact.len(), loose.len()), (64, 64));
    }

    #[test]
    fn clearing_the_history_clears_the_times() {
        let s = StateStore::open_in_memory().unwrap();
        s.record_statement_times("c", "db", &[ran("SELECT 1", 1)])
            .unwrap();
        s.delete_history(Some(&[1i64][..])).unwrap();
        assert_eq!(count(&s, "SELECT COUNT(*) FROM statement_times"), 1);
        s.delete_history(None).unwrap();
        assert_eq!(count(&s, "SELECT COUNT(*) FROM statement_times"), 0);
    }
}
