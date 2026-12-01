//! What MySQL and MariaDB report about how long a statement takes (#231):
//!
//! - [`dbine_driver::Session::own_process_id`]: the connection id
//!   (`CONNECTION_ID()`, known since the handshake), as `processes` lists
//!   the session.
//! - [`dbine_driver::Session::statement_progress`]:
//!   - MySQL: the thread's current stage in
//!     `performance_schema.events_stages_current` with its
//!     `WORK_COMPLETED / WORK_ESTIMATED` (InnoDB's ALTER TABLE stages and
//!     the like). Only with that consumer on (it's off by default) and the
//!     stage instruments: otherwise nothing.
//!   - MariaDB: its row in `information_schema.PROCESSLIST`, for the
//!     statements that report progress (ALTER TABLE, LOAD DATA, CHECK and
//!     REPAIR TABLE…): `PROGRESS` is that of the current `STAGE` of
//!     `MAX_STAGE`, so the statement's percent counts each stage alike (as
//!     SHOW PROCESSLIST's `Progress` does), and the phase is its `STATE`
//!     with the stage.
//! - [`dbine_driver::Session::statement_stats`]: MySQL 8.0.4+ only:
//!   `events_statements_summary_by_digest` by `STATEMENT_DIGEST(?)`, the
//!   server's own digest of the text, with its runs (`COUNT_STAR`) and time
//!   (`SUM_TIMER_WAIT`, ps) over every schema. MariaDB has no such function
//!   and its `DIGEST_TEXT` (normalized, cut at 1024 bytes) can't be
//!   matched reliably: nothing there, nor on older MySQL.
//!
//! A read the server refuses (no performance_schema, no privilege, a text
//! it can't parse) reports nothing; only a lost connection is an error.

use crate::session::{at, MySqlSession};
use crate::Variant;
use dbine_driver::{Error, Result, StatementProgress, StatementStats};
use mysql_async::prelude::Queryable;
use mysql_async::Row;

/// Engines whose sessions report progress.
pub(crate) fn progress_supported(v: Variant) -> bool {
    matches!(v.base(), Variant::MySql | Variant::MariaDb)
}

/// Engines whose sessions report past runs (MySQL 8.0.4+).
pub(crate) fn stats_supported(v: Variant) -> bool {
    v.base() == Variant::MySql
}

/// A read the server refused reports nothing; a lost connection stays an
/// error.
fn quiet<T>(what: &str, v: Variant, r: Result<Option<T>>) -> Result<Option<T>> {
    match r {
        Err(Error::Query(e)) => {
            tracing::debug!("{v:?}: {what} not read: {e}");
            Ok(None)
        }
        other => other,
    }
}

fn number(r: &Row, i: usize) -> Option<f64> {
    at(r, i).and_then(|v| v.trim().parse().ok())
}

pub(crate) fn own_id(s: &MySqlSession) -> Option<String> {
    progress_supported(s.variant).then(|| s.conn.id().to_string())
}

// ---------------------------------------------------------------------------
// Progress

fn progress_sql(v: Variant, id: u64) -> String {
    if v.base() == Variant::MariaDb {
        format!(
            "SELECT PROGRESS, STAGE, MAX_STAGE, STATE FROM information_schema.PROCESSLIST
              WHERE ID = {id} AND MAX_STAGE > 0"
        )
    } else {
        format!(
            "SELECT /*+ MAX_EXECUTION_TIME(2000) */ s.WORK_COMPLETED, s.WORK_ESTIMATED, s.EVENT_NAME
               FROM performance_schema.events_stages_current s
               JOIN performance_schema.threads t ON t.THREAD_ID = s.THREAD_ID
              WHERE t.PROCESSLIST_ID = {id} AND s.WORK_ESTIMATED > 0
              LIMIT 1"
        )
    }
}

/// MySQL's stage: work done of the estimate, and its name.
fn mysql_progress(
    done: Option<f64>,
    estimated: Option<f64>,
    stage: Option<String>,
) -> Option<StatementProgress> {
    let estimated = estimated.filter(|e| *e > 0.0)?;
    Some(StatementProgress {
        percent: Some((done.unwrap_or(0.0) / estimated * 100.0).clamp(0.0, 100.0)),
        remaining_ms: None,
        phase: stage,
        source: "events_stages_current".into(),
    })
}

/// MariaDB's PROCESSLIST row: the progress of its current stage, which
/// stage of how many (from 1), and what it's doing. The statement's
/// percent counts each stage alike, as SHOW PROCESSLIST's `Progress` does.
fn mariadb_progress(
    progress: Option<f64>,
    stage: Option<f64>,
    max_stage: Option<f64>,
    state: Option<String>,
) -> Option<StatementProgress> {
    let max_stage = max_stage.filter(|m| *m > 0.0)?;
    let stage = stage.unwrap_or(1.0).max(1.0);
    let stages = format!("{}/{}", stage as u64, max_stage as u64);
    let done = (stage - 1.0 + progress.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0) / max_stage;
    Some(StatementProgress {
        percent: Some((done * 100.0).clamp(0.0, 100.0)),
        remaining_ms: None,
        phase: Some(match state.filter(|s| !s.is_empty()) {
            Some(s) => format!("{s} ({stages})"),
            None => stages,
        }),
        source: "information_schema.PROCESSLIST".into(),
    })
}

pub(crate) async fn progress(s: &mut MySqlSession, id: &str) -> Result<Option<StatementProgress>> {
    if !progress_supported(s.variant) {
        return Ok(None);
    }
    let n = crate::blocking::session_id(id)?;
    let v = s.variant;
    let read = async {
        let rows = s.rows(&progress_sql(v, n)).await?;
        Ok(rows.first().and_then(|r| {
            if v.base() == Variant::MariaDb {
                mariadb_progress(number(r, 0), number(r, 1), number(r, 2), at(r, 3))
            } else {
                mysql_progress(number(r, 0), number(r, 1), at(r, 2))
            }
        }))
    };
    quiet("progress", v, read.await)
}

// ---------------------------------------------------------------------------
// Statistics

/// The server stops it before the app's 1.5 s are up (the connection stays
/// in step).
const STATS_SQL: &str =
    "SELECT /*+ MAX_EXECUTION_TIME(1400) */ SUM(COUNT_STAR), SUM(SUM_TIMER_WAIT)
   FROM performance_schema.events_statements_summary_by_digest
  WHERE DIGEST = STATEMENT_DIGEST(?)";

/// The digests' runs and time (ps) as the record: nothing without runs.
fn stats_of(runs: Option<f64>, wait_ps: Option<f64>) -> Option<StatementStats> {
    let runs = runs.filter(|n| *n >= 1.0)?;
    Some(StatementStats {
        mean_ms: (wait_ps.unwrap_or(0.0).max(0.0) / runs / 1e9).round() as u64,
        executions: runs as u64,
        source: "events_statements_summary_by_digest".into(),
    })
}

/// `sql` without the blanks around it and its final `;`s.
fn trimmed(sql: &str) -> &str {
    let mut s = sql.trim();
    while let Some(rest) = s.strip_suffix(';') {
        s = rest.trim_end();
    }
    s
}

pub(crate) async fn stats(s: &mut MySqlSession, sql: &str) -> Result<Option<StatementStats>> {
    let text = trimmed(sql);
    // STATEMENT_DIGEST came with 8.0.4.
    if !stats_supported(s.variant) || s.conn.server_version() < (8, 0, 4) || text.is_empty() {
        return Ok(None);
    }
    let v = s.variant;
    let read = async {
        let rows: Vec<Row> = s.conn.exec(STATS_SQL, (text,)).await.map_err(crate::err)?;
        Ok(rows
            .first()
            .and_then(|r| stats_of(number(r, 0), number(r, 1))))
    };
    quiet("statement digests", v, read.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_and_mariadb_report_progress_only_mysql_stats() {
        for v in [
            Variant::MySql,
            Variant::MariaDb,
            Variant::TiDb,
            Variant::OceanBase,
            Variant::SingleStore,
            Variant::StarRocks,
            Variant::Doris,
            Variant::Databend,
            Variant::Manticore,
            Variant::GreptimeDb,
            Variant::AuroraMySql,
            Variant::CloudSqlMySql,
            Variant::VeloDb,
        ] {
            let mysql = matches!(
                v,
                Variant::MySql | Variant::AuroraMySql | Variant::CloudSqlMySql
            );
            assert_eq!(
                progress_supported(v),
                mysql || v == Variant::MariaDb,
                "{v:?}"
            );
            assert_eq!(stats_supported(v), mysql, "{v:?}");
            let caps = crate::design::capabilities(v.base());
            assert_eq!(caps.statement_progress, progress_supported(v), "{v:?}");
            assert_eq!(caps.statement_stats, stats_supported(v), "{v:?}");
        }
    }

    #[test]
    fn progress_reads_each_engines_view() {
        let sql = progress_sql(Variant::MySql, 42);
        assert!(sql.contains("events_stages_current") && sql.contains("t.PROCESSLIST_ID = 42"));
        assert!(sql.contains("WORK_ESTIMATED > 0"));
        let sql = progress_sql(Variant::MariaDb, 42);
        assert!(
            sql.contains("information_schema.PROCESSLIST")
                && sql.contains("ID = 42 AND MAX_STAGE > 0")
        );
        assert_eq!(
            progress_sql(Variant::CloudSqlMySql, 7),
            progress_sql(Variant::MySql, 7)
        );
    }

    #[test]
    fn stages_give_their_percent() {
        let p = mysql_progress(
            Some(30.0),
            Some(120.0),
            Some("stage/innodb/alter table (read PK and internal sort)".into()),
        )
        .unwrap();
        assert_eq!(
            p,
            StatementProgress {
                percent: Some(25.0),
                remaining_ms: None,
                phase: Some("stage/innodb/alter table (read PK and internal sort)".into()),
                source: "events_stages_current".into(),
            }
        );
        // An estimate that grew past it: never over 100.
        assert_eq!(
            mysql_progress(Some(130.0), Some(120.0), None)
                .unwrap()
                .percent,
            Some(100.0)
        );
        assert_eq!(
            mysql_progress(None, Some(10.0), None).unwrap().percent,
            Some(0.0)
        );
        assert_eq!(mysql_progress(Some(1.0), None, None), None);
        assert_eq!(mysql_progress(Some(1.0), Some(0.0), None), None);

        // Half of the copy, the first of four stages (what MariaDB 11.8
        // reports for an ALTER TABLE … ALGORITHM=COPY): 12.5 % of it all.
        let p = mariadb_progress(
            Some(50.0),
            Some(1.0),
            Some(4.0),
            Some("copy to tmp table".into()),
        )
        .unwrap();
        assert_eq!(
            p,
            StatementProgress {
                percent: Some(12.5),
                remaining_ms: None,
                phase: Some("copy to tmp table (1/4)".into()),
                source: "information_schema.PROCESSLIST".into(),
            }
        );
        let p = mariadb_progress(
            Some(0.0),
            Some(2.0),
            Some(4.0),
            Some("Enabling keys".into()),
        );
        assert_eq!(p.unwrap().percent, Some(25.0));
        let p = mariadb_progress(Some(100.0), Some(4.0), Some(4.0), None).unwrap();
        assert_eq!((p.percent, p.phase.as_deref()), (Some(100.0), Some("4/4")));
        // No stage given: the first.
        let p = mariadb_progress(None, None, Some(1.0), Some(String::new())).unwrap();
        assert_eq!((p.percent, p.phase.as_deref()), (Some(0.0), Some("1/1")));
        assert_eq!(
            mariadb_progress(Some(0.0), Some(0.0), Some(0.0), None),
            None
        );
    }

    #[test]
    fn digests_give_the_mean_in_ms() {
        let s = stats_of(Some(4.0), Some(10e12)).unwrap();
        assert_eq!(
            s,
            StatementStats {
                mean_ms: 2500,
                executions: 4,
                source: "events_statements_summary_by_digest".into(),
            }
        );
        assert_eq!(stats_of(None, None), None);
        assert_eq!(stats_of(Some(0.0), Some(0.0)), None);
        assert_eq!(stats_of(Some(2.0), None).unwrap().mean_ms, 0);
        assert!(
            STATS_SQL.contains("DIGEST = STATEMENT_DIGEST(?)")
                && STATS_SQL.contains("MAX_EXECUTION_TIME(1400)")
        );
        assert_eq!(trimmed(" SELECT 1 ;\n"), "SELECT 1");
    }
}
