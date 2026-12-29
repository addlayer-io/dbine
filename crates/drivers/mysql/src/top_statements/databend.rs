//! Databend: `system_history.query_history`, with a row per finished run. On
//! in Databend Cloud; elsewhere it takes `[log.history]` in the server's
//! configuration and an Enterprise license.

use super::{is_digest, num, plan_of_sample, refused, MAX_TEXT};
use crate::session::{at, lit, MySqlSession};
use dbine_driver::sql::without_values;
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, WaitCategory,
};

const TABLE: &str = "system_history.query_history";

/// Databend's hash of the statement whatever its values, or of the text
/// where it has none.
const KEY: &str = "COALESCE(NULLIF(query_parameterized_hash, ''), query_hash)";

pub(super) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    // The time in the queue.
    waits: true,
    plans: true,
    force_plan: false,
};

fn filter(opts: &TopStatementsOptions) -> String {
    // 1 is the start of a run.
    let mut out = "log_type <> 1 AND query_text <> ''".to_string();
    for (op, at) in [(">=", opts.from), ("<", opts.to)] {
        if let Some(ms) = at {
            out.push_str(&format!(
                " AND query_start_time {op} TO_TIMESTAMP({})",
                ms.div_euclid(1000)
            ));
        }
    }
    if let Some(db) = opts.database.as_deref().filter(|d| !d.is_empty()) {
        out.push_str(&format!(" AND current_database = {}", lit(db)));
    }
    out
}

fn top_sql(opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        // It has no CPU by statement.
        TopStatementsOrder::Total | TopStatementsOrder::Cpu => "total_ms",
        TopStatementsOrder::Mean => "total_ms / runs",
        TopStatementsOrder::Reads => "examined",
        TopStatementsOrder::Runs => "runs",
    };
    format!(
        "SELECT id, db, one_text, runs, total_ms, max_ms, p95_ms, result_rows, examined, queued, last_run
           FROM (SELECT {KEY} AS id, current_database AS db, ANY_VALUE(LEFT(query_text, {MAX_TEXT})) AS one_text,
                        COUNT(*) AS runs, SUM(query_duration_ms) AS total_ms, MAX(query_duration_ms) AS max_ms,
                        QUANTILE_TDIGEST(0.95)(query_duration_ms) AS p95_ms,
                        SUM(COALESCE(result_rows, 0) + COALESCE(written_rows, 0)) AS result_rows,
                        SUM(scan_rows) AS examined, SUM(query_queued_duration_ms) AS queued,
                        TO_UNIX_TIMESTAMP(MAX(query_start_time)) AS last_run
                   FROM {TABLE}
                  WHERE {filter}
                  GROUP BY 1, 2) t
          ORDER BY {order} DESC
          LIMIT {limit}",
        filter = filter(opts),
        limit = opts.limit(),
    )
}

pub(super) async fn read(
    s: &mut MySqlSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: TABLE.into(),
        support: SUPPORT,
        ..Default::default()
    };
    out.read_at = s
        .rows("SELECT TO_UNIX_TIMESTAMP(NOW())")
        .await?
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| (n * 1000.0) as i64);
    let rows = match s.rows(&top_sql(opts)).await {
        Ok(rows) => rows,
        Err(e) => {
            return refused(out, e, |e| {
                format!("No se pudo leer {TABLE} ({e}). Databend Cloud la tiene siempre; en un servidor propio hacen falta [log.history] en la configuración y una licencia Enterprise. En los dos casos, el permiso SELECT sobre system_history.")
            })
        }
    };
    let dialect = s.dialect().await;
    for r in &rows {
        let Some(id) = at(r, 0) else { continue };
        out.statements.push(TopStatement {
            id,
            database: at(r, 1).filter(|d| !d.is_empty()),
            // The history keeps other users' values.
            text: without_values(&at(r, 2).unwrap_or_default(), &dialect),
            runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
            total_ms: num(r, 4).unwrap_or(0.0),
            max_ms: num(r, 5),
            p95_ms: num(r, 6),
            rows: num(r, 7),
            rows_examined: num(r, 8),
            waits: num(r, 9)
                .filter(|v| *v > 0.0)
                .map(|ms| StatementWait {
                    category: WaitCategory::Other,
                    name: "query_queued_duration_ms".into(),
                    ms,
                })
                .into_iter()
                .collect(),
            last_run: num(r, 10).map(|n| (n * 1000.0) as i64),
            ..Default::default()
        });
    }
    out.since = s
        .optional_rows(&format!(
            "SELECT TO_UNIX_TIMESTAMP(MIN(query_start_time)) FROM {TABLE}"
        ))
        .await
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| (n * 1000.0) as i64);
    Ok(out)
}

/// The plan the statement's last run would have now.
pub(super) async fn plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    if !is_digest(&which.statement) {
        return Err(Error::Query(format!(
            "«{}» no es un digest",
            which.statement
        )));
    }
    let filter = filter(&TopStatementsOptions {
        database: which.database.clone(),
        ..Default::default()
    });
    let sample = s
        .rows(&format!(
            "SELECT query_text FROM {TABLE} WHERE {filter} AND {KEY} = '{}' ORDER BY query_start_time DESC LIMIT 1",
            which.statement
        ))
        .await?
        .first()
        .and_then(|r| at(r, 0))
        .ok_or_else(|| Error::Query("el servidor ya no tiene esa consulta".into()))?;
    plan_of_sample(s, &sample, which.database.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_and_a_database_bound_the_read() {
        let sql = top_sql(&TopStatementsOptions {
            from: Some(1_767_000_000_999),
            to: Some(1_767_003_600_000),
            database: Some("o'b".into()),
            order_by: TopStatementsOrder::Mean,
            ..Default::default()
        });
        assert!(sql.contains("query_start_time >= TO_TIMESTAMP(1767000000)"));
        assert!(sql.contains("query_start_time < TO_TIMESTAMP(1767003600)"));
        assert!(sql.contains("current_database = 'o''b'"));
        assert!(sql.contains("ORDER BY total_ms / runs DESC") && sql.contains("log_type <> 1"));
    }
}
