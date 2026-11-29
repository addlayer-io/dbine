//! The vector search's queries (`Driver::vector_search`) against real
//! servers, ignored by default and skipped without their URL:
//!
//! ```sh
//! docker start dbine-test-atlas      # mongodb-atlas-local, 27205 (Vector Search)
//! docker start dbine-test-ferretdb   # FerretDB 2, 25203, root/secret
//! DBINE_TEST_ATLAS_URL='mongodb://localhost:27205/?directConnection=true' \
//! DBINE_TEST_FERRETDB_URL='mongodb://root:secret@localhost:25203/' \
//! DBINE_TEST_MONGODB_URL='mongodb://root:secret@localhost:25201/?authSource=admin' \
//!   cargo test -p dbine-driver-mongodb --test vector_search -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Each one makes three documents (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) in
//! the database `dbine_e2e_vsearch`, reads them as the grid does (which
//! notes the collection's vector indexes), searches near `[1,0,0]` and checks
//! the order, the score, a filter and a threshold. The database is dropped
//! first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, Fusion, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const DB: &str = "dbine_e2e_vsearch";
const DOCS: &str = "[{ _id: 1, cat: \"a\", emb: [1, 0, 0] }, { _id: 2, cat: \"b\", emb: [0, 1, 0] }, { _id: 3, cat: \"a\", emb: [0.9, 0.1, 0] }]";

fn cfg(var: &str, driver: &str) -> Option<ConnectionConfig> {
    let Ok(url) = std::env::var(var) else {
        eprintln!("{var} not set; skipping");
        return None;
    };
    let mut c = ConnectionConfig {
        driver: driver.into(),
        database: DB.into(),
        ..Default::default()
    };
    c.options.insert("connection_string".into(), url);
    Some(c)
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mongodb::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

fn coll(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    if let Some(e) = out.error.take() {
        panic!("{text}: {e}");
    }
    out
}

/// The `_id`s and scores of a search's result, in order (closest first).
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Vec<(i64, f64)> {
    let script = d.vector_search(target, req).unwrap();
    eprintln!("{}", script.text);
    let out = run(s, &script.text).await;
    let Some(r) = out.results.iter().find(|r| !r.columns.is_empty()) else {
        return Vec::new();
    };
    let at = |name: &str| {
        r.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or_else(|| panic!("no column {name}: {:?}", r.columns))
    };
    let (id, score) = (at("_id"), at(&script.score_column));
    // The engine's own copy of the score stays out of the rows.
    assert!(!r.columns.iter().any(|c| c.name == "__cosmos_meta__"));
    let num = |v: &Value| v.as_f64().unwrap_or_else(|| panic!("{v}"));
    let got: Vec<(i64, f64)> = r
        .rows
        .iter()
        .map(|row| (num(&row[id]) as i64, num(&row[score])))
        .collect();
    for w in got.windows(2) {
        if script.higher_is_closer {
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    got
}

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

fn near(k: u32) -> VectorSearch {
    VectorSearch {
        column: "emb".into(),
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

fn only(column: &str, value: &str) -> Vec<ColumnFilter> {
    vec![ColumnFilter {
        column: column.into(),
        op: FilterOp::Eq,
        values: vec![json!(value)],
        sql: None,
    }]
}

async fn guarded<F, C>(body: F, cleanup: C)
where
    F: std::future::Future<Output = ()>,
    C: std::future::Future<Output = ()>,
{
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    cleanup.await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

async fn drop_db(d: &dyn Driver, c: &ConnectionConfig) {
    if let Ok(mut s) = d.connect(c, None).await {
        let mut out = QueryOutcome::default();
        let _ = s.execute("db.dropDatabase()", 0, &mut out).await;
    }
}

/// Reads the collection as the grid does: the result's vector field makes
/// the session read (and note) its vector indexes.
async fn browse(s: &mut Box<dyn Session>, c: &str) {
    run(
        s,
        &format!("db.getCollection(\"{c}\").find({{}}).limit(50)"),
    )
    .await;
}

/// Waits until the collection's search index `name` is queryable.
async fn ready(s: &mut Box<dyn Session>, c: &str, name: &str) {
    for _ in 0..240 {
        let out = run(
            s,
            &format!("db.getCollection(\"{c}\").getSearchIndexes(\"{name}\")"),
        )
        .await;
        let r = &out.results[0];
        let q = r.columns.iter().position(|c| c.name == "queryable");
        if let (Some(q), Some(row)) = (q, r.rows.first()) {
            if row[q] == json!(true) {
                return;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    panic!("the search index {name} never got ready (mongot pauses index builds when the disk is over 85% full)");
}

/// Atlas Local: `$vectorSearch` over a `vectorSearch` index with `cat` as
/// its filter field.
#[tokio::test]
#[ignore]
async fn atlas_search() {
    let Some(c) = cfg("DBINE_TEST_ATLAS_URL", "mongodb") else {
        return;
    };
    let d = driver("mongodb");
    drop_db(&*d, &c).await;
    let body = async {
        let mut s = d.connect(&c, None).await.expect("connect");
        let t = "items";
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").insertMany({DOCS})"),
        )
        .await;
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").createSearchIndex({{ name: \"vix\", type: \"vectorSearch\", definition: {{ fields: [{{ type: \"vector\", path: \"emb\", numDimensions: 3, similarity: \"cosine\" }}, {{ type: \"filter\", path: \"cat\" }}] }} }})"),
        )
        .await;
        browse(&mut s, t).await;
        ready(&mut s, t, "vix").await;
        // mongot indexes the documents after the index is queryable.
        let mut got = Vec::new();
        for _ in 0..180 {
            got = found(&mut s, &*d, &coll(t), &near(2)).await;
            if got.len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        assert_eq!(ids(&got), [1, 3], "{got:?}");
        // Cosine normalized to 0..1: the same direction scores 1.
        assert!((got[0].1 - 1.0).abs() < 1e-6, "{got:?}");
        let mut r = near(3);
        r.filters = only("cat", "b");
        assert_eq!(ids(&found(&mut s, &*d, &coll(t), &r).await), [2]);
        let mut r = near(3);
        r.threshold = Some(0.999);
        assert_eq!(ids(&found(&mut s, &*d, &coll(t), &r).await), [1]);
        // A field the index doesn't filter by is refused with the reason.
        let mut r = near(3);
        r.filters = only("_id", "1");
        let e = d.vector_search(&coll(t), &r).unwrap_err().to_string();
        assert!(e.contains("«_id»") && e.contains("«vix»"), "{e}");

        // BinData float32 vectors, searched with an array.
        let b = "items_bin";
        run(
            &mut s,
            &format!("db.getCollection(\"{b}\").insertMany([{{ _id: 1, emb: BinData(9, \"JwAAAIA/AAAAAAAAAAA=\") }}, {{ _id: 2, emb: BinData(9, \"JwAAAAAAAACAPwAAAAA=\") }}])"),
        )
        .await;
        run(
            &mut s,
            &format!("db.getCollection(\"{b}\").createSearchIndex({{ name: \"bix\", type: \"vectorSearch\", definition: {{ fields: [{{ type: \"vector\", path: \"emb\", numDimensions: 3, similarity: \"euclidean\" }}] }} }})"),
        )
        .await;
        browse(&mut s, b).await;
        ready(&mut s, b, "bix").await;
        let mut got = Vec::new();
        for _ in 0..180 {
            got = found(&mut s, &*d, &coll(b), &near(2)).await;
            if got.len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        assert_eq!(ids(&got), [1, 2], "{got:?}");
    };
    guarded(body, drop_db(&*d, &c)).await;
}

/// Atlas Local: the hybrid search, `$rankFusion` and `$scoreFusion` of the
/// `$vectorSearch` and a `$search` over `desc` (an Atlas Search index that
/// maps it as a string), in its own database `dbine_e2e_vsearch_hybrid`.
#[tokio::test]
#[ignore]
async fn atlas_hybrid_search() {
    let Some(mut c) = cfg("DBINE_TEST_ATLAS_URL", "mongodb") else {
        return;
    };
    c.database = "dbine_e2e_vsearch_hybrid".into();
    let d = driver("mongodb");
    drop_db(&*d, &c).await;
    let body = async {
        let mut s = d.connect(&c, None).await.expect("connect");
        let version = s.server_version().await.unwrap();
        eprintln!("server: {version}");
        let t = "items";
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").insertMany([{{ _id: 1, cat: \"a\", desc: \"red running shoes\", emb: [1, 0, 0] }}, {{ _id: 2, cat: \"b\", desc: \"blue winter jacket\", emb: [0, 1, 0] }}, {{ _id: 3, cat: \"a\", desc: \"green garden hose\", emb: [0.9, 0.1, 0] }}, {{ _id: 4, cat: \"a\", desc: \"red jacket\", emb: [0, 0, 1] }}])"),
        )
        .await;
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").createSearchIndex({{ name: \"vix\", type: \"vectorSearch\", definition: {{ fields: [{{ type: \"vector\", path: \"emb\", numDimensions: 3, similarity: \"cosine\" }}, {{ type: \"filter\", path: \"cat\" }}] }} }})"),
        )
        .await;
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").createSearchIndex({{ name: \"text\", definition: {{ mappings: {{ dynamic: false, fields: {{ desc: {{ type: \"string\" }} }} }} }} }})"),
        )
        .await;
        ready(&mut s, t, "vix").await;
        ready(&mut s, t, "text").await;
        // Read as the grid does: notes both kinds of index.
        browse(&mut s, t).await;
        let hybrid = |fusion: Fusion, alpha: Option<f64>| {
            let mut r = near(4);
            r.keywords = Some("jacket".into());
            r.keywords_column = Some("desc".into());
            r.fusion = Some(fusion);
            r.alpha = alpha;
            r.server_version = Some(version.clone());
            r
        };
        // mongot indexes the documents after the indexes are queryable.
        let mut got = Vec::new();
        for _ in 0..180 {
            got = found(&mut s, &*d, &coll(t), &hybrid(Fusion::Rrf, None)).await;
            if got.len() == 4 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        // The two "jacket"s are in both rankings: they come first.
        let mut first: Vec<i64> = ids(&got)[..2].to_vec();
        first.sort();
        assert_eq!(first, [2, 4], "{got:?}");
        assert_eq!(ids(&got)[2..], [1, 3], "{got:?}");
        // The filter, on both sides.
        let mut r = hybrid(Fusion::Rrf, None);
        r.filters = only("cat", "a");
        assert_eq!(ids(&found(&mut s, &*d, &coll(t), &r).await), [4, 1, 3]);
        // $scoreFusion: alpha 1 is the vector ranking, 0 the keywords'
        // (min-max scaled: the lowest of each list scores 0).
        let got = found(&mut s, &*d, &coll(t), &hybrid(Fusion::Weighted, Some(1.0))).await;
        assert_eq!(ids(&got)[..2], [1, 3], "{got:?}");
        let got = found(&mut s, &*d, &coll(t), &hybrid(Fusion::Weighted, Some(0.0))).await;
        assert_eq!(ids(&got)[0], 4, "{got:?}");
        assert!(got[0].1 > got[1].1, "{got:?}");
        let got = found(&mut s, &*d, &coll(t), &hybrid(Fusion::Weighted, Some(0.5))).await;
        assert_eq!(got.len(), 4, "{got:?}");
        // A field no Atlas Search index maps as text.
        let mut r = hybrid(Fusion::Rrf, None);
        r.keywords_column = Some("cat".into());
        let e = d.vector_search(&coll(t), &r).unwrap_err().to_string();
        assert!(e.contains("«cat»") && e.contains("«text»"), "{e}");
    };
    guarded(body, drop_db(&*d, &c)).await;
}

/// FerretDB 2: `cosmosSearch` with COS (a similarity) and L2 (a distance),
/// and a filter on a field with an ordinary index.
#[tokio::test]
#[ignore]
async fn ferretdb_search() {
    let Some(c) = cfg("DBINE_TEST_FERRETDB_URL", "ferretdb") else {
        return;
    };
    let d = driver("ferretdb");
    drop_db(&*d, &c).await;
    let body = async {
        let mut s = d.connect(&c, None).await.expect("connect");
        let t = "items";
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").insertMany({DOCS})"),
        )
        .await;
        let index = |sim: &str| {
            format!("db.runCommand({{ createIndexes: \"{t}\", indexes: [{{ name: \"vix\", key: {{ emb: \"cosmosSearch\" }}, cosmosSearchOptions: {{ kind: \"vector-hnsw\", similarity: \"{sim}\", dimensions: 3 }} }}] }})")
        };
        run(&mut s, &index("COS")).await;
        browse(&mut s, t).await;
        let got = found(&mut s, &*d, &coll(t), &near(2)).await;
        assert_eq!(ids(&got), [1, 3]);
        assert!((got[0].1 - 1.0).abs() < 1e-6, "{got:?}");
        let mut r = near(3);
        r.threshold = Some(0.999);
        assert_eq!(ids(&found(&mut s, &*d, &coll(t), &r).await), [1]);
        // The filter needs an index on its field: the server says so.
        let mut r = near(3);
        r.filters = only("cat", "b");
        let script = d.vector_search(&coll(t), &r).unwrap();
        let mut out = QueryOutcome::default();
        let failed = s.execute(&script.text, 100, &mut out).await.is_err() || out.error.is_some();
        assert!(failed, "{:?}", out.results);
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").createIndex({{ cat: 1 }})"),
        )
        .await;
        assert_eq!(ids(&found(&mut s, &*d, &coll(t), &r).await), [2]);

        // L2: the score is the distance.
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").dropIndex(\"vix\")"),
        )
        .await;
        run(&mut s, &index("L2")).await;
        browse(&mut s, t).await;
        let script = d.vector_search(&coll(t), &near(2)).unwrap();
        assert!(!script.higher_is_closer);
        let got = found(&mut s, &*d, &coll(t), &near(2)).await;
        assert_eq!(ids(&got), [1, 3]);
        assert!(got[0].1.abs() < 1e-6, "{got:?}");
        let mut r = near(3);
        r.threshold = Some(0.2);
        assert_eq!(ids(&found(&mut s, &*d, &coll(t), &r).await), [1, 3]);
    };
    guarded(body, drop_db(&*d, &c)).await;
}

/// MongoDB without mongot has no search indexes: the search says there is
/// no vector index to search, and DocumentDB's query (with its computed
/// score) is checked as MongoDB runs the score part.
#[tokio::test]
#[ignore]
async fn mongodb_without_search() {
    let Some(c) = cfg("DBINE_TEST_MONGODB_URL", "mongodb") else {
        return;
    };
    let d = driver("mongodb");
    drop_db(&*d, &c).await;
    let body = async {
        let mut s = d.connect(&c, None).await.expect("connect");
        let t = "items_plain";
        run(
            &mut s,
            &format!("db.getCollection(\"{t}\").insertMany({DOCS})"),
        )
        .await;
        browse(&mut s, t).await;
        let e = d.vector_search(&coll(t), &near(2)).unwrap_err().to_string();
        assert!(e.contains("«items_plain»"), "{e}");
        // DocumentDB's score stage, run here over every document.
        let docdb = driver("documentdb");
        for (m, best) in [("cosine", 1.0), ("l2", 0.0), ("ip", 1.0)] {
            let mut r = near(3);
            r.metric = Some(m.into());
            let script = docdb.vector_search(&coll(t), &r).unwrap();
            let stage = script
                .text
                .lines()
                .find(|l| l.contains("$addFields"))
                .unwrap()
                .trim()
                .trim_end_matches(',');
            let sort = if script.higher_is_closer { -1 } else { 1 };
            let out = run(
                &mut s,
                &format!("db.getCollection(\"{t}\").aggregate([{stage}, {{ $sort: {{ _score: {sort} }} }}])"),
            )
            .await;
            let r = &out.results[0];
            let at = |n: &str| r.columns.iter().position(|c| c.name == n).unwrap();
            let (id, score) = (at("_id"), at("_score"));
            let order: Vec<i64> = r.rows.iter().map(|row| row[id].as_i64().unwrap()).collect();
            assert_eq!(order, [1, 3, 2], "{m}");
            assert!(
                (r.rows[0][score].as_f64().unwrap() - best).abs() < 1e-9,
                "{m}"
            );
        }
    };
    guarded(body, drop_db(&*d, &c)).await;
}
