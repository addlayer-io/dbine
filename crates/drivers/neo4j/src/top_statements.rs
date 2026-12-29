//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]) of Neo4j
//! from its query collector (`db.stats.retrieve('QUERIES')`), per database
//! and on by default: each recent query with its runs and the plan it used.
//! It keeps them as they were written, so they are grouped, and shown,
//! without their values.
//!
//! Memgraph and Neptune keep no history that can be read by query (their
//! logs go to files and to CloudWatch).

use crate::{Flavor, GraphSession};
use dbine_driver::sql::{without_values, ScriptDialect};
use dbine_driver::statement_runs::{last_run_of, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Plan, PlanNode, Result, Session, StatementPlan, StatementPlanRef, TopStatements,
    TopStatementsOptions, TopStatementsSupport,
};
use serde_json::Value;

pub(crate) fn support(f: Flavor) -> Option<TopStatementsSupport> {
    (f == Flavor::Neo4j).then_some(TopStatementsSupport {
        window: true,
        waits: false,
        plans: true,
        force_plan: false,
    })
}

/// The collector keeps fewer runs than these. The text is cut: a load's
/// values can take megabytes.
const RETRIEVE: &str = "CALL db.stats.retrieve('QUERIES', {maxInvocations: 100000}) YIELD data RETURN left(data.query, 4000), data.invocations";

/// Cypher's strings and comments. `--` is a relationship here.
fn dialect() -> ScriptDialect {
    ScriptDialect {
        backslash_escapes: true,
        slash_comments: true,
        dash_comment_space: true,
        ..ScriptDialect::generic()
    }
}

/// The runs of a query the collector gave; `n` is its place in the reply.
/// Made one at a time, so that its text isn't held once per run.
fn runs_of<'a>(
    n: usize,
    row: &'a [Value],
    database: &'a str,
) -> impl Iterator<Item = StatementRun> + 'a {
    row.first()
        .and_then(Value::as_str)
        .filter(|text| !text.contains("db.stats."))
        .into_iter()
        .flat_map(|text| {
            let runs = row.get(1).and_then(Value::as_array);
            runs.into_iter().flatten().map(move |r| (text, r))
        })
        .filter_map(move |(text, r)| {
            Some(StatementRun {
                id: n.to_string(),
                text: text.to_string(),
                database: Some(database.to_string()),
                started: r.get("startTimestampMillis").and_then(Value::as_i64),
                ms: r.get("elapsedExecutionTimeInUs")?.as_f64()? / 1e3,
                ..Default::default()
            })
        })
}

pub(crate) async fn read(
    s: &mut GraphSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let Some(support) = support(s.flavor) else {
        return Err(Error::Unsupported(
            "este servidor no guarda un historial de consultas".into(),
        ));
    };
    let dbs = match opts.database.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => vec![d.to_string()],
        None => s.list_databases().await?,
    };
    let (_, now) = s.query("RETURN timestamp()").await?;
    let mut out = TopStatements {
        source: "db.stats.retrieve".into(),
        support,
        read_at: now.first().and_then(|r| r.first()?.as_i64()),
        ..Default::default()
    };
    let (mut all, mut idle, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    let mut refusal = String::new();
    for db in dbs {
        match s.query_on(RETRIEVE, Some(&db)).await {
            Ok((_, rows)) => all.push((db.clone(), rows)),
            Err(e) if e.is_query() => {
                refusal = e.to_string();
                refused.push(db);
                continue;
            }
            Err(e) => return Err(e),
        }
        let status =
            "CALL db.stats.status() YIELD section, status WHERE section = 'QUERIES' RETURN status";
        if let Ok((_, rows)) = s.query_on(status, Some(&db)).await {
            let status = rows.first().and_then(|r| r.first()?.as_str());
            if status.is_some_and(|s| s != "collecting") {
                idle.push(db);
            }
        }
    }
    let runs = || {
        all.iter().flat_map(|(db, rows)| {
            let rows = rows.iter().enumerate();
            rows.flat_map(move |(n, r)| runs_of(n, r, db))
        })
    };
    out.since = runs().filter_map(|r| r.started).min();
    let inside = runs().filter(|r| {
        let at = r.started.unwrap_or(0);
        opts.from.is_none_or(|f| at >= f) && opts.to.is_none_or(|t| at <= t)
    });
    out.statements = top_of_runs(inside, &dialect(), opts);
    if !idle.is_empty() {
        out.notes.push(format!(
            "Neo4j no está registrando las consultas de {}: se activa con CALL db.stats.collect('QUERIES').",
            idle.join(", ")
        ));
    }
    if !refused.is_empty() {
        out.notes.push(format!(
            "No se pudieron leer las consultas de {} (db.stats.retrieve pide un administrador): {refusal}",
            refused.join(", ")
        ));
    }
    Ok(out)
}

/// The plan the collector keeps with the query's last run.
pub(crate) async fn statement_plan(
    s: &mut GraphSession,
    which: &StatementPlanRef,
) -> Result<StatementPlan> {
    let gone = || Error::Query("Neo4j ya no guarda esa consulta con su plan".into());
    let db = which.database.as_deref().ok_or_else(gone)?;
    let q = "CALL db.stats.retrieve('QUERIES', {maxInvocations: 100000}) YIELD data \
             RETURN left(data.query, 4000), data.invocations, data.queryExecutionPlan, data.estimatedRows";
    let (_, rows) = s.query_on(q, Some(db)).await?;
    let all = rows.iter().enumerate().flat_map(|(n, r)| runs_of(n, r, db));
    let run = last_run_of(which, all, &dialect()).ok_or_else(gone)?;
    let row = run.id.parse().ok().and_then(|n: usize| rows.get(n));
    let plan = row.and_then(|r| r.get(2)).ok_or_else(gone)?;
    let rows = row.and_then(|r| r.get(3)).and_then(Value::as_array);
    Ok(StatementPlan {
        plan: Plan {
            statement: without_values(&run.text, &dialect()),
            root: node(plan, rows.map(Vec::as_slice).unwrap_or_default()),
            actual: false,
            raw_format: "json".into(),
            raw: serde_json::to_string_pretty(plan).unwrap_or_default(),
        },
        ..Default::default()
    })
}

/// An operator: `rows` has the estimate of each one by its id.
fn node(p: &Value, rows: &[Value]) -> PlanNode {
    let id = p.get("id").and_then(Value::as_i64);
    PlanNode {
        op: p
            .get("operator")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string(),
        est_rows: id
            .and_then(|id| rows.get(usize::try_from(id).ok()?))
            .and_then(Value::as_f64),
        children: ["lhs", "rhs"]
            .iter()
            .filter_map(|k| p.get(k))
            .filter(|c| c.is_object())
            .map(|c| node(c, rows))
            .collect(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cypher_loses_its_values_and_keeps_its_patterns() {
        let t = |q: &str| without_values(q, &dialect());
        assert_eq!(
            t("MATCH (a:P {n: 'ana'})--(b) // it's a note\nWHERE b.k = \"e\\\"va\" AND b.n > 1.5 RETURN b"),
            "MATCH (a:P {n: ?})--(b) WHERE b.k = ? AND b.n > ? RETURN b"
        );
        assert_eq!(
            t("MATCH (`it's` {k: 'ana'}) RETURN 1"),
            "MATCH (`it's` {k: ?}) RETURN ?"
        );
        // Cut inside a string, as a long one is read.
        assert_eq!(t("CREATE (a {k: \"it's sec"), "CREATE (a {k: ?");
    }

    #[test]
    fn the_text_is_cut_by_the_server() {
        assert!(RETRIEVE.contains("left(data.query, 4000)"));
    }

    #[test]
    fn each_invocation_is_a_run() {
        let run = |at: i64, us: i64| json!({ "startTimestampMillis": at, "elapsedExecutionTimeInUs": us });
        let row = |q: &str, l: Vec<Value>| vec![json!(q), json!(l)];
        let rows = [
            row(
                "MATCH (n {k: 'ana'}) RETURN n",
                vec![run(1, 2000), run(5, 4000)],
            ),
            row("MATCH (n {k: 'eva'}) RETURN n", vec![run(9, 1000)]),
            row("CALL db.stats.status()", vec![run(9, 1000)]),
        ];
        let all = rows
            .iter()
            .enumerate()
            .flat_map(|(n, r)| runs_of(n, r, "neo4j"));
        let l = top_of_runs(all, &dialect(), &Default::default());
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].runs, l[0].total_ms, l[0].max_ms), (3, 7.0, Some(4.0)));
        assert_eq!(
            (l[0].last_run, l[0].database.as_deref()),
            (Some(9), Some("neo4j"))
        );
    }

    #[test]
    fn a_plan_is_a_tree_with_its_estimates() {
        let p = json!({ "lhs": { "operator": "AllNodesScan", "id": 1 },
            "rhs": { "operator": "Argument", "id": 2 }, "operator": "Apply", "id": 0 });
        let n = node(&p, &[json!(3.0), json!(10.0)]);
        assert_eq!(
            (n.op.as_str(), n.est_rows, n.children.len()),
            ("Apply", Some(3.0), 2)
        );
        assert_eq!(
            (n.children[0].est_rows, n.children[1].est_rows),
            (Some(10.0), None)
        );
    }

    #[test]
    fn only_neo4j_itself_has_a_source() {
        assert!(support(Flavor::Neo4j).is_some());
        assert!(support(Flavor::Memgraph).is_none() && support(Flavor::Neptune).is_none());
    }
}
