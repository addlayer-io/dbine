//! "Consultas costosas" from Snowflake's query history, grouped by its own
//! `query_parameterized_hash`.
//!
//! - `SNOWFLAKE.ACCOUNT_USAGE.QUERY_HISTORY`: everyone's statements for 365
//!   days, up to 45 minutes late.
//! - `INFORMATION_SCHEMA.QUERY_HISTORY`, for the short periods that delay
//!   would leave empty and for a role that can't read the first: 7 days, the
//!   last 10,000 statements, and only those the role may see.
//!
//! Each read runs on the session's warehouse, so it always has a period. The
//! history keeps the statements as written: their values are taken out here
//! ([`without_values`]).

use crate::monitor::Set;
use crate::profiler::{get, lit, quote};
use crate::{plan, script, SnowflakeSession};
use dbine_driver::sql::without_values;
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use serde_json::json;

/// QUERY_TAG of these reads, to leave them out.
const TAG: &str = "dbine-top-statements";
/// Characters of a statement's text read at most.
const MAX_TEXT: usize = 32_000;
/// The table function's most rows per call.
const RECENT_LIMIT: u32 = 10_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// Periods up to this long are read from INFORMATION_SCHEMA.
const SHORT: i64 = 3 * HOUR;
/// Read when no period is asked.
const DEFAULT_DAYS: i64 = 30;
const ACCOUNT_DAYS: i64 = 365;
const RECENT_DAYS: i64 = 7;
/// GET_QUERY_OPERATOR_STATS answers for this long.
const PLAN_DAYS: i64 = 14;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: true,
    force_plan: false,
};

const WAITS: [(&str, WaitCategory); 4] = [
    ("transaction_blocked_time", WaitCategory::Lock),
    ("queued_overload_time", WaitCategory::Other),
    ("queued_provisioning_time", WaitCategory::Other),
    ("queued_repair_time", WaitCategory::Other),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Account,
    Recent,
}

struct Range {
    from: i64,
    to: i64,
}

/// The period to read and where from.
fn range(opts: &TopStatementsOptions, now: i64) -> (Range, Source) {
    let to = opts.to.unwrap_or(now).min(now);
    let from = opts.from.unwrap_or(to - DEFAULT_DAYS * DAY);
    let recent = to - from <= SHORT && from > now - RECENT_DAYS * DAY;
    let source = if recent {
        Source::Recent
    } else {
        Source::Account
    };
    (Range { from, to }, source)
}

/// `database` is the one whose INFORMATION_SCHEMA is read.
fn top_sql(source: Source, r: &Range, database: &str, opts: &TopStatementsOptions) -> String {
    let (partitions, filter, table) = match source {
        Source::Account => (
            "SUM(partitions_scanned)",
            format!(
                " AND start_time >= TO_TIMESTAMP_LTZ({}, 3) AND start_time < TO_TIMESTAMP_LTZ({}, 3)",
                r.from, r.to
            ),
            "(SELECT *, NULL AS history_rows FROM SNOWFLAKE.ACCOUNT_USAGE.QUERY_HISTORY)".to_string(),
        ),
        Source::Recent => (
            "NULL",
            String::new(),
            format!(
                "(SELECT *, COUNT(*) OVER () AS history_rows
                    FROM TABLE({}.INFORMATION_SCHEMA.QUERY_HISTORY(
                         END_TIME_RANGE_START => TO_TIMESTAMP_LTZ({}, 3),
                         END_TIME_RANGE_END => TO_TIMESTAMP_LTZ({}, 3), RESULT_LIMIT => {RECENT_LIMIT})))",
                quote(database),
                r.from,
                r.to
            ),
        ),
    };
    let only = opts
        .database
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| format!(" AND database_name = {}", lit(d)))
        .unwrap_or_default();
    let order = match opts.order_by {
        TopStatementsOrder::Total => "total_ms",
        TopStatementsOrder::Mean => "total_ms / runs",
        // No CPU time in the history: the time spent running is the closest.
        TopStatementsOrder::Cpu => "running_ms",
        TopStatementsOrder::Reads => "scanned",
        TopStatementsOrder::Runs => "runs",
    };
    let waits: String = WAITS
        .iter()
        .map(|(c, _)| format!(", SUM({c}) AS {c}"))
        .collect();
    format!(
        "SELECT query_parameterized_hash AS id, database_name AS db, ANY_VALUE(LEFT(query_text, {MAX_TEXT})) AS txt,
                COUNT(*) AS runs, SUM(total_elapsed_time) AS total_ms, MAX(total_elapsed_time) AS max_ms,
                APPROX_PERCENTILE(total_elapsed_time, 0.95) AS p95_ms, SUM(rows_produced) AS produced,
                {partitions} AS partitions, SUM(bytes_scanned) AS scanned, SUM(execution_time) AS running_ms,
                DATE_PART(EPOCH_MILLISECOND, MAX(start_time)) AS last_ms, MAX(history_rows) AS history_rows{waits}
           FROM {table}
          WHERE query_parameterized_hash IS NOT NULL AND COALESCE(query_tag, '') <> '{TAG}'
            AND UPPER(execution_status) NOT IN ('RUNNING', 'QUEUED', 'BLOCKED', 'RESUMING_WAREHOUSE'){filter}{only}
          GROUP BY query_parameterized_hash, database_name
          ORDER BY {order} DESC NULLS LAST
          LIMIT {limit}",
        limit = opts.limit(),
    )
}

fn statements(set: &Set) -> Vec<TopStatement> {
    let dialect = script::dialect();
    set.rows
        .iter()
        .filter_map(|r| {
            let num = |c: &str| get(set, r, c).and_then(|v| v.parse::<f64>().ok());
            let mut waits: Vec<StatementWait> = WAITS
                .iter()
                .filter_map(|(c, category)| {
                    Some(StatementWait {
                        category: *category,
                        name: c.to_ascii_uppercase(),
                        ms: num(c).filter(|v| *v > 0.0)?,
                    })
                })
                .collect();
            waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
            Some(TopStatement {
                id: get(set, r, "id")?.to_string(),
                database: get(set, r, "db").map(str::to_string),
                text: without_values(get(set, r, "txt").unwrap_or_default(), &dialect),
                runs: num("runs")? as u64,
                total_ms: num("total_ms")?,
                max_ms: num("max_ms"),
                p95_ms: num("p95_ms"),
                rows: num("produced"),
                // Micro-partitions.
                logical_reads: num("partitions"),
                last_run: num("last_ms").map(|v| v as i64),
                waits,
                ..Default::default()
            })
        })
        .collect()
}

/// A refused read, not a lost connection.
fn refused(e: &Error) -> bool {
    matches!(e, Error::Query(_) | Error::AuthFailed(_))
}

impl SnowflakeSession {
    /// The server's clock, epoch ms: it needs no warehouse.
    async fn top_now(&self) -> Result<i64> {
        let set = self
            .tagged_rows(
                "SELECT DATE_PART(EPOCH_MILLISECOND, CURRENT_TIMESTAMP()) AS now",
                TAG,
            )
            .await?;
        set.rows
            .first()
            .and_then(|r| get(&set, r, "now"))
            .and_then(|v| v.parse::<f64>().ok())
            .map(|v| v as i64)
            .ok_or_else(|| Error::Query("Snowflake no devolvió la hora del servidor".into()))
    }

    /// The database whose INFORMATION_SCHEMA is read.
    fn top_schema(&self, asked: Option<&str>) -> String {
        asked
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .or_else(|| self.ctx.database.clone())
            .unwrap_or_else(|| "SNOWFLAKE".into())
    }

    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let now = self.top_now().await?;
        let mut out = TopStatements {
            support: SUPPORT,
            read_at: Some(now),
            ..Default::default()
        };
        let (mut period, source) = range(opts, now);
        if source == Source::Account {
            match self
                .tagged_rows(&top_sql(source, &period, "", opts), TAG)
                .await
            {
                Ok(set) => {
                    out.source = "ACCOUNT_USAGE.QUERY_HISTORY".into();
                    out.since = Some(now - ACCOUNT_DAYS * DAY);
                    out.notes.push(
                        "Snowflake publica este historial con hasta 45 minutos de demora: las consultas más recientes pueden faltar."
                            .into(),
                    );
                    if opts.from.is_none() {
                        out.since = Some(period.from);
                        out.notes.push(format!(
                            "Sin un período se leen los últimos {DEFAULT_DAYS} días, porque cada lectura consume créditos del warehouse."
                        ));
                    }
                    out.statements = statements(&set);
                    return Ok(out);
                }
                Err(e) if refused(&e) => out.notes.push(format!(
                    "No se pudo leer SNOWFLAKE.ACCOUNT_USAGE.QUERY_HISTORY ({e}): hace falta el rol de base de datos SNOWFLAKE.GOVERNANCE_VIEWER o IMPORTED PRIVILEGES sobre la base SNOWFLAKE."
                )),
                Err(e) => return Err(e),
            }
        }
        let oldest = now - RECENT_DAYS * DAY;
        out.source = "INFORMATION_SCHEMA.QUERY_HISTORY".into();
        out.since = Some(oldest);
        // A minute inside, or the server refuses the range.
        period.from = period.from.max(oldest + 60_000);
        if period.to <= period.from {
            return Ok(out);
        }
        let schema = self.top_schema(opts.database.as_deref());
        match self
            .tagged_rows(&top_sql(Source::Recent, &period, &schema, opts), TAG)
            .await
        {
            Ok(set) => {
                let read = set
                    .rows
                    .first()
                    .and_then(|r| get(&set, r, "history_rows"))
                    .and_then(|v| v.parse::<f64>().ok());
                if read >= Some(f64::from(RECENT_LIMIT)) {
                    out.notes.push(format!(
                        "Snowflake da como máximo {RECENT_LIMIT} consultas por lectura: solo se suman las últimas del período."
                    ));
                }
                out.notes.push(
                    "Se ven las consultas del usuario actual, y las de todos en los warehouses donde el rol tiene MONITOR u OPERATE."
                        .into(),
                );
                out.statements = statements(&set);
            }
            Err(e) if refused(&e) => out.notes.push(format!(
                "No se pudo leer INFORMATION_SCHEMA.QUERY_HISTORY (necesita un warehouse en marcha): {e}"
            )),
            Err(e) => return Err(e),
        }
        Ok(out)
    }

    /// The plan the statement's last run went by, measured by the server
    /// (`GET_QUERY_OPERATOR_STATS`, kept for 14 days).
    pub(crate) async fn read_statement_plan(
        &self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let id = &which.statement;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(Error::Query(format!("«{id}» no es un hash de consulta")));
        }
        let db = match which.database.as_deref() {
            Some(d) => format!("database_name = {}", lit(d)),
            None => "database_name IS NULL".into(),
        };
        // First the recent ones, which come at once.
        let schema = self.top_schema(which.database.as_deref());
        let tables = [
            format!(
                "TABLE({}.INFORMATION_SCHEMA.QUERY_HISTORY(RESULT_LIMIT => {RECENT_LIMIT})) WHERE TRUE",
                quote(&schema)
            ),
            format!(
                "SNOWFLAKE.ACCOUNT_USAGE.QUERY_HISTORY WHERE start_time > DATEADD(day, -{PLAN_DAYS}, CURRENT_TIMESTAMP())"
            ),
        ];
        let mut found = None;
        let mut failed = None;
        for table in tables {
            let sql = format!(
                "SELECT query_id, LEFT(query_text, {MAX_TEXT}) AS txt FROM {table}
                    AND query_parameterized_hash = '{id}' AND {db} AND UPPER(execution_status) = 'SUCCESS'
                  ORDER BY start_time DESC LIMIT 1"
            );
            match self.tagged_rows(&sql, TAG).await {
                Ok(set) => {
                    found = set.rows.first().and_then(|r| {
                        Some((
                            get(&set, r, "query_id")?.to_string(),
                            get(&set, r, "txt").unwrap_or_default().to_string(),
                        ))
                    });
                }
                Err(e) if refused(&e) => failed = Some(e),
                Err(e) => return Err(e),
            }
            if found.is_some() {
                break;
            }
        }
        let Some((query, sql)) = found else {
            return Err(failed.unwrap_or_else(|| {
                Error::Query(format!(
                    "Snowflake ya no tiene el plan de esa consulta: los guarda {PLAN_DAYS} días"
                ))
            }));
        };
        let rs = self
            .statement(
                "SELECT * FROM TABLE(GET_QUERY_OPERATOR_STATS(?)) ORDER BY step_id, operator_id",
                Some(json!({ "1": { "type": "TEXT", "value": query } })),
                100_000,
            )
            .await?;
        let sql = without_values(&sql, &script::dialect());
        let plan = plan::operator_stats(&sql, &query, &rs.named())
            .ok_or_else(|| Error::Query("Snowflake no guardó un plan de esa consulta".into()))?;
        Ok(StatementPlan {
            plan,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn a_short_recent_period_skips_the_late_view() {
        let of = |from, to| {
            let opts = TopStatementsOptions {
                from,
                to,
                ..Default::default()
            };
            range(&opts, NOW)
        };
        assert_eq!(of(Some(NOW - HOUR), None).1, Source::Recent);
        assert_eq!(of(Some(NOW - 2 * HOUR), Some(NOW - HOUR)).1, Source::Recent);
        assert_eq!(of(Some(NOW - DAY), None).1, Source::Account);
        assert_eq!(
            of(Some(NOW - 9 * DAY), Some(NOW - 9 * DAY + HOUR)).1,
            Source::Account
        );
        let (all, source) = of(None, None);
        assert_eq!((all.from, source), (NOW - 30 * DAY, Source::Account));
    }

    #[test]
    fn both_reads_are_bounded_and_quote_names() {
        let r = Range { from: 5, to: 9 };
        let opts = TopStatementsOptions {
            database: Some("o'b".into()),
            limit: 7,
            ..Default::default()
        };
        let account = top_sql(Source::Account, &r, "", &opts);
        assert!(account.contains("start_time >= TO_TIMESTAMP_LTZ(5, 3)"));
        assert!(account.contains("start_time < TO_TIMESTAMP_LTZ(9, 3)"));
        assert!(account.contains("database_name = 'o''b'") && account.ends_with("LIMIT 7"));
        let recent = top_sql(Source::Recent, &r, "A\"B", &opts);
        assert!(recent.contains("TABLE(\"A\"\"B\".INFORMATION_SCHEMA.QUERY_HISTORY("));
        assert!(recent.contains("END_TIME_RANGE_START => TO_TIMESTAMP_LTZ(5, 3)"));
        assert!(!recent.contains("partitions_scanned"));
    }

    #[test]
    fn a_row_shows_no_values_and_only_the_waits_there_were() {
        let cols = [
            "id",
            "db",
            "txt",
            "runs",
            "total_ms",
            "max_ms",
            "p95_ms",
            "produced",
            "partitions",
            "scanned",
            "running_ms",
            "last_ms",
            "history_rows",
            "transaction_blocked_time",
            "queued_overload_time",
        ];
        let row = [
            Some("abc1"),
            Some("VENTAS"),
            Some("SELECT * FROM t WHERE dni = '20-1'"),
            Some("3"),
            Some("90"),
            Some("50"),
            Some("48.5"),
            Some("6"),
            None,
            Some("1024"),
            Some("80"),
            Some("1700000000000"),
            None,
            Some("0"),
            Some("12"),
        ];
        let set = Set {
            cols: cols.map(String::from).to_vec(),
            rows: vec![row.map(|v| v.map(String::from)).to_vec()],
        };
        let list = statements(&set);
        let t = &list[0];
        assert_eq!(t.text, "SELECT * FROM t WHERE dni = ?");
        assert_eq!((t.runs, t.total_ms, t.rows), (3, 90.0, Some(6.0)));
        assert_eq!((t.logical_reads, t.cpu_ms), (None, None));
        assert_eq!(t.waits.len(), 1);
        assert_eq!(t.waits[0].name, "QUEUED_OVERLOAD_TIME");
    }
}
