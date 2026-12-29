//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]) from
//! `system:completed_requests`: the requests that took longer than
//! `queryCompletedThreshold` (1000 ms by default), the last
//! `queryCompletedLimit` of them (4000) on each query node. They have no
//! hash of the statement: it is grouped by its text without values. Each
//! one keeps the plan it ran, with its times.

use crate::profiler::{go_duration, post};
use crate::{dialect, plan, text, CbSession};
use dbine_driver::sql::without_values;
use dbine_driver::statement_runs::{last_run_of, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, TopStatements, TopStatementsOptions,
    TopStatementsSupport,
};
use serde_json::{json, Value};

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

/// The bucket of a query context (``default:`bucket`.`scope` ``).
fn bucket_of(ctx: &str) -> Option<String> {
    let c = ctx.split_once(':').map_or(ctx, |(_, c)| c);
    let b = match c.strip_prefix('`') {
        Some(c) => c.split('`').next().unwrap_or(""),
        None => c.split('.').next().unwrap_or(""),
    };
    Some(b.to_string()).filter(|b| !b.is_empty())
}

fn run_of(r: &Value, database: Option<&str>) -> Option<StatementRun> {
    let get = |k: &str| r.get(k).filter(|v| !v.is_null()).map(text);
    let count = |k: &str| r.get(k).and_then(Value::as_f64);
    Some(StatementRun {
        id: get("id")?,
        text: get("stmt")?,
        database: database
            .map(str::to_string)
            .or_else(|| get("ctx").as_deref().and_then(bucket_of)),
        started: count("ms").map(|ms| ms as i64),
        ms: get("elapsed").as_deref().and_then(go_duration)?,
        cpu_ms: get("cpu").as_deref().and_then(go_duration),
        rows: count("mut").or_else(|| count("res")),
        rows_examined: count("fetched"),
        waits: Vec::new(),
    })
}

/// The requests of the period. One that names no bucket in its context is
/// scoped by the bucket's name in its text, as in the profiler.
async fn runs(s: &CbSession, opts: &TopStatementsOptions) -> Result<Vec<StatementRun>> {
    let bucket = opts.database.as_deref().filter(|d| !d.is_empty());
    let mut only = String::new();
    if opts.from.is_some() {
        only += " AND STR_TO_MILLIS(r.requestTime) >= $since";
    }
    if opts.to.is_some() {
        only += " AND STR_TO_MILLIS(r.requestTime) <= $until";
    }
    if bucket.is_some() {
        only += " AND (CONTAINS(IFMISSINGORNULL(r.queryContext, \"\"), $bucket) OR CONTAINS(IFMISSINGORNULL(r.statement, r.preparedText), $bucket))";
    }
    let rows = post(
        s,
        &format!(
            "SELECT r.requestId AS id, STR_TO_MILLIS(r.requestTime) AS ms, r.elapsedTime AS elapsed, \
                    IFMISSINGORNULL(r.statement, r.preparedText) AS stmt, r.queryContext AS ctx, \
                    r.resultCount AS res, r.mutations AS mut, r.cpuTime AS cpu, r.phaseCounts.`fetch` AS fetched \
             FROM system:completed_requests r \
             WHERE IFMISSINGORNULL(r.clientContextID, \"\") NOT LIKE \"{}%\"{only}",
            crate::profiler::OWN
        ),
        json!({ "since": opts.from, "until": opts.to, "bucket": bucket }),
    )
    .await?;
    Ok(rows.iter().filter_map(|r| run_of(r, bucket)).collect())
}

pub(crate) async fn read(s: &CbSession, opts: &TopStatementsOptions) -> Result<TopStatements> {
    s.cancel
        .flag
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let mut out = TopStatements {
        source: "system:completed_requests".into(),
        support: SUPPORT,
        ..Default::default()
    };
    out.read_at = post(s, "SELECT RAW NOW_MILLIS()", json!({}))
        .await?
        .first()
        .and_then(Value::as_f64)
        .map(|ms| ms as i64);
    match runs(s, opts).await {
        Ok(runs) => out.statements = top_of_runs(runs, &dialect(), opts),
        Err(e) if e.is_query() => {
            out.notes.push(format!(
                "No se pudo leer system:completed_requests (hace falta el rol Query System Catalog): {e}"
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    }
    let first = "SELECT RAW MIN(STR_TO_MILLIS(r.requestTime)) FROM system:completed_requests r";
    out.since = post(s, first, json!({}))
        .await
        .ok()
        .and_then(|v| v.first()?.as_f64())
        .map(|ms| ms as i64);
    let settings = s
        .cancel
        .run(s.conn.mgmt_get("/settings/querySettings"))
        .await;
    out.notes.extend(match settings {
        Ok(v) => kept(&v),
        Err(_) => Some(
            "Couchbase solo guarda las consultas que superan un tiempo (queryCompletedThreshold, 1000 ms por omisión)."
                .into(),
        ),
    });
    Ok(out)
}

/// What the Query service keeps, unless it is everything.
fn kept(settings: &Value) -> Option<String> {
    let n = |k: &str| settings.get(k).and_then(Value::as_i64);
    match (n("queryCompletedThreshold")?, n("queryCompletedLimit")) {
        (ms, _) if ms < 0 => Some(
            "Couchbase no guarda las consultas terminadas (queryCompletedThreshold es negativo)."
                .into(),
        ),
        (_, Some(0)) => Some(
            "Couchbase no guarda las consultas terminadas (queryCompletedLimit es 0).".into(),
        ),
        (0, _) => None,
        (ms, Some(limit)) => Some(format!(
            "Couchbase solo guarda las consultas de más de {ms} ms (queryCompletedThreshold), las últimas {limit} de cada nodo."
        )),
        (ms, None) => Some(format!(
            "Couchbase solo guarda las consultas de más de {ms} ms (queryCompletedThreshold)."
        )),
    }
}

/// The plan of the statement's last run still in the list.
pub(crate) async fn statement_plan(
    s: &CbSession,
    which: &StatementPlanRef,
) -> Result<StatementPlan> {
    s.cancel
        .flag
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let gone =
        || Error::Query("Couchbase ya no guarda una ejecución de esa consulta con su plan".into());
    let opts = TopStatementsOptions {
        database: which.database.clone(),
        ..Default::default()
    };
    let run = last_run_of(which, runs(s, &opts).await?, &dialect()).ok_or_else(gone)?;
    let rows = post(
        s,
        "SELECT RAW META(r).plan FROM system:completed_requests r WHERE r.requestId = $id",
        json!({ "id": run.id }),
    )
    .await?;
    let mut p: Value = match rows.first() {
        Some(Value::String(t)) => serde_json::from_str(t).map_err(|_| gone())?,
        Some(v @ Value::Object(_)) => v.clone(),
        _ => return Err(gone()),
    };
    drop_values(&mut p);
    Ok(StatementPlan {
        plan: plan::from_json(&without_values(&run.text, &dialect()), &p, true),
        ..Default::default()
    })
}

/// The expressions of a plan without the query's values: every text but
/// the names and the figures.
fn drop_values(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, v) in m.iter_mut() {
                let name = k.starts_with('#')
                    || matches!(
                        k.as_str(),
                        "index"
                            | "index_id"
                            | "keyspace"
                            | "bucket"
                            | "scope"
                            | "namespace"
                            | "as"
                            | "using"
                            | "~versions"
                    );
                if !name {
                    drop_values(v);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(drop_values),
        Value::String(t) => *t = without_values(t, &dialect()),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_of_a_context() {
        assert_eq!(bucket_of("default:`b.1`.`s`").as_deref(), Some("b.1"));
        assert_eq!(bucket_of("default:b.s").as_deref(), Some("b"));
        assert_eq!(bucket_of("default:"), None);
    }

    #[test]
    fn requests_add_up_by_their_text() {
        let r = |v: &str| {
            let r = json!({ "id": v, "ms": 5, "elapsed": "2ms", "cpu": "1ms", "res": 3, "fetched": 4,
                "ctx": "default:`b`", "stmt": format!("SELECT * FROM `t` WHERE k = \"{v}\"") });
            run_of(&r, None).unwrap()
        };
        let l = top_of_runs([r("ana"), r("eva")], &dialect(), &Default::default());
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].text, "SELECT * FROM `t` WHERE k = ?");
        assert_eq!((l[0].runs, l[0].total_ms, l[0].cpu_ms), (2, 4.0, Some(2.0)));
        assert_eq!(l[0].database.as_deref(), Some("b"));
        assert_eq!((l[0].rows, l[0].rows_examined), (Some(6.0), Some(8.0)));
    }

    #[test]
    fn what_the_service_keeps() {
        let k = |ms: i64, n: i64| {
            kept(&json!({ "queryCompletedThreshold": ms, "queryCompletedLimit": n }))
        };
        assert_eq!(k(0, 4000), None);
        assert!(k(1000, 4000).unwrap().contains("1000 ms"));
        assert!(k(-1, 4000).unwrap().contains("negativo"));
        assert!(k(0, 0).unwrap().contains("queryCompletedLimit"));
    }

    #[test]
    fn plans_lose_their_values() {
        let mut p = json!({ "#operator": "Filter", "condition": "((`t`.`k`) = \"ana\")", "index": "ix 1",
            "#stats": { "execTime": "1ms" }, "spans": [{ "range": [{ "low": "\"ana\"", "inclusion": 3 }] }] });
        drop_values(&mut p);
        let s = p.to_string();
        assert!(
            !s.contains("ana") && s.contains("ix 1") && s.contains("1ms"),
            "{s}"
        );
    }
}
