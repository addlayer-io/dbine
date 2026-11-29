//! The vector search's requests (`Driver::vector_search`) against a real
//! Qdrant, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_QDRANT_URL=http://127.0.0.1:25061 \
//!   cargo test -p dbine-driver-qdrant --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes collections named `dbine_e2e_vsearch*` (three points near
//! `[1,0,0]`, `[0,1,0]` and `[0.9,0.1,0]`), searches near `[1,0,0]` and
//! checks the order, the score column, a filter, a threshold, a sparse
//! vector, a hybrid search (keywords in a BM25 sparse vector and in a
//! full-text index, fused by rank, weighted too) and the `vector` column on
//! each kind of collection. They're dropped first and at the end, also when
//! a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, Fusion, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const NAMED: &str = "dbine_e2e_vsearch";
const UNNAMED: &str = "dbine_e2e_vsearch_unnamed";
const CALLED_VECTOR: &str = "dbine_e2e_vsearch_vector";
const EUCLID: &str = "dbine_e2e_vsearch_euclid";
const ALL: &[&str] = &[NAMED, UNNAMED, CALLED_VECTOR, EUCLID];

fn driver() -> Arc<dyn Driver> {
    dbine_driver_qdrant::drivers().remove(0)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    if let Some(e) = out.error.take() {
        panic!("{text}: {e}");
    }
    out
}

fn target(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

fn near(column: &str, k: u32) -> VectorSearch {
    VectorSearch {
        column: column.into(),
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

/// The ids and scores of a search's result, in order, checked against the
/// script's direction.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    name: &str,
    req: &VectorSearch,
    higher_is_closer: bool,
) -> Vec<(i64, f64)> {
    let script = d.vector_search(&target(name), req).unwrap();
    eprintln!("{}", script.text);
    let out = run(s, &script.text).await;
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
        if higher_is_closer {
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

async fn drop_all(s: &mut Box<dyn Session>) {
    for c in ALL {
        let mut out = QueryOutcome::default();
        let _ = s
            .execute(&format!("DELETE /collections/{c}"), 0, &mut out)
            .await;
    }
}

/// Three points; `vector` writes each one's vector from `[x,y,z]`.
fn points(vector: impl Fn(&str) -> String) -> String {
    let p = |id: u32, cat: &str, body: &str, v: &str| {
        format!(
            r#"{{"id":{id},"payload":{{"cat":"{cat}","body":"{body}"}},"vector":{}}}"#,
            vector(v)
        )
    };
    format!(
        r#"{{"points":[{},{},{}]}}"#,
        p(1, "a", "red shoes", "[1,0,0]"),
        p(2, "b", "blue hat", "[0,1,0]"),
        p(3, "a", "red hat", "[0.9,0.1,0]")
    )
}

/// A hybrid search near `[1,0,0]` for `words` in `keywords_column`.
fn hybrid(words: &str, keywords_column: &str, ty: &str, version: &str) -> VectorSearch {
    let mut r = near("text", 3);
    r.keywords = Some(words.into());
    r.fusion = Some(Fusion::Rrf);
    r.keywords_column = Some(keywords_column.into());
    r.columns = vec!["id".into(), keywords_column.into()];
    r.column_types = vec!["integer".into(), ty.into()];
    r.server_version = Some(version.into());
    r
}

#[tokio::test]
#[ignore]
async fn qdrant_search() {
    let Ok(url) = std::env::var("DBINE_TEST_QDRANT_URL") else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "qdrant".into(),
        host: url,
        ..Default::default()
    };
    let d = driver();
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let version = s.server_version().await.unwrap();
    eprintln!("{version}");
    drop_all(&mut s).await;
    let body = async {
        // Named dense vectors and a sparse one; each point's sparse vector
        // has its 1 at its own id.
        run(
            &mut s,
            &format!(
                r#"PUT /collections/{NAMED}
{{"vectors":{{"text":{{"size":3,"distance":"Cosine"}}}},"sparse_vectors":{{"kw":{{}},"bm25":{{"modifier":"idf"}}}}}}

PUT /collections/{NAMED}/index?wait=true
{{"field_name":"body","field_schema":{{"type":"text","scoring":true}}}}

PUT /collections/{NAMED}/points?wait=true
{}"#,
                points(|v| {
                    let (i, words) = match v {
                        "[1,0,0]" => (1, "red shoes"),
                        "[0,1,0]" => (2, "blue hat"),
                        _ => (3, "red hat"),
                    };
                    format!(
                        r#"{{"text":{v},"kw":{{"indices":[{i}],"values":[1]}},"bm25":{{"text":"{words}","model":"qdrant/bm25"}}}}"#
                    )
                })
            ),
        )
        .await;
        let got = found(&mut s, &*d, NAMED, &near("text", 2), true).await;
        assert_eq!(ids(&got), [1, 3]);
        assert!((got[0].1 - 1.0).abs() < 1e-5, "{got:?}");
        // A filter on the payload.
        let mut r = near("text", 3);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, NAMED, &r, true).await), [2]);
        // And on the id.
        let mut r = near("text", 3);
        r.filters = vec![ColumnFilter {
            column: "id".into(),
            op: FilterOp::In,
            values: vec![json!(2), json!(3)],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, NAMED, &r, true).await), [3, 2]);
        // A similarity of at least 0.999 leaves only the same vector.
        let mut r = near("text", 3);
        r.threshold = Some(0.999);
        assert_eq!(ids(&found(&mut s, &*d, NAMED, &r, true).await), [1]);
        // Sparse: point 2 has its 1 at index 2.
        let mut r = near("kw", 1);
        r.query = VectorQuery::Sparse {
            indices: vec![2],
            values: vec![1.0],
            dims: None,
        };
        assert_eq!(ids(&found(&mut s, &*d, NAMED, &r, true).await), [2]);
        // Text, through the server's BM25 into the sparse vector.
        let mut r = near("bm25", 3);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert_eq!(ids(&found(&mut s, &*d, NAMED, &r, true).await), [1]);

        // Hybrid: "hat" by BM25 with the vector, in the sparse vector and
        // (Qdrant 1.20) in the full-text index. Point 1 is the vector's
        // first and no hat: by rank it comes after both hats.
        for (column, ty) in [("bm25", "sparse_vector"), ("body", "text")] {
            let r = hybrid("hat", column, ty, &version);
            let got = ids(&found(&mut s, &*d, NAMED, &r, true).await);
            assert_eq!(got.len(), 3, "{column}: {got:?}");
            assert_eq!(got[2], 1, "{column}: {got:?}");
            // Weighted RRF: the keywords alone rank the two hats first, the
            // vector alone as above.
            let mut r = hybrid("hat", column, ty, &version);
            r.alpha = Some(0.0);
            let got = ids(&found(&mut s, &*d, NAMED, &r, true).await);
            assert!(got[..2].contains(&2) && got[..2].contains(&3), "{got:?}");
            r.alpha = Some(1.0);
            assert_eq!(
                ids(&found(&mut s, &*d, NAMED, &r, true).await),
                [1, 3, 2],
                "{column}"
            );
            // The filter reaches both prefetches.
            let mut r = hybrid("hat", column, ty, &version);
            r.filters = vec![ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![json!("a")],
                sql: None,
            }];
            let mut got = ids(&found(&mut s, &*d, NAMED, &r, true).await);
            got.sort();
            assert_eq!(got, [1, 3], "{column}");
        }
        // A keyword index can't rank: the driver says so.
        let r = hybrid("hat", "cat", "keyword", &version);
        assert!(d.vector_search(&target(NAMED), &r).is_err());

        // The unnamed vector, as the `vector` column.
        run(
            &mut s,
            &format!(
                r#"PUT /collections/{UNNAMED}
{{"vectors":{{"size":3,"distance":"Dot"}}}}

PUT /collections/{UNNAMED}/points?wait=true
{}"#,
                points(str::to_string)
            ),
        )
        .await;
        assert_eq!(
            ids(&found(&mut s, &*d, UNNAMED, &near("vector", 2), true).await),
            [1, 3]
        );

        // A named vector called `vector`, the only one: the same column.
        run(
            &mut s,
            &format!(
                r#"PUT /collections/{CALLED_VECTOR}
{{"vectors":{{"vector":{{"size":3,"distance":"Cosine"}}}},"sparse_vectors":{{"bm25":{{"modifier":"idf"}}}}}}

PUT /collections/{CALLED_VECTOR}/points?wait=true
{}"#,
                points(|v| {
                    let words = match v {
                        "[1,0,0]" => "red shoes",
                        "[0,1,0]" => "blue hat",
                        _ => "red hat",
                    };
                    format!(r#"{{"vector":{v},"bm25":{{"text":"{words}","model":"qdrant/bm25"}}}}"#)
                })
            ),
        )
        .await;
        assert_eq!(
            ids(&found(&mut s, &*d, CALLED_VECTOR, &near("vector", 2), true).await),
            [1, 3]
        );
        // A hybrid search of it: the session names it in the prefetch.
        let mut r = hybrid("hat", "bm25", "sparse_vector", &version);
        r.column = "vector".into();
        r.alpha = Some(1.0);
        assert_eq!(
            ids(&found(&mut s, &*d, CALLED_VECTOR, &r, true).await),
            [1, 3, 2]
        );

        // Euclid: Qdrant's score is the distance, lower is closer, and the
        // threshold is the largest distance (what the script can't know,
        // see `vsearch`).
        run(
            &mut s,
            &format!(
                r#"PUT /collections/{EUCLID}
{{"vectors":{{"size":3,"distance":"Euclid"}}}}

PUT /collections/{EUCLID}/points?wait=true
{}"#,
                points(str::to_string)
            ),
        )
        .await;
        let got = found(&mut s, &*d, EUCLID, &near("vector", 3), false).await;
        assert_eq!(ids(&got), [1, 3, 2]);
        assert!(got[0].1.abs() < 1e-6, "{got:?}");
        let mut r = near("vector", 3);
        r.threshold = Some(0.2);
        assert_eq!(ids(&found(&mut s, &*d, EUCLID, &r, false).await), [1, 3]);
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_all(&mut s).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
