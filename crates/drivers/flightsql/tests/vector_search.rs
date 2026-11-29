//! The vector search's queries (`Driver::vector_search`) over Flight SQL,
//! against GizmoSQL (DuckDB behind), ignored by default and skipped
//! without its URL:
//!
//! ```sh
//! docker start dbine-test-flightsql
//! DBINE_TEST_FLIGHTSQL_URL=http://localhost:25337 \
//!   cargo test -p dbine-driver-flightsql --test vector_search -- --ignored --nocapture
//! ```
//!
//! Three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) in `FLOAT[3]` and
//! `DOUBLE[3]` columns are searched near `[1,0,0]`, checking the order, the
//! distance, a filter, a threshold and every metric; where vss is installed
//! on the server, the plan of the search uses an HNSW index. The table is
//! dropped first and at the end, also when a check fails.

use dbine_driver::{
    kinds, ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};

const TABLE: &str = "dbine_e2e_vsearch_items";

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_FLIGHTSQL_URL").ok()?;
    let rest = url.split("://").nth(1)?;
    let (host, port) = rest.trim_end_matches('/').rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "flightsql".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_USER").unwrap_or_else(|_| "gizmosql_user".into()),
        ),
        password: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_PASSWORD").unwrap_or_else(|_| "secreto1".into()),
        ),
        ..Default::default()
    })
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
}

async fn drop_table(s: &mut Box<dyn Session>) {
    let mut out = QueryOutcome::default();
    let _ = s
        .execute(&format!("DROP TABLE IF EXISTS {TABLE}"), 10, &mut out)
        .await;
}

#[tokio::test]
#[ignore]
async fn flightsql_search() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_FLIGHTSQL_URL not set; skipping");
        return;
    };
    let d = dbine_driver_flightsql::drivers().pop().unwrap();
    let mut s = d.connect(&c, None).await.expect("connect");
    drop_table(&mut s).await;
    // In a task of its own, so the table is dropped also when a check fails.
    let d2 = d.clone();
    let outcome = tokio::spawn(async move {
        let d = d2.as_ref();
        let version = run(&mut s, "SELECT version()").await;
        eprintln!("DuckDB behind: {:?}", version.results[0].rows[0][0]);
        // GizmoSQL names the engine and its version: `gizmosql duckdb v1.4.1`.
        let named = s.server_version().await.unwrap();
        eprintln!("{named}");
        assert!(named.to_lowercase().contains("duckdb v"), "{named}");
        run(
            &mut s,
            &format!("CREATE TABLE {TABLE} (id INTEGER, cat VARCHAR, v FLOAT[3], d DOUBLE[3])"),
        )
        .await;
        run(
            &mut s,
            &format!("INSERT INTO {TABLE} VALUES (1, 'a', [1,0,0], [1,0,0]), (2, 'b', [0,1,0], [0,1,0]), (3, 'a', [0.9,0.1,0], [0.9,0.1,0])"),
        )
        .await;
        let t = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: Some("main".into()),
            name: TABLE.into(),
        };
        checks(&mut s, d, &t, "v", None).await;
        checks(&mut s, d, &t, "d", None).await;
        // DuckDB 0.10–1.0's form, which later ones take too.
        checks(&mut s, d, &t, "v", Some("gizmosql duckdb v1.0.0")).await;
        // vss's HNSW, where the extension is installed on the server.
        let mut out = QueryOutcome::default();
        let vss = s.execute("LOAD vss", 10, &mut out).await.is_ok() && out.error.is_none();
        if vss {
            run(
                &mut s,
                &format!(
                    "SET hnsw_enable_experimental_persistence = true; CREATE INDEX {TABLE}_v ON {TABLE} USING HNSW (v) WITH (metric = 'cosine')"
                ),
            )
            .await;
            let mut r = near("v", 2);
            r.server_version = Some(s.server_version().await.unwrap());
            let script = d.vector_search(&t, &r).unwrap();
            let plan = run(&mut s, &format!("EXPLAIN {}", script.text)).await;
            let text = format!("{:?}", plan.results)
                .to_lowercase()
                .replace('_', " ");
            assert!(text.contains("hnsw index scan"), "{text}");
            assert_eq!(ids(&found(&mut s, d, &t, &near("v", 2)).await), [1, 3]);
        } else {
            eprintln!("flightsql: vss isn't installed on the server; the HNSW step is skipped");
        }
    })
    .await;
    let mut s = d.connect(&c, None).await.expect("connect");
    drop_table(&mut s).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
