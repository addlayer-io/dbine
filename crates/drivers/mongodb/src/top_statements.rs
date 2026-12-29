//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]):
//!
//! - `$queryStats` where the server gives it (Atlas from M10 up): totals per
//!   query shape since the server started, already without values.
//! - Else `system.profile` of each database whose profiler is on, a document
//!   per operation: by period, grouped on the server by the shape's hash.
//!   The plan is the one of the last run (`execStats`).
//!
//! Commands and plans of the profiler are shown without their values.
//! Neither is ever turned on here. FerretDB has none of them, and Amazon
//! DocumentDB's profiler writes to CloudWatch Logs.

use crate::monitor::num;
use crate::profiler::{server_now, shell_text};
use crate::{err, plan, Flavor, MongoSession};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan,
};
use futures::TryStreamExt;
use mongodb::bson::{doc, Bson, DateTime, Document};

/// The comment of this module's own reads, to leave them out.
const OWN: &str = "dbine-top-statements";
/// Databases whose profiler is looked at.
const MAX_DATABASES: usize = 100;

pub(crate) fn support(f: Flavor) -> Option<TopStatementsSupport> {
    (f == Flavor::Mongo).then_some(PROFILE)
}

const PROFILE: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

async fn all(
    db: &mongodb::Database,
    coll: Option<&str>,
    pipeline: Vec<Document>,
) -> mongodb::error::Result<Vec<Document>> {
    match coll {
        Some(c) => {
            let c = db.collection::<Document>(c);
            c.aggregate(pipeline)
                .comment(OWN)
                .await?
                .try_collect()
                .await
        }
        None => db.aggregate(pipeline).await?.try_collect().await,
    }
}

pub(crate) async fn read(s: &MongoSession, opts: &TopStatementsOptions) -> Result<TopStatements> {
    if support(s.flavor).is_none() {
        return Err(Error::Unsupported(
            "este servidor no guarda un historial de consultas".into(),
        ));
    }
    let mut notes = Vec::new();
    match all(&s.client.database("admin"), None, query_stats(opts)).await {
        Ok(rows) if !rows.is_empty() => return stats_result(s, opts, &rows).await,
        // The profiler may know more: nothing recorded, or not offered here.
        Ok(_) => {}
        Err(e) => match err(e) {
            e if e.is_query() => {
                if e.to_string().contains("Unauthorized") {
                    notes.push(
                        "Para leer $queryStats, que tiene los totales por consulta, hace falta el privilegio queryStatsRead."
                            .to_string(),
                    );
                }
            }
            e => return Err(e),
        },
    }
    profiled(s, opts, notes).await
}

// ------------------------------------------------------------ $queryStats

fn query_stats(opts: &TopStatementsOptions) -> Vec<Document> {
    let ns = opts
        .database
        .as_deref()
        .filter(|d| !d.is_empty())
        .map_or_else(
            || doc! { "$nin": ["admin", "config", "local"] },
            |d| doc! { "$eq": d },
        );
    // From MongoDB 9 on, the documents' counters are inside `queryExec`.
    let docs = |k: &str| {
        doc! { "$sum": { "$ifNull": [format!("$metrics.queryExec.{k}.sum"), format!("$metrics.{k}.sum")] } }
    };
    let by = match opts.order_by {
        TopStatementsOrder::Total => "us",
        TopStatementsOrder::Mean => "mean",
        TopStatementsOrder::Cpu => "cpu",
        TopStatementsOrder::Reads => "examined",
        TopStatementsOrder::Runs => "runs",
    };
    vec![
        doc! { "$queryStats": {} },
        doc! { "$match": { "key.queryShape.cmdNs.db": ns } },
        doc! { "$group": {
            "_id": "$key.queryShape",
            "hash": { "$first": "$queryShapeHash" },
            "runs": { "$sum": "$metrics.execCount" },
            "us": { "$sum": "$metrics.totalExecMicros.sum" },
            "max": { "$max": "$metrics.totalExecMicros.max" },
            "cpu": { "$sum": { "$ifNull": ["$metrics.queryExec.cpuNanos.sum", "$metrics.cpuNanos.sum"] } },
            "hasCpu": { "$max": { "$ifNull": ["$metrics.queryExec.cpuNanos.sum", "$metrics.cpuNanos.sum"] } },
            "rows": docs("docsReturned"),
            "examined": docs("docsExamined"),
            "hasExamined": { "$max": { "$ifNull": ["$metrics.queryExec.docsExamined.sum", "$metrics.docsExamined.sum"] } },
            "last": { "$max": "$metrics.latestSeenTimestamp" },
            "since": { "$min": "$metrics.firstSeenTimestamp" },
        }},
        doc! { "$match": { "runs": { "$gt": 0 } } },
        doc! { "$set": { "mean": { "$divide": ["$us", "$runs"] } } },
        doc! { "$sort": { by: -1, "us": -1 } },
        doc! { "$limit": i64::from(opts.limit()) },
    ]
}

fn shape_statement(d: &Document) -> Option<TopStatement> {
    let shape = d.get_document("_id").ok()?;
    let ns = shape.get_document("cmdNs").ok()?;
    let coll = ns.get_str("coll").unwrap_or("");
    let name = shape.get_str("command").ok()?;
    let mut cmd = doc! { name: coll };
    for (k, v) in shape {
        if k != "cmdNs" && k != "command" {
            cmd.insert(k, v.clone());
        }
    }
    let text = shell_text(&cmd, coll);
    Some(TopStatement {
        id: d
            .get_str("hash")
            .map(str::to_string)
            .unwrap_or_else(|_| dbine_driver::statement_runs::statement_id(&text)),
        text,
        database: ns.get_str("db").ok().map(str::to_string),
        runs: num(d, &["runs"])? as u64,
        total_ms: num(d, &["us"])? / 1e3,
        max_ms: num(d, &["max"]).map(|us| us / 1e3),
        cpu_ms: num(d, &["hasCpu"]).and(num(d, &["cpu"])).map(|n| n / 1e6),
        rows: num(d, &["rows"]),
        rows_examined: num(d, &["hasExamined"]).and(num(d, &["examined"])),
        last_run: millis(d, "last"),
        ..Default::default()
    })
}

async fn stats_result(
    s: &MongoSession,
    opts: &TopStatementsOptions,
    rows: &[Document],
) -> Result<TopStatements> {
    let admin = s.client.database("admin");
    let mut out = TopStatements {
        source: "$queryStats".into(),
        support: TopStatementsSupport::default(),
        read_at: Some(server_now(&admin).await?),
        // Entries are evicted one by one: the oldest one still there.
        since: rows.iter().filter_map(|d| millis(d, "since")).min(),
        statements: rows.iter().filter_map(shape_statement).collect(),
        ..Default::default()
    };
    if let Ok(up) = admin
        .run_command(doc! { "serverStatus": 1, "repl": 0, "metrics": 0, "comment": OWN })
        .await
    {
        out.counters_since = num(&up, &["uptimeMillis"])
            .zip(out.read_at)
            .map(|(up, now)| now - up as i64);
    }
    const RATE: &str = "internalQueryStatsSampleRate";
    if let Ok(p) = admin
        .run_command(doc! { "getParameter": 1, RATE: 1, "comment": OWN })
        .await
    {
        if let Some(rate) = num(&p, &[RATE]).filter(|r| *r < 1.0) {
            out.notes.push(format!(
                "El servidor registra una muestra del {} % de las consultas ({RATE}): las cifras son de esa muestra.",
                rate * 100.0
            ));
        }
    }
    sort(&mut out.statements, opts);
    Ok(out)
}

// --------------------------------------------------------- system.profile

fn millis(d: &Document, k: &str) -> Option<i64> {
    d.get_datetime(k).ok().map(|t| t.timestamp_millis())
}

/// What a document of the profiler is grouped by. A write without a filter
/// (`insert`) and the commands have no hash.
fn key() -> Document {
    let hash = doc! { "$ifNull": ["$queryShapeHash", { "$ifNull": ["$planCacheShapeHash", { "$ifNull": ["$queryHash", ""] }] }] };
    let first = doc! { "$arrayElemAt": [{ "$objectToArray": "$command" }, 0] };
    doc! {
        "op": "$op",
        "cmd": { "$let": { "vars": { "f": first }, "in": { "$ifNull": ["$$f.k", ""] } } },
        "hash": hash,
        "ns": "$ns",
    }
}

fn period(db: &str, opts: &TopStatementsOptions) -> Document {
    let mut m = doc! {
        "ns": { "$ne": format!("{db}.system.profile") },
        "command.comment": { "$ne": OWN },
        // A cursor's next batches, not statements.
        "op": { "$nin": ["getmore", "killcursors"] },
    };
    let mut ts = Document::new();
    if let Some(from) = opts.from {
        ts.insert("$gte", DateTime::from_millis(from));
    }
    if let Some(to) = opts.to {
        ts.insert("$lte", DateTime::from_millis(to));
    }
    if !ts.is_empty() {
        m.insert("ts", ts);
    }
    m
}

fn profile_pipeline(db: &str, opts: &TopStatementsOptions) -> Vec<Document> {
    let written = ["$ninserted", "$nModified", "$ndeleted"]
        .iter()
        .rev()
        .fold(Bson::Null, |or, k| doc! { "$ifNull": [k, or] }.into());
    let by = match opts.order_by {
        TopStatementsOrder::Total => "ms",
        TopStatementsOrder::Mean => "mean",
        TopStatementsOrder::Cpu => "cpu",
        TopStatementsOrder::Reads => "examined",
        TopStatementsOrder::Runs => "runs",
    };
    // `$sum` of nothing is 0: `has…` tells it from a figure.
    vec![
        doc! { "$match": period(db, opts) },
        doc! { "$set": {
            "ms": { "$ifNull": [{ "$divide": ["$micros", 1000] }, "$millis"] },
            "rows": { "$ifNull": ["$nreturned", written] },
        }},
        doc! { "$group": {
            "_id": { "k": key(), "plan": "$planCacheKey" },
            "runs": { "$sum": 1 },
            "ms": { "$sum": "$ms" },
            "max": { "$max": "$ms" },
            "cpu": { "$sum": "$cpuNanos" }, "hasCpu": { "$max": "$cpuNanos" },
            "rows": { "$sum": "$rows" }, "hasRows": { "$max": "$rows" },
            "examined": { "$sum": "$docsExamined" }, "hasExamined": { "$max": "$docsExamined" },
            "last": { "$max": "$ts" },
            "command": { "$first": "$command" },
        }},
        doc! { "$group": {
            "_id": "$_id.k",
            "runs": { "$sum": "$runs" },
            "ms": { "$sum": "$ms" },
            "max": { "$max": "$max" },
            "cpu": { "$sum": "$cpu" }, "hasCpu": { "$max": "$hasCpu" },
            "rows": { "$sum": "$rows" }, "hasRows": { "$max": "$hasRows" },
            "examined": { "$sum": "$examined" }, "hasExamined": { "$max": "$hasExamined" },
            "last": { "$max": "$last" },
            "command": { "$first": "$command" },
            "plans": { "$push": { "id": "$_id.plan", "runs": "$runs", "ms": "$ms", "last": "$last" } },
        }},
        doc! { "$set": { "mean": { "$divide": ["$ms", "$runs"] } } },
        doc! { "$sort": { by: -1, "ms": -1 } },
        doc! { "$limit": i64::from(opts.limit()) },
    ]
}

fn profile_statement(d: &Document) -> Option<TopStatement> {
    let k = d.get_document("_id").ok()?;
    let part = |p: &str| k.get_str(p).unwrap_or("");
    let ns = part("ns");
    let (db, coll) = ns.split_once('.').unwrap_or((ns, ""));
    let mut plans: Vec<UsedPlan> = d
        .get_array("plans")
        .into_iter()
        .flatten()
        .filter_map(Bson::as_document)
        .filter_map(|p| {
            Some(UsedPlan {
                id: p.get_str("id").ok()?.to_string(),
                runs: num(p, &["runs"])? as u64,
                total_ms: num(p, &["ms"])?,
                last_used: millis(p, "last"),
                ..Default::default()
            })
        })
        .collect();
    plans.sort_by(|a, b| b.runs.cmp(&a.runs).then(b.total_ms.total_cmp(&a.total_ms)));
    let command = d.get_document("command").cloned().unwrap_or_default();
    Some(TopStatement {
        id: [part("op"), part("cmd"), part("hash"), ns].join("/"),
        text: command_text(part("op"), &command, coll),
        database: Some(db.to_string()),
        runs: num(d, &["runs"])? as u64,
        total_ms: num(d, &["ms"])?,
        max_ms: num(d, &["max"]),
        // CPU time is only recorded on Linux (MongoDB 6.3+).
        cpu_ms: num(d, &["hasCpu"]).and(num(d, &["cpu"])).map(|n| n / 1e6),
        rows: num(d, &["hasRows"]).and(num(d, &["rows"])),
        rows_examined: num(d, &["hasExamined"]).and(num(d, &["examined"])),
        last_run: millis(d, "last"),
        plans,
        ..Default::default()
    })
}

fn sort(list: &mut Vec<TopStatement>, opts: &TopStatementsOptions) {
    let by = |t: &TopStatement| match opts.order_by {
        TopStatementsOrder::Total => t.total_ms,
        TopStatementsOrder::Mean => t.total_ms / t.runs.max(1) as f64,
        TopStatementsOrder::Cpu => t.cpu_ms.unwrap_or(-1.0),
        TopStatementsOrder::Reads => t.rows_examined.unwrap_or(-1.0),
        TopStatementsOrder::Runs => t.runs as f64,
    };
    list.sort_by(|a, b| {
        by(b)
            .total_cmp(&by(a))
            .then(b.total_ms.total_cmp(&a.total_ms))
            .then(a.id.cmp(&b.id))
    });
    list.truncate(opts.limit() as usize);
}

async fn profiled(
    s: &MongoSession,
    opts: &TopStatementsOptions,
    mut notes: Vec<String>,
) -> Result<TopStatements> {
    let now = server_now(&s.db).await?;
    let names = match opts.database.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => vec![d.to_string()],
        None => match s.client.list_database_names().await {
            Ok(mut l) => {
                l.retain(|d| !matches!(d.as_str(), "admin" | "config" | "local"));
                l.truncate(MAX_DATABASES);
                l
            }
            Err(e) => match err(e) {
                e if e.is_query() => vec![s.db.name().to_string()],
                e => return Err(e),
            },
        },
    };
    let mut out = TopStatements {
        source: "system.profile".into(),
        support: PROFILE,
        read_at: Some(now),
        ..Default::default()
    };
    let (mut off, mut slow, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    let mut refusal = String::new();
    for name in names {
        let db = s.client.database(&name);
        // -1 only reads the level.
        if let Ok(p) = db.run_command(doc! { "profile": -1, "comment": OWN }).await {
            match num(&p, &["was"]).unwrap_or(0.0) as i32 {
                0 => off.push(name.clone()),
                1 => slow.push(format!(
                    "{name} ({} ms)",
                    num(&p, &["slowms"]).unwrap_or(100.0)
                )),
                _ => {}
            }
        }
        match all(&db, Some("system.profile"), profile_pipeline(&name, opts)).await {
            Ok(rows) => {
                if rows.is_empty() {
                    continue;
                }
                out.statements
                    .extend(rows.iter().filter_map(profile_statement));
                let first = db
                    .collection::<Document>("system.profile")
                    .find_one(doc! {})
                    .sort(doc! { "$natural": 1 })
                    .comment(OWN)
                    .await;
                if let Some(t) = first.ok().flatten().and_then(|d| millis(&d, "ts")) {
                    out.since = Some(out.since.map_or(t, |s| s.min(t)));
                }
            }
            Err(e) => match err(e) {
                e if e.is_query() => {
                    refusal = e.to_string();
                    refused.push(name);
                }
                e => return Err(e),
            },
        }
    }
    sort(&mut out.statements, opts);
    if !off.is_empty() {
        notes.push(format!(
            "El profiler está apagado en {}: con db.setProfilingLevel(1) el servidor registra las operaciones lentas.",
            off.join(", ")
        ));
    }
    if !slow.is_empty() {
        notes.push(format!(
            "El profiler registra solo las operaciones que superan un tiempo: {}.",
            slow.join(", ")
        ));
    }
    if !refused.is_empty() {
        notes.push(format!(
            "No se pudo leer system.profile de {} (hace falta el rol dbAdmin): {refusal}",
            refused.join(", ")
        ));
    }
    out.notes = notes;
    Ok(out)
}

/// The plan the last run of the statement used, from the profiler.
pub(crate) async fn statement_plan(
    s: &MongoSession,
    which: &StatementPlanRef,
) -> Result<StatementPlan> {
    let bad = || Error::Query("la consulta no salió del profiler: no hay un plan guardado".into());
    let mut parts = which.statement.splitn(4, '/');
    let mut part = || parts.next().ok_or_else(bad);
    let (op, cmd, hash, ns) = (part()?, part()?, part()?, part()?);
    let (name, coll) = ns.split_once('.').ok_or_else(bad)?;
    let mut filter = doc! { "op": op, "ns": ns, "execStats": { "$exists": true } };
    if let Some(p) = &which.plan {
        filter.insert("planCacheKey", p.as_str());
    }
    let same =
        doc! { "$expr": { "$eq": [key(), { "op": op, "cmd": cmd, "hash": hash, "ns": ns }] } };
    let rows = all(
        &s.client.database(name),
        Some("system.profile"),
        vec![
            doc! { "$match": filter },
            doc! { "$match": same },
            doc! { "$sort": { "ts": -1 } },
            doc! { "$limit": 1 },
        ],
    )
    .await
    .map_err(err)?;
    let d = rows
        .first()
        .ok_or_else(|| Error::Query("el profiler ya no tiene un plan de esa consulta".into()))?;
    let command = d.get_document("command").cloned().unwrap_or_default();
    let kind = match (op, cmd) {
        ("command" | "query", c) if !c.is_empty() => c,
        (op, _) => op,
    };
    Ok(StatementPlan {
        plan: plan::from_explain(
            &command_text(op, &command, coll),
            kind,
            &explained(d, ns),
            true,
        ),
        ..Default::default()
    })
}

/// A profiled operation as the reply of `explain` with its execution.
fn explained(d: &Document, ns: &str) -> Document {
    let stages = Bson::Document(
        d.get_document("execStats")
            .map(plan_shape)
            .unwrap_or_default(),
    );
    let mut stats = Document::new();
    for (to, from) in [
        ("nReturned", "nreturned"),
        ("executionTimeMillis", "millis"),
        ("totalKeysExamined", "keysExamined"),
        ("totalDocsExamined", "docsExamined"),
    ] {
        if let Some(v) = d.get(from) {
            stats.insert(to, v.clone());
        }
    }
    stats.insert("executionStages", stages.clone());
    let mut planner = doc! { "namespace": ns, "winningPlan": stages };
    for k in ["planCacheKey", "queryHash"] {
        if let Some(v) = d.get(k) {
            planner.insert(k, v.clone());
        }
    }
    doc! { "queryPlanner": planner, "executionStats": stats }
}

// ------------------------------------------------------- without the values

/// The operation as in the shell, its values as `"?"`.
fn command_text(op: &str, command: &Document, coll: &str) -> String {
    let c = command_shape(command);
    let c = match op {
        "insert" => doc! { "insert": coll, "documents": ["?"] },
        "update" if !c.contains_key("update") => doc! { "update": coll, "updates": [c] },
        "remove" if !c.contains_key("delete") => doc! { "delete": coll, "deletes": [c] },
        _ => c,
    };
    shell_text(&c, coll)
}

fn command_shape(c: &Document) -> Document {
    let mut out = Document::new();
    for (i, (k, v)) in c.iter().enumerate() {
        let v = match k.as_str() {
            // Who sent it, not what it asks.
            "comment" | "$comment" | "$client" | "cursor" | "maxTimeMS" => continue,
            "pipeline" => stages(v),
            "projection" | "fields" => expression(v, true),
            "sort" | "hint" | "limit" | "skip" | "multi" | "upsert" | "new" | "remove"
            | "collation" | "key" => v.clone(),
            _ if i == 0 && !k.starts_with('$') && v.as_document().is_none() => v.clone(),
            _ => values(v),
        };
        out.insert(k, v);
    }
    out
}

fn unknown() -> Bson {
    Bson::String("?".into())
}

/// A filter or a document: every value goes, the field names stay.
fn values(v: &Bson) -> Bson {
    match v {
        Bson::Document(d) => each(d, |k, v| match k {
            "$expr" => expression(v, false),
            _ => values(v),
        }),
        Bson::Array(a) => list(a.iter().map(values)),
        _ => unknown(),
    }
}

/// An aggregation expression: the field paths and variables (`$…`) stay.
fn expression(v: &Bson, numbers: bool) -> Bson {
    match v {
        Bson::Document(d) => each(d, |k, v| match k {
            "$literal" => unknown(),
            _ => expression(v, numbers),
        }),
        Bson::Array(a) => list(a.iter().map(|v| expression(v, numbers))),
        Bson::String(s) if s.starts_with('$') => v.clone(),
        Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_) | Bson::Boolean(_) if numbers => {
            v.clone()
        }
        _ => unknown(),
    }
}

fn stages(v: &Bson) -> Bson {
    match v {
        Bson::Array(a) => Bson::Array(a.iter().map(stages).collect()),
        Bson::Document(d) => each(d, |k, v| match k {
            "$match" | "$geoNear" | "$search" | "$vectorSearch" | "$documents" => values(v),
            "$sort" | "$limit" | "$skip" | "$count" | "$out" | "$sample" => v.clone(),
            "$project" => expression(v, true),
            "$facet" => match v {
                Bson::Document(d) => each(d, |_, v| stages(v)),
                _ => unknown(),
            },
            "$lookup" | "$graphLookup" | "$unionWith" => match v {
                Bson::Document(d) => each(d, |k, v| match k {
                    "from" | "coll" | "localField" | "foreignField" | "as" | "connectFromField"
                    | "connectToField" => v.clone(),
                    "pipeline" => stages(v),
                    "restrictSearchWithMatch" => values(v),
                    _ => expression(v, false),
                }),
                v => v.clone(),
            },
            _ => expression(v, false),
        }),
        _ => unknown(),
    }
}

fn each(d: &Document, f: impl Fn(&str, &Bson) -> Bson) -> Bson {
    Bson::Document(d.iter().map(|(k, v)| (k.clone(), f(k, v))).collect())
}

/// A list whose elements all read the same is one of them.
fn list(items: impl Iterator<Item = Bson>) -> Bson {
    let mut out: Vec<Bson> = Vec::new();
    for v in items {
        if out.last() != Some(&v) {
            out.push(v);
        }
    }
    Bson::Array(out)
}

/// The stages of a plan with their figures, and without the query's values
/// (filters, index bounds, the slot engine's programs).
fn plan_shape(d: &Document) -> Document {
    let mut out = Document::new();
    for (k, v) in d {
        let v = match (k.as_str(), v) {
            ("filter" | "indexBounds" | "parsedQuery" | "bounds", v) => values(v),
            ("keyPattern" | "sortPattern" | "multiKeyPaths", v) => v.clone(),
            (
                "stage" | "indexName" | "direction" | "type" | "namespace" | "ns" | "shardName"
                | "indexCollation",
                v,
            ) => v.clone(),
            (_, Bson::Document(d)) => Bson::Document(plan_shape(d)),
            (_, Bson::Array(a)) if a.iter().all(|v| v.as_document().is_some()) => {
                let docs = a.iter().filter_map(Bson::as_document);
                Bson::Array(docs.map(|d| Bson::Document(plan_shape(d))).collect())
            }
            (_, Bson::String(_) | Bson::Array(_)) => unknown(),
            (_, v) => v.clone(),
        };
        out.insert(k, v);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_keep_their_shape_and_lose_their_values() {
        let find = doc! { "find": "people", "filter": { "name": "ana", "from": "x@y", "age": { "$in": [1, 2, 3] },
        "$expr": { "$gt": ["$a", 5] } }, "sort": { "age": -1 }, "limit": 5, "comment": "secreto", "$db": "d" };
        assert_eq!(
            command_text("query", &find, "people"),
            r#"db.people.find({"name":"?","from":"?","age":{"$in":["?"]},"$expr":{"$gt":["$a","?"]}}).sort({"age":-1}).limit(5)"#
        );
        let agg = doc! { "aggregate": "v", "pipeline": [
            { "$match": { "a": "$9.99" } },
            { "$lookup": { "from": "c", "localField": "x", "foreignField": "y", "as": "z",
                "pipeline": [{ "$match": { "k": 7 } }] } },
            { "$group": { "_id": "$k", "n": { "$sum": { "$multiply": ["$b", 42] } } } },
            { "$sort": { "n": -1 } },
        ], "cursor": {} };
        assert_eq!(
            command_text("command", &agg, "v"),
            r#"db.v.aggregate([{"$match":{"a":"?"}},{"$lookup":{"from":"c","localField":"x","foreignField":"y","as":"z","pipeline":[{"$match":{"k":"?"}}]}},{"$group":{"_id":"$k","n":{"$sum":{"$multiply":["$b","?"]}}}},{"$sort":{"n":-1}}])"#
        );
        assert_eq!(
            command_text(
                "update",
                &doc! { "q": { "_id": 9 }, "u": { "$set": { "n": "ana" } }, "multi": false },
                "v"
            ),
            r#"db.v.updateOne({"_id":"?"}, {"$set":{"n":"?"}})"#
        );
        assert_eq!(
            command_text("remove", &doc! { "q": { "n": "ana" }, "limit": 1 }, "v"),
            r#"db.v.deleteOne({"n":"?"})"#
        );
        assert_eq!(
            command_text(
                "insert",
                &doc! { "insert": "v", "documents": [{ "n": "ana" }] },
                "v"
            ),
            r#"db.v.insertMany(["?"])"#
        );
        let cut = command_text("command", &doc! { "$truncated": "{ find: 'ana'" }, "v");
        assert!(!cut.contains("ana"), "{cut}");
    }

    #[test]
    fn plans_lose_their_values() {
        let d = doc! { "nreturned": 2, "millis": 3, "docsExamined": 2, "keysExamined": 2, "execStats": {
        "stage": "FETCH", "filter": { "n": { "$eq": "ana" } }, "nReturned": 2,
        "inputStage": { "stage": "IXSCAN", "indexName": "ix", "keyPattern": { "n": 1 }, "nReturned": 2,
            "indexBounds": { "n": ["[\"ana\", \"ana\"]"] }, "program": "traverse(s1, 'ana')" } } };
        let p = plan::from_explain("x", "find", &explained(&d, "d.v"), true);
        let json = serde_json::to_string(&p).unwrap();
        assert!(!json.contains("ana"), "{json}");
        let fetch = &p.root.children[0];
        assert_eq!((fetch.op.as_str(), fetch.actual_rows), ("FETCH", Some(2.0)));
        assert_eq!(fetch.children[0].object.as_deref(), Some("ix"));
    }

    #[test]
    fn a_query_shape_reads_as_a_shell_call() {
        let d = doc! { "_id": { "cmdNs": { "db": "d", "coll": "v" }, "command": "find",
        "filter": { "k": { "$eq": "?number" } } }, "hash": "AB", "runs": 4_i64, "us": 8000_i64,
        "max": 5000_i64, "cpu": 0, "hasCpu": Bson::Null, "rows": 4, "examined": 8, "hasExamined": 8 };
        let t = shape_statement(&d).unwrap();
        assert_eq!(t.text, r#"db.v.find({"k":{"$eq":"?number"}})"#);
        assert_eq!((t.id.as_str(), t.runs, t.total_ms), ("AB", 4, 8.0));
        assert_eq!((t.cpu_ms, t.rows_examined), (None, Some(8.0)));
    }

    #[test]
    fn only_mongodb_itself_has_a_source() {
        assert!(support(Flavor::Mongo).is_some());
        assert!(support(Flavor::Ferret).is_none() && support(Flavor::DocumentDb).is_none());
    }
}
