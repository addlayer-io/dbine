//! "Consultas costosas" for Phoenix from `SYSTEM.LOG`: a row per query, when
//! `phoenix.log.level` is on in the client that runs it (OFF by default; for
//! the Query Server's own, in its `hbase-site.xml`). It has no normalized
//! text, so runs are added up by their text without values. Its plan is
//! kept from the level DEBUG on; `SYSTEM` tables' queries aren't logged.

use crate::{dialect, plan, text, PhoenixSession};
use dbine_driver::sql::without_values;
use dbine_driver::statement_runs::{epoch_ms, last_run_of, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, TopStatements, TopStatementsOptions,
    TopStatementsSupport,
};
use serde_json::Value;

/// Runs read, in no order: sorting them takes the server memory for as many
/// rows in each of the log's 32 buckets, more than it has. The buckets are a
/// hash, so what a full read leaves out is spread over the period.
const RUNS: usize = 20_000;
/// Characters read of a statement at most: a load's values can take
/// megabytes.
const MAX_TEXT: usize = 4_000;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

/// `START_TIME` is a DECIMAL of epoch ms.
fn query(from: Option<i64>, to: Option<i64>, with_plan: bool) -> String {
    let mut cond = String::from("WALL_CLOCK_TIME_MS IS NOT NULL AND QUERY NOT LIKE 'EXPLAIN %'");
    if with_plan {
        cond += " AND EXPLAIN_PLAN IS NOT NULL";
    }
    if let Some(f) = from {
        cond += &format!(" AND START_TIME >= {f}");
    }
    if let Some(t) = to {
        cond += &format!(" AND START_TIME < {t}");
    }
    format!(
        "SELECT START_TIME, QUERY_ID, SUBSTR(QUERY, 1, {MAX_TEXT}), WALL_CLOCK_TIME_MS, NO_OF_RESULTS_ITERATED, COUNT_ROWS_SCANNED \
         FROM SYSTEM.LOG WHERE {cond} LIMIT {RUNS}"
    )
}

fn run(r: &[Value]) -> Option<StatementRun> {
    let get = |i: usize| r.get(i).filter(|v| !v.is_null()).map(text);
    let num = |i: usize| get(i).and_then(|v| v.parse::<f64>().ok());
    let started = get(0)?;
    Some(StatementRun {
        id: get(1)?,
        text: get(2)?,
        started: started
            .parse::<f64>()
            .map(|t| t as i64)
            .ok()
            .or_else(|| epoch_ms(&started)),
        ms: num(3)?,
        rows: num(4),
        // Counted from the level TRACE on: 0 below it.
        rows_examined: num(5).filter(|n| *n > 0.0),
        ..Default::default()
    })
}

/// A query id as the log writes it (a UUID).
fn query_id(id: &str) -> Result<&str> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        Ok(id)
    } else {
        Err(Error::Query("identificador de consulta inválido".into()))
    }
}

impl PhoenixSession {
    pub(crate) async fn read_top_statements(
        &mut self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let mut out = TopStatements {
            source: "SYSTEM.LOG".into(),
            support: SUPPORT,
            ..Default::default()
        };
        let rows = match self.rows(&query(opts.from, opts.to, false)).await {
            Ok(r) => r,
            Err(e) if e.is_connect() => return Err(e),
            Err(e) => {
                out.notes.push(format!(
                    "No se pudo leer SYSTEM.LOG ({e}): puede faltar permiso de lectura sobre esa tabla."
                ));
                return Ok(out);
            }
        };
        out.notes.push(
            "Phoenix registra solo las consultas de los clientes que tienen phoenix.log.level en INFO o más (OFF por omisión), sin las que escriben datos ni las de tablas SYSTEM."
                .into(),
        );
        let runs: Vec<StatementRun> = rows.iter().filter_map(|r| run(r)).collect();
        if rows.len() == RUNS {
            out.notes.push(format!(
                "El período tiene más de {RUNS} consultas: se leyeron solo esas, repartidas en todo el período."
            ));
        }
        out.statements = top_of_runs(runs, &dialect(), opts);
        Ok(out)
    }

    /// The plan logged with the statement's last run that has one.
    pub(crate) async fn read_statement_plan(
        &mut self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let gone = || {
            Error::Query(
                "SYSTEM.LOG no tiene el plan de esa consulta: Phoenix lo guarda con phoenix.log.level en DEBUG o TRACE"
                    .into(),
            )
        };
        let rows = self.rows(&query(None, None, true)).await?;
        let last =
            last_run_of(which, rows.iter().filter_map(|r| run(r)), &dialect()).ok_or_else(gone)?;
        let kept = self
            .rows(&format!(
                "SELECT EXPLAIN_PLAN FROM SYSTEM.LOG WHERE START_TIME = {} AND QUERY_ID = '{}'",
                last.started.unwrap_or(0),
                query_id(&last.id)?
            ))
            .await?;
        let kept = kept.first().and_then(|r| r.first()).map(text);
        let steps: Vec<String> = kept.ok_or_else(gone)?.lines().map(str::to_string).collect();
        Ok(StatementPlan {
            plan: plan::from_rows(&without_values(&last.text, &dialect()), &steps, None, None),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_read_stays_in_the_period() {
        let q = query(Some(5), Some(9), true);
        assert!(q.contains("EXPLAIN_PLAN IS NOT NULL AND START_TIME >= 5 AND START_TIME < 9"));
        let all = query(None, None, false);
        assert!(!all.contains("START_TIME >"));
        assert!(all.contains("SUBSTR(QUERY, 1, 4000)") && all.ends_with("LIMIT 20000"));
    }

    #[test]
    fn a_row_of_the_log_is_a_run() {
        let r = run(&[
            json!("1798562135516"),
            json!("742c5cc3-857b"),
            json!("SELECT 1"),
            json!(21),
            json!(1),
            json!(0),
        ])
        .unwrap();
        assert_eq!((r.started, r.ms), (Some(1_798_562_135_516), 21.0));
        assert_eq!((r.rows, r.rows_examined), (Some(1.0), None));
    }

    #[test]
    fn a_query_id_that_isnt_one_never_reaches_the_sql() {
        assert!(query_id("742c5cc3-857b-49c4-9b1e-86b3f65485db").is_ok());
        assert!(query_id("x' OR 1=1").is_err() && query_id("").is_err());
    }
}
