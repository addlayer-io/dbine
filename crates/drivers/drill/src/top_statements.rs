//! "Consultas costosas" from Drill's profile store, which keeps a profile of
//! every query: `/profiles.json` lists them, newest first, with their times,
//! and `sys.profiles` has the texts the list cuts. There is no normalized
//! text, so runs are added up by their text without values. Each profile has
//! the plan the query ran with. Profiles don't say which schema it used.

use crate::profiler::{list, queries, start_ms, LISTED_TEXT};
use crate::{dialect, plan, text, DrillSession};
use dbine_driver::sql::without_values;
use dbine_driver::statement_runs::{last_run_of, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, TopStatements, TopStatementsOptions,
    TopStatementsSupport,
};
use serde_json::Value;
use std::collections::HashMap;

/// In this module's own reads, to leave them out.
const OWN: &str = "/* dbine top statements */";
/// Profiles read, the newest first. Drill fails the whole list when one in it
/// is damaged (it was killed while writing it): then fewer are asked.
const PROFILES: [usize; 3] = [1000, 500, 100];

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

fn run(q: &Value, texts: &HashMap<String, String>) -> Option<StatementRun> {
    let id = q.get("queryId").map(text)?;
    let started = start_ms(q)?;
    let end = q
        .get("endTime")
        .and_then(|v| v.as_i64().or_else(|| text(v).parse().ok()))?;
    let sql = match texts.get(&id) {
        Some(whole) => whole.clone(),
        None => q.get("query").map(text)?,
    };
    (!sql.starts_with(OWN)).then(|| StatementRun {
        id,
        text: sql,
        started: Some(started),
        ms: (end - started).max(0) as f64,
        ..Default::default()
    })
}

impl DrillSession {
    /// The latest runs, and how many profiles were asked.
    async fn profiled_runs(&self) -> Result<(usize, Vec<StatementRun>)> {
        let mut asked = PROFILES[0];
        let mut found = list(self, asked).await;
        for max in &PROFILES[1..] {
            if !matches!(found, Err(Error::Query(_))) {
                break;
            }
            asked = *max;
            found = list(self, asked).await;
        }
        let list = found?;
        let cut = queries(&list, "finishedQueries").any(|q| {
            q.get("query")
                .map(text)
                .is_some_and(|t| t.chars().count() >= LISTED_TEXT)
        });
        let mut texts = HashMap::new();
        if cut {
            let sql = format!(
                "{OWN} SELECT queryId, query FROM sys.profiles ORDER BY startTime DESC LIMIT {asked}"
            );
            match self.strings(&sql).await {
                Ok(rows) => texts.extend(
                    rows.into_iter()
                        .filter_map(|r| <[String; 2]>::try_from(r).ok())
                        .map(|[id, sql]| (id, sql)),
                ),
                // The list's texts, cut as they are.
                Err(e) => tracing::debug!("drill: sys.profiles not read: {e}"),
            }
        }
        let runs = queries(&list, "finishedQueries")
            .filter_map(|q| run(q, &texts))
            .collect();
        Ok((asked, runs))
    }

    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let mut out = TopStatements {
            source: "sys.profiles".into(),
            support: SUPPORT,
            ..Default::default()
        };
        let (asked, runs) = match self.profiled_runs().await {
            Ok(r) => r,
            Err(e @ (Error::Query(_) | Error::AuthFailed(_))) => {
                out.notes.push(format!(
                    "No se pudieron leer los perfiles de las consultas ({e}): con autenticación, cada usuario ve los suyos y un administrador los de todos."
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        out.since = runs.iter().filter_map(|r| r.started).min();
        out.notes.push(format!(
            "Drill guarda el perfil de cada consulta sin indicar el esquema: se suman los últimos {asked} de todo el cluster."
        ));
        let inside = runs.into_iter().filter(|r| {
            let at = r.started.unwrap_or(0);
            opts.from.is_none_or(|f| at >= f) && opts.to.is_none_or(|t| at < t)
        });
        out.statements = top_of_runs(inside, &dialect(), opts);
        Ok(out)
    }

    /// The plan and figures of the statement's last run.
    pub(crate) async fn read_statement_plan(
        &self,
        which: &StatementPlanRef,
    ) -> Result<StatementPlan> {
        let gone = || Error::Query("Drill ya no tiene el perfil de esa consulta".into());
        let d = dialect();
        let last = last_run_of(which, self.profiled_runs().await?.1, &d).ok_or_else(gone)?;
        let profile = self
            .conn
            .get(&format!("/profiles/{}.json", last.id))
            .await?;
        let raw = profile
            .get("plan")
            .map(text)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| Error::Query("Drill no guardó un plan de esa consulta".into()))?;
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
    fn a_listed_query_takes_its_whole_text() {
        let q =
            json!({ "queryId": "a", "startTime": 1000, "endTime": 1120, "query": "SELECT 1, …" });
        let r = run(&q, &HashMap::new()).unwrap();
        assert_eq!(
            (r.ms, r.started, r.text.as_str()),
            (120.0, Some(1000), "SELECT 1, …")
        );
        let texts = HashMap::from([("a".to_string(), "SELECT 1, 2".to_string())]);
        assert_eq!(run(&q, &texts).unwrap().text, "SELECT 1, 2");
        let own = HashMap::from([("a".to_string(), format!("{OWN} SELECT"))]);
        assert!(run(&q, &own).is_none());
    }
}
