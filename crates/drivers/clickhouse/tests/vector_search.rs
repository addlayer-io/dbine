//! The vector search's queries (`Driver::vector_search`) against real
//! servers, ignored by default and skipped without their URL:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//! DBINE_TEST_CLICKHOUSE_22_URL=http://dbine:dbine@localhost:25124 \
//! DBINE_TEST_TIMEPLUS_URL=http://localhost:25119 \
//!   cargo test -p dbine-driver-clickhouse --test vector_search -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Each one makes three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`), searches
//! near `[1,0,0]` and checks the order, the score column, a filter, a
//! threshold and every metric. On ClickHouse 25.8 and later the column has a
//! `vector_similarity` index, and the plan shows the search uses it (also a
//! `dotProduct` one from 26.4). What a test creates (a database, or a Proton
//! stream) is dropped first and at the end, also when a check fails.

use dbine_driver::{
    kinds, ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const NAME: &str = "dbine_e2e_vsearch";

fn cfg(var: &str, id: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(var).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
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

/// The search's query for the request with the session's version, as the
/// app sends it, unless it names one.
async fn script(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> dbine_driver::VectorSearchScript {
    let mut req = req.clone();
    if req.server_version.is_none() {
        req.server_version = Some(s.server_version().await.unwrap());
    }
    d.vector_search(target, &req).unwrap()
}

/// The `id`s and scores of a search's result, in order.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Vec<(i64, f64)> {
    let script = script(s, d, target, req).await;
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
    // In order: closest first.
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

const ROWS: &str = "(1, 'a', [1,0,0]), (2, 'b', [0,1,0]), (3, 'a', [0.9,0.1,0])";

/// The checks every engine of the family passes on `column`, with
/// `metrics` tried one by one (the inner product as a score). `as_version`:
/// the requests are written for that version instead of the session's.
async fn checks(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    column: &str,
    metrics: &[&str],
    as_version: Option<&str>,
) {
    let near = |column: &str, k: u32| {
        let mut r = near(column, k);
        r.server_version = as_version.map(Into::into);
        r
    };
    let got = found(s, d, target, &near(column, 2)).await;
    assert_eq!(ids(&got), [1, 3], "{column}");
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
    for m in metrics {
        let mut r = near(column, 1);
        r.metric = Some((*m).into());
        assert_eq!(ids(&found(s, d, target, &r).await), [1], "{column} {m}");
    }
    // The inner product is a score: [1,0,0] scores 1, [0.9,0.1,0] 0.9.
    if metrics.contains(&"ip") {
        let mut r = near(column, 3);
        r.metric = Some("ip".into());
        r.threshold = Some(0.5);
        let got = found(s, d, target, &r).await;
        assert_eq!(ids(&got), [1, 3], "{got:?}");
        assert!((got[0].1 - 1.0).abs() < 1e-3, "{got:?}");
    }
}

/// `(major, minor)` of the server.
async fn version(s: &mut Box<dyn Session>) -> (u32, u32) {
    let out = run(s, "SELECT version()").await;
    let v = out.results[0].rows[0][0].as_str().unwrap().to_string();
    let mut it = v.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// The plan of the search uses the `index` (EXPLAIN shows it among the
/// skip indexes).
async fn uses_index(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
    index: &str,
) {
    let script = script(s, d, target, req).await;
    let plan = run(s, &format!("EXPLAIN indexes = 1 {}", script.text)).await;
    let text = format!("{:?}", plan.results);
    assert!(text.contains(&format!("Name: {index}")), "{text}");
}

async fn drop_db(d: &dyn Driver, c: &ConnectionConfig) {
    if let Ok(mut s) = d.connect(c, None).await {
        let mut out = QueryOutcome::default();
        let _ = s
            .execute(&format!("DROP DATABASE IF EXISTS {NAME}"), 0, &mut out)
            .await;
    }
}

async fn clickhouse(var: &str) {
    let Some(c) = cfg(var, "clickhouse") else {
        eprintln!("{var} not set; skipping");
        return;
    };
    let d = driver("clickhouse");
    drop_db(&*d, &c).await;
    let mut s = d.connect(&c, None).await.expect("connect");
    let (major, minor) = version(&mut s).await;
    let at_least = |a: u32, b: u32| (major, minor) >= (a, b);
    eprintln!("ClickHouse {major}.{minor}");
    run(&mut s, &format!("CREATE DATABASE {NAME}")).await;
    let body = async {
        // The index with the dimension is 25.8's; BFloat16 is 25.1's.
        let index = if at_least(25, 8) {
            ",\n INDEX ix_v v TYPE vector_similarity('hnsw', 'cosineDistance', 3) GRANULARITY 100000000"
        } else {
            ""
        };
        let bf16 = if at_least(25, 1) {
            ", b Array(BFloat16)"
        } else {
            ""
        };
        run(
            &mut s,
            &format!(
                "CREATE TABLE {NAME}.items (id Int32, cat String, v Array(Float32){bf16}, d Array(Float64){index}) ENGINE = MergeTree ORDER BY id SETTINGS index_granularity = 1"
            ),
        )
        .await;
        // Each row's vector in every vector column.
        let vectors = if at_least(25, 1) { 3 } else { 2 };
        let rows: Vec<String> = [
            (1, "a", "[1,0,0]"),
            (2, "b", "[0,1,0]"),
            (3, "a", "[0.9,0.1,0]"),
        ]
        .iter()
        .map(|(id, cat, v)| format!("({id}, '{cat}', {})", vec![*v; vectors].join(", ")))
        .collect();
        let cols = if at_least(25, 1) {
            "id, cat, v, b, d"
        } else {
            "id, cat, v, d"
        };
        run(
            &mut s,
            &format!(
                "INSERT INTO {NAME}.items ({cols}) VALUES {}",
                rows.join(", ")
            ),
        )
        .await;
        let t = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: Some(NAME.into()),
            name: "items".into(),
        };
        // 22.8's dotProduct takes tuples only (arrays came in 23.5): the
        // inner product is written with arrayMap there.
        let metrics: &[&str] = &["cosine", "l2", "ip", "l1"];
        checks(&mut s, &*d, &t, "v", metrics, None).await;
        checks(&mut s, &*d, &t, "d", metrics, None).await;
        // The form of servers before 22.6 (arrayMap for every distance),
        // which every later one takes too.
        checks(&mut s, &*d, &t, "v", metrics, Some("ClickHouse 22.3.15.33")).await;
        if at_least(25, 1) {
            checks(&mut s, &*d, &t, "b", &["cosine", "l2"], None).await;
        }
        if at_least(25, 8) {
            uses_index(&mut s, &*d, &t, &near("v", 2), "ix_v").await;
            // With the grid's filter and the threshold too.
            let mut r = near("v", 2);
            r.threshold = Some(0.5);
            r.filters = vec![ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![json!("a")],
                sql: None,
            }];
            uses_index(&mut s, &*d, &t, &r, "ix_v").await;
        }
        if at_least(26, 4) {
            run(
                &mut s,
                &format!(
                    "CREATE TABLE {NAME}.dp (id Int32, cat String, v Array(Float32), INDEX ix_dp v TYPE vector_similarity('hnsw', 'dotProduct', 3) GRANULARITY 100000000) ENGINE = MergeTree ORDER BY id SETTINGS index_granularity = 1"
                ),
            )
            .await;
            run(
                &mut s,
                &format!("INSERT INTO {NAME}.dp (id, cat, v) VALUES {ROWS}"),
            )
            .await;
            let t = ObjectRef {
                kind: kinds::TABLE.into(),
                schema: Some(NAME.into()),
                name: "dp".into(),
            };
            let mut r = near("v", 2);
            r.metric = Some("ip".into());
            assert_eq!(ids(&found(&mut s, &*d, &t, &r).await), [1, 3]);
            uses_index(&mut s, &*d, &t, &r, "ix_dp").await;
        }
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_db(&*d, &c).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test]
#[ignore]
async fn clickhouse_search() {
    clickhouse("DBINE_TEST_CLICKHOUSE_URL").await;
}

#[tokio::test]
#[ignore]
async fn clickhouse_22_search() {
    clickhouse("DBINE_TEST_CLICKHOUSE_22_URL").await;
}

#[tokio::test]
#[ignore]
async fn timeplus_search() {
    let Some(c) = cfg("DBINE_TEST_TIMEPLUS_URL", "timeplus") else {
        eprintln!("DBINE_TEST_TIMEPLUS_URL not set; skipping");
        return;
    };
    let d = driver("timeplus");
    // The stock image's `default` user may only use the `default` database.
    let mut s = d.connect(&c, Some("default")).await.expect("connect");
    let stream = format!("{NAME}_items");
    let drop_stream = format!("DROP STREAM IF EXISTS {stream}");
    run(&mut s, &drop_stream).await;
    let body = async {
        run(
            &mut s,
            &format!("CREATE STREAM {stream} (id int32, cat string, v array(float32))"),
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO {stream} (id, cat, v) VALUES {ROWS}"),
        )
        .await;
        // Wait until the rows are in the stream's historical store.
        for _ in 0..50 {
            let out = run(&mut s, &format!("SELECT count() FROM table({stream})")).await;
            if out.results[0].rows[0][0] == json!(3) || out.results[0].rows[0][0] == json!("3") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        let t = ObjectRef {
            kind: kinds::STREAM.into(),
            schema: None,
            name: stream.clone(),
        };
        checks(&mut s, &*d, &t, "v", &["cosine", "l2", "l1"], None).await;
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    let mut out = QueryOutcome::default();
    let _ = s.execute(&drop_stream, 0, &mut out).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
