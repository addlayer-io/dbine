//! "Consultas costosas" for Athena from the workgroup's query history
//! (`ListQueryExecutions` and `BatchGetQueryExecution`), kept for 45 days.
//! It has no normalized text, so runs are added up by their text without
//! values. The API is free and takes a page of 50 per call, newest first:
//! a read stops at the period's start or after [`PAGES`] pages.

use crate::profiler::{belongs, done, submitted, PAGE};
use crate::{err, AthenaSession};
use aws_sdk_athena::types::QueryExecution;
use dbine_driver::sql::{without_values, ScriptDialect};
use dbine_driver::statement_runs::{last_run_of, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatements,
    TopStatementsOptions, TopStatementsSupport, WaitCategory,
};

const PAGES: usize = 20;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: true,
    force_plan: false,
};

fn run(q: &QueryExecution) -> Option<StatementRun> {
    let st = q.statistics();
    Some(StatementRun {
        id: q.query_execution_id()?.to_string(),
        text: q.query().filter(|t| !t.trim().is_empty())?.to_string(),
        database: q
            .query_execution_context()
            .and_then(|c| c.database())
            .filter(|d| !d.is_empty())
            .map(str::to_string),
        started: submitted(q),
        ms: st.and_then(|s| s.total_execution_time_in_millis())? as f64,
        waits: st
            .and_then(|s| s.query_queue_time_in_millis())
            .map(|ms| StatementWait {
                category: WaitCategory::Other,
                name: "QueryQueueTime".into(),
                ms: ms as f64,
            })
            .into_iter()
            .collect(),
        ..Default::default()
    })
}

/// The finished executions of a period.
fn runs_in(
    list: &[QueryExecution],
    catalog: &str,
    opts: &TopStatementsOptions,
) -> Vec<StatementRun> {
    let database = opts.database.as_deref().unwrap_or("");
    list.iter()
        .filter(|q| done(q) && belongs(q, catalog, database))
        .filter(|q| {
            let at = submitted(q).unwrap_or(0);
            opts.from.is_none_or(|f| at >= f) && opts.to.is_none_or(|t| at < t)
        })
        .filter_map(run)
        .collect()
}

fn refused(e: &Error) -> bool {
    matches!(e, Error::Query(_) | Error::AuthFailed(_))
}

impl AthenaSession {
    /// The runs of the period, and since when when the pages didn't reach
    /// its start.
    async fn history(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<(Vec<StatementRun>, Option<i64>)> {
        let mut out = Vec::new();
        let mut oldest = i64::MAX;
        let mut token: Option<String> = None;
        for _ in 0..PAGES {
            let page = self
                .client
                .list_query_executions()
                .work_group(&self.workgroup)
                .max_results(PAGE)
                .set_next_token(token.take())
                .send()
                .await
                .map_err(err)?;
            let ids = page.query_execution_ids().to_vec();
            if !ids.is_empty() {
                let got = self
                    .client
                    .batch_get_query_execution()
                    .set_query_execution_ids(Some(ids))
                    .send()
                    .await
                    .map_err(err)?;
                let list = got.query_executions();
                oldest = list.iter().filter_map(submitted).fold(oldest, i64::min);
                out.extend(runs_in(list, &self.catalog, opts));
            }
            token = page.next_token().map(str::to_string);
            if token.is_none() || opts.from.is_some_and(|f| oldest < f) {
                return Ok((out, None));
            }
        }
        Ok((out, Some(oldest).filter(|o| *o < i64::MAX)))
    }

    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let mut out = TopStatements {
            source: format!("ListQueryExecutions ({})", self.workgroup),
            support: SUPPORT,
            ..Default::default()
        };
        let (runs, since) = match self.history(opts).await {
            Ok(r) => r,
            Err(e) if refused(&e) => {
                out.notes.push(format!(
                    "No se pudo leer el historial del workgroup {} ({e}): hacen falta los permisos athena:ListQueryExecutions y athena:BatchGetQueryExecution.",
                    self.workgroup
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        out.since = since;
        if since.is_some() {
            out.notes.push(format!(
                "Se leyeron solo las últimas {} ejecuciones del workgroup.",
                PAGES * PAGE as usize
            ));
        }
        out.notes.push(format!(
            "Se ven solo las consultas del workgroup {}, que Athena guarda 45 días.",
            self.workgroup
        ));
        out.statements = top_of_runs(runs, &ScriptDialect::generic(), opts);
        Ok(out)
    }

    /// What Athena keeps of the statement's last run.
    pub(crate) async fn read_statement_plan(
        &self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let gone = || Error::Query("Athena ya no tiene el plan de esa consulta".into());
        let d = ScriptDialect::generic();
        let opts = TopStatementsOptions {
            database: which.database.clone(),
            ..Default::default()
        };
        let (runs, _) = self.history(&opts).await?;
        let last = last_run_of(which, runs, &d).ok_or_else(gone)?;
        let plan = self
            .runtime_plan(&last.id, &without_values(&last.text, &d))
            .await?
            .ok_or_else(gone)?;
        Ok(StatementPlan {
            plan,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_sdk_athena::primitives::DateTime;
    use aws_sdk_athena::types::{
        QueryExecutionContext, QueryExecutionState, QueryExecutionStatistics, QueryExecutionStatus,
    };

    fn execution(id: &str, at: i64, state: QueryExecutionState, sql: &str) -> QueryExecution {
        QueryExecution::builder()
            .query_execution_id(id)
            .query(sql)
            .query_execution_context(QueryExecutionContext::builder().database("ventas").build())
            .status(
                QueryExecutionStatus::builder()
                    .state(state)
                    .submission_date_time(DateTime::from_secs(at))
                    .build(),
            )
            .statistics(
                QueryExecutionStatistics::builder()
                    .total_execution_time_in_millis(200)
                    .query_queue_time_in_millis(20)
                    .build(),
            )
            .build()
    }

    #[test]
    fn finished_runs_of_the_period_add_up() {
        use QueryExecutionState::{Running, Succeeded};
        let list = [
            execution(
                "a",
                10,
                Succeeded,
                "SELECT * FROM t -- ana's\nWHERE n = 'x1'",
            ),
            execution("b", 20, Succeeded, "SELECT * FROM t WHERE n = 'x2'"),
            execution("c", 30, Running, "SELECT * FROM t WHERE n = 'x3'"),
            execution("d", 40, Succeeded, "SELECT * FROM t WHERE n = 'x4'"),
        ];
        let opts = TopStatementsOptions {
            from: Some(5_000),
            to: Some(40_000),
            database: Some("ventas".into()),
            limit: 10,
            ..Default::default()
        };
        let runs = runs_in(&list, "AwsDataCatalog", &opts);
        let top = top_of_runs(runs.clone(), &ScriptDialect::generic(), &opts);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].text, "SELECT * FROM t WHERE n = ?");
        assert_eq!((top[0].runs, top[0].total_ms), (2, 400.0));
        assert_eq!(top[0].waits[0].ms, 40.0);
        assert_eq!(top[0].last_run, Some(20_000));
        let which = StatementPlanRef {
            statement: top[0].id.clone(),
            database: top[0].database.clone(),
            ..Default::default()
        };
        let last = last_run_of(&which, runs, &ScriptDialect::generic()).unwrap();
        assert_eq!(last.id, "b");
        let other = TopStatementsOptions {
            database: Some("otra".into()),
            ..opts
        };
        assert!(runs_in(&list, "AwsDataCatalog", &other).is_empty());
    }
}
