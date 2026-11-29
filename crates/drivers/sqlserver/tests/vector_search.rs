//! The vector search's query (`Driver::vector_search`) against a real SQL
//! Server 2025, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER2025_URL='mssql://sa:Pw_12345!@localhost:27202' \
//!   cargo test -p dbine-driver-sqlserver --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`), searches near
//! `[1,0,0]` and checks the order, the score column, a filter, a threshold
//! and each metric, then again with a DiskANN index on the column (a
//! preview feature, turned on in the test's own database). Its database is
//! dropped first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const ENV: &str = "DBINE_TEST_SQLSERVER2025_URL";
const DB: &str = "dbine_e2e_vsearch";

fn config() -> Option<ConnectionConfig> {
    let Ok(url) = std::env::var(ENV) else {
        eprintln!("{ENV} not set; skipping");
        return None;
    };
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap();
    let (user, pass) = auth.split_once(':').unwrap();
    let (host, port) = hostport.rsplit_once(':').unwrap();
    Some(ConnectionConfig {
        driver: "sqlserver".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        trust_server_certificate: true,
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_sqlserver::drivers().remove(0)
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

async fn drop_db(d: &dyn Driver, cfg: &ConnectionConfig) {
    if let Ok(mut admin) = d.connect(cfg, Some("master")).await {
        let mut out = QueryOutcome::default();
        let _ = admin
            .execute(
                &format!(
                    "IF DB_ID('{DB}') IS NOT NULL BEGIN ALTER DATABASE [{DB}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{DB}]; END"
                ),
                0,
                &mut out,
            )
            .await;
    }
}

fn target() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("dbo".into()),
        name: "items".into(),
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

/// The `id`s and distances of a search's result, in order.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(i64, f64)> {
    let script = d.vector_search(&target(), req).unwrap();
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
    // The table's columns, the vector marked, and the distance.
    assert!(r.columns[at("v")].vector.is_some(), "{:?}", r.columns);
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
        assert!(w[0].1 <= w[1].1, "{got:?}");
    }
    got
}

fn ids(rows: &[(i64, f64)]) -> Vec<i64> {
    rows.iter().map(|r| r.0).collect()
}

async fn checks(s: &mut Box<dyn Session>, d: &dyn Driver) {
    let got = found(s, d, &near(2)).await;
    assert_eq!(ids(&got), [1, 3]);
    assert!(got[0].1.abs() < 1e-6, "{got:?}");
    let mut r = near(3);
    r.filters = vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(s, d, &r).await), [2]);
    r.threshold = Some(0.5);
    // Row 2 is at cosine distance 1.
    assert!(found(s, d, &r).await.is_empty());
    let mut r = near(3);
    r.threshold = Some(0.001);
    assert_eq!(ids(&found(s, d, &r).await), [1]);
    for m in ["cosine", "l2", "ip"] {
        let mut r = near(3);
        r.metric = Some(m.into());
        let got = found(s, d, &r).await;
        assert_eq!(ids(&got), [1, 3, 2], "{m}");
    }
    // `dot` is the negative dot product: the closest is the lowest.
    let mut r = near(1);
    r.metric = Some("ip".into());
    assert!((found(s, d, &r).await[0].1 + 1.0).abs() < 1e-6);
}

#[tokio::test]
#[ignore]
async fn sqlserver_search() {
    let Some(cfg) = config() else { return };
    let d = driver();
    drop_db(&*d, &cfg).await;
    let mut admin = d.connect(&cfg, Some("master")).await.expect("connect");
    run(&mut admin, &format!("CREATE DATABASE [{DB}]")).await;
    drop(admin);
    let body = async {
        let mut s = d.connect(&cfg, Some(DB)).await.expect("connect");
        run(
            &mut s,
            "CREATE TABLE dbo.items (id int PRIMARY KEY, cat nvarchar(10), v vector(3))",
        )
        .await;
        run(
            &mut s,
            "INSERT INTO dbo.items (id, cat, v) VALUES (1, N'a', N'[1,0,0]'), (2, N'b', N'[0,1,0]'), (3, N'a', N'[0.9,0.1,0]')",
        )
        .await;
        checks(&mut s, &*d).await;
        // The same with a DiskANN index on the column (a preview feature;
        // the table takes no more writes while it exists).
        run(
            &mut s,
            "ALTER DATABASE SCOPED CONFIGURATION SET PREVIEW_FEATURES = ON",
        )
        .await;
        run(
            &mut s,
            "CREATE VECTOR INDEX ix_items_v ON dbo.items (v) WITH (METRIC = 'cosine', TYPE = 'DiskANN')",
        )
        .await;
        checks(&mut s, &*d).await;
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_db(&*d, &cfg).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
