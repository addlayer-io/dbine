//! The vector search's query (`Driver::vector_search`) against a real SQL
//! Server 2025, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER2025_URL='mssql://sa:Pw_12345!@localhost:27202' \
//!   cargo test -p dbine-driver-sqlserver --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) in a float32
//! and a float16 column (a preview feature, turned on in the test's own
//! database), searches near `[1,0,0]` and checks the order, the score
//! column, a filter, a threshold and each metric; then again with a DiskANN
//! index on each column (cosine, euclidean) named in the request: the
//! metric of the index searches through it (`VECTOR_SEARCH`, its plan has
//! the vector index seek), the others and the filtered ones exactly. With
//! `PREVIEW_FEATURES` off the index search fails with what to turn on. Its
//! database is dropped first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, SearchIndex,
    Session, VectorElement, VectorMeta, VectorQuery, VectorSearch,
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

/// What the request knows of the searched column: its element and its
/// index (as the describe reads it), and the server's version.
#[derive(Clone, Default)]
struct Column {
    name: &'static str,
    element: VectorElement,
    index: Option<SearchIndex>,
    version: Option<String>,
}

fn near(c: &Column, k: u32) -> VectorSearch {
    VectorSearch {
        column: c.name.into(),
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
        column_type: Some(VectorMeta::dense(Some(3), c.element)),
        index: c.index.clone(),
        columns: vec![],
        column_types: vec![],
        keywords_column: None,
        server_version: c.version.clone(),
    }
}

/// Whether the column's index serves the search: it measures with the
/// metric searched (the index's own when none is asked for), and there are
/// no grid filters (SQL Server 2025 would filter the `k` found).
fn through_index(req: &VectorSearch) -> bool {
    let Some(ix) = req.index.as_ref().and_then(|i| i.metric.as_deref()) else {
        return false;
    };
    req.filters.is_empty() && req.metric.as_deref().is_none_or(|m| m == ix)
}

/// The operators of a plan, every level.
fn ops(nodes: &[dbine_driver::PlanNode], into: &mut Vec<String>) {
    for n in nodes {
        into.push(n.op.clone());
        ops(&n.children, into);
    }
}

/// The `id`s and distances of a search's result, in order. A search through
/// the index is `VECTOR_SEARCH`, and its estimated plan seeks the index.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(i64, f64)> {
    let script = d.vector_search(&target(), req).unwrap();
    eprintln!("{}", script.text);
    assert_eq!(script.score_column, "distance");
    assert!(!script.higher_is_closer);
    let indexed = through_index(req);
    assert_eq!(
        script.text.contains("VECTOR_SEARCH("),
        indexed,
        "{}",
        script.text
    );
    // One statement, a read to the read-only guard (charts and exports
    // run it again through it).
    assert_eq!(d.split_script(&script.text).len(), 1, "{}", script.text);
    assert_eq!(
        dbine_driver::read_only::first_write_in(&script.text, &d.script_dialect()),
        None
    );
    // A query can wrap it, as a chart's GROUP BY does.
    let wrapped = run(
        s,
        &format!("SELECT COUNT(*) AS n FROM (\n{}\n) AS w", script.text),
    )
    .await;
    assert!(wrapped.error.is_none(), "{:?}", wrapped.error);
    let mut plan = QueryOutcome::default();
    s.explain(&script.text, false, 0, &mut plan)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", script.text));
    assert!(plan.error.is_none(), "{:?}", plan.error);
    let mut seen = Vec::new();
    for p in &plan.plans {
        ops(std::slice::from_ref(&p.root), &mut seen);
    }
    let seek = seen
        .iter()
        .any(|o| o.eq_ignore_ascii_case("Vector Index Seek"));
    eprintln!("plan: {seen:?}");
    assert_eq!(seek, indexed, "{seen:?}");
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

async fn checks(s: &mut Box<dyn Session>, d: &dyn Driver, c: &Column) {
    let got = found(s, d, &near(c, 2)).await;
    assert_eq!(ids(&got), [1, 3]);
    assert!(got[0].1.abs() < 1e-3, "{got:?}");
    let mut r = near(c, 3);
    r.filters = vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(s, d, &r).await), [2]);
    // Row 2 is at cosine distance 1, euclidean 1.41.
    r.threshold = Some(0.5);
    assert!(found(s, d, &r).await.is_empty());
    let mut r = near(c, 3);
    r.threshold = Some(0.001);
    assert_eq!(ids(&found(s, d, &r).await), [1]);
    for m in ["cosine", "l2", "ip"] {
        let mut r = near(c, 3);
        r.metric = Some(m.into());
        let got = found(s, d, &r).await;
        assert_eq!(ids(&got), [1, 3, 2], "{m}");
    }
    // `dot` is the negative dot product: the closest is the lowest.
    let mut r = near(c, 1);
    r.metric = Some("ip".into());
    assert!((found(s, d, &r).await[0].1 + 1.0).abs() < 1e-3);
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
        let version = s.server_version().await.ok();
        eprintln!("{version:?}");
        // float16 vectors and vector indexes are preview features.
        run(
            &mut s,
            "ALTER DATABASE SCOPED CONFIGURATION SET PREVIEW_FEATURES = ON",
        )
        .await;
        run(
            &mut s,
            "CREATE TABLE dbo.items (id int PRIMARY KEY, cat nvarchar(10), v vector(3), h vector(3, float16))",
        )
        .await;
        run(
            &mut s,
            "INSERT INTO dbo.items (id, cat, v, h) VALUES (1, N'a', N'[1,0,0]', N'[1,0,0]'), (2, N'b', N'[0,1,0]', N'[0,1,0]'), (3, N'a', N'[0.9,0.1,0]', N'[0.9,0.1,0]')",
        )
        .await;
        let v = Column {
            name: "v",
            element: VectorElement::F32,
            index: None,
            version: version.clone(),
        };
        let h = Column {
            name: "h",
            element: VectorElement::F16,
            ..v.clone()
        };
        checks(&mut s, &*d, &v).await;
        checks(&mut s, &*d, &h).await;
        // The same with a DiskANN index on each column, named in the
        // request (the table takes no more writes while they exist).
        run(
            &mut s,
            "CREATE VECTOR INDEX ix_items_v ON dbo.items (v) WITH (METRIC = 'cosine', TYPE = 'DiskANN')",
        )
        .await;
        run(
            &mut s,
            "CREATE VECTOR INDEX ix_items_h ON dbo.items (h) WITH (METRIC = 'euclidean', TYPE = 'DiskANN')",
        )
        .await;
        let index = |name: &str, metric: &str| {
            Some(SearchIndex {
                name: Some(name.into()),
                metric: Some(metric.into()),
                algorithm: Some("diskann".into()),
            })
        };
        let v = Column {
            index: index("ix_items_v", "cosine"),
            ..v
        };
        let h = Column {
            index: index("ix_items_h", "l2"),
            ..h
        };
        checks(&mut s, &*d, &v).await;
        checks(&mut s, &*d, &h).await;
        // Without PREVIEW_FEATURES the server doesn't parse VECTOR_SEARCH:
        // the error says what to turn on.
        run(
            &mut s,
            "ALTER DATABASE SCOPED CONFIGURATION SET PREVIEW_FEATURES = OFF",
        )
        .await;
        let script = d.vector_search(&target(), &near(&v, 2)).unwrap();
        let mut out = QueryOutcome::default();
        let _ = s.execute(&script.text, 10, &mut out).await;
        let e = out.error.expect("an error without PREVIEW_FEATURES");
        assert!(e.contains("PREVIEW_FEATURES = ON"), "{e}");
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_db(&*d, &cfg).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
