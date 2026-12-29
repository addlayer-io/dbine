//! "Consultas costosas" from Spanner's own query statistics, per database:
//! `SPANNER_SYS.QUERY_STATS_TOP_MINUTE` (kept 6 hours), `…_10MINUTE` (4 days)
//! and `…_HOUR` (30 days), by `TEXT_FINGERPRINT`. Each interval keeps only
//! the queries that used the most CPU.
//!
//! `TEXT` has the literals the query was written with: they are taken out
//! here ([`without_values`]). No plan is kept, so one is asked now
//! (`queryMode: PLAN`, which runs nothing). The emulator has no `SPANNER_SYS`.
//!
//! The SQL is the same for both dialects.

use crate::profiler::{epoch_ms, utc};
use crate::{script, SpannerSession};
use dbine_driver::sql::without_values;
use dbine_driver::{
    Error, QueryOutcome, Result, Session, StatementPlan, StatementPlanRef, TopStatement,
    TopStatements, TopStatementsOptions, TopStatementsOrder, TopStatementsSupport,
};

/// Characters of a statement's text read at most.
const MAX_TEXT: usize = 32_000;
const HOUR: i64 = 3_600_000;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

/// The finest table that still keeps the period and the one before it, and
/// how long it keeps.
fn table(opts: &TopStatementsOptions, now: i64) -> (&'static str, i64) {
    let length = opts.from.map(|f| opts.to.unwrap_or(now) - f);
    match length {
        Some(l) if l <= 3 * HOUR => ("QUERY_STATS_TOP_MINUTE", 6 * HOUR),
        Some(l) if l <= 48 * HOUR => ("QUERY_STATS_TOP_10MINUTE", 96 * HOUR),
        _ => ("QUERY_STATS_TOP_HOUR", 30 * 24 * HOUR),
    }
}

fn top_sql(table: &str, opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "SUM(AVG_LATENCY_SECONDS * EXECUTION_COUNT)",
        TopStatementsOrder::Mean => {
            "SUM(AVG_LATENCY_SECONDS * EXECUTION_COUNT) / SUM(EXECUTION_COUNT)"
        }
        TopStatementsOrder::Cpu => "SUM(AVG_CPU_SECONDS * EXECUTION_COUNT)",
        TopStatementsOrder::Reads => "SUM(AVG_ROWS_SCANNED * EXECUTION_COUNT)",
        TopStatementsOrder::Runs => "SUM(EXECUTION_COUNT)",
    };
    let from = opts
        .from
        .map(|t| format!(" AND INTERVAL_END > '{}Z'", utc(t)))
        .unwrap_or_default();
    let to = opts
        .to
        .map(|t| format!(" AND INTERVAL_END <= '{}Z'", utc(t)))
        .unwrap_or_default();
    format!(
        "SELECT TEXT_FINGERPRINT, MIN(SUBSTR(TEXT, 1, {MAX_TEXT})), SUM(EXECUTION_COUNT),
                SUM(AVG_LATENCY_SECONDS * EXECUTION_COUNT) * 1000, SUM(AVG_CPU_SECONDS * EXECUTION_COUNT) * 1000,
                SUM(AVG_ROWS * EXECUTION_COUNT), SUM(AVG_ROWS_SCANNED * EXECUTION_COUNT), MAX(INTERVAL_END)
           FROM SPANNER_SYS.{table}
          WHERE EXECUTION_COUNT > 0{from}{to}
          GROUP BY TEXT_FINGERPRINT
          ORDER BY {order} DESC
          LIMIT {limit}",
        limit = opts.limit(),
    )
}

fn statement(r: &[Option<String>], database: &str) -> Option<TopStatement> {
    let num = |i: usize| r.get(i)?.as_deref()?.parse::<f64>().ok();
    Some(TopStatement {
        id: r.first()?.clone()?,
        database: Some(database.to_string()),
        text: without_values(r.get(1)?.as_deref().unwrap_or(""), &script::dialect()),
        runs: num(2)? as u64,
        total_ms: num(3)?,
        cpu_ms: num(4),
        rows: num(5),
        rows_examined: num(6),
        // The end of the last interval it ran in.
        last_run: r.get(7)?.as_deref().and_then(epoch_ms),
        ..Default::default()
    })
}

/// A refused read, not a lost connection.
fn refused(e: &Error) -> bool {
    matches!(e, Error::Query(_) | Error::AuthFailed(_))
}

impl SpannerSession {
    fn emulated(&self) -> bool {
        !self.api.base.starts_with(crate::API)
    }

    pub(crate) async fn read_top_statements(
        &mut self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let clock = self.text_rows("SELECT CURRENT_TIMESTAMP", &[]).await?;
        let now = clock
            .first()
            .and_then(|r| r.first()?.as_deref().and_then(epoch_ms))
            .ok_or_else(|| Error::Query("sin hora del servidor".into()))?;
        let (table, kept) = table(opts, now);
        let mut out = TopStatements {
            source: format!("SPANNER_SYS.{table}"),
            support: SUPPORT,
            read_at: Some(now),
            since: Some(now - kept),
            ..Default::default()
        };
        if self.emulated() {
            out.notes
                .push("El emulador de Spanner no implementa SPANNER_SYS.".into());
            return Ok(out);
        }
        let database = self.database.rsplit('/').next().unwrap_or("").to_string();
        match self.text_rows(&top_sql(table, opts), &[]).await {
            Ok(rows) => {
                out.statements = rows
                    .iter()
                    .filter_map(|r| statement(r, &database))
                    .collect();
                out.notes.push(
                    "Spanner solo guarda, de cada intervalo, las consultas que más CPU usaron."
                        .into(),
                );
            }
            Err(e) if refused(&e) => out.notes.push(format!(
                "No se pudo leer SPANNER_SYS.{table} ({e}): hace falta el permiso spanner.databases.select, o el rol spanner_sys_reader si la base usa control de acceso detallado."
            )),
            Err(e) => return Err(e),
        }
        Ok(out)
    }

    /// The statement as Spanner would plan it now, from its text.
    pub(crate) async fn read_statement_plan(
        &mut self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let id: i64 = which.statement.parse().map_err(|_| {
            Error::Query(format!(
                "«{}» no es una huella de consulta",
                which.statement
            ))
        })?;
        if self.emulated() {
            return Err(Error::Unsupported(
                "el emulador de Spanner no implementa SPANNER_SYS".into(),
            ));
        }
        let mut found = None;
        for table in [
            "QUERY_STATS_TOP_MINUTE",
            "QUERY_STATS_TOP_10MINUTE",
            "QUERY_STATS_TOP_HOUR",
        ] {
            let sql = format!(
                "SELECT TEXT, TEXT_TRUNCATED FROM SPANNER_SYS.{table}
                  WHERE TEXT_FINGERPRINT = {id} ORDER BY INTERVAL_END DESC LIMIT 1"
            );
            found = self.text_rows(&sql, &[]).await?.into_iter().next();
            if found.is_some() {
                break;
            }
        }
        let row =
            found.ok_or_else(|| Error::Query("el servidor ya no tiene esa consulta".into()))?;
        let cell = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
        if cell(1) == "true" {
            return Err(Error::Unsupported(
                "Spanner guardó la consulta cortada y no puede estimar su plan".into(),
            ));
        }
        let mut out = QueryOutcome::default();
        self.explain(&cell(0), false, 1, &mut out).await?;
        let mut plan = out.plans.pop().ok_or_else(|| {
            Error::Unsupported("Spanner no da un plan de este tipo de sentencia".into())
        })?;
        plan.statement = without_values(&cell(0), &script::dialect());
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

    #[test]
    fn the_table_fits_the_period_and_the_one_before() {
        let of = |hours: i64| {
            let opts = TopStatementsOptions {
                from: Some(100 * HOUR),
                to: Some((100 + hours) * HOUR),
                ..Default::default()
            };
            table(&opts, 900 * HOUR).0
        };
        assert_eq!(of(1), "QUERY_STATS_TOP_MINUTE");
        assert_eq!(of(24), "QUERY_STATS_TOP_10MINUTE");
        assert_eq!(of(24 * 7), "QUERY_STATS_TOP_HOUR");
        assert_eq!(table(&Default::default(), 0).0, "QUERY_STATS_TOP_HOUR");
    }

    #[test]
    fn the_read_is_bounded_by_the_intervals() {
        let opts = TopStatementsOptions {
            from: Some(0),
            to: Some(HOUR),
            limit: 7,
            ..Default::default()
        };
        let sql = top_sql("QUERY_STATS_TOP_MINUTE", &opts);
        assert!(sql.contains("INTERVAL_END > '1970-01-01 00:00:00.000Z' AND INTERVAL_END <= '1970-01-01 01:00:00.000Z'"));
        assert!(sql.ends_with("LIMIT 7"));
        assert!(!top_sql("QUERY_STATS_TOP_HOUR", &Default::default()).contains("INTERVAL_END >"));
    }

    #[test]
    fn a_row_shows_no_values() {
        let row = [
            "-77",
            "SELECT a FROM t WHERE b = 'ana' AND c = @c",
            "3",
            "90.5",
            "12",
            "6",
            "300",
            "1970-01-01T01:00:00Z",
        ]
        .map(|v| Some(v.to_string()));
        let t = statement(&row, "ventas").unwrap();
        assert_eq!(t.text, "SELECT a FROM t WHERE b = ? AND c = @c");
        assert_eq!((t.runs, t.total_ms, t.cpu_ms), (3, 90.5, Some(12.0)));
        assert_eq!((t.last_run, t.max_ms), (Some(HOUR), None));
    }
}
