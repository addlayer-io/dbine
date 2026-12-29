//! "Consultas costosas" from Databricks' query history. It has no normalized
//! text or hash, so runs are added up by their text without values.
//!
//! - `system.query.history`: everyone's statements for a year, with a delay
//!   of its own, added up by the warehouse.
//! - The Query History API, for the short periods that delay would leave
//!   empty and where the system table can't be read: no SQL (it doesn't wake
//!   a warehouse), up to [`PAGE`] × [`PAGES`] queries.
//!
//! Neither says which catalog a query used.

use crate::profiler::{num, text, PAGE, PAGES};
use crate::{ddl::Row, script, DatabricksSession};
use dbine_driver::sql::without_values;
use dbine_driver::statement_runs::{top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementWait, TopStatement, TopStatements, TopStatementsOptions,
    TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use serde_json::Value as Json;

/// In this module's own reads, to leave them out.
const OWN: &str = "/* dbine-top-statements */";
/// Characters of a statement's text read at most.
const MAX_TEXT: usize = 32_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// Periods up to this long are read from the API.
const SHORT: i64 = 3 * HOUR;
/// Read when no period is asked.
const DEFAULT_DAYS: i64 = 30;
const TABLE_DAYS: i64 = 365;
const API_DAYS: i64 = 30;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: false,
    force_plan: false,
};

const WAITS: [&str; 2] = [
    "waiting_at_capacity_duration_ms",
    "waiting_for_compute_duration_ms",
];

/// The text with its strings and numbers as `?`, for the warehouse to group
/// by. What is shown goes through [`without_values`], which reads the SQL.
fn normalized() -> String {
    let values = r"\x27[^\x27\\]*(?:\\.[^\x27\\]*)*\x27|\x22[^\x22\\]*(?:\\.[^\x22\\]*)*\x22|\b\d+(?:\.\d+)?\b";
    format!(
        "regexp_replace(regexp_replace(regexp_replace(LEFT(statement_text, {MAX_TEXT}), r'{values}', '?'), \
         r'\\s+', ' '), r'\\?(?: ?, ?\\?)+', '?')"
    )
}

fn top_sql(from: i64, to: i64, opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "total_ms",
        TopStatementsOrder::Mean => "total_ms / runs",
        TopStatementsOrder::Cpu => "task_ms",
        TopStatementsOrder::Reads => "examined",
        TopStatementsOrder::Runs => "runs",
    };
    let waits: String = WAITS.iter().map(|c| format!(", SUM({c}) AS {c}")).collect();
    format!(
        "SELECT {OWN} id, txt, runs, total_ms, max_ms, p95_ms, task_ms, produced, examined, last_ms, {waits_out}
           FROM (SELECT sha2({normalized}, 256) AS id, any_value(LEFT(statement_text, {MAX_TEXT})) AS txt, COUNT(*) AS runs,
                        SUM(total_duration_ms) AS total_ms, MAX(total_duration_ms) AS max_ms,
                        approx_percentile(total_duration_ms, 0.95) AS p95_ms, SUM(total_task_duration_ms) AS task_ms,
                        SUM(produced_rows) AS produced, SUM(read_rows) AS examined,
                        unix_millis(MAX(start_time)) AS last_ms{waits}
                   FROM system.query.history
                  WHERE start_time >= timestamp_millis({from}) AND start_time < timestamp_millis({to})
                    AND execution_status IN ('FINISHED', 'FAILED', 'CANCELED')
                    AND statement_text <> '' AND NOT contains(statement_text, '{OWN}')
                  GROUP BY 1)
          ORDER BY {order} DESC NULLS LAST
          LIMIT {limit}",
        waits_out = WAITS.join(", "),
        normalized = normalized(),
        limit = opts.limit(),
    )
}

fn statement(r: &Row) -> Option<TopStatement> {
    let num = |c: &str| r.get(c).and_then(|v| v.parse::<f64>().ok());
    let mut waits: Vec<StatementWait> = WAITS
        .iter()
        .filter_map(|c| {
            Some(StatementWait {
                category: WaitCategory::Other,
                name: c.to_string(),
                ms: num(c).filter(|v| *v > 0.0)?,
            })
        })
        .collect();
    waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    Some(TopStatement {
        id: r.get("id")?.to_string(),
        text: without_values(r.get("txt").map_or("", String::as_str), &script::dialect()),
        runs: num("runs")? as u64,
        total_ms: num("total_ms")?,
        max_ms: num("max_ms"),
        p95_ms: num("p95_ms"),
        // The summed time of its tasks, the closest figure to CPU time.
        cpu_ms: num("task_ms"),
        rows: num("produced"),
        rows_examined: num("examined"),
        last_run: num("last_ms").map(|v| v as i64),
        waits,
        ..Default::default()
    })
}

/// A finished query of the API's list.
fn run(q: &Json) -> Option<StatementRun> {
    if !matches!(text(q, "status"), Some("FINISHED" | "FAILED" | "CANCELED")) {
        return None;
    }
    let started = num(q, "query_start_time_ms")?;
    let metrics = q.get("metrics").unwrap_or(&Json::Null);
    Some(StatementRun {
        text: text(q, "query_text")?.to_string(),
        started: Some(started as i64),
        ms: num(q, "duration")
            .or_else(|| num(q, "query_end_time_ms").map(|end| (end - started).max(0.0)))?,
        cpu_ms: num(metrics, "task_total_time_ms"),
        rows: num(q, "rows_produced"),
        rows_examined: num(metrics, "rows_read_count"),
        ..Default::default()
    })
}

/// A refused read, not a lost connection.
fn refused(e: &Error) -> bool {
    matches!(e, Error::Query(_) | Error::AuthFailed(_))
}

impl DatabricksSession {
    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let now = crate::profiler::now_ms();
        let to = opts.to.unwrap_or(now);
        let from = opts.from.unwrap_or(to - DEFAULT_DAYS * DAY);
        let mut out = TopStatements {
            support: SUPPORT,
            read_at: Some(now),
            ..Default::default()
        };
        if opts.from.is_none() {
            out.notes.push(format!(
                "Sin un período se leen los últimos {DEFAULT_DAYS} días, porque la lectura usa el warehouse."
            ));
        }
        let since = |days: i64| {
            Some(match opts.from {
                Some(_) => now - days * DAY,
                None => from,
            })
        };
        if to - from > SHORT {
            match self.named_rows(&top_sql(from, to, opts)).await {
                Ok(rows) => {
                    out.source = "system.query.history".into();
                    out.since = since(TABLE_DAYS);
                    out.statements = rows.iter().filter_map(statement).collect();
                    out.notes.push(
                        "Databricks actualiza system.query.history con demora, a lo largo del día: las consultas más recientes pueden faltar. Tiene las de todos los workspaces de la región, sin decir de qué catálogo son."
                            .into(),
                    );
                    return Ok(out);
                }
                Err(e) if refused(&e) => out.notes.push(format!(
                    "No se pudo leer system.query.history ({e}): hacen falta USE CATALOG sobre system, y USE SCHEMA y SELECT sobre system.query. Se lee la API del historial de consultas."
                )),
                Err(e) => return Err(e),
            }
        }
        out.source = "Query History API".into();
        out.support.waits = false;
        out.since = since(API_DAYS);
        let runs = match self.started_between(from, Some(to), PAGE, PAGES).await {
            Ok(runs) => runs,
            Err(e) if refused(&e) => {
                out.notes.push(format!(
                    "No se pudo leer el historial de consultas del workspace: {e}"
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        if runs.len() >= PAGE * PAGES {
            out.notes.push(format!(
                "Se leen como máximo {} consultas del historial: solo se suman las últimas del período.",
                PAGE * PAGES
            ));
        }
        out.notes.push(
            "Databricks no informa el catálogo de cada consulta: se ven las de todos los warehouses del workspace. Sin permisos de administrador (o CAN_MANAGE sobre el warehouse) solo se ven tus consultas."
                .into(),
        );
        out.statements = top_of_runs(runs.iter().filter_map(run), &script::dialect(), opts);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_table_is_read_for_the_period_only() {
        let opts = TopStatementsOptions {
            order_by: TopStatementsOrder::Runs,
            limit: 7,
            ..Default::default()
        };
        let sql = top_sql(5, 9, &opts);
        assert!(
            sql.contains("start_time >= timestamp_millis(5) AND start_time < timestamp_millis(9)")
        );
        assert!(sql.contains("ORDER BY runs DESC") && sql.ends_with("LIMIT 7"));
        // The regular expressions are raw strings: no quote inside.
        assert!(sql.contains(r"r'\x27[^\x27\\]*(?:"), "{sql}");
        assert!(
            sql.contains(r"r'\s+', ' '), r'\?(?: ?, ?\?)+', '?')"),
            "{sql}"
        );
    }

    #[test]
    fn a_row_shows_no_values() {
        let row: Row = [
            ("id", "abc"),
            ("txt", "SELECT * FROM t WHERE a = \"o'x\" AND b = 'it\\'s'"),
            ("runs", "3"),
            ("total_ms", "90"),
            ("waiting_at_capacity_duration_ms", "12"),
            ("waiting_for_compute_duration_ms", "0"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let t = statement(&row).unwrap();
        assert_eq!(t.text, "SELECT * FROM t WHERE a = ? AND b = ?");
        assert_eq!((t.waits.len(), t.waits[0].ms), (1, 12.0));
        assert_eq!(t.cpu_ms, None);
    }

    #[test]
    fn only_finished_queries_of_the_api_count() {
        let q = json!({ "status": "FINISHED", "query_text": "SELECT 1", "query_start_time_ms": 5, "duration": 7,
            "rows_produced": 1, "metrics": { "task_total_time_ms": 3, "rows_read_count": 40 } });
        let r = run(&q).unwrap();
        assert_eq!(
            (r.ms, r.cpu_ms, r.rows_examined),
            (7.0, Some(3.0), Some(40.0))
        );
        assert!(
            run(&json!({ "status": "RUNNING", "query_text": "x", "query_start_time_ms": 5 }))
                .is_none()
        );
    }
}
