//! The vector search's requests (`Driver::vector_search`) against Pinecone
//! Local, Pinecone's emulator (see `integration.rs` for the container),
//! ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_PINECONE_URL=http://127.0.0.1:25076 \
//!   cargo test -p dbine-driver-pinecone --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes `dbine-e2e-vsearch*` indexes (Pinecone allows no `_` in a
//! name), two at a time (the emulator holds three): a cosine one and a
//! sparse one, then a euclidean one, with three records near `[1,0,0]`,
//! `[0,1,0]` and `[0.9,0.1,0]`, searches near `[1,0,0]` and checks the
//! order, the score column and a metadata filter. They're deleted first
//! and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const COSINE: &str = "dbine-e2e-vsearch";
const SPARSE: &str = "dbine-e2e-vsearch-sparse";
const EUCLID: &str = "dbine-e2e-vsearch-euclid";
const ALL: &[&str] = &[COSINE, SPARSE, EUCLID];

fn cfg(url: &str, version: Option<&str>) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "pinecone".into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("api_key".into(), "test-key".into());
    if let Some(v) = version {
        c.options.insert("api_version".into(), v.into());
    }
    c
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_pinecone::drivers().remove(0)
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

/// The ids and scores of a search's result, in order. `higher`: the
/// direction the index's metric has.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    name: &str,
    req: &VectorSearch,
    higher: bool,
) -> Vec<(String, f64)> {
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
    let got: Vec<(String, f64)> = r
        .rows
        .iter()
        .map(|row| (row[id].as_str().unwrap().to_string(), num(&row[score])))
        .collect();
    for w in got.windows(2) {
        if higher {
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    got
}

fn ids(got: &[(String, f64)]) -> Vec<&str> {
    got.iter().map(|r| r.0.as_str()).collect()
}

async fn delete(url: &str, names: &[&str]) {
    if let Ok(mut s) = driver().connect(&cfg(url, None), None).await {
        for n in names {
            let mut out = QueryOutcome::default();
            let _ = s
                .execute(&format!("DELETE /indexes/{n}"), 0, &mut out)
                .await;
        }
    }
}

fn dense_index(name: &str, metric: &str) -> String {
    format!(
        r#"POST /indexes
{{"name":"{name}","dimension":3,"metric":"{metric}","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}}}}

POST /indexes/{name}/vectors/upsert
{{"vectors":[
  {{"id":"a","values":[1,0,0],"metadata":{{"cat":"a"}}}},
  {{"id":"b","values":[0,1,0],"metadata":{{"cat":"b"}}}},
  {{"id":"c","values":[0.9,0.1,0],"metadata":{{"cat":"a"}}}}
]}}"#
    )
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn pinecone_search() {
    let Ok(url) = std::env::var("DBINE_TEST_PINECONE_URL") else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    delete(&url, ALL).await;
    let body = async {
        let d = driver();
        let mut s = d.connect(&cfg(&url, None), None).await.expect("connect");
        eprintln!("{}", s.server_version().await.unwrap());
        run(&mut s, &dense_index(COSINE, "cosine")).await;
        let got = found(&mut s, &*d, COSINE, &near("values", 2), true).await;
        assert_eq!(ids(&got), ["a", "c"]);
        assert!((got[0].1 - 1.0).abs() < 1e-5, "{got:?}");
        let mut r = near("values", 3);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, COSINE, &r, true).await), ["b"]);

        // A sparse index (the emulator makes them with API 2025-01).
        let mut s25 = d
            .connect(&cfg(&url, Some("2025-01")), None)
            .await
            .expect("connect");
        run(
            &mut s25,
            &format!(
                r#"POST /indexes
{{"name":"{SPARSE}","metric":"dotproduct","vector_type":"sparse","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}}}}

POST /indexes/{SPARSE}/vectors/upsert
{{"vectors":[
  {{"id":"a","sparseValues":{{"indices":[1],"values":[1]}}}},
  {{"id":"b","sparseValues":{{"indices":[2],"values":[1]}}}},
  {{"id":"c","sparseValues":{{"indices":[1,3],"values":[0.5,0.5]}}}}
]}}"#
            ),
        )
        .await;
        let mut r = near("sparse_values", 3);
        r.query = VectorQuery::Sparse {
            indices: vec![1],
            values: vec![1.0],
            dims: None,
        };
        let got = found(&mut s25, &*d, SPARSE, &r, true).await;
        assert_eq!(ids(&got)[..2], ["a", "c"]);
        delete(&url, &[COSINE, SPARSE]).await;

        // Euclidean: Pinecone's score is then a distance.
        run(&mut s, &dense_index(EUCLID, "euclidean")).await;
        let got = found(&mut s, &*d, EUCLID, &near("values", 3), false).await;
        eprintln!("euclidean: {got:?}");
        assert_eq!(ids(&got), ["a", "c", "b"]);
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    delete(&url, ALL).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
