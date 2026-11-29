//! The vector search's `GETSIMN`s (`Driver::vector_search`) against a real
//! `ahnlich-db` and AI proxy (see `integration.rs` and `ai.rs` for the
//! containers), ignored by default and skipped without their URLs:
//!
//! ```sh
//! DBINE_TEST_AHNLICH_URL=127.0.0.1:25080 DBINE_TEST_AHNLICH_AI_URL=127.0.0.1:25081 \
//!   cargo test -p dbine-driver-ahnlich --test vector_search -- --ignored --nocapture
//! ```
//!
//! On the DB, `dbine_e2e_vsearch` holds three entries at `[1,0,0]`,
//! `[0,1,0]` and `[0.9,0.1,0]` (with a KD-tree and an HNSW index); each
//! algorithm searches near `[1,0,0]` and the order, the `similarity`
//! column's direction and a filter are checked. On the AI proxy,
//! `dbine_e2e_vsearch_ai` holds three texts and a text searches them. The
//! stores are dropped first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const STORE: &str = "dbine_e2e_vsearch";
const AI_STORE: &str = "dbine_e2e_vsearch_ai";

fn cfg(driver: &str, url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: driver.into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

fn drivers() -> (Arc<dyn Driver>, Arc<dyn Driver>) {
    let mut all = dbine_driver_ahnlich::drivers();
    let ai = all.remove(1);
    (all.remove(0), ai)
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

fn near(metric: Option<&str>, k: u32) -> VectorSearch {
    VectorSearch {
        column: "key".into(),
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

/// The entries' `n` and similarities of a search's result, in order,
/// checked against the script's direction.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    store: &str,
    req: &VectorSearch,
) -> Vec<(String, f64)> {
    // As the app sends it: with the session's version.
    let mut req = req.clone();
    req.server_version = Some(s.server_version().await.unwrap());
    let script = d.vector_search(&target(store), &req).unwrap();
    eprintln!(
        "{} (higher is closer: {})",
        script.text, script.higher_is_closer
    );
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
            .unwrap_or_else(|| panic!("no column {n}: {:?}", r.columns))
    };
    let (n, score) = (at("n"), at(&script.score_column));
    let num = |v: &Value| match v {
        Value::Number(x) => x.as_f64().unwrap(),
        Value::String(t) => t.parse().unwrap(),
        o => panic!("{o}"),
    };
    let got: Vec<(String, f64)> = r
        .rows
        .iter()
        .map(|row| {
            (
                row[n].as_str().unwrap_or_default().to_string(),
                num(&row[score]),
            )
        })
        .collect();
    eprintln!("{got:?}");
    for w in got.windows(2) {
        if script.higher_is_closer {
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    got
}

fn ns(got: &[(String, f64)]) -> Vec<&str> {
    got.iter().map(|r| r.0.as_str()).collect()
}

async fn drop_store(d: &dyn Driver, c: &ConnectionConfig, store: &str) {
    if let Ok(mut s) = d.connect(c, None).await {
        let mut out = QueryOutcome::default();
        let _ = s
            .execute(&format!("DROPSTORE {store} IF EXISTS"), 0, &mut out)
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn ahnlich_db_search() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_URL not set; skipping");
        return;
    };
    let (d, _) = drivers();
    let c = cfg("ahnlich", &url);
    drop_store(&*d, &c, STORE).await;
    let body = async {
        let mut s = d.connect(&c, None).await.expect("connect");
        eprintln!("{}", s.server_version().await.unwrap());
        run(
            &mut s,
            &format!(
                "CREATESTORE {STORE} DIMENSION 3 PREDICATES (cat) NONLINEARALGORITHMINDEX (kdtree, hnsw {{distance: cosine}})
SET (([1, 0, 0], {{cat: a, n: 1}}), ([0, 1, 0], {{cat: b, n: 2}}), ([0.9, 0.1, 0], {{cat: a, n: 3}})) IN {STORE}"
            ),
        )
        .await;
        for m in [None, Some("cosine"), Some("ip"), Some("l2"), Some("hnsw")] {
            let got = found(&mut s, &*d, STORE, &near(m, 2)).await;
            assert_eq!(ns(&got), ["1", "3"], "{m:?}");
        }
        // The KD-tree: squared Euclidean distances, lower is closer. Ahnlich
        // 0.3.2's KD-tree finds the entry itself first but skipped the next
        // closest one here, so only the first is checked.
        let got = found(&mut s, &*d, STORE, &near(Some("kdtree"), 2)).await;
        assert_eq!(ns(&got)[0], "1");
        assert!(got[0].1.abs() < 1e-6, "{got:?}");
        let mut r = near(None, 3);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ns(&found(&mut s, &*d, STORE, &r).await), ["2"]);
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_store(&*d, &c, STORE).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn ahnlich_ai_search() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_AI_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_AI_URL not set; skipping");
        return;
    };
    let (_, d) = drivers();
    let c = cfg("ahnlich-ai", &url);
    drop_store(&*d, &c, AI_STORE).await;
    let body = async {
        let mut s = d.connect(&c, None).await.expect("connect");
        run(
            &mut s,
            &format!(
                "CREATESTORE {AI_STORE} QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (cat) STOREORIGINAL
SET (([the dog barks at the mailman], {{cat: a, n: 1}}), ([quarterly revenue grew by ten percent], {{cat: b, n: 2}}), ([a puppy chases its tail], {{cat: a, n: 3}})) IN {AI_STORE}"
            ),
        )
        .await;
        let mut r = near(None, 2);
        r.query = VectorQuery::Text {
            text: "pets and animals".into(),
        };
        let got = found(&mut s, &*d, AI_STORE, &r).await;
        let mut first: Vec<&str> = ns(&got);
        first.sort();
        assert_eq!(first, ["1", "3"]);
        r.k = 3;
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ns(&found(&mut s, &*d, AI_STORE, &r).await), ["2"]);
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_store(&*d, &c, AI_STORE).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
