//! The vector search's queries (`Driver::vector_search`) against real
//! servers, one test per engine, ignored by default and skipped without
//! their URL (`mysql://user:pass@host:port`, as in `tests/vectors.rs`):
//!
//! ```sh
//! DBINE_TEST_MYSQL9_URL=mysql://root:pw@127.0.0.1:27201 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@127.0.0.1:25012 \
//! DBINE_TEST_TIDB8_URL=mysql://root@127.0.0.1:25044 \
//! DBINE_TEST_GREPTIMEDB_URL=mysql://127.0.0.1:25017 \
//! DBINE_TEST_MANTICORE_URL=mysql://127.0.0.1:25036 \
//! DBINE_TEST_OCEANBASE_URL=mysql://root@test:pw@127.0.0.1:25035 \
//! DBINE_TEST_DORIS_URL=mysql://root@127.0.0.1:25031 \
//! DBINE_TEST_STARROCKS_URL=mysql://root@127.0.0.1:25030 \
//!   cargo test -p dbine-driver-mysql --test vector_search -- --ignored --nocapture --test-threads 1
//! ```
//!
//! SingleStore (`DBINE_TEST_SINGLESTORE_URL`) and Databend
//! (`DBINE_TEST_DATABEND_URL`) have no container of their own.
//!
//! Each one makes four rows near `[1,0,0]` (`[1,0,0]`, `[0,1,0]`,
//! `[0.9,0.1,0]`, `[0,0,1]`) in `v`, searches near `[1,0,0]` and checks the
//! order, the score column, a filter, a threshold and every metric the
//! engine offers; where the engine takes them, a second column `w` holds
//! the same vectors but the fourth row's NULL, which the search leaves
//! out. What it creates (the `dbine_e2e_vsearch` database, or Manticore's
//! table) is dropped first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, SearchIndex,
    Session, VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const NAME: &str = "dbine_e2e_vsearch";

fn parse_url(driver: &str, url: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport
        .rsplit_once(':')
        .map_or((hostport, 0), |(h, p)| (h, p.parse().unwrap()));
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    }
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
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
    // In order: closest first.
    for w in got.windows(2) {
        if script.higher_is_closer {
            assert!(w[0].1 >= w[1].1 - 1e-6, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1 + 1e-6, "{got:?}");
        }
    }
    got
}

async fn ids(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Vec<i64> {
    found(s, d, target, req).await.iter().map(|r| r.0).collect()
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

fn cat_is(value: &str) -> Vec<ColumnFilter> {
    vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!(value)],
        sql: None,
    }]
}

/// The four rows, each vector written by `lit`; with `w`, its column too
/// (NULL in the fourth row).
fn rows(table: &str, lit: fn(&str) -> String, w: bool) -> String {
    let data = [
        (1, "a", "[1,0,0]"),
        (2, "b", "[0,1,0]"),
        (3, "a", "[0.9,0.1,0]"),
        (4, "a", "[0,0,1]"),
    ];
    let values: Vec<String> = data
        .iter()
        .map(|(id, cat, v)| {
            let wv = if *id == 4 { "NULL".into() } else { lit(v) };
            if w {
                format!("({id}, '{cat}', {}, {wv})", lit(v))
            } else {
                format!("({id}, '{cat}', {})", lit(v))
            }
        })
        .collect();
    let cols = if w { "id, cat, v, w" } else { "id, cat, v" };
    format!("INSERT INTO {table} ({cols}) VALUES {}", values.join(", "))
}

/// The checks every engine passes on `v`, with `metrics` tried one by one:
/// the nearest two, a filter, a threshold.
async fn checks(s: &mut Box<dyn Session>, d: &dyn Driver, t: &ObjectRef, metrics: &[&str]) {
    let got = found(s, d, t, &near("v", 2)).await;
    assert_eq!(got.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 3]);
    let script = d.vector_search(t, &near("v", 2)).unwrap();
    if !script.higher_is_closer {
        assert!(got[0].1.abs() < 1e-5, "{got:?}");
    }
    let mut r = near("v", 4);
    r.filters = cat_is("b");
    assert_eq!(ids(s, d, t, &r).await, [2]);
    for m in std::iter::once(None).chain(metrics.iter().map(|m| Some(*m))) {
        let mut r = near("v", 1);
        r.metric = m.map(Into::into);
        assert_eq!(ids(s, d, t, &r).await, [1], "{m:?}");
        // Only the row itself is that close: a distance near 0, a
        // similarity near its own.
        let closer = d.vector_search(t, &r).unwrap().higher_is_closer;
        let mut r = near("v", 4);
        r.metric = m.map(Into::into);
        r.threshold = Some(if closer { 0.999 } else { 0.001 });
        assert_eq!(ids(s, d, t, &r).await, [1], "{m:?}");
    }
}

/// `w`'s fourth row has no vector: it isn't found, with or without filters.
async fn null_checks(s: &mut Box<dyn Session>, d: &dyn Driver, t: &ObjectRef) {
    assert_eq!(ids(s, d, t, &near("w", 4)).await, [1, 3, 2]);
    let mut r = near("w", 3);
    r.filters = cat_is("a");
    assert_eq!(ids(s, d, t, &r).await, [1, 3]);
}

async fn guarded<F, C>(body: F, cleanup: C)
where
    F: std::future::Future<Output = ()>,
    C: std::future::Future<Output = ()>,
{
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    cleanup.await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

async fn drop_db(d: &dyn Driver, cfg: &ConnectionConfig) {
    if let Ok(mut admin) = d.connect(cfg, None).await {
        let mut out = QueryOutcome::default();
        let _ = admin
            .execute(&format!("DROP DATABASE IF EXISTS {NAME}"), 0, &mut out)
            .await;
    }
}

fn target() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some(NAME.into()),
        name: "items".into(),
    }
}

/// An engine with databases: `dbine_e2e_vsearch` made, `setup` run in it,
/// `body` run, the database dropped.
async fn with_db<F, Fut>(id: &str, env: &str, setup: &[String], body: F)
where
    F: FnOnce(Box<dyn Session>, Arc<dyn Driver>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let cfg = parse_url(id, &url);
    let d = driver(id);
    drop_db(&*d, &cfg).await;
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    run(&mut admin, &format!("CREATE DATABASE {NAME}")).await;
    drop(admin);
    let dd = d.clone();
    let main = async move {
        let mut s = dd
            .connect(&parse_url(id, &url), Some(NAME))
            .await
            .expect("connect");
        for sql in setup {
            run(&mut s, sql).await;
        }
        body(s, dd).await;
    };
    guarded(main, drop_db(&*d, &cfg)).await;
}

/// The plan of a query, as text.
async fn plan(s: &mut Box<dyn Session>, sql: &str) -> String {
    let out = run(s, &format!("EXPLAIN {sql}")).await;
    format!("{:?}", out.results)
}

fn quoted(v: &str) -> String {
    format!("'{v}'")
}

fn bare(v: &str) -> String {
    v.to_string()
}

#[tokio::test]
#[ignore]
async fn mysql9_search() {
    fn lit(v: &str) -> String {
        format!("STRING_TO_VECTOR('{v}')")
    }
    let setup = [
        "CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3), w VECTOR(3))".into(),
        rows("items", lit, true),
    ];
    with_db(
        "mysql",
        "DBINE_TEST_MYSQL9_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["cosine", "l2", "ip", "l1"]).await;
            null_checks(&mut s, &*d, &t).await;
            // Distances as MySQL's own arithmetic gives them.
            let mut r = near("v", 2);
            r.metric = Some("cosine".into());
            let got = found(&mut s, &*d, &t, &r).await;
            assert!((got[1].1 - 0.006116).abs() < 1e-4, "{got:?}");
            // A query vector of another dimension finds nothing.
            let mut r = near("v", 2);
            r.query = VectorQuery::Dense {
                values: vec![1.0, 0.0],
            };
            assert!(ids(&mut s, &*d, &t, &r).await.is_empty());
        },
    )
    .await;
}

/// MariaDB 11.8: the generic checks, then the searches naming the column's
/// cosine index as the describe reads it: `VEC_DISTANCE` (the index's own
/// distance, also when the describe has no metric for it) through the index
/// (EXPLAIN's key), another metric and the grid's filters without it. On
/// 300 rows the filtered search finds the `k` nearest of those that match
/// (through the index MariaDB would filter the few it found: one of three).
#[tokio::test]
#[ignore]
async fn mariadb_search() {
    fn lit(v: &str) -> String {
        format!("VEC_FromText('{v}')")
    }
    let setup = [
        "CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, w VECTOR(3), VECTOR INDEX iv (v) DISTANCE=cosine)".into(),
        rows("items", lit, true),
        "CREATE TABLE many (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, VECTOR INDEX mv (v))".into(),
        "INSERT INTO many WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) \
         SELECT i, IF(i % 50 = 0, 'b', 'a'), VEC_FromText(CONCAT('[', COS(i * 0.02), ',', SIN(i * 0.02), ',', (i % 7) * 0.05, ']')) FROM n".into(),
    ];
    with_db(
        "mariadb",
        "DBINE_TEST_MARIADB_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["l2", "cosine"]).await;
            null_checks(&mut s, &*d, &t).await;
            let version = s.server_version().await.ok();
            eprintln!("{version:?}");
            let indexed = |metric: Option<&str>, name: &str| {
                let mut r = near("v", 2);
                r.server_version = version.clone();
                r.index = Some(SearchIndex {
                    name: Some(name.into()),
                    metric: metric.map(Into::into),
                    algorithm: Some("hnsw".into()),
                });
                r
            };
            // Through the index: its metric, or none known.
            for metric in [Some("cosine"), None] {
                let r = indexed(metric, "iv");
                let script = d.vector_search(&t, &r).unwrap();
                assert!(script.text.contains("VEC_DISTANCE(`v`"), "{}", script.text);
                let p = plan(&mut s, &script.text).await;
                assert!(p.contains("String(\"iv\")"), "{p}");
                assert_eq!(ids(&mut s, &*d, &t, &r).await, [1, 3]);
            }
            // Another metric: its function, the index doesn't serve it.
            let mut r = indexed(Some("cosine"), "iv");
            r.metric = Some("l2".into());
            let script = d.vector_search(&t, &r).unwrap();
            assert!(
                script.text.contains("VEC_DISTANCE_EUCLIDEAN("),
                "{}",
                script.text
            );
            let p = plan(&mut s, &script.text).await;
            assert!(!p.contains("String(\"iv\")"), "{p}");
            assert_eq!(ids(&mut s, &*d, &t, &r).await, [1, 3]);
            // The grid's filters: without the index for the order.
            let mut r = indexed(Some("cosine"), "iv");
            r.filters = cat_is("a");
            let script = d.vector_search(&t, &r).unwrap();
            let p = plan(&mut s, &script.text).await;
            assert!(!p.contains("String(\"iv\")"), "{p}");
            assert_eq!(ids(&mut s, &*d, &t, &r).await, [1, 3]);
            // On 300 rows: the three nearest of the six `b` rows.
            let many = ObjectRef {
                name: "many".into(),
                ..target()
            };
            let mut r = indexed(None, "mv");
            r.k = 3;
            let script = d.vector_search(&many, &r).unwrap();
            let p = plan(&mut s, &script.text).await;
            assert!(p.contains("String(\"mv\")"), "{p}");
            assert_eq!(ids(&mut s, &*d, &many, &r).await.len(), 3);
            r.filters = cat_is("b");
            assert_eq!(ids(&mut s, &*d, &many, &r).await, [300, 50, 250]);
        },
    )
    .await;
}

/// TiDB 8.4+ without TiFlash (where its vector index lives): the searches
/// scan, with rows without a vector left out around them.
#[tokio::test]
#[ignore]
async fn tidb8_search() {
    let setup = [
        "CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3), w VECTOR(3))".into(),
        rows("items", quoted, true),
    ];
    with_db(
        "tidb",
        "DBINE_TEST_TIDB8_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["cosine", "l2", "ip", "l1"]).await;
            null_checks(&mut s, &*d, &t).await;
        },
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn oceanbase_search() {
    let setup = [
        "CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, w VECTOR(3), VECTOR INDEX iv (v) WITH (distance=l2, type=hnsw, lib=vsag))".into(),
        rows("items", quoted, true),
    ];
    with_db(
        "oceanbase",
        "DBINE_TEST_OCEANBASE_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["l2", "cosine", "ip"]).await;
            null_checks(&mut s, &*d, &t).await;
            // The L2 index serves the default search.
            let p = plan(&mut s, &d.vector_search(&t, &near("v", 2)).unwrap().text).await;
            eprintln!("{p}");
            assert!(p.to_ascii_lowercase().contains("iv"), "{p}");
        },
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn singlestore_search() {
    let setup = [
        "CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, w VECTOR(3), VECTOR INDEX iv (v) INDEX_OPTIONS '{\"index_type\":\"HNSW_FLAT\",\"metric_type\":\"DOT_PRODUCT\"}')".into(),
        rows("items", quoted, true),
    ];
    with_db(
        "singlestore",
        "DBINE_TEST_SINGLESTORE_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["ip", "l2"]).await;
            null_checks(&mut s, &*d, &t).await;
        },
    )
    .await;
}

/// Doris and StarRocks: a DUPLICATE KEY table (where they build vector
/// indexes) with an HNSW L2 index on `v`.
fn olap_table(index: &str) -> String {
    format!(
        "CREATE TABLE items (id INT NOT NULL, cat VARCHAR(10), v ARRAY<FLOAT> NOT NULL, w ARRAY<FLOAT> NULL, {index}) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES (\"replication_num\" = \"1\")"
    )
}

#[tokio::test]
#[ignore]
async fn doris_search() {
    let setup = [
        olap_table("INDEX iv (v) USING ANN PROPERTIES(\"index_type\" = \"hnsw\", \"metric_type\" = \"l2_distance\", \"dim\" = \"3\")"),
        rows("items", bare, true),
    ];
    with_db(
        "doris",
        "DBINE_TEST_DORIS_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["l2", "ip", "cosine", "l1"]).await;
            null_checks(&mut s, &*d, &t).await;
            // The L2 index serves the default search, also with a range.
            let mut r = near("v", 2);
            let p = plan(&mut s, &d.vector_search(&t, &r).unwrap().text).await;
            assert!(p.contains("ANN SORT"), "{p}");
            r.threshold = Some(0.5);
            let p = plan(&mut s, &d.vector_search(&t, &r).unwrap().text).await;
            assert!(p.contains("ANN SORT"), "{p}");
        },
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn starrocks_search() {
    let setup = [
        // Its vector indexes are experimental: the FE has to allow them.
        "ADMIN SET FRONTEND CONFIG (\"enable_experimental_vector\" = \"true\")".into(),
        olap_table("INDEX iv (v) USING VECTOR (\"index_type\" = \"hnsw\", \"metric_type\" = \"l2_distance\", \"dim\" = \"3\", \"is_vector_normed\" = \"false\")"),
        rows("items", bare, true),
    ];
    with_db(
        "starrocks",
        "DBINE_TEST_STARROCKS_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["l2", "cosine"]).await;
            // The distance shown is L2's own, not the squared one it orders by.
            let got = found(&mut s, &*d, &t, &near("v", 3)).await;
            assert!((got[1].1 - 0.141421).abs() < 1e-4, "{got:?}");
            let mut r = near("v", 4);
            r.threshold = Some(0.2);
            assert_eq!(ids(&mut s, &*d, &t, &r).await, [1, 3]);
            // The L2 index serves the search, also with a range; any other
            // WHERE turns it off.
            let p = plan(&mut s, &d.vector_search(&t, &r).unwrap().text).await;
            assert!(p.contains("VECTORINDEX: ON"), "{p}");
            r.threshold = None;
            let p = plan(&mut s, &d.vector_search(&t, &r).unwrap().text).await;
            assert!(p.contains("VECTORINDEX: ON"), "{p}");
            // A nullable column, which takes no vector index: StarRocks
            // refuses its NULLs in the distance, unless the grid's filters
            // (which leave them out) are there.
            let mut r = near("w", 3);
            r.filters = cat_is("a");
            assert_eq!(ids(&mut s, &*d, &t, &r).await, [1, 3]);
            let script = d.vector_search(&t, &near("w", 4)).unwrap();
            let mut out = QueryOutcome::default();
            let err = match s.execute(&script.text, 100, &mut out).await {
                Err(e) => e.to_string(),
                Ok(()) => out.error.unwrap_or_default(),
            };
            assert!(err.contains("null"), "{err}");
        },
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn databend_search() {
    let setup = [
        "CREATE TABLE items (id INT, cat VARCHAR, v VECTOR(3) NOT NULL, w VECTOR(3) NULL, VECTOR INDEX iv (v) distance='cosine,l2,l1')".into(),
        rows("items", bare, true),
    ];
    with_db(
        "databend",
        "DBINE_TEST_DATABEND_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["cosine", "l2", "l1", "ip"]).await;
            null_checks(&mut s, &*d, &t).await;
        },
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn greptimedb_search() {
    let setup = [
        "CREATE TABLE items (ts TIMESTAMP TIME INDEX DEFAULT '2024-01-01 00:00:00', `id` INT PRIMARY KEY, cat STRING, v VECTOR(3) VECTOR INDEX WITH(metric = 'l2sq'), w VECTOR(3))".into(),
        rows("items", quoted, true).replace("(id, cat, v, w)", "(`id`, cat, v, w)"),
    ];
    with_db(
        "greptimedb",
        "DBINE_TEST_GREPTIMEDB_URL",
        &setup,
        |mut s, d| async move {
            let t = target();
            checks(&mut s, &*d, &t, &["l2", "cosine", "ip"]).await;
            null_checks(&mut s, &*d, &t).await;
            // The distance shown is L2's own, not the squared one it orders by.
            let got = found(&mut s, &*d, &t, &near("v", 4)).await;
            assert!((got[1].1 - 0.141421).abs() < 1e-4, "{got:?}");
            assert!(
                (got[2].1 - std::f64::consts::SQRT_2).abs() < 1e-4,
                "{got:?}"
            );
        },
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn manticore_search() {
    let Ok(url) = std::env::var("DBINE_TEST_MANTICORE_URL") else {
        eprintln!("DBINE_TEST_MANTICORE_URL not set; skipping");
        return;
    };
    let cfg = parse_url("manticore", &url);
    let d = driver("manticore");
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let table = format!("{NAME}_items");
    let text_table = format!("{NAME}_text");
    let drops = [
        format!("DROP TABLE IF EXISTS {table}"),
        format!("DROP TABLE IF EXISTS {text_table}"),
    ];
    for sql in &drops {
        run(&mut s, sql).await;
    }
    let body = async {
        run(
            &mut s,
            &format!("CREATE TABLE {table} (title text, cat string, v float_vector knn_type='hnsw' knn_dims='3' hnsw_similarity='L2')"),
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO {table} (id, title, cat, v) VALUES (1, 'red shoes', 'a', (1,0,0)), (2, 'blue hat', 'b', (0,1,0)), (3, 'red hat', 'a', (0.9,0.1,0)), (4, 'green cup', 'a', (0,0,1))"),
        )
        .await;
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: table.clone(),
        };
        checks(&mut s, &*d, &t, &[]).await;
        // Keywords and the vector fused by rank: only 3 has both words
        // (the parenthesis, escaped, opens no group), and it is
        // the second nearest, so it comes first.
        let mut r = near("v", 2);
        r.keywords = Some("red hat (".into());
        let got = found(&mut s, &*d, &t, &r).await;
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].0, 3, "{got:?}");
        r.filters = cat_is("b");
        assert_eq!(ids(&mut s, &*d, &t, &r).await, [2]);
        // Text the column's embedding model turns into the vector (the
        // model downloads on first use).
        run(
            &mut s,
            &format!("CREATE TABLE {text_table} (title text, v float_vector knn_type='hnsw' hnsw_similarity='l2' model_name='sentence-transformers/all-MiniLM-L6-v2' from='title')"),
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO {text_table} (id, title) VALUES (1, 'red running shoes'), (2, 'blue winter hat'), (3, 'green tea cup')"),
        )
        .await;
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: text_table.clone(),
        };
        let mut r = near("v", 3);
        r.query = VectorQuery::Text {
            text: "sneakers for jogging".into(),
        };
        assert_eq!(ids(&mut s, &*d, &t, &r).await[0], 1);
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    for sql in &drops {
        let mut out = QueryOutcome::default();
        let _ = s.execute(sql, 0, &mut out).await;
    }
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
