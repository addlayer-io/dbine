//! "Consultas costosas" for TDengine 3 from its slow query log, which
//! taosKeeper writes to `log.taos_slow_sql_detail`: a row per statement over
//! `slowLogThreshold` (10 s by default), with no normalized text, so runs are
//! added up by their text without values.

use crate::ddl::lit;
use crate::{text, TdSession};
use dbine_driver::sql::ScriptDialect;
use dbine_driver::statement_runs::{epoch_ms, top_of_runs, StatementRun};
use dbine_driver::{Error, Result, TopStatements, TopStatementsOptions, TopStatementsSupport};
use serde_json::{Map, Value};

/// Runs read, the newest first.
const RUNS: usize = 10_000;
/// Characters read of a statement at most: a load's values can take
/// megabytes.
const MAX_TEXT: usize = 4_000;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: false,
    force_plan: false,
};

fn query(opts: &TopStatementsOptions) -> String {
    let mut cond = String::from("`sql` IS NOT NULL");
    if let Some(f) = opts.from {
        cond += &format!(" AND start_ts >= {f}");
    }
    if let Some(t) = opts.to {
        cond += &format!(" AND start_ts < {t}");
    }
    if let Some(db) = opts.database.as_deref().filter(|d| !d.is_empty()) {
        cond += &format!(" AND db = {}", lit(db));
    }
    format!(
        "SELECT start_ts, query_time, rows_num, SUBSTR(`sql`, 1, {MAX_TEXT}) AS `sql`, db FROM log.taos_slow_sql_detail \
         WHERE {cond} ORDER BY start_ts DESC LIMIT {RUNS}"
    )
}

/// `query_time` is in milliseconds.
fn run(r: &Map<String, Value>) -> Option<StatementRun> {
    let get = |k: &str| r.get(k).filter(|v| !v.is_null()).map(text);
    let num = |k: &str| get(k).and_then(|v| v.parse::<f64>().ok());
    Some(StatementRun {
        text: get("sql")?,
        database: get("db").filter(|d| !d.is_empty()),
        started: get("start_ts").as_deref().and_then(epoch_ms),
        ms: num("query_time")?,
        rows: num("rows_num"),
        ..Default::default()
    })
}

impl TdSession {
    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let mut out = TopStatements {
            source: "log.taos_slow_sql_detail".into(),
            support: SUPPORT,
            ..Default::default()
        };
        let rows = match self.records(&query(opts)).await {
            Ok(r) => r,
            Err(e @ (Error::Query(_) | Error::AuthFailed(_))) => {
                out.notes.push(format!(
                    "No se pudo leer log.taos_slow_sql_detail ({e}): la escribe taosKeeper, con el parámetro monitor activado, y hace falta permiso de lectura sobre la base log."
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        out.notes.push(
            "TDengine registra solo las consultas que superan slowLogThreshold (10 segundos por omisión), y solo de los tipos que indica slowLogScope."
                .into(),
        );
        let runs: Vec<StatementRun> = rows.iter().filter_map(run).collect();
        if rows.len() == RUNS {
            out.since = runs.iter().filter_map(|r| r.started).min();
            out.notes.push(format!(
                "Se leyeron solo las últimas {RUNS} consultas lentas del período."
            ));
        }
        out.statements = top_of_runs(runs, &ScriptDialect::for_hint("tdengine"), opts);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_period_and_the_database_are_filtered() {
        let q = query(&TopStatementsOptions {
            from: Some(5),
            to: Some(9),
            database: Some("a'b".into()),
            ..Default::default()
        });
        assert!(
            q.contains("start_ts >= 5 AND start_ts < 9 AND db = 'a"),
            "{q}"
        );
        assert!(!q.contains("'a'b'"), "{q}");
        let all = query(&Default::default());
        assert!(!all.contains("db ="));
        assert!(all.contains("SUBSTR(`sql`, 1, 4000)") && all.ends_with("LIMIT 10000"));
    }

    #[test]
    fn a_row_of_the_log_is_a_run() {
        let row = json!({"start_ts": "1970-01-01T00:00:05.989Z", "query_time": 1500,
                         "rows_num": 3, "sql": "SELECT 1", "db": ""});
        let r = run(row.as_object().unwrap()).unwrap();
        assert_eq!((r.ms, r.started, r.rows), (1500.0, Some(5989), Some(3.0)));
        assert_eq!(r.database, None);
    }
}
