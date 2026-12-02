//! The vector search's requests (`Driver::vector_search`) against a real
//! Milvus, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_MILVUS_URL=http://127.0.0.1:25065 \
//!   cargo test -p dbine-driver-milvus --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes `dbine_e2e_vsearch`: three entities near `[1,0,0]`, `[0,1,0]`
//! and `[0.9,0.1,0]` in a COSINE field and an L2 one, a sparse field and a
//! BM25 function's field over a text, then searches each and checks the
//! order, the distance column and its direction, a filter, the radius and a
//! hybrid search (the vector with BM25 keywords, by rank and weighted).
//! It's dropped first and at the end, also when a check fails.

mod support;

use dbine_driver::{ColumnFilter, Driver, FilterOp, Fusion, VectorQuery, VectorSearch};
use dbine_driver::{QueryOutcome, Session};
use serde_json::{json, Value};
use std::sync::Arc;
use support::*;

const NAME: &str = "dbine_e2e_vsearch";

fn driver() -> Arc<dyn Driver> {
    dbine_driver_milvus::drivers().remove(0)
}

fn near(column: &str, metric: Option<&str>, k: u32) -> VectorSearch {
    VectorSearch {
        column: column.into(),
        query: VectorQuery::Dense {
            values: vec![1.0, 0.0, 0.0],
        },
        k,
        metric: metric.map(Into::into),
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

async fn ok(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = run(s, text).await.unwrap_or_else(|e| panic!("{text}: {e}"));
    if let Some(e) = out.error.take() {
        panic!("{text}: {e}");
    }
    out
}

/// The ids and distances of a search's result, in order, checked against
/// the script's direction.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(i64, f64)> {
    let script = d.vector_search(&object("collection", NAME), req).unwrap();
    eprintln!("{}", script.text);
    let out = ok(s, &script.text).await;
    let r = out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())
        .expect("a result");
    let at = |n: &str| {
        r.columns
            .iter()
            .position(|c| c.name == n)
            .unwrap_or_else(|| panic!("no column {n}"))
    };
    let (id, score) = (at("id"), at(&script.score_column));
    let num = |v: &Value| match v {
        Value::Number(n) => n.as_f64().unwrap(),
        Value::String(t) => t.parse().unwrap(),
        o => panic!("{o}"),
    };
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

/// A hybrid search near `[1,0,0]` in `emb` for `words` in the BM25 field.
fn hybrid(words: &str, fusion: Fusion, version: &str) -> VectorSearch {
    let mut r = near("emb", Some("cosine"), 3);
    r.keywords = Some(words.into());
    r.fusion = Some(fusion);
    r.keywords_column = Some("bm".into());
    r.columns = vec!["id".into(), "emb".into(), "bm".into()];
    r.column_types = vec![
        "Int64".into(),
        "FloatVector(3)".into(),
        "SparseFloatVector".into(),
    ];
    r.server_version = Some(version.into());
    r
}

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

const FIELDS: &str = r#"[
  {"fieldName":"id","dataType":"Int64","isPrimary":true},
  {"fieldName":"cat","dataType":"VarChar","elementTypeParams":{"max_length":20}},
  {"fieldName":"body","dataType":"VarChar","elementTypeParams":{"max_length":200,"enable_analyzer":true}},
  {"fieldName":"emb","dataType":"FloatVector","elementTypeParams":{"dim":3}},
  {"fieldName":"l2","dataType":"FloatVector","elementTypeParams":{"dim":3}},
  {"fieldName":"sp","dataType":"SparseFloatVector"},
  {"fieldName":"bm","dataType":"SparseFloatVector"}
]"#;

const FUNCTIONS: &str = r#"[
  {"name":"body_bm25","type":"BM25","inputFieldNames":["body"],"outputFieldNames":["bm"]}
]"#;

const INDEXES: &str = r#"[
  {"fieldName":"emb","indexName":"emb","metricType":"COSINE","indexType":"HNSW","params":{"M":16,"efConstruction":64}},
  {"fieldName":"l2","indexName":"l2","metricType":"L2","indexType":"FLAT"},
  {"fieldName":"sp","indexName":"sp","metricType":"IP","indexType":"SPARSE_INVERTED_INDEX"},
  {"fieldName":"bm","indexName":"bm","metricType":"BM25","indexType":"SPARSE_INVERTED_INDEX"}
]"#;

const ROWS: &str = r#"[
  {"id":1,"cat":"a","body":"red shoes","emb":[1,0,0],"l2":[1,0,0],"sp":{"1":1}},
  {"id":2,"cat":"b","body":"blue hat","emb":[0,1,0],"l2":[0,1,0],"sp":{"2":1}},
  {"id":3,"cat":"a","body":"red hat","emb":[0.9,0.1,0],"l2":[0.9,0.1,0],"sp":{"3":1}}
]"#;

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn milvus_search() {
    let Some(url) = url() else { return };
    drop_all(&url, None, &[NAME], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        let version = s.server_version().await.unwrap();
        eprintln!("{version}");
        ok(
            &mut s,
            &format!(
                r#"POST /v2/vectordb/collections/create
{{"collectionName":"{NAME}","schema":{{"autoID":false,"fields":{FIELDS},"functions":{FUNCTIONS}}},"indexParams":{INDEXES}}}

POST /v2/vectordb/entities/insert
{{"collectionName":"{NAME}","data":{ROWS}}}"#
            ),
        )
        .await;
        let d = driver();
        // COSINE, with the index's metric and without one.
        for m in [Some("cosine"), None] {
            let got = found(&mut s, &*d, &near("emb", m, 2)).await;
            assert_eq!(ids(&got), [1, 3], "{m:?}");
            assert!((got[0].1 - 1.0).abs() < 1e-5, "{got:?}");
        }
        let mut r = near("emb", Some("cosine"), 3);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [2]);
        // The radius: a similarity above 0.999.
        let mut r = near("emb", Some("cosine"), 3);
        r.threshold = Some(0.999);
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1]);
        // L2: a distance (squared), lower is closer; the radius its largest.
        let got = found(&mut s, &*d, &near("l2", Some("l2"), 3)).await;
        assert_eq!(ids(&got), [1, 3, 2]);
        assert!(got[0].1.abs() < 1e-6, "{got:?}");
        let mut r = near("l2", Some("l2"), 3);
        r.threshold = Some(0.1);
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
        // A metric that isn't the index's: Milvus refuses it.
        let script = d
            .vector_search(&object("collection", NAME), &near("emb", Some("l2"), 1))
            .unwrap();
        let mut out = QueryOutcome::default();
        let refused = s.execute(&script.text, 10, &mut out).await.is_err() || out.error.is_some();
        assert!(refused, "{:?}", out.results);
        // Sparse, IP: entity 2 has its 1 at position 2.
        let mut r = near("sp", Some("ip"), 1);
        r.query = VectorQuery::Sparse {
            indices: vec![2],
            values: vec![1.0],
            dims: None,
        };
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [2]);
        // Text, through the BM25 function's field.
        let mut r = near("bm", None, 3);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1]);

        // Hybrid: "hat" by BM25 with the vector. Entity 1 is the vector's
        // first and no hat: by rank it comes after both hats.
        let got = ids(&found(&mut s, &*d, &hybrid("hat", Fusion::Rrf, &version)).await);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[2], 1, "{got:?}");
        // Weighted: the keywords alone rank the two hats first, the vector
        // alone as above.
        let mut r = hybrid("hat", Fusion::Weighted, &version);
        r.alpha = Some(0.0);
        let got = ids(&found(&mut s, &*d, &r).await);
        assert!(got[..2].contains(&2) && got[..2].contains(&3), "{got:?}");
        r.alpha = Some(1.0);
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3, 2]);
        // The filter goes in both searches.
        let mut r = hybrid("hat", Fusion::Rrf, &version);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("a")],
            sql: None,
        }];
        let mut got = ids(&found(&mut s, &*d, &r).await);
        got.sort();
        assert_eq!(got, [1, 3]);
        // The text field itself: the driver points at the BM25 field.
        let mut r = hybrid("hat", Fusion::Rrf, &version);
        r.keywords_column = Some("body".into());
        r.columns.push("body".into());
        r.column_types.push("VarChar(200)".into());
        assert!(d.vector_search(&object("collection", NAME), &r).is_err());
    };
    guarded(test, drop_all(&url, None, &[NAME], &[])).await;
}
