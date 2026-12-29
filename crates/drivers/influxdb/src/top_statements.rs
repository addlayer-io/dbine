//! "Consultas costosas" for InfluxDB 3 from `system.queries`, the server's
//! log of its latest queries (`--query-log-size`, 1000 by default). It has no
//! normalized text, so runs are added up by their text without values, and
//! no database: the whole server is read.
//!
//! InfluxDB 1.x (`SHOW QUERIES`) only shows what runs now, and 2.x writes its
//! query log to the server's own log: neither keeps a history to read.

use crate::profiler::{iso_duration_ms, text, v3_sql};
use crate::v3::SqlSession;
use dbine_driver::sql::ScriptDialect;
use dbine_driver::statement_runs::{epoch_ms, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementWait, TopStatements, TopStatementsOptions, TopStatementsSupport,
    WaitCategory,
};
use serde_json::Value as J;

/// Starts this module's own reads, to leave them out.
const OWN: &str = "/* dbine top statements */";
/// Queries read, the newest first.
const QUERIES: usize = 10_000;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: false,
    force_plan: false,
};

fn run(cols: &[String], r: &[J]) -> Option<StatementRun> {
    let get = |name: &str| {
        let i = cols.iter().position(|c| c == name)?;
        r.get(i).filter(|v| !v.is_null()).map(text)
    };
    let ms = |name: &str| get(name).as_deref().and_then(iso_duration_ms);
    Some(StatementRun {
        text: get("query_text")?,
        started: get("issue_time").as_deref().and_then(epoch_ms),
        ms: ms("duration")?,
        cpu_ms: ms("compute"),
        waits: ms("permit")
            .map(|ms| StatementWait {
                category: WaitCategory::Other,
                name: "permit_duration".into(),
                ms,
            })
            .into_iter()
            .collect(),
        ..Default::default()
    })
}

pub(crate) async fn read(s: &mut SqlSession, opts: &TopStatementsOptions) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "system.queries".into(),
        support: SUPPORT,
        ..Default::default()
    };
    // Any database sees the whole log.
    let db = opts
        .database
        .clone()
        .filter(|d| !d.is_empty())
        .or_else(|| s.db.clone())
        .unwrap_or_else(|| "_internal".into());
    let sql = format!(
        "{OWN} SELECT CAST(issue_time AS VARCHAR) AS issue_time, query_text, \
                CAST(end2end_duration AS VARCHAR) AS duration, CAST(compute_duration AS VARCHAR) AS compute, \
                CAST(permit_duration AS VARCHAR) AS permit \
         FROM system.queries WHERE running = false AND query_text NOT LIKE '{OWN}%' \
         ORDER BY issue_time DESC LIMIT {QUERIES}"
    );
    let (cols, rows) = match v3_sql(s, &db, &sql).await {
        Ok(r) => r,
        Err(e @ (Error::Query(_) | Error::AuthFailed(_))) => {
            out.notes.push(format!(
                "No se pudo leer system.queries ({e}): hace falta un token de administrador o con acceso a las tablas de sistema."
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    let runs: Vec<StatementRun> = rows.iter().filter_map(|r| run(&cols, r)).collect();
    out.since = runs.iter().filter_map(|r| r.started).min();
    out.notes.push(
        "InfluxDB 3 guarda solo las últimas consultas de todo el servidor (1000 por omisión, --query-log-size), sin indicar la base."
            .into(),
    );
    let inside = runs.into_iter().filter(|r| {
        let at = r.started.unwrap_or(0);
        opts.from.is_none_or(|f| at >= f) && opts.to.is_none_or(|t| at < t)
    });
    out.statements = top_of_runs(inside, &ScriptDialect::generic(), opts);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_row_of_the_log_is_a_run() {
        let cols = ["issue_time", "query_text", "duration", "compute", "permit"].map(String::from);
        let row = [
            json!("1970-01-01T00:00:05.855241632"),
            json!("SELECT 1"),
            json!("PT0.25S"),
            json!(null),
            json!("PT0.002S"),
        ];
        let r = run(&cols, &row).unwrap();
        assert_eq!((r.ms, r.started, r.cpu_ms), (250.0, Some(5855), None));
        assert_eq!(r.waits[0].ms, 2.0);
    }
}
