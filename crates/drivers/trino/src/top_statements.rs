//! "Consultas costosas" for Trino, Presto and Starburst, from the queries the
//! coordinator still lists (`GET /v1/query`): the last `query.max-history`
//! (100 by default), for at least `query.min-expire-age` (15 min). There is no
//! older history without an event listener, and no normalized text, so runs
//! are added up by their text without values. The coordinator also keeps the
//! plan each one ran with.

use crate::monitor::duration_secs;
use crate::profiler::{finished, in_catalog};
use crate::{plan, script_dialect, TrinoSession};
use dbine_driver::sql::without_values;
use dbine_driver::statement_runs::{epoch_ms, statement_id, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatements,
    TopStatementsOptions, TopStatementsSupport, WaitCategory,
};
use serde_json::{Map, Value};

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: true,
    force_plan: false,
};

fn created(q: &Value) -> Option<i64> {
    epoch_ms(q["queryStats"]["createTime"].as_str()?)
}

fn catalog(q: &Value) -> Option<String> {
    q["session"]["catalog"].as_str().map(str::to_string)
}

fn run(q: &Value) -> Option<StatementRun> {
    let st = &q["queryStats"];
    let ms = |k: &str| {
        st[k]
            .as_str()
            .and_then(duration_secs)
            .map(|s| (s * 1e6).round() / 1000.0)
    };
    Some(StatementRun {
        text: q["query"].as_str()?.to_string(),
        database: catalog(q),
        started: created(q),
        ms: ms("elapsedTime")?,
        cpu_ms: ms("totalCpuTime"),
        rows: None,
        rows_examined: st["processedInputPositions"]
            .as_f64()
            .or_else(|| st["rawInputPositions"].as_f64()),
        waits: ms("queuedTime")
            .map(|ms| StatementWait {
                category: WaitCategory::Other,
                name: "queuedTime".into(),
                ms,
            })
            .into_iter()
            .collect(),
    })
}

/// The fragments' plans of a query's own info, as `EXPLAIN (FORMAT JSON)`
/// gives them: Trino lists its stages, Presto nests them.
fn fragments(info: &Value) -> Map<String, Value> {
    fn add(stage: &Value, out: &mut Map<String, Value>) {
        let p = &stage["plan"];
        let tree = p["jsonRepresentation"]
            .as_str()
            .and_then(|j| serde_json::from_str(j).ok());
        if let (Some(id), Some(tree)) = (p["id"].as_str(), tree) {
            out.insert(id.to_string(), tree);
        }
        for s in stage["subStages"].as_array().into_iter().flatten() {
            add(s, out);
        }
    }
    let mut out = Map::new();
    for s in info["stages"]["stages"].as_array().into_iter().flatten() {
        add(s, &mut out);
    }
    add(&info["outputStage"], &mut out);
    out
}

impl TrinoSession {
    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let mut out = TopStatements {
            source: "/v1/query".into(),
            support: SUPPORT,
            ..Default::default()
        };
        let list = match self.get_json("/v1/query").await {
            Ok(list) => list,
            Err(Error::Query(e)) => {
                out.notes.push(format!(
                    "No se pudo leer la lista de consultas del coordinador (/v1/query): {e}. Hace falta que el control de acceso deje ver las consultas de otros usuarios."
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        let list: Vec<&Value> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter(|q| finished(q))
            .collect();
        out.since = list.iter().filter_map(|q| created(q)).min();
        let database = opts.database.as_deref().unwrap_or("");
        let runs = list
            .iter()
            .filter(|q| {
                let at = created(q).unwrap_or(0);
                opts.from.is_none_or(|f| at >= f)
                    && opts.to.is_none_or(|t| at < t)
                    && in_catalog(q, database)
            })
            .filter_map(|q| run(q));
        out.statements = top_of_runs(runs, &script_dialect(), opts);
        out.notes.push(
            "El coordinador solo guarda las últimas consultas (query.max-history, 100 por defecto) y las que el control de acceso deja ver a este usuario."
                .into(),
        );
        Ok(out)
    }

    /// The plan the statement's last run went by.
    pub(crate) async fn read_statement_plan(
        &self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let gone = || Error::Query("el coordinador ya no tiene el plan de esa consulta".into());
        let d = script_dialect();
        let list = self.get_json("/v1/query").await?;
        let last = list
            .as_array()
            .into_iter()
            .flatten()
            .filter(|q| finished(q) && catalog(q) == which.database)
            .filter_map(|q| {
                let text = without_values(q["query"].as_str()?, &d);
                (statement_id(&text) == which.statement).then_some((created(q), q, text))
            })
            .max_by_key(|(at, ..)| *at);
        let (_, q, text) = last.ok_or_else(gone)?;
        let id = q["queryId"].as_str().ok_or_else(gone)?;
        let info = self.get_json(&format!("/v1/query/{id}")).await?;
        let trees = fragments(&info);
        if trees.is_empty() {
            return Err(gone());
        }
        let raw = serde_json::to_string_pretty(&trees)?;
        Ok(StatementPlan {
            plan: plan::plan_json(&text, &raw).map_err(Error::Query)?,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_listed_query_is_a_run() {
        let q = json!({ "queryId": "q1", "state": "FINISHED", "query": "SELECT 1",
            "session": { "catalog": "tpch" },
            "queryStats": { "createTime": "1970-01-01T00:00:05.000Z", "elapsedTime": "1.70s", "totalCpuTime": "1.02s",
                "queuedTime": "8.43ms", "processedInputPositions": 60175 } });
        let r = run(&q).unwrap();
        assert_eq!(
            (r.ms, r.cpu_ms, r.started),
            (1700.0, Some(1020.0), Some(5000))
        );
        assert_eq!((r.waits[0].ms, r.rows_examined), (8.43, Some(60175.0)));
    }

    #[test]
    fn both_shapes_of_stages_give_the_fragments() {
        let stage = |id: &str| json!({ "plan": { "id": id, "jsonRepresentation": "{\"name\":\"Output\"}" } });
        let trino = json!({ "stages": { "stages": [stage("0"), stage("1")] } });
        assert_eq!(fragments(&trino).len(), 2);
        let mut out = stage("0");
        out["subStages"] = json!([stage("1")]);
        assert_eq!(fragments(&json!({ "outputStage": out })).len(), 2);
        assert!(fragments(&json!({ "pruned": true })).is_empty());
    }
}
