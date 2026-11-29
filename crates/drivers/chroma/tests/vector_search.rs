//! The vector search's requests (`Driver::vector_search`) against a real
//! Chroma, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 \
//!   cargo test -p dbine-driver-chroma --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes `dbine_e2e_vsearch` (cosine) and `dbine_e2e_vsearch_l2` with
//! three records near `[1,0,0]`, `[0,1,0]` and `[0.9,0.1,0]`, searches near
//! `[1,0,0]` and checks the order, the distance column and the filters.
//! They're dropped first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const COSINE: &str = "dbine_e2e_vsearch";
const L2: &str = "dbine_e2e_vsearch_l2";

fn driver() -> Arc<dyn Driver> {
    dbine_driver_chroma::drivers().remove(0)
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

fn near(k: u32) -> VectorSearch {
    VectorSearch {
        column: "embedding".into(),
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

fn filter(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
    ColumnFilter {
        column: column.into(),
        op,
        values,
        sql: None,
    }
}

/// The ids and distances of a search's result, in order (closest first).
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    name: &str,
    req: &VectorSearch,
) -> Vec<(String, f64)> {
    // As the app sends it: with the session's version.
    let mut req = req.clone();
    req.server_version = Some(s.server_version().await.unwrap());
    let script = d.vector_search(&target(name), &req).unwrap();
    eprintln!("{}", script.text);
    assert!(!script.higher_is_closer);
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
    let got: Vec<(String, f64)> = r
        .rows
        .iter()
        .map(|row| {
            (
                row[id].as_str().unwrap().to_string(),
                row[score].as_f64().unwrap(),
            )
        })
        .collect();
    for w in got.windows(2) {
        assert!(w[0].1 <= w[1].1, "{got:?}");
    }
    got
}

fn ids(got: &[(String, f64)]) -> Vec<&str> {
    got.iter().map(|r| r.0.as_str()).collect()
}

async fn drop_all(s: &mut Box<dyn Session>) {
    for c in [COSINE, L2] {
        let mut out = QueryOutcome::default();
        let _ = s
            .execute(
                &format!("DELETE /collections/{c}?dbine_records_first=true"),
                0,
                &mut out,
            )
            .await;
    }
}

fn seed(name: &str, space: &str) -> String {
    format!(
        r#"POST /collections
{{"name":"{name}","configuration":{{"hnsw":{{"space":"{space}"}}}}}}

POST /collections/{name}/add
{{"ids":["a","b","c"],
  "embeddings":[[1,0,0],[0,1,0],[0.9,0.1,0]],
  "documents":["red shoes","blue hat","red hat"],
  "metadatas":[{{"cat":"a"}},{{"cat":"b"}},{{"cat":"a"}}]}}"#
    )
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn chroma_search() {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "chroma".into(),
        host: url,
        ..Default::default()
    };
    let d = driver();
    let mut s = d.connect(&cfg, None).await.expect("connect");
    eprintln!("{}", s.server_version().await.unwrap());
    drop_all(&mut s).await;
    let body = async {
        run(&mut s, &seed(COSINE, "cosine")).await;
        let got = found(&mut s, &*d, COSINE, &near(2)).await;
        assert_eq!(ids(&got), ["a", "c"]);
        assert!(got[0].1.abs() < 1e-5, "{got:?}");
        let mut r = near(3);
        r.filters = vec![filter("cat", FilterOp::Eq, vec![json!("b")])];
        assert_eq!(ids(&found(&mut s, &*d, COSINE, &r).await), ["b"]);
        let mut r = near(3);
        r.filters = vec![filter("document", FilterOp::Contains, vec![json!("hat")])];
        assert_eq!(ids(&found(&mut s, &*d, COSINE, &r).await), ["c", "b"]);
        let mut r = near(3);
        r.filters = vec![
            filter("id", FilterOp::In, vec![json!("b"), json!("c")]),
            filter("cat", FilterOp::Eq, vec![json!("a")]),
        ];
        assert_eq!(ids(&found(&mut s, &*d, COSINE, &r).await), ["c"]);
        // L2: squared distances, still lower is closer.
        run(&mut s, &seed(L2, "l2")).await;
        let got = found(&mut s, &*d, L2, &near(3)).await;
        assert_eq!(ids(&got), ["a", "c", "b"]);
        assert!((got[2].1 - 2.0).abs() < 1e-5, "{got:?}");
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_all(&mut s).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
