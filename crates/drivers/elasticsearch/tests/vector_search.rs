//! The vector search's requests (`Driver::vector_search`) against real
//! servers, ignored by default and skipped without their URL:
//!
//! ```sh
//! DBINE_TEST_ELASTICSEARCH_URL=http://localhost:25520 \
//! DBINE_TEST_ELASTICSEARCH9_URL=http://localhost:25525 \
//! DBINE_TEST_ELASTICSEARCH7_URL=http://localhost:25526 \
//! DBINE_TEST_OPENSEARCH_URL=http://localhost:25521 \
//! DBINE_TEST_OPENDISTRO_URL=http://localhost:25524 \
//!   cargo test -p dbine-driver-elasticsearch --test vector_search -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Each one makes the index `dbine_e2e_vsearch` with three documents
//! (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`, and a 16-bit vector each), runs
//! the requests the driver writes through the session as the app does,
//! and checks the order, the score column, a filter (applied while
//! searching: one result asked, the one that passes it found), a
//! threshold, the hybrid searches and a bit vector given one 0 / 1 per
//! dimension. Each request carries the session's version, as the app
//! sends it: OpenSearch before 2.19 refuses RRF up front, Elasticsearch 7
//! (7.3+) gets the exact `script_score` search, 9.2+ the vectors in the
//! hits. On an 8.x server the requests written for 7.17 and 8.0–8.3 (and
//! 8.8–8.13's `rank`, with a trial license) run too. The index is dropped
//! first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, Fusion, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const INDEX: &str = "dbine_e2e_vsearch";

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_elasticsearch::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

fn config(id: &str, url: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: id.into(),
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

async fn drop_index(s: &mut Box<dyn Session>) {
    let mut out = QueryOutcome::default();
    let _ = s
        .execute(
            &format!("DELETE /{INDEX}?ignore_unavailable=true"),
            1,
            &mut out,
        )
        .await;
}

/// Drops the index when the test ends, whether it passed or failed partway
/// (in a thread of its own: the test's runtime may be unwinding).
struct Guard {
    id: &'static str,
    url: String,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let (id, url) = (self.id, self.url.clone());
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                if let Ok(mut s) = driver(id).connect(&config(id, &url), None).await {
                    drop_index(&mut s).await;
                }
            });
        })
        .join();
    }
}

fn target() -> ObjectRef {
    ObjectRef {
        kind: "index".into(),
        schema: None,
        name: INDEX.into(),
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

/// The result of running a search's request, or its error (the driver's
/// refusal or the server's). The request carries the session's version, as
/// the app sends it, unless it names one.
async fn try_found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    req: &VectorSearch,
) -> Result<Vec<(String, f64)>, String> {
    let mut req = req.clone();
    if req.server_version.is_none() {
        req.server_version = Some(s.server_version().await.unwrap());
    }
    let script = d
        .vector_search(&target(), &req)
        .map_err(|e| e.to_string())?;
    eprintln!("{}", script.text);
    assert_eq!(script.score_column, "_score");
    assert!(script.higher_is_closer);
    let mut out = QueryOutcome::default();
    if let Err(e) = s.execute(&script.text, 100, &mut out).await {
        return Err(e.to_string());
    }
    if let Some(e) = out.error.take() {
        return Err(e.to_string());
    }
    let Some(r) = out.results.iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let at = |name: &str| {
        r.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or_else(|| panic!("no column {name}"))
    };
    let (id, score) = (at("_id"), at(&script.score_column));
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
    Ok(got)
}

async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<String> {
    try_found(s, d, req)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .map(|r| r.0)
        .collect()
}

/// Each document's 16 bits: its own id's bit set, and the last one.
fn bits(id: usize) -> Vec<f64> {
    (0..16)
        .map(|i| if i == id || i == 15 { 1.0 } else { 0.0 })
        .collect()
}

fn packed(id: usize) -> String {
    let b = bits(id);
    let bytes: Vec<String> = b
        .chunks(8)
        .map(|c| {
            let byte = c.iter().fold(0u8, |acc, bit| (acc << 1) | (*bit as u8));
            (byte as i8).to_string()
        })
        .collect();
    format!("[{}]", bytes.join(","))
}

/// The documents, `_bulk` with a refresh.
fn bulk(bits_packed: bool) -> String {
    let rows = [
        (1, "a", "red shoes", "[1,0,0]"),
        (2, "b", "blue shoes", "[0,1,0]"),
        (3, "a", "green hat", "[0.9,0.1,0]"),
    ];
    let mut text = format!("POST /{INDEX}/_bulk?refresh=true\n");
    for (id, cat, title, v) in rows {
        let bits = if bits_packed {
            format!(",\"bits\":{}", packed(id))
        } else {
            String::new()
        };
        text.push_str(&format!(
            "{{\"index\":{{\"_id\":\"{id}\"}}}}\n{{\"cat\":\"{cat}\",\"title\":\"{title}\",\"v\":{v}{bits}}}\n"
        ));
    }
    text
}

/// What every flavor passes: nearest first, a filter applied while
/// searching and a threshold of the score.
async fn common_checks(s: &mut Box<dyn Session>, d: &dyn Driver) {
    assert_eq!(found(s, d, &near(2)).await, ["1", "3"]);
    // Cosine's score is (1 + cos) / 2: 1 for the same direction.
    let got = try_found(s, d, &near(1)).await.unwrap();
    assert!((got[0].1 - 1.0).abs() < 1e-4, "{got:?}");
    let mut r = near(3);
    r.threshold = Some(0.999);
    assert_eq!(found(s, d, &r).await, ["1"]);
}

/// One result asked with a filter: the nearest document that passes it,
/// so the filter applies while searching, not to the nearest one.
async fn filter_checks(s: &mut Box<dyn Session>, d: &dyn Driver) {
    let mut r = near(1);
    r.filters = only_b();
    assert_eq!(found(s, d, &r).await, ["2"]);
}

/// The weighted hybrid search: all on the vector gives its order; all on
/// the keywords puts the documents that have them first.
async fn weighted_checks(s: &mut Box<dyn Session>, d: &dyn Driver) {
    let mut r = near(3);
    r.keywords = Some("shoes".into());
    r.fusion = Some(Fusion::Weighted);
    r.alpha = Some(1.0);
    assert_eq!(found(s, d, &r).await, ["1", "3", "2"]);
    r.alpha = Some(0.0);
    let mut top: Vec<String> = found(s, d, &r).await.into_iter().take(2).collect();
    top.sort();
    assert_eq!(top, ["1", "2"]);
    // With the filter on both sides.
    r.alpha = Some(0.5);
    r.filters = only_b();
    assert_eq!(found(s, d, &r).await, ["2"]);
}

#[tokio::test]
#[ignore]
async fn elasticsearch_search() {
    let Ok(url) = std::env::var("DBINE_TEST_ELASTICSEARCH_URL") else {
        eprintln!("DBINE_TEST_ELASTICSEARCH_URL not set; skipping");
        return;
    };
    elasticsearch(&url).await;
}

#[tokio::test]
#[ignore]
async fn elasticsearch9_search() {
    let Ok(url) = std::env::var("DBINE_TEST_ELASTICSEARCH9_URL") else {
        eprintln!("DBINE_TEST_ELASTICSEARCH9_URL not set; skipping");
        return;
    };
    elasticsearch(&url).await;
}

async fn elasticsearch(url: &str) {
    let d = driver("elasticsearch");
    let mut s = d
        .connect(&config("elasticsearch", url), None)
        .await
        .expect("connect");
    drop_index(&mut s).await;
    let _guard = Guard {
        id: "elasticsearch",
        url: url.to_string(),
    };
    run(
        &mut s,
        &format!(
            r#"PUT /{INDEX}
{{"mappings":{{"properties":{{"v":{{"type":"dense_vector","dims":3,"index":true,"similarity":"cosine"}},"bits":{{"type":"dense_vector","dims":16,"element_type":"bit","index":true,"similarity":"l2_norm"}},"cat":{{"type":"keyword"}},"title":{{"type":"text"}}}}}}}}"#
        ),
    )
    .await;
    run(&mut s, &bulk(true)).await;
    common_checks(&mut s, &*d).await;
    filter_checks(&mut s, &*d).await;
    weighted_checks(&mut s, &*d).await;
    // By rank: an Enterprise or trial license; a basic one refuses it.
    let license = run(&mut s, "GET /_license").await;
    let basic = format!("{:?}", license.results).contains("basic");
    let mut r = near(3);
    r.keywords = Some("shoes".into());
    r.fusion = Some(Fusion::Rrf);
    match try_found(&mut s, &*d, &r).await {
        Ok(got) => {
            assert!(!basic, "{got:?}");
            let ids: Vec<&str> = got.iter().map(|g| g.0.as_str()).collect();
            // In both rankings near the top: first.
            assert_eq!(ids[0], "1", "{got:?}");
            r.filters = only_b();
            assert_eq!(found(&mut s, &*d, &r).await, ["2"]);
        }
        Err(e) => {
            assert!(basic, "{e}");
            assert!(e.contains("license"), "{e}");
            eprintln!("RRF refused on a basic license, as expected: {e}");
        }
    }
    // A bit vector one 0 / 1 per dimension, as the grid shows it: packed
    // by the session from the mapping.
    let mut r = near(1);
    r.column = "bits".into();
    r.query = VectorQuery::Dense { values: bits(2) };
    assert_eq!(found(&mut s, &*d, &r).await, ["2"]);
    // The hits carry the vectors, also on 9.2+ (which leaves them out of
    // `_source` unless asked): a hit can be searched from in turn.
    let hit = first_hit(&mut s, &*d, &near(1)).await;
    assert_eq!(
        hit.get("v").and_then(Value::as_str),
        Some("[1,0,0]"),
        "{hit:?}"
    );
    older_forms(&mut s, &*d, !basic).await;
}

/// The first hit of a search, by column name.
async fn first_hit(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    req: &VectorSearch,
) -> serde_json::Map<String, Value> {
    let mut req = req.clone();
    req.server_version = Some(s.server_version().await.unwrap());
    let script = d.vector_search(&target(), &req).unwrap();
    let out = run(s, &script.text).await;
    let r = out.results.iter().find(|r| !r.columns.is_empty()).unwrap();
    r.columns
        .iter()
        .zip(&r.rows[0])
        .map(|(c, v)| (c.name.clone(), v.clone()))
        .collect()
}

/// The requests of older servers (7.x's exact search, 8.0–8.3's k-NN
/// search API, 8.8–8.13's `rank`), which 8.x servers take too: written for
/// the older version, run on this one. `rrf`: the license allows RRF.
async fn older_forms(s: &mut Box<dyn Session>, d: &dyn Driver, rrf: bool) {
    let version = s.server_version().await.unwrap();
    if dbine_driver::functions::version_at_least(&version, "9.0") {
        // 9 dropped the k-NN search API and the search's `rank`.
        return;
    }
    let at = |v: &str, mut r: VectorSearch| {
        r.server_version = Some(v.into());
        r
    };
    // (7.3–7.5's `doc['f']` argument isn't one: 8.x takes the name only.)
    for v in ["Elasticsearch 7.17.0", "Elasticsearch 8.3.3"] {
        eprintln!("-- as {v}");
        // The exact search scores as the k-NN search: the same order, the
        // same scores.
        let mut r = at(v, near(3));
        r.threshold = Some(0.9);
        let exact = try_found(s, d, &r).await.unwrap();
        let mut r = near(3);
        r.threshold = Some(0.9);
        let knn = try_found(s, d, &r).await.unwrap();
        assert_eq!(exact.len(), 2, "{exact:?}");
        for (a, b) in exact.iter().zip(&knn) {
            assert_eq!(a.0, b.0);
            assert!((a.1 - b.1).abs() < 1e-4, "{exact:?} {knn:?}");
        }
        let mut r = at(v, near(1));
        r.filters = only_b();
        assert_eq!(found(s, d, &r).await, ["2"]);
        // Keywords, weighted.
        let mut r = at(v, near(3));
        r.keywords = Some("shoes".into());
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(1.0);
        assert_eq!(found(s, d, &r).await, ["1", "3", "2"]);
        r.alpha = Some(0.0);
        let mut top: Vec<String> = found(s, d, &r).await.into_iter().take(2).collect();
        top.sort();
        assert_eq!(top, ["1", "2"]);
        r.alpha = Some(0.5);
        r.filters = only_b();
        assert_eq!(found(s, d, &r).await, ["2"]);
    }
    // 8.0–8.3's k-NN search API, with a filter from 8.2.
    let r = at("Elasticsearch 8.3.3", near(2));
    assert!(d
        .vector_search(&target(), &r)
        .unwrap()
        .text
        .starts_with("GET /dbine_e2e_vsearch/_knn_search"));
    assert_eq!(found(s, d, &r).await, ["1", "3"]);
    let mut r = at("Elasticsearch 8.2.0", near(1));
    r.filters = only_b();
    assert_eq!(found(s, d, &r).await, ["2"]);
    // 8.8–8.13's `rank: {rrf}`.
    if rrf {
        let mut r = at("Elasticsearch 8.11.4", near(3));
        r.keywords = Some("shoes".into());
        r.fusion = Some(Fusion::Rrf);
        assert!(d
            .vector_search(&target(), &r)
            .unwrap()
            .text
            .contains("\"rank\""));
        assert_eq!(found(s, d, &r).await[0], "1");
        r.filters = only_b();
        assert_eq!(found(s, d, &r).await, ["2"]);
    }
}

/// A real Elasticsearch 7 (7.3+): the exact search, with the filters, a
/// threshold and weighted keywords; no fusion by rank before 8.8.
#[tokio::test]
#[ignore]
async fn elasticsearch7_search() {
    let Ok(url) = std::env::var("DBINE_TEST_ELASTICSEARCH7_URL") else {
        eprintln!("DBINE_TEST_ELASTICSEARCH7_URL not set; skipping");
        return;
    };
    let d = driver("elasticsearch");
    let mut s = d
        .connect(&config("elasticsearch", &url), None)
        .await
        .expect("connect");
    eprintln!("{}", s.server_version().await.unwrap());
    drop_index(&mut s).await;
    let _guard = Guard {
        id: "elasticsearch",
        url: url.clone(),
    };
    // Elasticsearch 7's dense_vector: no index, no similarity.
    run(
        &mut s,
        &format!(
            r#"PUT /{INDEX}
{{"mappings":{{"properties":{{"v":{{"type":"dense_vector","dims":3}},"cat":{{"type":"keyword"}},"title":{{"type":"text"}}}}}}}}"#
        ),
    )
    .await;
    run(&mut s, &bulk(false)).await;
    // A document without the vector is left out, not an error.
    run(
        &mut s,
        &format!("PUT /{INDEX}/_doc/4?refresh=true\n{{\"cat\":\"b\",\"title\":\"no vector\"}}"),
    )
    .await;
    let script = {
        let mut r = near(2);
        r.server_version = Some(s.server_version().await.unwrap());
        d.vector_search(&target(), &r).unwrap().text
    };
    assert!(script.contains("\"script_score\""), "{script}");
    common_checks(&mut s, &*d).await;
    filter_checks(&mut s, &*d).await;
    weighted_checks(&mut s, &*d).await;
    let mut r = near(3);
    r.keywords = Some("shoes".into());
    r.fusion = Some(Fusion::Rrf);
    let e = try_found(&mut s, &*d, &r).await.unwrap_err();
    assert!(e.contains("Elasticsearch 8.8 o posterior"), "{e}");
}

#[tokio::test]
#[ignore]
async fn opensearch_search() {
    let Ok(url) = std::env::var("DBINE_TEST_OPENSEARCH_URL") else {
        eprintln!("DBINE_TEST_OPENSEARCH_URL not set; skipping");
        return;
    };
    let d = driver("opensearch");
    let mut s = d
        .connect(&config("opensearch", &url), None)
        .await
        .expect("connect");
    drop_index(&mut s).await;
    let _guard = Guard {
        id: "opensearch",
        url: url.clone(),
    };
    // Lucene: filters while searching on every 2.x and 3.x (Faiss from
    // 2.9; NMSLIB refuses filters).
    run(
        &mut s,
        &format!(
            r#"PUT /{INDEX}
{{"settings":{{"index.knn":true}},"mappings":{{"properties":{{"v":{{"type":"knn_vector","dimension":3,"method":{{"name":"hnsw","space_type":"cosinesimil","engine":"lucene"}}}},"bits":{{"type":"knn_vector","dimension":16,"data_type":"binary","method":{{"name":"hnsw","space_type":"hamming","engine":"faiss"}}}},"cat":{{"type":"keyword"}},"title":{{"type":"text"}}}}}}}}"#
        ),
    )
    .await;
    run(&mut s, &bulk(true)).await;
    common_checks(&mut s, &*d).await;
    filter_checks(&mut s, &*d).await;
    weighted_checks(&mut s, &*d).await;
    // By rank: OpenSearch 2.19+; the driver refuses it on older servers,
    // saying so.
    let version = s.server_version().await.unwrap();
    eprintln!("{version}");
    let mut r = near(3);
    r.keywords = Some("shoes".into());
    r.fusion = Some(Fusion::Rrf);
    let before_2_19 = !dbine_driver::functions::version_at_least(&version, "2.19");
    match try_found(&mut s, &*d, &r).await {
        Ok(got) => {
            assert!(!before_2_19, "{version}: {got:?}");
            assert_eq!(got[0].0, "1", "{got:?}");
            r.filters = only_b();
            assert_eq!(found(&mut s, &*d, &r).await, ["2"]);
        }
        Err(e) => {
            assert!(before_2_19, "{version}: {e}");
            assert!(e.contains("OpenSearch 2.19 o posterior"), "{e}");
            eprintln!("RRF refused before OpenSearch 2.19, as expected: {e}");
        }
    }
    let mut r = near(1);
    r.column = "bits".into();
    r.query = VectorQuery::Dense { values: bits(2) };
    assert_eq!(found(&mut s, &*d, &r).await, ["2"]);
}

#[tokio::test]
#[ignore]
async fn opendistro_search() {
    let Ok(url) = std::env::var("DBINE_TEST_OPENDISTRO_URL") else {
        eprintln!("DBINE_TEST_OPENDISTRO_URL not set; skipping");
        return;
    };
    let d = driver("opendistro");
    let mut s = d
        .connect(&config("opendistro", &url), None)
        .await
        .expect("connect");
    drop_index(&mut s).await;
    let _guard = Guard {
        id: "opendistro",
        url: url.clone(),
    };
    run(
        &mut s,
        &format!(
            r#"PUT /{INDEX}
{{"settings":{{"index.knn":true,"index.knn.space_type":"cosinesimil"}},"mappings":{{"properties":{{"v":{{"type":"knn_vector","dimension":3}},"cat":{{"type":"keyword"}},"title":{{"type":"text"}}}}}}}}"#
        ),
    )
    .await;
    run(&mut s, &bulk(false)).await;
    assert_eq!(found(&mut s, &*d, &near(2)).await, ["1", "3"]);
    // Open Distro's cosine score is 1 / (2 - cos): 1 for the same direction.
    let got = try_found(&mut s, &*d, &near(1)).await.unwrap();
    assert!((got[0].1 - 1.0).abs() < 1e-4, "{got:?}");
    let mut r = near(3);
    r.threshold = Some(0.999);
    assert_eq!(found(&mut s, &*d, &r).await, ["1"]);
}
