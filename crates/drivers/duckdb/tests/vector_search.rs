//! The vector search's queries (`Driver::vector_search`) on a temporary
//! DuckDB file, ignored by default:
//!
//! ```sh
//! cargo test -p dbine-driver-duckdb --test vector_search -- --ignored --nocapture
//! ```
//!
//! It needs the network once (DuckDB downloads the vss extension for the
//! HNSW index); vss is removed again if it wasn't installed before. Three
//! rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) in `FLOAT[3]` and `DOUBLE[3]`
//! columns are searched near `[1,0,0]`, checking the order, the distance,
//! a filter, a threshold and every metric, and that the plan of the search
//! uses the HNSW index. The file is removed first and at the end, also when
//! a check fails.

use dbine_driver::{
    kinds, ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_duckdb::drivers().remove(0)
}

async fn open(path: &str) -> Box<dyn Session> {
    let cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: path.into(),
        ..Default::default()
    };
    driver().connect(&cfg, None).await.unwrap()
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

/// The `id`s and distances of a search's result, in order.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Vec<(i64, f64)> {
    // The session's version, as the app sends it, unless the request names
    // one.
    let mut req = req.clone();
    if req.server_version.is_none() {
        req.server_version = Some(s.server_version().await.unwrap());
    }
    let script = d.vector_search(target, &req).unwrap();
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
    assert!(!script.higher_is_closer);
    for w in got.windows(2) {
        assert!(w[0].1 <= w[1].1, "{got:?}");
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

fn only(cat: &str) -> Vec<ColumnFilter> {
    vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!(cat)],
        sql: None,
    }]
}

/// `as_version`: the requests are written for that version instead of the
/// session's.
async fn checks(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    column: &str,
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
    r.filters = only("b");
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
}

/// The plan of the search, as text.
async fn plan(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> String {
    let script = d.vector_search(target, req).unwrap();
    let out = run(s, &format!("EXPLAIN {}", script.text)).await;
    // `HNSW_INDEX_SCAN`, or `Hnsw Index Scan` (DuckDB 2.0).
    format!("{:?}", out.results)
        .to_lowercase()
        .replace('_', " ")
}

/// Where vss is installed, if it is (asked of an in-memory database).
async fn vss_installed() -> Option<String> {
    let mut s = open(":memory:").await;
    let out = run(
        &mut s,
        "SELECT install_path FROM duckdb_extensions() WHERE extension_name = 'vss' AND installed",
    )
    .await;
    out.results[0]
        .rows
        .first()
        .and_then(|r| r[0].as_str())
        .map(str::to_string)
}

fn remove_db(path: &str) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{path}.wal"));
}

#[tokio::test]
#[ignore]
async fn duckdb_search() {
    let path = std::env::temp_dir()
        .join(format!("dbine_e2e_vsearch-{}.duckdb", std::process::id()))
        .to_string_lossy()
        .to_string();
    remove_db(&path);
    let vss_before = vss_installed().await;
    let body = {
        let path = path.clone();
        tokio::spawn(async move {
            let d = driver();
            let mut s = open(&path).await;
            let version = run(&mut s, "SELECT version()").await;
            eprintln!("DuckDB {:?}", version.results[0].rows[0][0]);
            run(
                &mut s,
                "CREATE TABLE main.items (id INTEGER, cat VARCHAR, v FLOAT[3], d DOUBLE[3])",
            )
            .await;
            run(
                &mut s,
                "INSERT INTO main.items VALUES (1, 'a', [1,0,0], [1,0,0]), (2, 'b', [0,1,0], [0,1,0]), (3, 'a', [0.9,0.1,0], [0.9,0.1,0])",
            )
            .await;
            let t = ObjectRef {
                kind: kinds::TABLE.into(),
                schema: Some("main".into()),
                name: "items".into(),
            };
            checks(&mut s, &*d, &t, "v", None).await;
            checks(&mut s, &*d, &t, "d", None).await;
            // DuckDB 0.10–1.0's form (no array_cosine_distance nor
            // array_negative_inner_product), which later ones take too.
            checks(&mut s, &*d, &t, "v", Some("DuckDB v1.0.0")).await;
            // The HNSW index serves the search of its metric.
            run(
                &mut s,
                "INSTALL vss; LOAD vss; SET hnsw_enable_experimental_persistence = true;",
            )
            .await;
            run(
                &mut s,
                "CREATE INDEX items_v ON main.items USING HNSW (v) WITH (metric = 'cosine')",
            )
            .await;
            let p = plan(&mut s, &*d, &t, &near("v", 2)).await;
            assert!(p.contains("hnsw index scan"), "{p}");
            assert_eq!(ids(&found(&mut s, &*d, &t, &near("v", 2)).await), [1, 3]);
            let mut r = near("v", 2);
            r.threshold = Some(0.5);
            let p = plan(&mut s, &*d, &t, &r).await;
            assert!(p.contains("hnsw index scan"), "{p}");
            // With a filter DuckDB may scan instead; the result is the same.
            let mut r = near("v", 3);
            r.filters = only("a");
            eprintln!(
                "filtered plan uses HNSW: {}",
                plan(&mut s, &*d, &t, &r).await.contains("hnsw index scan")
            );
            assert_eq!(ids(&found(&mut s, &*d, &t, &r).await), [1, 3]);
        })
    };
    let res = body.await;
    remove_db(&path);
    if vss_before.is_none() {
        if let Some(p) = vss_installed().await {
            let _ = std::fs::remove_file(&p);
            let _ = std::fs::remove_file(format!("{p}.info"));
        }
    }
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}
