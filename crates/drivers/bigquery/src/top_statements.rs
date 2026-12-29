//! "Consultas costosas" from the region's `INFORMATION_SCHEMA.JOBS`, kept
//! for 180 days, grouped by BigQuery's own hash of the query without its
//! literals (`query_info.query_hashes.normalized_literals`).
//!
//! Each read is a billed query, so it always has a period: `creation_time`
//! is the view's partition. `JOBS` needs `bigquery.jobs.listAll`; without it
//! `JOBS_BY_USER` has the login's own. The view keeps the queries as written:
//! their values are taken out here ([`without_values`]).

use crate::ddl::{lit, Row};
use crate::monitor::region_qualifier;
use crate::{plan, script, BigQuerySession};
use dbine_driver::sql::without_values;
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport,
};

/// In this module's own reads, to leave them out.
const OWN: &str = "/* dbine-top-statements */";
/// Characters of a statement's text read at most.
const MAX_TEXT: usize = 32_000;
const DAY: i64 = 24 * 3_600_000;
const KEPT_DAYS: i64 = 180;
/// Read when no period is asked, and to find a statement's last job.
const DEFAULT_DAYS: i64 = 30;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

fn top_sql(
    region: &str,
    view: &str,
    from: i64,
    to: Option<i64>,
    opts: &TopStatementsOptions,
) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "total_ms",
        TopStatementsOrder::Mean => "total_ms / runs",
        TopStatementsOrder::Cpu => "slot_ms",
        TopStatementsOrder::Reads => "bytes",
        TopStatementsOrder::Runs => "runs",
    };
    let until = to
        .map(|t| format!(" AND creation_time < TIMESTAMP_MILLIS({t})"))
        .unwrap_or_default();
    let only = opts
        .database
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| {
            format!(
                " AND EXISTS (SELECT 1 FROM UNNEST(referenced_tables) AS t WHERE t.dataset_id = {})",
                lit(d)
            )
        })
        .unwrap_or_default();
    format!(
        "SELECT {OWN} id, db, txt, runs, total_ms, max_ms, p95_ms, slot_ms, last_ms
           FROM (SELECT query_info.query_hashes.normalized_literals AS id,
                        MIN((SELECT MIN(t.dataset_id) FROM UNNEST(referenced_tables) AS t)) AS db,
                        ANY_VALUE(SUBSTR(query, 1, {MAX_TEXT})) AS txt, COUNT(*) AS runs,
                        SUM(TIMESTAMP_DIFF(end_time, start_time, MILLISECOND)) AS total_ms,
                        MAX(TIMESTAMP_DIFF(end_time, start_time, MILLISECOND)) AS max_ms,
                        APPROX_QUANTILES(TIMESTAMP_DIFF(end_time, start_time, MILLISECOND), 100)[OFFSET(95)] AS p95_ms,
                        SUM(total_slot_ms) AS slot_ms, SUM(total_bytes_processed) AS bytes,
                        UNIX_MILLIS(MAX(start_time)) AS last_ms
                   FROM {region}.INFORMATION_SCHEMA.{view}
                  WHERE creation_time >= TIMESTAMP_MILLIS({from}){until}
                    AND job_type = 'QUERY' AND state = 'DONE' AND IFNULL(statement_type, '') != 'SCRIPT'
                    AND query_info.query_hashes.normalized_literals IS NOT NULL
                    AND STRPOS(query, '{OWN}') = 0{only}
                  GROUP BY id)
          ORDER BY {order} DESC
          LIMIT {limit}",
        limit = opts.limit(),
    )
}

fn job_sql(region: &str, view: &str, id: &str) -> String {
    format!(
        "SELECT {OWN} job_id FROM {region}.INFORMATION_SCHEMA.{view}
          WHERE creation_time >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL {DEFAULT_DAYS} DAY)
            AND job_type = 'QUERY' AND state = 'DONE' AND query_info.query_hashes.normalized_literals = {}
          ORDER BY creation_time DESC LIMIT 1",
        lit(id)
    )
}

fn statement(r: &Row) -> Option<TopStatement> {
    let num = |c: &str| r.get(c).and_then(|v| v.parse::<f64>().ok());
    Some(TopStatement {
        id: r.get("id")?.clone(),
        database: r.get("db").cloned(),
        text: without_values(r.get("txt").map_or("", String::as_str), &script::dialect()),
        runs: num("runs")? as u64,
        total_ms: num("total_ms")?,
        max_ms: num("max_ms"),
        p95_ms: num("p95_ms"),
        // Slot time, BigQuery's closest figure to CPU time.
        cpu_ms: num("slot_ms"),
        last_run: num("last_ms").map(|v| v as i64),
        ..Default::default()
    })
}

/// A refused read, not a lost connection.
fn refused(e: &Error) -> bool {
    matches!(e, Error::Query(_) | Error::AuthFailed(_))
}

/// The job without the values of its query.
fn hide_values(job: &mut serde_json::Value, text: &str) {
    if let Some(q) = job
        .pointer_mut("/configuration/query")
        .and_then(serde_json::Value::as_object_mut)
    {
        q.remove("queryParameters");
        q.insert("query".into(), text.into());
    }
}

impl BigQuerySession {
    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let now = chrono::Utc::now().timestamp_millis();
        let mut out = TopStatements {
            source: "INFORMATION_SCHEMA.JOBS".into(),
            support: SUPPORT,
            read_at: Some(now),
            since: Some(now - KEPT_DAYS * DAY),
            ..Default::default()
        };
        if self.api.emulator {
            out.notes
                .push("El emulador de BigQuery no tiene INFORMATION_SCHEMA.JOBS.".into());
            return Ok(out);
        }
        let from = opts.from.unwrap_or_else(|| {
            let from = opts.to.unwrap_or(now) - DEFAULT_DAYS * DAY;
            out.since = Some(from);
            out.notes.push(format!(
                "Sin un período se leen los últimos {DEFAULT_DAYS} días, porque cada lectura es una consulta facturada."
            ));
            from
        });
        let region = region_qualifier(self.api.location.as_deref());
        for view in ["JOBS", "JOBS_BY_USER"] {
            let sql = top_sql(&region, view, from, opts.to, opts);
            match self.named_rows(&sql).await {
                Ok(rows) => {
                    if view == "JOBS_BY_USER" {
                        out.source = "INFORMATION_SCHEMA.JOBS_BY_USER".into();
                        out.notes.push("Solo cuentan tus consultas: para ver las de todos hace falta el permiso bigquery.jobs.listAll en el proyecto.".into());
                    }
                    out.notes.push(
                        "Las consultas que BigQuery respondió desde la caché y las que fallaron no se cuentan."
                            .into(),
                    );
                    out.statements = rows.iter().filter_map(statement).collect();
                    return Ok(out);
                }
                Err(e) if refused(&e) && view == "JOBS" => {
                    tracing::debug!("bigquery: INFORMATION_SCHEMA.JOBS not read: {e}");
                }
                Err(e) if refused(&e) => out.notes.push(format!(
                    "No se pudo leer INFORMATION_SCHEMA.JOBS ({e}): hace falta el permiso bigquery.jobs.listAll, o bigquery.jobs.list para las consultas propias."
                )),
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// The stages the statement's last job ran with (`jobs.get`).
    pub(crate) async fn read_statement_plan(
        &self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let region = region_qualifier(self.api.location.as_deref());
        let rows = match self
            .named_rows(&job_sql(&region, "JOBS", &which.statement))
            .await
        {
            Err(e) if refused(&e) => {
                self.named_rows(&job_sql(&region, "JOBS_BY_USER", &which.statement))
                    .await?
            }
            r => r?,
        };
        let id = rows.first().and_then(|r| r.get("job_id")).ok_or_else(|| {
            Error::Query(format!(
                "no hay una ejecución de esa consulta en los últimos {DEFAULT_DAYS} días"
            ))
        })?;
        let mut job = self.get_job(id, self.api.location.as_deref()).await?;
        let text = without_values(
            job.pointer("/configuration/query/query")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
            &script::dialect(),
        );
        hide_values(&mut job, &text);
        Ok(StatementPlan {
            plan: plan::job_plan(&text, &job),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_read_is_bounded_by_the_partition() {
        let opts = TopStatementsOptions {
            database: Some("o'b".into()),
            order_by: TopStatementsOrder::Cpu,
            limit: 7,
            ..Default::default()
        };
        let sql = top_sql("`region-eu`", "JOBS", 5, Some(9), &opts);
        assert!(sql.contains("FROM `region-eu`.INFORMATION_SCHEMA.JOBS\n"));
        assert!(sql.contains(
            "creation_time >= TIMESTAMP_MILLIS(5) AND creation_time < TIMESTAMP_MILLIS(9)"
        ));
        assert!(sql.contains(r"t.dataset_id = 'o\'b'"));
        assert!(sql.contains("ORDER BY slot_ms DESC") && sql.ends_with("LIMIT 7"));
        assert!(job_sql("`region-us`", "JOBS", "x' OR 1").contains(r"= 'x\' OR 1'"));
    }

    #[test]
    fn a_row_and_a_job_show_no_values() {
        let row: Row = [
            ("id", "abc"),
            ("db", "ventas"),
            ("txt", "SELECT * FROM ventas.t WHERE dni = '''20'1'''"),
            ("runs", "3"),
            ("total_ms", "90"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let t = statement(&row).unwrap();
        assert_eq!(t.text, "SELECT * FROM ventas.t WHERE dni = ?");
        assert_eq!((t.runs, t.total_ms, t.cpu_ms), (3, 90.0, None));

        let mut job = json!({ "configuration": { "query": {
            "query": "SELECT 'secreto'", "queryParameters": [{ "name": "a" }] } } });
        hide_values(&mut job, "SELECT ?");
        assert!(!job.to_string().contains("secreto") && !job.to_string().contains("name"));
    }
}
