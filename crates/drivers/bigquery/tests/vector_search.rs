//! The vector search's queries (`Driver::vector_search`) against
//! bigquery-emulator, ignored by default and skipped without its URL:
//!
//! ```sh
//! docker start dbine-test-bigquery
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 \
//!   cargo test -p dbine-driver-bigquery --test vector_search -- --ignored --nocapture
//! ```
//!
//! The emulator has no `VECTOR_SEARCH`; the request carries the session's
//! version (`BigQuery (emulador, …)`), as the app sends it, so the driver
//! writes the exact search with the distance functions. Four rows
//! (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]` and one without a vector) are
//! searched near `[1,0,0]`, checking the order, the distance, a filter, a
//! threshold and both metrics. The table is dropped first and at the end,
//! also when a check fails.

use dbine_driver::{
    kinds, ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const TABLE: &str = "dbine_e2e_vsearch_items";

async fn open() -> Option<(Arc<dyn Driver>, Box<dyn Session>)> {
    let url = std::env::var("DBINE_TEST_BIGQUERY_URL").ok()?;
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    let d = dbine_driver_bigquery::drivers().pop().unwrap();
    let s = d.connect(&c, Some("ds1")).await.unwrap();
    Some((d, s))
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 1000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    if let Some(e) = &out.error {
        panic!("{sql}: {e}");
    }
    out
}

async fn drop_table(s: &mut Box<dyn Session>) {
    let mut out = QueryOutcome::default();
    let _ = s
        .execute(&format!("DROP TABLE IF EXISTS ds1.{TABLE}"), 10, &mut out)
        .await;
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

/// The `id`s and distances of a search's result, in order. The request
/// carries the session's version, as the app sends it.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(i64, f64)> {
    let mut req = req.clone();
    req.server_version = Some(s.server_version().await.unwrap());
    let t = ObjectRef {
        kind: kinds::TABLE.into(),
        schema: Some("ds1".into()),
        name: TABLE.into(),
    };
    let script = d.vector_search(&t, &req).unwrap();
    eprintln!("{}", script.text);
    assert_eq!(script.score_column, "distance");
    assert!(!script.higher_is_closer);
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
    let (id, distance) = (at("id"), at("distance"));
    let num = |v: &Value| match v {
        Value::Number(n) => n.as_f64().unwrap(),
        Value::String(t) => t.parse().unwrap(),
        o => panic!("{o}"),
    };
    let got: Vec<(i64, f64)> = r
        .rows
        .iter()
        .map(|row| (num(&row[id]) as i64, num(&row[distance])))
        .collect();
    for w in got.windows(2) {
        assert!(w[0].1 <= w[1].1, "{got:?}");
    }
    got
}

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

#[tokio::test]
#[ignore]
async fn emulator_search() {
    let Some((d, mut s)) = open().await else {
        eprintln!("DBINE_TEST_BIGQUERY_URL not set; skipping");
        return;
    };
    eprintln!("{}", s.server_version().await.unwrap());
    drop_table(&mut s).await;
    let d2 = d.clone();
    let outcome = tokio::spawn(async move {
        let d = d2.as_ref();
        run(
            &mut s,
            &format!("CREATE TABLE ds1.{TABLE} (id INT64, cat STRING, v ARRAY<FLOAT64>)"),
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO ds1.{TABLE} VALUES (1, 'a', [1.0, 0.0, 0.0]), (2, 'b', [0.0, 1.0, 0.0]), (3, 'a', [0.9, 0.1, 0.0]), (4, 'b', NULL)"),
        )
        .await;
        // Euclidean by default; the row without a vector is left out.
        let got = found(&mut s, d, &near(5)).await;
        assert_eq!(ids(&got), [1, 3, 2], "{got:?}");
        assert!(got[0].1.abs() < 1e-9 && (got[1].1 - 0.02f64.sqrt()).abs() < 1e-9);
        let mut r = near(2);
        r.metric = Some("cosine".into());
        let got = found(&mut s, d, &r).await;
        assert_eq!(ids(&got), [1, 3], "{got:?}");
        // One asked with a filter: the nearest that passes it.
        let mut r = near(1);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, d, &r).await), [2]);
        let mut r = near(3);
        r.threshold = Some(0.5);
        assert_eq!(ids(&found(&mut s, d, &r).await), [1, 3]);
    })
    .await;
    let (_, mut s) = open().await.unwrap();
    drop_table(&mut s).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
