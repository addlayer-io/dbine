//! The vector search's queries (`Driver::vector_search`) against the Cloud
//! Spanner emulator, ignored by default and skipped without its URL:
//!
//! ```sh
//! docker start dbine-test-spanner
//! DBINE_TEST_SPANNER_URL=http://localhost:25303 \
//!   cargo test -p dbine-driver-spanner --test vector_search -- --ignored --nocapture
//! ```
//!
//! Three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) and one without vectors,
//! in `ARRAY<FLOAT32>` and `ARRAY<FLOAT64>` columns (the first with a vector
//! index), are searched near `[1,0,0]`, checking the order, the score
//! column, a filter, a threshold and every metric. Everything lives in its
//! own database, dropped first and at the end, also when a check fails.

use dbine_driver::{
    kinds, ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const DB: &str = "dbine_e2e_vsearch";

async fn admin(url: &str, method: reqwest::Method, path: &str, body: Option<Value>) {
    let http = reqwest::Client::new();
    let mut r = http.request(method, format!("{url}/v1/projects/test/instances{path}"));
    if let Some(b) = body {
        r = r.json(&b);
    }
    let _ = r.send().await;
}

async fn drop_database(url: &str) {
    admin(
        url,
        reqwest::Method::DELETE,
        &format!("/i1/databases/{DB}"),
        None,
    )
    .await;
}

async fn connect(url: &str) -> Box<dyn Session> {
    let mut cfg = ConnectionConfig {
        driver: "spanner".into(),
        database: DB.into(),
        ..Default::default()
    };
    for (k, v) in [
        ("project_id", "test"),
        ("instance", "i1"),
        ("endpoint_url", url),
    ] {
        cfg.options.insert(k.into(), v.into());
    }
    driver().connect(&cfg, None).await.expect("connect")
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_spanner::drivers().pop().unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10_000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    if let Some(e) = out.error.take() {
        panic!("{sql}: {e}");
    }
    out
}

/// The `id`s and scores of a search's result, in order.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Vec<(i64, f64)> {
    let script = d.vector_search(target, req).unwrap();
    eprintln!("{}", script.text);
    let out = run(s, &script.text).await;
    let r = out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())
        .expect("a result");
    let at = |name: &str| {
        r.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or_else(|| panic!("no column {name}"))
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

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

async fn checks(s: &mut Box<dyn Session>, d: &dyn Driver, target: &ObjectRef, column: &str) {
    // The row without a vector (4) isn't among them.
    let got = found(s, d, target, &near(column, 3)).await;
    assert_eq!(ids(&got), [1, 3, 2], "{column}");
    assert!(got[0].1.abs() < 1e-6, "{got:?}");
    let mut r = near(column, 3);
    r.filters = vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(s, d, target, &r).await), [2], "{column}");
    let mut r = near(column, 3);
    r.threshold = Some(0.001);
    assert_eq!(ids(&found(s, d, target, &r).await), [1], "{column}");
    for m in ["cosine", "l2", "ip"] {
        let mut r = near(column, 3);
        r.metric = Some(m.into());
        assert_eq!(
            ids(&found(s, d, target, &r).await),
            [1, 3, 2],
            "{column} {m}"
        );
    }
    // The dot product is a score: [1,0,0] 1, [0.9,0.1,0] 0.9.
    let mut r = near(column, 3);
    r.metric = Some("ip".into());
    r.threshold = Some(0.5);
    let got = found(s, d, target, &r).await;
    assert_eq!(ids(&got), [1, 3], "{got:?}");
}

#[tokio::test]
#[ignore]
async fn spanner_search() {
    let Ok(url) = std::env::var("DBINE_TEST_SPANNER_URL") else {
        eprintln!("DBINE_TEST_SPANNER_URL not set; skipping");
        return;
    };
    admin(
        &url,
        reqwest::Method::POST,
        "",
        Some(json!({ "instanceId": "i1", "instance": { "config": "projects/test/instanceConfigs/emulator-config", "displayName": "i1", "nodeCount": 1 } })),
    )
    .await;
    drop_database(&url).await;
    admin(
        &url,
        reqwest::Method::POST,
        "/i1/databases",
        Some(json!({ "createStatement": format!("CREATE DATABASE `{DB}`") })),
    )
    .await;
    // In a task of its own, so the database is dropped also when a check fails.
    let body = {
        let url = url.clone();
        tokio::spawn(async move {
            let d = driver();
            let mut s = connect(&url).await;
            run(
                &mut s,
                "CREATE TABLE items (id INT64 NOT NULL, cat STRING(10), v ARRAY<FLOAT32>(vector_length=>3), d ARRAY<FLOAT64>(vector_length=>3)) PRIMARY KEY (id)",
            )
            .await;
            run(
                &mut s,
                "CREATE VECTOR INDEX items_v ON items(v) WHERE v IS NOT NULL OPTIONS (distance_type = 'COSINE')",
            )
            .await;
            run(
                &mut s,
                "INSERT INTO items (id, cat, v, d) VALUES (1, 'a', ARRAY<FLOAT32>[1, 0, 0], ARRAY<FLOAT64>[1, 0, 0]), (2, 'b', ARRAY<FLOAT32>[0, 1, 0], ARRAY<FLOAT64>[0, 1, 0]), (3, 'a', ARRAY<FLOAT32>[0.9, 0.1, 0], ARRAY<FLOAT64>[0.9, 0.1, 0]), (4, 'b', NULL, NULL)",
            )
            .await;
            let t = ObjectRef {
                kind: kinds::TABLE.into(),
                schema: None,
                name: "items".into(),
            };
            checks(&mut s, &*d, &t, "v").await;
            checks(&mut s, &*d, &t, "d").await;
        })
    };
    let res = body.await;
    drop_database(&url).await;
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}
