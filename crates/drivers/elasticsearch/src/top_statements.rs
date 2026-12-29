//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]) of
//! OpenSearch, from Query Insights (`_insights/top_queries`): the slowest
//! searches of each window, one by one or added up by similarity, with the
//! hash of their structure. Newer versions keep past windows in an index
//! and take a period; the older ones give the current window and the last.
//! The searches are shown without their values.
//!
//! Elasticsearch and Open Distro only write their slow logs to files.

use crate::jobs::rfc3339_ms;
use crate::json::J;
use crate::{EsSession, Flavor};
use dbine_driver::sql::{without_values, ScriptDialect};
use dbine_driver::statement_runs::statement_id;
use dbine_driver::{
    Error, Result, TopStatement, TopStatements, TopStatementsOptions, TopStatementsOrder,
    TopStatementsSupport,
};
use std::collections::HashMap;

pub(crate) fn support(f: Flavor) -> Option<TopStatementsSupport> {
    (f == Flavor::OpenSearch).then_some(TopStatementsSupport {
        window: true,
        waits: false,
        plans: false,
        force_plan: false,
    })
}

const PATH: &str = "/_insights/top_queries?type=";

pub(crate) async fn read(s: &EsSession, opts: &TopStatementsOptions) -> Result<TopStatements> {
    let Some(support) = support(s.flavor()) else {
        return Err(Error::Unsupported(
            "este servidor no guarda un historial de búsquedas".into(),
        ));
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let mut out = TopStatements {
        source: "_insights/top_queries".into(),
        support,
        read_at: Some(now),
        ..Default::default()
    };
    // What is measured is chosen metric by metric.
    let (first, other) = match opts.order_by {
        TopStatementsOrder::Cpu => ("cpu", "latency"),
        _ => ("latency", "cpu"),
    };
    let mut found = metric(s, first, opts, now).await;
    // Versions tell a metric that is off with an error or an empty list.
    let settings =
        "/_cluster/settings?include_defaults=true&filter_path=*.search.insights.top_queries";
    let settings = s.get_json(settings).await.ok();
    let off = |m: &str| settings.as_ref().and_then(|v| enabled(v, m)) == Some(false);
    if off(first) && !off(other) {
        if let Ok(l) = metric(s, other, opts, now).await {
            out.notes.push(format!(
                "Query Insights no guarda las búsquedas por {first} (search.insights.top_queries.{first}.enabled): se muestran las de {other}."
            ));
            found = Ok(l);
        }
    }
    let (records, history) = match found {
        Ok(f) => f,
        Err(e) if e.is_query() => {
            out.notes.push(format!(
                "No se pudo leer Query Insights (hacen falta el plugin query-insights y el permiso cluster:admin/opensearch/insights/top_queries): {e}"
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    if off(first) && off(other) {
        out.notes.push(
            "Query Insights está apagado: con search.insights.top_queries.latency.enabled en true, OpenSearch guarda las búsquedas más costosas."
                .into(),
        );
        return Ok(out);
    }
    out.since = records.iter().filter_map(started).min();
    let kept: Vec<J> = records
        .into_iter()
        .filter(|r| {
            let at = started(r).unwrap_or(now);
            opts.from.is_none_or(|f| at >= f) && opts.to.is_none_or(|t| at <= t)
        })
        .collect();
    out.statements = group(&kept, opts);
    out.notes.push(
        "Query Insights guarda solo las búsquedas más costosas de cada ventana (search.insights.top_queries.latency.top_n_size): las demás no están en los totales."
            .into(),
    );
    if !history {
        out.notes.push(
            "Esta versión de OpenSearch solo da la ventana en curso y la anterior (search.insights.top_queries.latency.window_size)."
                .into(),
        );
    }
    Ok(out)
}

/// The records of a metric, and whether the server honoured the period.
async fn metric(
    s: &EsSession,
    name: &str,
    opts: &TopStatementsOptions,
    now: i64,
) -> Result<(Vec<J>, bool)> {
    let records = |v: J| {
        let l = v.get("top_queries").and_then(J::as_arr);
        l.map(<[J]>::to_vec).unwrap_or_default()
    };
    // It takes both ends or none.
    let from = opts.from.unwrap_or(now - 7 * 86_400_000).max(0);
    let to = opts.to.unwrap_or(now).max(from);
    let period = format!(
        "{PATH}{name}&from={}&to={}",
        rfc3339_ms(from),
        rfc3339_ms(to)
    );
    match s.get_json(&period).await {
        Ok(v) => Ok((records(v), true)),
        Err(e) if e.is_query() => {
            let v = s.get_json(&format!("{PATH}{name}")).await?;
            Ok((records(v), false))
        }
        Err(e) => Err(e),
    }
}

/// Whether a metric is recorded, from `_cluster/settings`.
fn enabled(settings: &J, metric: &str) -> Option<bool> {
    ["transient", "persistent", "defaults"]
        .iter()
        .find_map(|level| {
            let path = [
                level,
                "search",
                "insights",
                "top_queries",
                metric,
                "enabled",
            ];
            settings.at(&path)?.text().parse().ok()
        })
}

fn started(r: &J) -> Option<i64> {
    r.get("timestamp")?.as_u64().map(|t| t as i64)
}

fn figure(r: &J, metric: &str, what: &str) -> Option<f64> {
    r.at(&["measurements", metric, what])?.text().parse().ok()
}

fn group(records: &[J], opts: &TopStatementsOptions) -> Vec<TopStatement> {
    let mut found: HashMap<String, TopStatement> = HashMap::new();
    for r in records {
        // Milliseconds the sum of `count` searches.
        let ms = figure(r, "latency", "number");
        let cpu = figure(r, "cpu", "number").map(|ns| ns / 1e6);
        if ms.is_none() && cpu.is_none() {
            continue;
        }
        let runs = figure(r, "latency", "count")
            .or_else(|| figure(r, "cpu", "count"))
            .unwrap_or(1.0)
            .max(1.0) as u64;
        let indices = r
            .get("indices")
            .and_then(J::as_arr)
            .map(|a| a.iter().map(J::text).collect::<Vec<_>>().join(","))
            .unwrap_or_default();
        let text = text(r, &indices);
        // The hash covers the structure alone: `_search` without a body is
        // the same on every index.
        let hash = ["query_group_hashcode", "query_hashcode"]
            .iter()
            .find_map(|k| r.get(k).map(J::text).filter(|h| !h.is_empty()));
        let id = match hash {
            Some(h) => statement_id(&format!("{h} {indices}")),
            None => statement_id(&text),
        };
        let t = found.entry(id).or_insert_with_key(|id| TopStatement {
            id: id.clone(),
            text,
            ..Default::default()
        });
        t.runs += runs;
        t.total_ms += ms.unwrap_or(0.0);
        // A record of several searches says nothing of the longest one.
        t.max_ms = match (runs, ms) {
            (1, Some(ms)) if t.runs == 1 => Some(ms),
            (1, Some(ms)) => t.max_ms.map(|m| m.max(ms)),
            _ => None,
        };
        if let Some(cpu) = cpu {
            t.cpu_ms = Some(t.cpu_ms.unwrap_or(0.0) + cpu);
        }
        t.last_run = t.last_run.max(started(r));
    }
    let by = |t: &TopStatement| match opts.order_by {
        TopStatementsOrder::Mean => t.total_ms / t.runs as f64,
        TopStatementsOrder::Cpu => t.cpu_ms.unwrap_or(-1.0),
        TopStatementsOrder::Runs => t.runs as f64,
        TopStatementsOrder::Total | TopStatementsOrder::Reads => t.total_ms,
    };
    let mut list: Vec<TopStatement> = found.into_values().collect();
    list.sort_by(|a, b| {
        by(b)
            .total_cmp(&by(a))
            .then(b.total_ms.total_cmp(&a.total_ms))
            .then(a.id.cmp(&b.id))
    });
    list.truncate(opts.limit() as usize);
    list
}

/// The search as a request of the console, or the SQL or PPL it was.
fn text(r: &J, indices: &str) -> String {
    if let Some(q) = r
        .get("query_text")
        .and_then(J::as_str)
        .filter(|q| !q.is_empty())
    {
        // Both languages also take "…" as a string.
        let dialect = ScriptDialect {
            backslash_escapes: true,
            ..ScriptDialect::generic()
        };
        return without_values(q, &dialect);
    }
    let head = if indices.is_empty() {
        "GET /_search".to_string()
    } else {
        format!("GET /{indices}/_search")
    };
    // Some versions give it as text, cut when it is long: then only the
    // index is known without risking a value.
    let source = match r.get("source") {
        Some(J::Str(s)) => J::parse(s).ok(),
        Some(o @ J::Obj(_)) => Some(o.clone()),
        _ => None,
    };
    match source.as_ref().map(search) {
        Some(body @ J::Obj(_)) => format!("{head}\n{}", body.compact()),
        _ => head,
    }
}

fn unknown() -> J {
    J::Str("?".into())
}

/// The body of a search: what it asks for stays, its values don't.
fn search(body: &J) -> J {
    let J::Obj(o) = body else {
        return unknown();
    };
    J::Obj(
        o.iter()
            .map(|(k, v)| {
                let v = match k.as_str() {
                    "aggs" | "aggregations" => shape(v),
                    "sort" | "_source" | "fields" | "docvalue_fields" | "stored_fields"
                    | "collapse" => names(v),
                    "size" | "from" | "track_total_hits" | "track_scores" | "version"
                    | "explain" | "min_score" => v.clone(),
                    _ => values(v),
                };
                (k.clone(), v)
            })
            .collect(),
    )
}

/// Defaults the server writes out in every clause.
fn is_default(k: &str, v: &J) -> bool {
    match k {
        "boost" => v.text().parse() == Ok(1.0),
        "adjust_pure_negative" => v.as_bool() == Some(true),
        _ => false,
    }
}

/// A query: every value goes, the clauses and the fields' names stay.
fn values(v: &J) -> J {
    match v {
        J::Obj(o) => J::Obj(
            o.iter()
                .filter(|(k, v)| !is_default(k, v))
                .map(|(k, v)| (k.clone(), values(v)))
                .collect(),
        ),
        J::Arr(a) => list(a.iter().map(values)),
        _ => unknown(),
    }
}

/// Field names and how they sort; scripts lose their text.
fn names(v: &J) -> J {
    match v {
        J::Obj(o) => J::Obj(
            o.iter()
                .map(|(k, v)| {
                    let v = match k.as_str() {
                        "script" | "missing" | "params" | "filter" | "query" => values(v),
                        _ => names(v),
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        J::Arr(a) => J::Arr(a.iter().map(names).collect()),
        _ => v.clone(),
    }
}

/// Aggregations: their fields, sizes and intervals stay.
fn shape(v: &J) -> J {
    match v {
        J::Obj(o) => J::Obj(
            o.iter()
                .map(|(k, v)| {
                    let v = match k.as_str() {
                        "filter" | "filters" | "script" | "missing" | "include" | "exclude"
                        | "ranges" | "query" => values(v),
                        "field" | "size" | "shard_size" | "interval" | "fixed_interval"
                        | "calendar_interval" | "order" | "sort" | "path"
                            if v.is_scalar() || matches!(k.as_str(), "order" | "sort") =>
                        {
                            names(v)
                        }
                        _ => shape(v),
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        J::Arr(a) => list(a.iter().map(shape)),
        _ => unknown(),
    }
}

/// A list whose elements all read the same is one of them.
fn list(items: impl Iterator<Item = J>) -> J {
    let mut out: Vec<J> = Vec::new();
    for v in items {
        if out.last() != Some(&v) {
            out.push(v);
        }
    }
    J::Arr(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = r#"{"size":5,"query":{"bool":{"filter":[{"term":{"k":{"value":"ana","boost":1.0}}},{"terms":{"path":["x","y"]}},{"range":{"n":{"from":1,"to":null}}}],"adjust_pure_negative":true,"boost":1.0}},"sort":[{"n":{"order":"desc"}}],"aggs":{"por_k":{"terms":{"field":"k","size":10,"missing":"ana"}}}}"#;

    fn record(ms: f64, n: u64, at: i64) -> J {
        J::parse(&format!(
            r#"{{"timestamp":{at},"source":{SEARCH},"query_hashcode":"dc1e","indices":["ventas"],
                "measurements":{{"cpu":{{"number":2000000,"count":{n}}},"latency":{{"number":{ms},"count":{n}}}}}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn a_search_keeps_its_shape_and_loses_its_values() {
        assert_eq!(
            text(&record(1.0, 1, 1), "ventas"),
            "GET /ventas/_search\n{\"size\":5,\"query\":{\"bool\":{\"filter\":[{\"term\":{\"k\":{\"value\":\"?\"}}},{\"terms\":{\"path\":[\"?\"]}},{\"range\":{\"n\":{\"from\":\"?\",\"to\":\"?\"}}}]}},\"sort\":[{\"n\":{\"order\":\"desc\"}}],\"aggs\":{\"por_k\":{\"terms\":{\"field\":\"k\",\"size\":10,\"missing\":\"?\"}}}}"
        );
        let cut = J::parse(r#"{"source":"{\"query\":{\"term\":{\"k\":\"ana"}"#).unwrap();
        assert_eq!(text(&cut, "v"), "GET /v/_search");
        let sql = J::parse(r#"{"query_text":"SELECT a FROM t WHERE k = 'ana'"}"#).unwrap();
        assert_eq!(text(&sql, "t"), "SELECT a FROM t WHERE k = ?");
        let ppl = J::parse(r#"{"query_text":"source=t | where k = \"ana\""}"#).unwrap();
        assert_eq!(text(&ppl, "t"), "source=t | where k = ?");
    }

    #[test]
    fn records_add_up_by_their_hash() {
        let l = group(
            &[record(3.0, 3, 10), record(4.0, 1, 30), record(9.0, 1, 20)],
            &Default::default(),
        );
        assert_eq!(l.len(), 1);
        assert_eq!(
            (l[0].runs, l[0].total_ms, l[0].cpu_ms),
            (5, 16.0, Some(6.0))
        );
        assert_eq!((l[0].last_run, l[0].max_ms), (Some(30), None));
        let l = group(
            &[record(4.0, 1, 30), record(9.0, 1, 20)],
            &Default::default(),
        );
        assert_eq!(l[0].max_ms, Some(9.0));
    }

    #[test]
    fn the_nearest_setting_wins() {
        let v = J::parse(
            r#"{"transient":{"search":{"insights":{"top_queries":{"latency":{"enabled":"true"}}}}},
                "defaults":{"search":{"insights":{"top_queries":{"latency":{"enabled":"false"},"cpu":{"enabled":"false"}}}}}}"#,
        )
        .unwrap();
        assert_eq!(enabled(&v, "latency"), Some(true));
        assert_eq!(enabled(&v, "cpu"), Some(false));
        assert_eq!(enabled(&v, "memory"), None);
    }

    #[test]
    fn only_opensearch_has_a_source() {
        assert!(support(Flavor::OpenSearch).is_some());
        assert!(support(Flavor::Elastic).is_none() && support(Flavor::OpenDistro).is_none());
    }
}
