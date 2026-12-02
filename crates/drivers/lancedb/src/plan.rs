//! Execution plans (`Session::explain`). A query's is DataFusion's physical
//! plan (`EXPLAIN`, or `EXPLAIN ANALYZE` with the actual figures), over
//! LanceDB's table provider; a vector search's is LanceDB's own
//! (`explain_plan`, `analyze_plan`): the KNN, the index it uses and the
//! prefilter. Writes go through LanceDB's calls, which have no plan: an
//! estimated plan skips them (nothing runs), an analyzed one runs them as
//! the console does and says there's no plan; an INSERT, which DataFusion
//! plans, gets its estimated plan before it runs.

use crate::query::{self, df_err, lance_err};
use crate::stmt::{self, Stmt};
use crate::LanceSession;
use dbine_driver::{Error, QueryOutcome, Result};
use futures::TryStreamExt;
use lancedb::arrow::arrow_array::{Array, RecordBatch, StringArray};
use lancedb::query::ExecutableQuery;

/// The text of DataFusion's `EXPLAIN` result: its physical plan (the one
/// with metrics after `ANALYZE`), else every plan it gave.
pub fn plan_text(batches: &[RecordBatch]) -> String {
    let mut plans: Vec<(String, String)> = Vec::new();
    for b in batches {
        let (Some(kind), Some(plan)) = (b.column_by_name("plan_type"), b.column_by_name("plan"))
        else {
            continue;
        };
        let (Some(kind), Some(plan)) = (
            kind.as_any().downcast_ref::<StringArray>(),
            plan.as_any().downcast_ref::<StringArray>(),
        ) else {
            continue;
        };
        for i in 0..b.num_rows() {
            if !kind.is_null(i) && !plan.is_null(i) {
                plans.push((kind.value(i).to_string(), plan.value(i).to_string()));
            }
        }
    }
    plans
        .iter()
        .find(|(k, _)| k == "Plan with Metrics" || k == "physical_plan")
        .map(|(_, p)| p.clone())
        .unwrap_or_else(|| {
            plans
                .iter()
                .map(|(k, p)| format!("{k}:\n{p}"))
                .collect::<Vec<_>>()
                .join("\n")
        })
}

/// Whether DBine can plan the statement as a query: SELECT, WITH, VALUES.
fn plannable(text: &str) -> bool {
    let mut words = text
        .trim_start_matches(|c: char| c.is_whitespace() || c == '(')
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty());
    words.next().is_some_and(|w| {
        ["select", "with", "values"]
            .iter()
            .any(|k| w.eq_ignore_ascii_case(k))
    })
}

impl LanceSession {
    async fn datafusion_plan(&self, text: &str, analyze: bool, insert: bool) -> Result<String> {
        let sql = format!("EXPLAIN {}{text}", if analyze { "ANALYZE " } else { "" });
        let opts = if insert {
            query::insert_options()
        } else {
            query::read_options()
        };
        let stream = query::run(&self.db, &self.ns, &sql, opts).await?;
        let batches: Vec<RecordBatch> = stream.try_collect().await.map_err(df_err)?;
        Ok(plan_text(&batches))
    }

    pub(crate) async fn explain_script(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let units = dbine_driver::sql::split_script(text, &dbine_driver::ScriptDialect::generic());
        if units.is_empty() {
            return Err(Error::Query(
                "No hay ninguna sentencia para explicar.".into(),
            ));
        }
        for u in &units {
            let s = stmt::parse(&u.text).map_err(Error::Query)?;
            match s {
                Stmt::Query if plannable(&u.text) => {
                    if let Some(search) = crate::vsearch::detect(&u.text) {
                        let names = self.table_names().await?;
                        if let Some(real) = query::resolve_name(&names, &search.table) {
                            let q =
                                query::nearest_query(&self.db, &self.ns, &real, &search).await?;
                            let raw = if analyze {
                                self.run_statement(&u.text, max_rows, out).await?;
                                q.analyze_plan().await.map_err(lance_err)?
                            } else {
                                q.explain_plan(true).await.map_err(lance_err)?
                            };
                            out.plans
                                .push(dbine_driver::plan::plan_from_text(&u.text, &raw, analyze));
                            continue;
                        }
                    }
                    if analyze {
                        self.run_statement(&u.text, max_rows, out).await?;
                    }
                    let raw = self.datafusion_plan(&u.text, analyze, false).await?;
                    out.plans
                        .push(dbine_driver::plan::plan_from_text(&u.text, &raw, analyze));
                }
                Stmt::Insert => {
                    if self.read_only {
                        return Err(crate::exec::read_only_refusal(&u.text));
                    }
                    // The estimated plan; with analyze, it runs once after.
                    let raw = self.datafusion_plan(&u.text, false, true).await?;
                    out.plans
                        .push(dbine_driver::plan::plan_from_text(&u.text, &raw, false));
                    if analyze {
                        self.run_statement(&u.text, max_rows, out).await?;
                    }
                }
                other => {
                    let first: String = u
                        .text
                        .split_whitespace()
                        .take(3)
                        .collect::<Vec<_>>()
                        .join(" ");
                    if analyze && other.writes() {
                        self.run_statement(&u.text, max_rows, out).await?;
                        out.info(format!(
                            "«{first}…» corrió sin plan: LanceDB no planifica sus cambios de datos y estructura."
                        ));
                    } else {
                        out.info(format!(
                            "«{first}…» no tiene plan: LanceDB planifica las consultas (SELECT, WITH, VALUES) y los INSERT; no se ejecutó."
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_gets_a_plan() {
        for q in [
            "SELECT 1",
            " (select 1)",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "values (1)",
        ] {
            assert!(plannable(q), "{q}");
        }
        for q in [
            "EXPLAIN SELECT 1",
            "SHOW TABLES",
            "DESCRIBE t",
            "DELETE FROM t",
        ] {
            assert!(!plannable(q), "{q}");
        }
    }
}
