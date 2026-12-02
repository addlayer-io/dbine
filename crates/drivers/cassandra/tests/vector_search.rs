//! The vector search's queries (`Driver::vector_search`) against real
//! servers, ignored by default and skipped without their URL:
//!
//! ```sh
//! docker start dbine-test-cassandra   # Cassandra 5, 25402
//! DBINE_TEST_CASSANDRA_URL=localhost:25402 \
//!   cargo test -p dbine-driver-cassandra --test vector_search -- --ignored --nocapture
//! ```
//!
//! Three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) with an SAI vector index
//! of each similarity; the table is read with `SELECT *` (which notes its
//! columns and the index's similarity), then searched near `[1,0,0]`: the
//! order, the score by the index's function, a filter on an SAI column and
//! one on a column without an index (the server refuses it). The keyspace
//! `dbine_e2e_vsearch` is dropped first and at the end, also when a check
//! fails.

use dbine_driver::{
    kinds, ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const KS: &str = "dbine_e2e_vsearch";

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_cassandra::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn open(id: &str, url: &str) -> Box<dyn Session> {
    let (host, port) = url.rsplit_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: id.into(),
        host: host.into(),
        port: port.parse().unwrap(),
        ..Default::default()
    };
    driver(id).connect(&cfg, None).await.unwrap()
}

async fn try_run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out)
        .await
        .map_err(|e| e.to_string())?;
    match out.error.take() {
        Some(e) => Err(e.to_string()),
        None => Ok(out),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    try_run(s, text)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn target(t: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::TABLE.into(),
        schema: Some(KS.into()),
        name: t.into(),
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

fn only(column: &str, value: &str) -> Vec<ColumnFilter> {
    vec![ColumnFilter {
        column: column.into(),
        op: FilterOp::Eq,
        values: vec![json!(value)],
        sql: None,
    }]
}

/// The ids and scores of a search, in order (closest first). A new index
/// answers INDEX_NOT_AVAILABLE until it is built: retried a while.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    t: &str,
    req: &VectorSearch,
) -> Result<Vec<(i64, f64)>, String> {
    let script = d
        .vector_search(&target(t), req)
        .map_err(|e| e.to_string())?;
    eprintln!("{}", script.text);
    let mut out = None;
    for _ in 0..60 {
        match try_run(s, &script.text).await {
            Ok(o) => {
                out = Some(o);
                break;
            }
            Err(e) if e.contains("INDEX_NOT_AVAILABLE") => {
                tokio::time::sleep(Duration::from_millis(500)).await
            }
            Err(e) => return Err(e),
        }
    }
    let out = out.expect("the index never got available");
    let r = &out.results[0];
    let at = |name: &str| r.columns.iter().position(|c| c.name == name).unwrap();
    let (id, score) = (at("id"), at(&script.score_column));
    assert!(r.columns.iter().any(|c| c.name == "cat"));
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
    assert!(script.higher_is_closer);
    for w in got.windows(2) {
        assert!(w[0].1 >= w[1].1, "{got:?}");
    }
    Ok(got)
}

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

#[tokio::test]
#[ignore]
async fn cassandra_search() {
    let Ok(url) = std::env::var("DBINE_TEST_CASSANDRA_URL") else {
        eprintln!("DBINE_TEST_CASSANDRA_URL not set; skipping");
        return;
    };
    let d = driver("cassandra");
    let mut s = open("cassandra", &url).await;
    let drop = format!("DROP KEYSPACE IF EXISTS {KS}");
    run(&mut s, &drop).await;
    run(
        &mut s,
        &format!("CREATE KEYSPACE {KS} WITH replication = {{'class': 'SimpleStrategy', 'replication_factor': 1}}"),
    )
    .await;
    let body = async {
        for (t, sim, best) in [
            ("items_cos", "COSINE", 1.0),
            ("items_l2", "EUCLIDEAN", 1.0),
            ("items_dot", "DOT_PRODUCT", 1.0),
        ] {
            run(
                &mut s,
                &format!("CREATE TABLE {KS}.{t} (id int PRIMARY KEY, cat text, tag text, score int, v vector<float, 3>)"),
            )
            .await;
            for (id, cat, v) in [
                (1, "a", "[1, 0, 0]"),
                (2, "b", "[0, 1, 0]"),
                (3, "a", "[0.9, 0.1, 0]"),
            ] {
                run(
                    &mut s,
                    &format!("INSERT INTO {KS}.{t} (id, cat, tag, score, v) VALUES ({id}, '{cat}', 'x', 7, {v})"),
                )
                .await;
            }
            run(
                &mut s,
                &format!("CREATE INDEX {t}_vix ON {KS}.{t} (v) USING 'sai' WITH OPTIONS = {{'similarity_function': '{sim}'}}"),
            )
            .await;
            run(
                &mut s,
                &format!("CREATE INDEX {t}_cat ON {KS}.{t} (cat) USING 'sai'"),
            )
            .await;
            // Not read yet: the search says so.
            let e = found(&mut s, &*d, t, &near(2)).await.unwrap_err();
            assert!(e.contains(t), "{e}");
            run(&mut s, &format!("SELECT * FROM {KS}.{t} LIMIT 10")).await;
            let got = found(&mut s, &*d, t, &near(2)).await.unwrap();
            assert_eq!(ids(&got), [1, 3], "{sim}");
            assert!((got[0].1 - best).abs() < 1e-6, "{sim}: {got:?}");
            let script = d.vector_search(&target(t), &near(2)).unwrap();
            let function = match sim {
                "COSINE" => "similarity_cosine",
                "EUCLIDEAN" => "similarity_euclidean",
                _ => "similarity_dot_product",
            };
            assert!(script.text.contains(function), "{}", script.text);
            // The table's own `score` stays: the similarity has another name.
            assert_eq!(script.score_column, "similarity");
            // A filter on an SAI column, and one on a column without an index.
            let mut r = near(3);
            r.filters = only("cat", "b");
            assert_eq!(ids(&found(&mut s, &*d, t, &r).await.unwrap()), [2]);
            let mut r = near(3);
            r.filters = only("tag", "x");
            let e = found(&mut s, &*d, t, &r).await.unwrap_err();
            assert!(e.contains("indexed"), "{e}");
        }
        // The session's version (5.x) searches; one before 5.0 is refused
        // with the version needed.
        let version = s.server_version().await.unwrap();
        eprintln!("server: {version}");
        let mut r = near(2);
        r.server_version = Some(version);
        assert_eq!(
            ids(&found(&mut s, &*d, "items_cos", &r).await.unwrap()),
            [1, 3]
        );
        r.server_version = Some("Apache Cassandra 4.1.5".into());
        let e = d
            .vector_search(&target("items_cos"), &r)
            .unwrap_err()
            .to_string();
        assert!(e.contains("Cassandra 5.0 o posterior"), "{e}");
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    let mut out = QueryOutcome::default();
    let _ = s.execute(&drop, 0, &mut out).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
