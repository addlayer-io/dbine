//! The vector search's requests (`Driver::vector_search`) against a real
//! SolrCloud, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_SOLRCLOUD_URL=http://localhost:25523 \
//!   cargo test -p dbine-driver-solr --test vector_search -- --ignored --nocapture
//! ```
//!
//! The test makes the collection `dbine_e2e_vsearch` (its own copy of
//! `_default`, so the schema changes stay in it) with a float and a `BYTE`
//! vector field and three documents (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`),
//! runs the requests the driver writes through the session as the app
//! does, and checks the order, the score column, a filter (applied while
//! searching: one result asked, the one that passes it found) and a
//! threshold. The request is the same on a standalone server, where cores
//! share their configset's schema (see `vectors.rs`), so it isn't run
//! there. The collection is dropped first and at the end, also when a
//! check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};

const COLL: &str = "dbine_e2e_vsearch";

fn config(url: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: "solr".into(),
        host: url.into(),
        ..Default::default()
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}\n{e}"));
    if let Some(e) = out.error.take() {
        panic!("{text}\n{e}");
    }
    out
}

async fn drop_collection(s: &mut Box<dyn Session>) {
    let mut out = QueryOutcome::default();
    let _ = s
        .execute(&format!("DELETE /solr/{COLL}?if_exists=true"), 1, &mut out)
        .await;
}

/// Drops the collection when the test ends, whether it passed or failed
/// partway (in a thread of its own: the test's runtime may be unwinding).
struct Guard(String);

impl Drop for Guard {
    fn drop(&mut self) {
        let url = self.0.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let d = dbine_driver_solr::drivers().remove(0);
                if let Ok(mut s) = d.connect(&config(&url), None).await {
                    drop_collection(&mut s).await;
                }
            });
        })
        .join();
    }
}

fn target() -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: COLL.into(),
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

fn only_b() -> Vec<ColumnFilter> {
    vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }]
}

/// The `id`s and scores of a search's result, in order. The request
/// carries the session's version, as the app sends it.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(String, f64)> {
    let mut req = req.clone();
    req.server_version = Some(s.server_version().await.unwrap());
    let script = d.vector_search(&target(), &req).unwrap();
    eprintln!("{}", script.text);
    assert_eq!(script.score_column, "score");
    assert!(script.higher_is_closer);
    let out = run(s, &script.text).await;
    let Some(r) = out.results.iter().find(|r| !r.columns.is_empty()) else {
        return Vec::new();
    };
    let at = |name: &str| {
        r.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or_else(|| panic!("no column {name}"))
    };
    let (id, score) = (at("id"), at(&script.score_column));
    let got: Vec<(String, f64)> = r
        .rows
        .iter()
        .map(|row| {
            let n = match &row[score] {
                Value::Number(n) => n.as_f64().unwrap(),
                Value::String(t) => t.parse().unwrap(),
                o => panic!("{o}"),
            };
            (row[id].as_str().unwrap().to_string(), n)
        })
        .collect();
    for w in got.windows(2) {
        assert!(w[0].1 >= w[1].1, "{got:?}");
    }
    got
}

async fn ids(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<String> {
    found(s, d, req).await.into_iter().map(|r| r.0).collect()
}

#[tokio::test]
#[ignore]
async fn solrcloud_search() {
    let Ok(url) = std::env::var("DBINE_TEST_SOLRCLOUD_URL") else {
        eprintln!("DBINE_TEST_SOLRCLOUD_URL not set; skipping");
        return;
    };
    let d = dbine_driver_solr::drivers().remove(0);
    let mut s = d.connect(&config(&url), None).await.expect("connect");
    eprintln!("{}", s.server_version().await.unwrap());
    drop_collection(&mut s).await;
    let _guard = Guard(url.clone());
    run(&mut s, &format!("PUT /solr/{COLL}")).await;
    run(
        &mut s,
        &format!(
            r#"POST /solr/{COLL}/schema
{{"add-field-type": [
  {{"name": "dbine_e2e_vsearch_f", "class": "solr.DenseVectorField", "vectorDimension": 3, "similarityFunction": "cosine"}},
  {{"name": "dbine_e2e_vsearch_b", "class": "solr.DenseVectorField", "vectorDimension": 3, "vectorEncoding": "BYTE", "similarityFunction": "cosine"}}
], "add-field": [
  {{"name": "v", "type": "dbine_e2e_vsearch_f", "indexed": true, "stored": true}},
  {{"name": "b", "type": "dbine_e2e_vsearch_b", "indexed": true, "stored": true}},
  {{"name": "cat", "type": "string", "indexed": true, "stored": true}}
]}}"#
        ),
    )
    .await;
    run(
        &mut s,
        &format!(
            r#"POST /solr/{COLL}/update?commit=true
[{{"id": "1", "cat": "a", "v": [1, 0, 0], "b": [1, 0, 0]}},
 {{"id": "2", "cat": "b", "v": [0, 1, 0], "b": [0, 1, 0]}},
 {{"id": "3", "cat": "a", "v": [0.9, 0.1, 0], "b": [9, 1, 0]}}]"#
        ),
    )
    .await;
    let d = &*d;
    assert_eq!(ids(&mut s, d, &near(2)).await, ["1", "3"]);
    // Cosine's score is (1 + cos) / 2: 1 for the same direction.
    let got = found(&mut s, d, &near(1)).await;
    assert!((got[0].1 - 1.0).abs() < 1e-4, "{got:?}");
    // One result asked with a filter: the nearest that passes it.
    let mut r = near(1);
    r.filters = only_b();
    assert_eq!(ids(&mut s, d, &r).await, ["2"]);
    // A threshold: every document that close, the best k of them.
    let mut r = near(3);
    r.threshold = Some(0.999);
    assert_eq!(ids(&mut s, d, &r).await, ["1"]);
    let mut r = near(1);
    r.threshold = Some(0.4);
    r.filters = only_b();
    assert_eq!(ids(&mut s, d, &r).await, ["2"]);
    // BYTE vectors take integers.
    let mut r = near(2);
    r.column = "b".into();
    assert_eq!(ids(&mut s, d, &r).await, ["1", "3"]);
}
