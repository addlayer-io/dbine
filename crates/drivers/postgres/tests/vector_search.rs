//! The vector search's queries (`Driver::vector_search`) against real
//! servers, ignored by default and skipped without their URL:
//!
//! ```sh
//! DBINE_TEST_PGVECTOR_URL=postgres://postgres:pw@localhost:27200/postgres \
//! DBINE_TEST_COCKROACH_URL=postgres://root@localhost:26014/defaultdb \
//! DBINE_TEST_CRATEDB_URL=postgres://crate@localhost:25021/doc \
//! DBINE_TEST_RISINGWAVE_URL=postgres://root@localhost:25023/dev \
//!   cargo test -p dbine-driver-postgres --test vector_search -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Each one makes three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`), searches
//! near `[1,0,0]` and checks the order, the score column, a filter and a
//! threshold. What it creates (a database, or a schema) is dropped first
//! and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const NAME: &str = "dbine_e2e_vsearch";

fn parse_url(driver: &str, url: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport
        .rsplit_once(':')
        .map_or((hostport, 0), |(h, p)| (h, p.parse().unwrap()));
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    }
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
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
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    got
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

fn only_b() -> Vec<ColumnFilter> {
    vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }]
}

const ROWS: &str = "(1, 'a', '[1,0,0]'), (2, 'b', '[0,1,0]'), (3, 'a', '[0.9,0.1,0]')";

/// The checks every SQL engine of the family passes (distances, lower is
/// closer), with `metrics` tried one by one.
async fn distance_checks(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    target: &ObjectRef,
    metrics: &[&str],
) {
    let got = found(s, d, target, &near(2)).await;
    assert_eq!(got.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 3]);
    assert!(got[0].1.abs() < 1e-6, "{got:?}");
    let mut r = near(3);
    r.filters = only_b();
    assert_eq!(
        found(s, d, target, &r)
            .await
            .iter()
            .map(|r| r.0)
            .collect::<Vec<_>>(),
        [2]
    );
    let mut r = near(3);
    r.threshold = Some(0.001);
    assert_eq!(
        found(s, d, target, &r)
            .await
            .iter()
            .map(|r| r.0)
            .collect::<Vec<_>>(),
        [1]
    );
    for m in metrics {
        let mut r = near(1);
        r.metric = Some((*m).into());
        assert_eq!(found(s, d, target, &r).await[0].0, 1, "{m}");
    }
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

async fn drop_db(d: &dyn Driver, cfg: &ConnectionConfig, how: &str) {
    if let Ok(mut admin) = d.connect(cfg, None).await {
        let mut out = QueryOutcome::default();
        let _ = admin
            .execute(
                &format!("DROP DATABASE IF EXISTS {NAME} {how}"),
                0,
                &mut out,
            )
            .await;
    }
}

fn target(schema: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some(schema.into()),
        name: "items".into(),
    }
}

#[tokio::test]
#[ignore]
async fn pgvector_search() {
    let Ok(url) = std::env::var("DBINE_TEST_PGVECTOR_URL") else {
        eprintln!("DBINE_TEST_PGVECTOR_URL not set; skipping");
        return;
    };
    let cfg = parse_url("postgres", &url);
    let d = driver("postgres");
    drop_db(&*d, &cfg, "WITH (FORCE)").await;
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    run(&mut admin, &format!("CREATE DATABASE {NAME}")).await;
    drop(admin);
    let body = async {
        let mut s = d.connect(&cfg, Some(NAME)).await.expect("connect");
        run(&mut s, "CREATE EXTENSION vector").await;
        run(
            &mut s,
            "CREATE TABLE public.items (id int PRIMARY KEY, cat text, v vector(3), h halfvec(3), sp sparsevec(5))",
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO public.items (id, cat, v) VALUES {ROWS}"),
        )
        .await;
        run(&mut s, "UPDATE public.items SET h = v::halfvec").await;
        // Each row's sparse vector has its 1 at its own id (one-based).
        run(
            &mut s,
            "UPDATE public.items SET sp = ('{' || id || ':1}/5')::sparsevec",
        )
        .await;
        run(
            &mut s,
            "CREATE INDEX ON public.items USING hnsw (v vector_cosine_ops)",
        )
        .await;
        let t = target("public");
        distance_checks(&mut s, &*d, &t, &["cosine", "l2", "ip", "l1"]).await;
        // halfvec through the same operators.
        let mut r = near(1);
        r.column = "h".into();
        assert_eq!(found(&mut s, &*d, &t, &r).await[0].0, 1);
        // Sparse: row 2 has its 1 at the second position (one-based 2).
        let mut r = near(1);
        r.column = "sp".into();
        r.metric = Some("l2".into());
        r.query = VectorQuery::Sparse {
            indices: vec![1],
            values: vec![1.0],
            dims: Some(5),
        };
        assert_eq!(found(&mut s, &*d, &t, &r).await[0].0, 2);
        // The cosine index serves the cosine search.
        let script = d.vector_search(&t, &near(2)).unwrap();
        let plan = run(
            &mut s,
            &format!("SET enable_seqscan = off; EXPLAIN {}", script.text),
        )
        .await;
        let text = format!("{:?}", plan.results);
        assert!(text.contains("items_v_idx"), "{text}");
    };
    guarded(body, drop_db(&*d, &cfg, "WITH (FORCE)")).await;
}

#[tokio::test]
#[ignore]
async fn cockroach_search() {
    let Ok(url) = std::env::var("DBINE_TEST_COCKROACH_URL") else {
        eprintln!("DBINE_TEST_COCKROACH_URL not set; skipping");
        return;
    };
    let cfg = parse_url("cockroachdb", &url);
    let d = driver("cockroachdb");
    drop_db(&*d, &cfg, "CASCADE").await;
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    run(&mut admin, &format!("CREATE DATABASE {NAME}")).await;
    drop(admin);
    let body = async {
        let mut s = d.connect(&cfg, Some(NAME)).await.expect("connect");
        run(
            &mut s,
            "CREATE TABLE public.items (id INT PRIMARY KEY, cat STRING, v VECTOR(3))",
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO public.items (id, cat, v) VALUES {ROWS}"),
        )
        .await;
        distance_checks(&mut s, &*d, &target("public"), &["cosine", "l2", "ip"]).await;
    };
    guarded(body, drop_db(&*d, &cfg, "CASCADE")).await;
}

#[tokio::test]
#[ignore]
async fn risingwave_search() {
    let Ok(url) = std::env::var("DBINE_TEST_RISINGWAVE_URL") else {
        eprintln!("DBINE_TEST_RISINGWAVE_URL not set; skipping");
        return;
    };
    let cfg = parse_url("risingwave", &url);
    let d = driver("risingwave");
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let drop_schema = format!("DROP SCHEMA IF EXISTS {NAME} CASCADE");
    run(&mut s, &drop_schema).await;
    run(&mut s, &format!("CREATE SCHEMA {NAME}")).await;
    let body = async {
        run(
            &mut s,
            &format!("CREATE TABLE {NAME}.items (id int, cat varchar, v vector(3))"),
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO {NAME}.items (id, cat, v) VALUES {ROWS}"),
        )
        .await;
        run(&mut s, "FLUSH").await;
        distance_checks(&mut s, &*d, &target(NAME), &["cosine", "l2", "ip", "l1"]).await;
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    let mut out = QueryOutcome::default();
    let _ = s.execute(&drop_schema, 0, &mut out).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test]
#[ignore]
async fn cratedb_search() {
    let Ok(url) = std::env::var("DBINE_TEST_CRATEDB_URL") else {
        eprintln!("DBINE_TEST_CRATEDB_URL not set; skipping");
        return;
    };
    let cfg = parse_url("cratedb", &url);
    let d = driver("cratedb");
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let drop_table = format!("DROP TABLE IF EXISTS {NAME}.items");
    run(&mut s, &drop_table).await;
    let body = async {
        run(
            &mut s,
            &format!("CREATE TABLE {NAME}.items (id INT, cat TEXT, v FLOAT_VECTOR(3))"),
        )
        .await;
        run(
            &mut s,
            &format!(
                "INSERT INTO {NAME}.items (id, cat, v) VALUES (1, 'a', [1, 0, 0]), (2, 'b', [0, 1, 0]), (3, 'a', [0.9, 0.1, 0])"
            ),
        )
        .await;
        run(&mut s, &format!("REFRESH TABLE {NAME}.items")).await;
        let t = target(NAME);
        let got = found(&mut s, &*d, &t, &near(2)).await;
        assert_eq!(got.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 3]);
        let mut r = near(3);
        r.filters = only_b();
        assert_eq!(
            found(&mut s, &*d, &t, &r)
                .await
                .iter()
                .map(|r| r.0)
                .collect::<Vec<_>>(),
            [2]
        );
        let mut r = near(3);
        r.threshold = Some(got[0].1 - 1e-6);
        assert_eq!(
            found(&mut s, &*d, &t, &r)
                .await
                .iter()
                .map(|r| r.0)
                .collect::<Vec<_>>(),
            [1]
        );
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    let mut out = QueryOutcome::default();
    let _ = s.execute(&drop_table, 0, &mut out).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
