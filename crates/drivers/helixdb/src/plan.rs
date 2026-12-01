//! Execution plans (`Session::explain`): HelixDB plans a Cypher or SQL
//! statement without running it (`POST /v2/cypher/explain`,
//! `/v2/sql/explain`) and answers its operators in order, each one fed by
//! the one before (`Match`, then `Project`…), with the access a `Match`
//! reads by (a label scan, an index lookup or range) and its estimated
//! rows, the planner's selected cost and its notices (a Cartesian product,
//! an exhausted optimizer budget…). A native query has no plan in the API.
//! With actual figures (`analyze`), the statement runs once and the plan
//! carries the server's own time for it (its `Server-Timing` header).

use crate::console::{self, Unit};
use crate::HelixSession;
use dbine_driver::{Error, Plan, PlanNode, QueryOutcome, Result, ScriptError};
use dbine_driver_elasticsearch::json::J;
use dbine_driver_elasticsearch::steps::Step;

/// The first `key` anywhere in `j`.
fn find<'a>(j: &'a J, key: &str) -> Option<&'a J> {
    match j {
        J::Obj(fields) => fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .or_else(|| fields.iter().find_map(|(_, v)| find(v, key))),
        J::Arr(items) => items.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

/// How a `Match` source reads: its access method and what it reads
/// (`label_scan Doc`, `unique node_eq:Doc:title`), and the label.
pub fn access_of(step: &J) -> Option<(String, Option<String>)> {
    let plan = step.at(&["op", "access", "plan"])?;
    // `{"node": {"<method>": {…}}}` (or `edge`).
    let (_, by_element) = plan.as_obj()?.first()?;
    let (method, body) = by_element.as_obj()?.first()?;
    let label = find(body, "label").map(J::text);
    let what = find(body, "index_id")
        .map(J::text)
        .or_else(|| label.clone());
    Some((
        match what {
            Some(w) => format!("{method} {w}"),
            None => method.clone(),
        },
        label,
    ))
}

fn num(j: Option<&J>) -> Option<f64> {
    match j? {
        J::Num(n) => n.as_f64(),
        _ => None,
    }
}

/// The plan of one statement from its explain.
pub fn plan_of(statement: &str, explain: &J, actual_ms: Option<f64>) -> Plan {
    let operators = explain
        .get("operators")
        .and_then(J::as_arr)
        .unwrap_or_default();
    let notices = explain
        .get("notices")
        .and_then(J::as_arr)
        .unwrap_or_default();
    let notice_text = |n: &J| {
        let kind = n.get("kind").map(J::text).unwrap_or_default();
        match n.get("count").and_then(J::as_u64) {
            Some(c) => format!("{kind} ({c})"),
            None => kind,
        }
    };
    let mut nodes: Vec<PlanNode> = operators
        .iter()
        .map(|o| {
            let position = o.get("position").and_then(J::as_u64);
            let op = o
                .get("logical")
                .and_then(J::as_obj)
                .and_then(|l| l.first())
                .map(|(k, _)| k.clone())
                .unwrap_or_default();
            let mut node = PlanNode {
                op,
                ..PlanNode::default()
            };
            let mut details = Vec::new();
            let sources = o
                .at(&["graph", "sources"])
                .and_then(J::as_arr)
                .unwrap_or_default();
            let mut cost = None::<f64>;
            for src in sources {
                for step in src
                    .at(&["access", "steps"])
                    .and_then(J::as_arr)
                    .unwrap_or_default()
                {
                    if let Some((how, label)) = access_of(step) {
                        details.push(how);
                        if node.object.is_none() {
                            node.object = label;
                        }
                    }
                    if let Some(l) = num(step.at(&["cost", "latency"])) {
                        cost = Some(cost.unwrap_or(0.0) + l);
                    }
                }
            }
            node.self_cost = cost;
            node.est_rows = num(o.at(&["graph", "estimated_rows_per_input"])).or_else(|| {
                sources
                    .iter()
                    .filter_map(|s| num(s.get("estimated_rows")))
                    .reduce(f64::max)
            });
            let blocking: Vec<String> = o
                .get("blocking")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .map(J::text)
                .collect();
            if !blocking.is_empty() {
                details.push(format!("blocking: {}", blocking.join(", ")));
            }
            node.detail = details.join("; ");
            node.warnings = notices
                .iter()
                .filter(|n| n.get("operator").and_then(J::as_u64) == position && position.is_some())
                .map(notice_text)
                .collect();
            node
        })
        .collect();
    // Each operator feeds the next: the last is the root.
    let mut root = nodes.pop().unwrap_or_else(|| PlanNode {
        op: "PLAN".into(),
        ..PlanNode::default()
    });
    {
        let mut at = &mut root;
        while let Some(child) = nodes.pop() {
            at.children.push(child);
            at = at.children.last_mut().expect("just pushed");
        }
    }
    root.total_cost = num(explain.at(&["planner", "selected_cost", "latency"]));
    root.warnings.extend(
        notices
            .iter()
            .filter(|n| n.get("operator").is_none())
            .map(notice_text),
    );
    root.actual_ms = actual_ms;
    Plan {
        statement: statement.to_string(),
        root,
        actual: actual_ms.is_some(),
        raw_format: "json".into(),
        raw: explain.pretty(),
    }
}

/// The time in a `Server-Timing` header (`exec;dur=1.8, commit;dur=0.4`):
/// every phase added up, in milliseconds.
pub fn server_timing(header: &str) -> Option<f64> {
    let mut total = None::<f64>;
    for part in header.split(',') {
        if let Some(d) = part
            .split(';')
            .find_map(|p| p.trim().strip_prefix("dur="))
            .and_then(|d| d.trim().parse::<f64>().ok())
        {
            total = Some(total.unwrap_or(0.0) + d);
        }
    }
    total
}

/// A request's plan with only the server's time (a native query has no
/// plan in the API).
fn timed(statement: &str, ms: Option<f64>) -> Plan {
    Plan {
        statement: statement.to_string(),
        root: PlanNode {
            op: "POST /v2/query".into(),
            actual_ms: ms,
            ..PlanNode::default()
        },
        actual: ms.is_some(),
        raw_format: "text".into(),
        raw: String::new(),
    }
}

impl HelixSession {
    /// The plan of each Cypher or SQL statement of `text` (a request to
    /// `/v2/cypher` or `/v2/sql` included); with `analyze`, each unit runs
    /// once and its plan carries the server's time.
    pub(crate) async fn explain_script(
        &self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let units = console::parse_located(text).map_err(|e| {
            Error::from(
                ScriptError::new(e.message)
                    .at_offset(e.offset)
                    .at_line(e.line),
            )
        })?;
        let own = out.current_statement.is_none();
        let mut planned = 0usize;
        for (i, u) in units.iter().enumerate() {
            let step = Step::start(out, own, i, u.offset, u.line);
            // The statement and whether it's SQL, for the ones with a plan.
            let statement = match &u.unit {
                Unit::Cypher(t) => Some((t.clone(), false, None)),
                Unit::Sql(t) => Some((t.clone(), true, None)),
                Unit::Rest(req) if matches!(req.path_only(), "/v2/cypher" | "/v2/sql") => req
                    .body
                    .as_deref()
                    .and_then(|b| J::parse(b).ok())
                    .and_then(|b| {
                        let q = b.get("query").map(J::text)?;
                        Some((q, req.path_only() == "/v2/sql", Some(b)))
                    }),
                Unit::Rest(_) => None,
            };
            let r = async {
                match (&statement, &u.unit) {
                    (Some((q, sql, body)), _) => {
                        if !self.cypher {
                            return Err(Error::Unsupported(crate::unsupported::NO_CYPHER.into()));
                        }
                        let path = if *sql {
                            "/v2/sql/explain"
                        } else {
                            "/v2/cypher/explain"
                        };
                        let body = body
                            .clone()
                            .unwrap_or_else(|| J::Obj(vec![("query".into(), J::Str(q.clone()))]));
                        let plan = self
                            .api
                            .call("POST", path, Some(&body.compact()))
                            .await
                            .map_err(|e| match &u.unit {
                                Unit::Rest(_) => e,
                                _ => crate::place(e, q),
                            })?;
                        let actual = if analyze {
                            match &u.unit {
                                Unit::Rest(req) => {
                                    self.run_request_timed(req, max_rows, out).await?
                                }
                                _ => self.run_statement_timed(q, *sql, max_rows, out).await?,
                            }
                        } else {
                            None
                        };
                        out.plans.push(plan_of(q, &plan, actual));
                        planned += 1;
                        Ok(())
                    }
                    (None, Unit::Rest(req)) if analyze => {
                        let ms = self.run_request_timed(req, max_rows, out).await?;
                        out.plans
                            .push(timed(&format!("{} {}", req.method, req.path), ms));
                        planned += 1;
                        Ok(())
                    }
                    _ => {
                        out.info(crate::unsupported::EXPLAIN_NATIVE);
                        Ok(())
                    }
                }
            }
            .await;
            step.end(out, r)?;
        }
        if planned == 0 {
            return Err(Error::Unsupported(
                crate::unsupported::EXPLAIN_NATIVE.into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn explain() -> J {
        J::parse(r#"{"effect":"Read","bindings":[],"returns":[["t",1]],
          "operators":[
            {"position":0,"logical":{"Match":{}},"contract":{},"graph":{"steps":[{"Scan":0}],"sources":[{"slot":0,"access":{"steps":[{"op":{"access":{"plan":{"node":{"unique":{"lookup":{"index":{"index_id":"node_eq:Doc:title","uniqueness":"unique"},"key":{"label":"Doc","property":"title"}}}}}}},"cost":{"latency":7050}}]},"estimated_rows":1}],"estimated_rows_per_input":1,"cartesian_products":0},"batch_consumer":null,"blocking":[]},
            {"position":1,"logical":{"Project":{}},"contract":{},"graph":null,"batch_consumer":null,"blocking":["aggregation","ordering"]}
          ],
          "planner":{"selected_cost":{"latency":8060}},
          "notices":[{"kind":"buffered_response"},{"kind":"cartesian_product","operator":0}]}"#).unwrap()
    }

    #[test]
    fn operators_chain_from_the_last() {
        let p = plan_of("MATCH (d:Doc {title: 'x'}) RETURN d", &explain(), None);
        assert_eq!(p.statement, "MATCH (d:Doc {title: 'x'}) RETURN d");
        assert!(!p.actual);
        assert_eq!(p.raw_format, "json");
        let root = &p.root;
        assert_eq!(root.op, "Project");
        assert!(root.detail.contains("aggregation"), "{}", root.detail);
        assert_eq!(root.total_cost, Some(8060.0));
        let m = &root.children[0];
        assert_eq!(m.op, "Match");
        assert_eq!(m.detail, "unique node_eq:Doc:title");
        assert_eq!(m.object.as_deref(), Some("Doc"));
        assert_eq!(m.est_rows, Some(1.0));
        assert_eq!(m.self_cost, Some(7050.0));
        assert!(
            m.warnings.iter().any(|w| w.contains("cartesian_product")),
            "{:?}",
            m.warnings
        );
        assert!(
            root.warnings
                .iter()
                .any(|w| w.contains("buffered_response")),
            "{:?}",
            root.warnings
        );
    }

    #[test]
    fn actual_time_on_the_root() {
        let p = plan_of("x", &explain(), Some(2.5));
        assert!(p.actual);
        assert_eq!(p.root.actual_ms, Some(2.5));
    }

    #[test]
    fn label_scans() {
        let step =
            J::parse(r#"{"op":{"access":{"plan":{"node":{"label_scan":{"label":"Doc"}}}}}}"#)
                .unwrap();
        assert_eq!(
            access_of(&step),
            Some(("label_scan Doc".into(), Some("Doc".into())))
        );
    }

    #[test]
    fn timings() {
        assert_eq!(server_timing("exec;dur=1.814"), Some(1.814));
        assert_eq!(
            server_timing("exec;dur=1.5, commit;dur=0.5, durable;dur=2"),
            Some(4.0)
        );
        assert_eq!(server_timing("nothing"), None);
    }
}
