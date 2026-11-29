//! The vector search's commands (`Driver::vector_search`) against real
//! servers, ignored by default and skipped without their address:
//!
//! ```sh
//! DBINE_TEST_REDIS8_URL=localhost:27203 \
//! DBINE_TEST_REDIS8_OLDER_URL=localhost:27205 \
//! DBINE_TEST_VALKEY_SEARCH_URL=localhost:27204 \
//! DBINE_TEST_DRAGONFLY_URL=localhost:25407 \
//!   cargo test -p dbine-driver-redis --test vector_search -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Each one makes a search index over hashes and one over JSON documents
//! (`dbine_e2e_vsearch`, `dbine_e2e_vsearch_json`, three documents each:
//! `[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) and, on Redis, a vector set
//! (`dbine_e2e_vsearch_set`), runs the commands the driver writes through
//! the session as the app does, and checks the order, the score column, a
//! threshold and the hybrid searches where the server has them (each
//! request carries the session's version, as the app sends it: older
//! servers refuse the hybrid search up front). Search
//! indexes live in database 0 on Redis and Dragonfly, so the test uses it,
//! with keys of its own (`dbine_e2e_vsearch*`), deleted at the start and at
//! the end, also when a check fails.

use dbine_driver::{
    kinds, ConnectionConfig, Driver, Fusion, ObjectRef, QueryOutcome, Session, VectorQuery,
    VectorSearch,
};
use serde_json::Value;
use std::sync::Arc;

const INDEX: &str = "dbine_e2e_vsearch";
const JSON_INDEX: &str = "dbine_e2e_vsearch_json";
const SET: &str = "dbine_e2e_vsearch_set";

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_redis::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn open(d: &Arc<dyn Driver>, url: &str) -> Box<dyn Session> {
    let rest = url.trim_start_matches("redis://").trim_end_matches('/');
    let (host, port) = rest.rsplit_once(':').unwrap_or((rest, "6379"));
    let cfg = ConnectionConfig {
        driver: d.info().id.into(),
        host: host.into(),
        port: port.parse().unwrap(),
        ..Default::default()
    };
    d.connect(&cfg, Some("db0")).await.unwrap()
}

async fn try_run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(text, 100, &mut out)
        .await
        .map_err(|e| e.to_string())?;
    match out.error.take() {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    try_run(s, text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"))
}

async fn cleanup(s: &mut Box<dyn Session>) {
    for c in [
        format!("FT.DROPINDEX {INDEX}"),
        format!("FT.DROPINDEX {JSON_INDEX}"),
    ] {
        let _ = try_run(s, &c).await;
    }
    let mut keys = vec![SET.to_string()];
    for i in 1..=3 {
        keys.push(format!("{INDEX}:{i}"));
        keys.push(format!("{JSON_INDEX}:{i}"));
    }
    let _ = try_run(s, &format!("DEL {}", keys.join(" "))).await;
}

fn object(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

fn near(k: u32) -> VectorSearch {
    VectorSearch {
        column: "v".into(),
        query: VectorQuery::Dense {
            values: vec![1.0, 0.0, 0.0],
        },
        k,
        metric: None,
        threshold: None,
        filters: vec![],
        keywords: None,
        fusion: None,
        alpha: None,
        column_type: None,
        index: None,
        columns: vec![],
        column_types: vec![],
        keywords_column: None,
        server_version: None,
    }
}

const ROWS: [(u32, &str, &str, [f32; 3]); 3] = [
    (1, "a", "red shoes", [1.0, 0.0, 0.0]),
    (2, "b", "blue shoes", [0.0, 1.0, 0.0]),
    (3, "a", "green hat", [0.9, 0.1, 0.0]),
];

/// A FLOAT32 blob as the editor writes it.
fn blob(v: &[f32]) -> String {
    let hex: String = v
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .map(|b| format!("\\x{b:02x}"))
        .collect();
    format!("\"{hex}\"")
}

/// The search's command for the request with the session's version, as
/// the app sends it.
async fn script(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> dbine_driver::Result<dbine_driver::VectorSearchScript> {
    let mut req = req.clone();
    req.server_version = Some(s.server_version().await.unwrap());
    d.vector_search(target, &req)
}

/// The ids (keys or elements, without the prefix) and scores of a
/// search's result, in order, or its error.
async fn try_found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Result<Vec<(String, f64)>, String> {
    let script = script(s, d, target, req).await.map_err(|e| e.to_string())?;
    eprintln!("{}", script.text);
    let out = try_run(s, &script.text).await?;
    let Some(r) = out.results.iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let at = |names: &[&str]| {
        r.columns
            .iter()
            .position(|c| names.contains(&c.name.as_str()))
            .unwrap_or_else(|| panic!("no column {names:?} in {:?}", r.columns))
    };
    let (id, score) = (
        at(&["id", "__key", "element"]),
        at(&[script.score_column.as_str()]),
    );
    let got: Vec<(String, f64)> = r
        .rows
        .iter()
        .map(|row| {
            let n = match &row[score] {
                Value::Number(n) => n.as_f64().unwrap(),
                Value::String(t) => t.parse().unwrap(),
                o => panic!("{o}"),
            };
            let key = row[id].as_str().unwrap();
            let short = key.rsplit_once(':').map_or(key, |(_, i)| i);
            (short.to_string(), n)
        })
        .collect();
    for w in got.windows(2) {
        if script.higher_is_closer {
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    Ok(got)
}

async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Vec<String> {
    try_found(s, d, target, req)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .map(|r| r.0)
        .collect()
}

/// Waits until the index has its three documents (valkey-search indexes
/// in the background).
async fn indexed(s: &mut Box<dyn Session>, d: &dyn Driver, target: &ObjectRef) {
    for _ in 0..50 {
        if try_found(s, d, target, &near(3))
            .await
            .is_ok_and(|g| g.len() == 3)
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("{} never had its documents", target.name);
}

/// The KNN searches every server runs, over `target`.
async fn knn_checks(s: &mut Box<dyn Session>, d: &dyn Driver, target: &ObjectRef) {
    let script = script(s, d, target, &near(1)).await.unwrap();
    assert_eq!(script.score_column, "__distance");
    assert!(!script.higher_is_closer);
    let got = try_found(s, d, target, &near(2)).await.unwrap();
    assert_eq!(
        got.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(),
        ["1", "3"]
    );
    // Cosine distance: 0 for the same direction.
    assert!(got[0].1.abs() < 1e-4, "{got:?}");
}

async fn body(id: &'static str, url: String) {
    let d = driver(id);
    let mut s = open(&d, &url).await;
    let redis = id == "redis";
    let valkey = id == "valkey";
    let text = if valkey { "" } else { " title TEXT" };
    run(
        &mut s,
        &format!("FT.CREATE {INDEX} ON HASH PREFIX 1 {INDEX}: SCHEMA cat TAG{text} v VECTOR HNSW 6 TYPE FLOAT32 DIM 3 DISTANCE_METRIC COSINE"),
    )
    .await;
    for (i, cat, title, v) in ROWS {
        run(
            &mut s,
            &format!(
                "HSET {INDEX}:{i} cat {cat} title \"{title}\" v {}",
                blob(&v)
            ),
        )
        .await;
    }
    let index = object(kinds::INDEX, INDEX);
    // A describe reads the index, as the explorer does: the scripts take
    // the field's type from it.
    s.columns(&index).await.unwrap();
    let d = &*d;
    let version = s.server_version().await.unwrap();
    eprintln!("{version}");
    indexed(&mut s, d, &index).await;
    knn_checks(&mut s, d, &index).await;
    let mut r = near(1);
    r.column = "cat".into();
    assert!(d.vector_search(&index, &r).is_err());
    // Keywords: FT.HYBRID, Redis 8.4+ and Dragonfly 1.39+; refused up front
    // on older ones, with the version needed.
    let hybrid = !valkey
        && dbine_driver::functions::version_at_least(&version, if redis { "8.4" } else { "1.39" });
    if !valkey && !hybrid {
        let mut r = near(3);
        r.keywords = Some("shoes".into());
        let e = try_found(&mut s, d, &index, &r).await.unwrap_err();
        assert!(
            e.contains("o posterior para combinar palabras clave"),
            "{e}"
        );
    }
    if !valkey {
        // A threshold of the distance.
        let mut r = near(3);
        r.threshold = Some(0.001);
        assert_eq!(found(&mut s, d, &index, &r).await, ["1"]);
    }
    if hybrid {
        let mut r = near(3);
        r.keywords = Some("shoes".into());
        let got = try_found(&mut s, d, &index, &r).await.unwrap();
        // In both rankings near the top: first.
        assert_eq!(got[0].0, "1", "{got:?}");
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(1.0);
        assert_eq!(found(&mut s, d, &index, &r).await, ["1", "3", "2"]);
        r.alpha = Some(0.0);
        let mut top: Vec<String> = found(&mut s, d, &index, &r)
            .await
            .into_iter()
            .take(2)
            .collect();
        top.sort();
        assert_eq!(top, ["1", "2"]);
        if redis {
            // Redis gives the documents' fields back too.
            let script = script(&mut s, d, &index, &r).await.unwrap();
            let out = run(&mut s, &script.text).await;
            let cols: Vec<&str> = out.results[0]
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            assert!(
                cols.contains(&"cat") && cols.contains(&"__score"),
                "{cols:?}"
            );
        }
    }
    // A JSON index, where the server has JSON documents.
    let json = object(kinds::INDEX, JSON_INDEX);
    if try_run(&mut s, &format!("JSON.SET {JSON_INDEX}:probe $ 1"))
        .await
        .is_ok()
    {
        run(&mut s, &format!("DEL {JSON_INDEX}:probe")).await;
        run(
            &mut s,
            &format!("FT.CREATE {JSON_INDEX} ON JSON PREFIX 1 {JSON_INDEX}: SCHEMA $.cat AS cat TAG $.v AS v VECTOR HNSW 6 TYPE FLOAT32 DIM 3 DISTANCE_METRIC COSINE"),
        )
        .await;
        for (i, cat, _, v) in ROWS {
            run(
                &mut s,
                &format!(
                    "JSON.SET {JSON_INDEX}:{i} $ '{{\"cat\":\"{cat}\",\"v\":[{},{},{}]}}'",
                    v[0], v[1], v[2]
                ),
            )
            .await;
        }
        s.columns(&json).await.unwrap();
        indexed(&mut s, d, &json).await;
        knn_checks(&mut s, d, &json).await;
        // Its attributes come as columns, the vector one too.
        let script = script(&mut s, d, &json, &near(1)).await.unwrap();
        let out = run(&mut s, &script.text).await;
        let cols: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert!(cols.contains(&"v") && cols.contains(&"cat"), "{cols:?}");
    } else {
        eprintln!("{id}: no JSON documents; the JSON index isn't checked");
    }
    // A vector set (Redis 8).
    let set = object(kinds::KEY, SET);
    if redis {
        for (i, _, _, v) in ROWS {
            run(
                &mut s,
                &format!("VADD {SET} VALUES 3 {} {} {} e{i}", v[0], v[1], v[2]),
            )
            .await;
        }
        let script = script(&mut s, d, &set, &near(1)).await.unwrap();
        assert_eq!(script.score_column, "score");
        assert!(script.higher_is_closer);
        let got = try_found(&mut s, d, &set, &near(2)).await.unwrap();
        assert_eq!(
            got.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(),
            ["e1", "e3"]
        );
        assert!((got[0].1 - 1.0).abs() < 1e-4, "{got:?}");
        let mut r = near(3);
        r.threshold = Some(0.999);
        assert_eq!(found(&mut s, d, &set, &r).await, ["e1"]);
        // e3's similarity is (1 + cos) / 2 ≈ 0.99694, its distance d ≈
        // 0.0061: in at 0.995 (EPSILON 0.01 where it is the distance, 0.005
        // against d / 2 where it is half of it), out at 0.998.
        r.threshold = Some(0.995);
        assert_eq!(found(&mut s, d, &set, &r).await, ["e1", "e3"]);
        r.threshold = Some(0.998);
        assert_eq!(found(&mut s, d, &set, &r).await, ["e1"]);
        // A threshold of 1 (no EPSILON 0, which the server refuses).
        r.threshold = Some(1.0);
        assert_eq!(found(&mut s, d, &set, &r).await, ["e1"]);
    } else {
        assert!(d.vector_search(&set, &near(1)).is_err());
    }
}

async fn search_on(id: &'static str, env: &str) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let mut admin = open(&driver(id), &url).await;
    cleanup(&mut admin).await;
    // In a task of its own: a failure there still lets the cleanup run.
    let r = tokio::spawn(body(id, url.clone())).await;
    cleanup(&mut admin).await;
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test]
#[ignore]
async fn redis8_search() {
    search_on("redis", "DBINE_TEST_REDIS8_URL").await;
}

/// An older Redis 8 (8.0.0–8.0.3, 8.2.0–8.2.1: EPSILON is the distance
/// itself; before 8.4: no FT.HYBRID).
#[tokio::test]
#[ignore]
async fn redis8_older_search() {
    search_on("redis", "DBINE_TEST_REDIS8_OLDER_URL").await;
}

#[tokio::test]
#[ignore]
async fn valkey_search() {
    search_on("valkey", "DBINE_TEST_VALKEY_SEARCH_URL").await;
}

#[tokio::test]
#[ignore]
async fn dragonfly_search() {
    search_on("dragonfly", "DBINE_TEST_DRAGONFLY_URL").await;
}
