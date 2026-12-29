//! "Consultas costosas" from `system.query_log`, which ClickHouse and
//! Timeplus Proton write by default: every statement that ran, grouped by the
//! server's own `normalized_query_hash`.
//!
//! The log is each server's own: on a cluster, these are the statements of
//! the node the connection reaches. No plan is kept, so one is estimated from
//! the last run's text. That text has other users' values: it is never given
//! as the statement's, which is `normalizeQuery`'s.

use crate::{dialect, plan, statements, strip_comments, ClickHouseSession};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use serde_json::Value;

/// Characters of a statement's text read at most.
const MAX_TEXT: usize = 32_000;
/// In this module's own reads, to leave them out.
const OWN: &str = "/* dbine-top-statements */";

/// Time a statement's threads spent waiting: the `ProfileEvents` counter, how
/// many of it make a millisecond, and what it is.
const WAITS: [(&str, f64, WaitCategory); 8] = [
    ("OSIOWaitMicroseconds", 1000.0, WaitCategory::Disk),
    ("ReadBufferFromS3Microseconds", 1000.0, WaitCategory::Disk),
    (
        "ReadBufferFromAzureMicroseconds",
        1000.0,
        WaitCategory::Disk,
    ),
    ("OSCPUWaitMicroseconds", 1000.0, WaitCategory::Cpu),
    (
        "NetworkSendElapsedMicroseconds",
        1000.0,
        WaitCategory::Network,
    ),
    (
        "NetworkReceiveElapsedMicroseconds",
        1000.0,
        WaitCategory::Network,
    ),
    ("RWLockReadersWaitMilliseconds", 1.0, WaitCategory::Lock),
    ("RWLockWritersWaitMilliseconds", 1.0, WaitCategory::Lock),
];

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: true,
    force_plan: false,
};

fn num(r: &[Value], i: usize) -> Option<f64> {
    match r.get(i)? {
        Value::Number(n) => n.as_f64(),
        // 64-bit numbers come quoted.
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn text(r: &[Value], i: usize) -> Option<String> {
    r.get(i)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn top_sql(opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "total_ms",
        TopStatementsOrder::Mean => "total_ms / runs",
        TopStatementsOrder::Cpu => "cpu_us",
        TopStatementsOrder::Reads => "examined",
        TopStatementsOrder::Runs => "runs",
    };
    let mut filter = String::new();
    // `event_date` and `event_time` are the log's sorting key.
    for (op, at) in [(">=", opts.from), ("<", opts.to)] {
        if let Some(at) = at {
            let secs = at.div_euclid(1000);
            filter += &format!(
                " AND event_date {day} toDate(toDateTime({secs})) AND event_time {op} toDateTime({secs})",
                day = if op == "<" { "<=" } else { op },
            );
        }
    }
    if opts.database.as_deref().is_some_and(|d| !d.is_empty()) {
        filter += " AND current_database = {db:String}";
    }
    let waits: String = WAITS
        .iter()
        .map(|(event, ..)| format!(", sum(ProfileEvents['{event}'])"))
        .collect();
    format!(
        "SELECT {OWN} toString(normalized_query_hash) AS id, current_database AS db,
                substringUTF8(normalizeQuery(any(query)), 1, {MAX_TEXT}) AS txt,
                count() AS runs, sum(query_duration_ms) AS total_ms, max(query_duration_ms) AS max_ms,
                quantile(0.95)(query_duration_ms) AS p95_ms,
                sum(ProfileEvents['UserTimeMicroseconds'] + ProfileEvents['SystemTimeMicroseconds']) AS cpu_us,
                sum(if(written_rows > 0, written_rows, result_rows)) AS row_count, sum(read_rows) AS examined,
                toUnixTimestamp(max(query_start_time)) AS last_s{waits}
           FROM system.query_log
          WHERE type IN ('QueryFinish', 'ExceptionWhileProcessing') AND is_initial_query
            AND position(query, '{OWN}') = 0{filter}
          GROUP BY normalized_query_hash, current_database
          ORDER BY {order} DESC
          LIMIT {limit}",
        limit = opts.limit(),
    )
}

fn statement(r: &[Value]) -> Option<TopStatement> {
    let mut waits: Vec<StatementWait> = WAITS
        .iter()
        .enumerate()
        .filter_map(|(i, (name, per_ms, category))| {
            Some(StatementWait {
                category: *category,
                name: name.to_string(),
                ms: num(r, 11 + i).filter(|v| *v > 0.0)? / per_ms,
            })
        })
        .collect();
    waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    Some(TopStatement {
        id: text(r, 0)?,
        database: text(r, 1),
        text: text(r, 2).unwrap_or_default(),
        runs: num(r, 3)? as u64,
        total_ms: num(r, 4)?,
        max_ms: num(r, 5),
        p95_ms: num(r, 6),
        cpu_ms: num(r, 7).map(|us| us / 1000.0),
        rows: num(r, 8),
        rows_examined: num(r, 9),
        last_run: num(r, 10).map(|s| s as i64 * 1000),
        waits,
        ..Default::default()
    })
}

impl ClickHouseSession {
    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        // First what any user can read: it failing is the connection.
        let clock = self
            .rows("SELECT toUnixTimestamp64Milli(now64(3))", &[])
            .await?;
        let mut out = TopStatements {
            source: "system.query_log".into(),
            support: SUPPORT,
            read_at: clock.first().and_then(|r| num(r, 0)).map(|n| n as i64),
            ..Default::default()
        };
        let params: Vec<(&str, &str)> = opts
            .database
            .as_deref()
            .map(|d| ("db", d))
            .into_iter()
            .collect();
        match self.rows(&top_sql(opts), &params).await {
            Ok(rows) => out.statements = rows.iter().filter_map(|r| statement(r)).collect(),
            // A refused read is a 403 or a query error.
            Err(e @ (Error::Query(_) | Error::AuthFailed(_))) => {
                out.notes.push(format!(
                    "No se pudo leer system.query_log ({e}): hace falta el permiso SELECT sobre esa tabla, y que query_log esté en la configuración del servidor."
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        }
        let oldest = self
            .rows(
                "SELECT toUnixTimestamp(min(event_time)), count() FROM system.query_log
                  WHERE event_date = (SELECT min(event_date) FROM system.query_log)",
                &[],
            )
            .await
            .unwrap_or_default();
        out.since = oldest
            .first()
            .filter(|r| num(r, 1).unwrap_or(0.0) > 0.0)
            .and_then(|r| num(r, 0))
            .map(|s| s as i64 * 1000);
        let logged = self
            .rows(
                "SELECT value FROM system.settings WHERE name = 'log_queries'",
                &[],
            )
            .await
            .unwrap_or_default();
        if logged.first().and_then(|r| num(r, 0)) == Some(0.0) {
            out.notes.push(
                "log_queries está desactivado para este usuario: las consultas de los usuarios con ese perfil no se registran."
                    .into(),
            );
        }
        Ok(out)
    }

    /// The statement as the server would plan it now, from its last run's
    /// text. Another user wrote it, so it goes with `readonly`, which also
    /// refuses the table functions that reach files and other servers.
    pub(crate) async fn read_statement_plan(
        &self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        if which.statement.parse::<u64>().is_err() {
            return Err(Error::Query(format!(
                "«{}» no es un hash de consulta",
                which.statement
            )));
        }
        let db = which.database.as_deref().unwrap_or("");
        let rows = self
            .rows(
                &format!(
                    "SELECT {OWN} query, normalizeQuery(query) FROM system.query_log
                      WHERE normalized_query_hash = {hash} AND current_database = {{db:String}}
                        AND type IN ('QueryFinish', 'ExceptionWhileProcessing') AND is_initial_query
                      ORDER BY event_date DESC, event_time DESC LIMIT 1",
                    hash = which.statement
                ),
                &[("db", db)],
            )
            .await?;
        let gone = || Error::Query("el servidor ya no tiene esa consulta".into());
        let row = rows.first().ok_or_else(gone)?;
        let d = dialect();
        let mut parts = statements(&text(row, 0).ok_or_else(gone)?)
            .into_iter()
            .map(|(s, _)| strip_comments(&s, &d, false).trim().to_string())
            .filter(|s| !s.is_empty());
        let stmt = match (parts.next(), parts.next()) {
            (Some(one), None) if plan::explainable(&one) => one,
            _ => {
                return Err(Error::Unsupported(
                    "ClickHouse solo da el plan de las consultas SELECT".into(),
                ))
            }
        };
        let already = self.sends_readonly() || self.profile_readonly().await > 0;
        let settings: &[(&str, &str)] = if already { &[] } else { &[("readonly", "1")] };
        let raw = self
            .rows_in(
                Some(db).filter(|d| !d.is_empty()),
                &format!("EXPLAIN json = 1, indexes = 1, description = 1 {stmt}"),
                &[],
                settings,
            )
            .await?;
        let raw = raw
            .first()
            .and_then(|r| text(r, 0))
            .ok_or_else(|| Error::Query("EXPLAIN no devolvió un plan".into()))?;
        let mut plan = plan::plan_json(&stmt, &raw).map_err(Error::Query)?;
        plan.statement = text(row, 1).unwrap_or_default();
        Ok(StatementPlan {
            plan,
            compiled_params: vec![],
            estimated_now: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_read_is_bounded_and_binds_the_database() {
        let sql = top_sql(&TopStatementsOptions {
            from: Some(1_700_000_000_500),
            to: Some(1_700_003_600_000),
            database: Some("o'b".into()),
            order_by: TopStatementsOrder::Reads,
            limit: 7,
        });
        assert!(sql.contains("event_time >= toDateTime(1700000000)"));
        assert!(sql.contains("event_time < toDateTime(1700003600)"));
        assert!(sql.contains("event_date <= toDate(toDateTime(1700003600))"));
        assert!(sql.contains("current_database = {db:String}") && !sql.contains("o'b"));
        assert!(sql.contains("ORDER BY examined DESC") && sql.ends_with("LIMIT 7"));
        assert!(!top_sql(&Default::default()).contains("event_time"));
    }

    #[test]
    fn a_row_keeps_only_the_waits_there_were() {
        let mut row = vec![
            json!("77"),
            json!("ventas"),
            json!("SELECT ?"),
            json!("3"),
            json!("90"),
            json!("50"),
            json!(48.5),
            json!("12000"),
            json!("3"),
            json!("300"),
            json!(1_700_000_000),
        ];
        row.extend([0, 0, 0, 2000, 9000, 0, 5, 0].map(|v| json!(v.to_string())));
        let t = statement(&row).unwrap();
        assert_eq!((t.runs, t.total_ms, t.cpu_ms), (3, 90.0, Some(12.0)));
        assert_eq!(t.last_run, Some(1_700_000_000_000));
        let waits: Vec<_> = t.waits.iter().map(|w| (w.category, w.ms)).collect();
        assert_eq!(
            waits,
            [
                (WaitCategory::Network, 9.0),
                (WaitCategory::Lock, 5.0),
                (WaitCategory::Cpu, 2.0)
            ]
        );
    }
}
