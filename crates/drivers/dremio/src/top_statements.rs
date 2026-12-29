//! "Consultas costosas" from Dremio's job history (`sys.jobs_recent`, or
//! `sys.jobs` before 25), kept `jobs.max.age_in_days`. It has no normalized
//! text, so runs are added up by their text without values. Each job's
//! profile has the plan it ran with.

use crate::profiler::{first_level, in_database};
use crate::{dialect, plan, text, DremioSession};
use dbine_driver::sql::without_values;
use dbine_driver::statement_runs::{last_run_of, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, TopStatements, TopStatementsOptions,
    TopStatementsSupport,
};
use serde_json::{Map, Value};

/// Starts this module's own reads, to leave them out.
const OWN: &str = "/* dbine top statements */";
/// Jobs read, the newest first.
const JOBS: usize = 10_000;
/// Characters read of a statement at most: a load's values can take
/// megabytes.
const MAX_TEXT: usize = 4_000;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

fn jobs_sql(table: &str, from: Option<i64>, to: Option<i64>) -> String {
    // `context` exists only in `sys.jobs_recent`.
    let context = if table == "sys.jobs_recent" {
        "context"
    } else {
        "'' AS context"
    };
    let from = from
        .map(|t| format!(" AND submitted_epoch_millis >= {t}"))
        .unwrap_or_default();
    let to = to
        .map(|t| format!(" AND submitted_epoch_millis < {t}"))
        .unwrap_or_default();
    format!(
        "{OWN} SELECT job_id, queried_datasets, {context}, submitted_epoch_millis, final_state_epoch_millis, \
                rows_returned, rows_scanned, execution_cpu_time_millis, SUBSTR(query, 1, {MAX_TEXT}) AS query \
         FROM {table} \
         WHERE status IN ('COMPLETED', 'FAILED', 'CANCELED', 'CANCELLED') AND query NOT LIKE '{OWN}%'{from}{to} \
         ORDER BY submitted_epoch_millis DESC LIMIT {JOBS}"
    )
}

/// A finished job of `database` (any, when empty).
fn run(r: &Map<String, Value>, database: &str) -> Option<StatementRun> {
    let s = |k: &str| r.get(k).map(text).unwrap_or_default();
    let n = |k: &str| s(k).parse::<f64>().ok().filter(|v| *v >= 0.0);
    let context = s("context");
    if !in_database(database, &context, &s("queried_datasets")) {
        return None;
    }
    let started = n("submitted_epoch_millis")?;
    let end = n("final_state_epoch_millis").filter(|e| *e > 0.0)?;
    Some(StatementRun {
        id: s("job_id"),
        text: s("query"),
        database: first_level(&context),
        started: Some(started as i64),
        ms: (end - started).max(0.0),
        cpu_ms: n("execution_cpu_time_millis"),
        rows: n("rows_returned"),
        rows_examined: n("rows_scanned"),
        ..Default::default()
    })
}

impl DremioSession {
    /// The jobs of a period and the table they come from.
    async fn finished_jobs(
        &self,
        from: Option<i64>,
        to: Option<i64>,
    ) -> Result<(&'static str, Vec<Map<String, Value>>)> {
        match self.records(&jobs_sql("sys.jobs_recent", from, to)).await {
            Ok(rows) => Ok(("sys.jobs_recent", rows)),
            Err(Error::Query(first)) => match self.records(&jobs_sql("sys.jobs", from, to)).await {
                Ok(rows) => Ok(("sys.jobs", rows)),
                Err(Error::Query(_)) => Err(Error::Query(first)),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let mut out = TopStatements {
            source: "sys.jobs_recent".into(),
            support: SUPPORT,
            ..Default::default()
        };
        let (table, rows) = match self.finished_jobs(opts.from, opts.to).await {
            Ok(r) => r,
            Err(Error::Query(e)) => {
                out.notes.push(format!(
                    "No se pudo leer el historial de trabajos (sys.jobs_recent / sys.jobs): {e}"
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        out.source = table.into();
        out.since = self
            .strings(&format!(
                "{OWN} SELECT min(submitted_epoch_millis) AS t FROM {table}"
            ))
            .await
            .ok()
            .and_then(|r| r.first()?.first()?.parse().ok());
        out.notes
            .push("Sin permiso de administrador solo se ven los trabajos propios.".into());
        if rows.len() >= JOBS {
            out.notes.push(format!(
                "Se leen como máximo {JOBS} trabajos: solo se suman los últimos del período."
            ));
        }
        let database = opts.database.as_deref().unwrap_or("");
        let runs = rows.iter().filter_map(|r| run(r, database));
        out.statements = top_of_runs(runs, &dialect(), opts);
        Ok(out)
    }

    /// The plan and figures of the statement's last job.
    pub(crate) async fn read_statement_plan(
        &self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let d = dialect();
        let (_, rows) = self.finished_jobs(None, None).await?;
        let last =
            last_run_of(which, rows.iter().filter_map(|r| run(r, "")), &d).ok_or_else(|| {
                Error::Query("Dremio ya no tiene los trabajos de esa consulta".into())
            })?;
        let profile = self.job_profile(&last.id).await?;
        let raw = plan::physical_text(&profile)
            .ok_or_else(|| Error::Query("Dremio no guardó un plan de esa consulta".into()))?;
        Ok(StatementPlan {
            plan: plan::actual(&without_values(&last.text, &d), &raw, &profile),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_read_is_bounded_by_the_period() {
        let sql = jobs_sql("sys.jobs", Some(5), Some(9));
        assert!(sql.contains("submitted_epoch_millis >= 5 AND submitted_epoch_millis < 9"));
        assert!(sql.contains("'' AS context"));
        assert!(sql.contains("SUBSTR(query, 1, 4000) AS query"));
        assert!(!jobs_sql("sys.jobs_recent", None, None).contains("millis >="));
    }

    #[test]
    fn a_job_is_a_run_of_its_container() {
        let job = json!({ "job_id": "1a", "query": "SELECT 1", "context": "[ventas, sub]", "queried_datasets": "[otra.t]",
            "submitted_epoch_millis": "1000", "final_state_epoch_millis": 1250, "rows_scanned": 40,
            "execution_cpu_time_millis": 7 });
        let job = job.as_object().unwrap();
        let r = run(job, "ventas").unwrap();
        assert_eq!((r.ms, r.started, r.cpu_ms), (250.0, Some(1000), Some(7.0)));
        assert_eq!((r.database.as_deref(), r.rows), (Some("ventas"), None));
        assert!(run(job, "otra").is_some() && run(job, "sys").is_none());
    }
}
