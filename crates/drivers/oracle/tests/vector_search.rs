//! The vector search's query (`Driver::vector_search`) against a real
//! Oracle 23ai / 26ai, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_ORACLE_URL=oracle://dbine:Dbine123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`, with BINARY
//! and SPARSE vectors too), searches near the first and checks the order,
//! the score column, a filter, a threshold and each distance, then that an
//! IVF index (which needs no vector memory pool) serves the search. Its
//! table is dropped first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const TABLE: &str = "DBINE_E2E_VSEARCH";
/// The table of the index check: never searched before its plan is read
/// (Oracle's optimizer keeps what it learnt from a search of a small
/// table and then scans it whole).
const IX_TABLE: &str = "DBINE_E2E_VSEARCH_IX";

fn config() -> Option<ConnectionConfig> {
    let Ok(url) = std::env::var("DBINE_TEST_ORACLE_URL") else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return None;
    };
    let rest = url
        .strip_prefix("oracle://")
        .expect("oracle://user:pass@host:port/service");
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (hostport, service) = addr.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    Some(cfg)
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_oracle::drivers().remove(0)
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

async fn drop_tables(s: &mut Box<dyn Session>) {
    for t in [TABLE, IX_TABLE] {
        let mut out = QueryOutcome::default();
        let _ = s
            .execute(&format!("DROP TABLE {t} PURGE"), 0, &mut out)
            .await;
    }
}

fn target(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: name.into(),
    }
}

fn near(column: &str, values: &[f64], k: u32) -> VectorSearch {
    VectorSearch {
        column: column.into(),
        query: VectorQuery::Dense {
            values: values.to_vec(),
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

fn v(k: u32) -> VectorSearch {
    near("V", &[1.0, 0.0, 0.0], k)
}

/// The `ID`s and distances of a search's result, in order.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(i64, f64)> {
    found_in(s, d, TABLE, req).await
}

async fn found_in(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    table: &str,
    req: &VectorSearch,
) -> Vec<(i64, f64)> {
    let script = d.vector_search(&target(table), req).unwrap();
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
            .unwrap_or_else(|| panic!("no column {name}: {:?}", r.columns))
    };
    // The table's columns, the vectors marked, and the distance.
    assert!(r.columns[at("V")].vector.is_some(), "{:?}", r.columns);
    let (id, score) = (at("ID"), at(&script.score_column));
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
    let got = found(s, d, &v(2)).await;
    assert_eq!(ids(&got), [1, 3]);
    assert!(got[0].1.abs() < 1e-6, "{got:?}");
    let mut r = v(3);
    r.filters = vec![ColumnFilter {
        column: "CAT".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(s, d, &r).await), [2]);
    let mut r = v(3);
    r.threshold = Some(0.001);
    assert_eq!(ids(&found(s, d, &r).await), [1]);
    for m in ["cosine", "l2", "euclidean_squared", "ip", "l1", "hamming"] {
        let mut r = v(3);
        r.metric = Some(m.into());
        assert_eq!(found(s, d, &r).await[0].0, 1, "{m}");
    }
    // DOT is the negative dot product.
    let mut r = v(1);
    r.metric = Some("ip".into());
    assert!((found(s, d, &r).await[0].1 + 1.0).abs() < 1e-6);
}

#[tokio::test]
#[ignore]
async fn oracle_search() {
    let Some(cfg) = config() else { return };
    let d = driver();
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    drop_tables(&mut admin).await;
    // In a task: a failed check still drops the tables.
    let outcome = tokio::spawn(scenario(d, cfg)).await;
    drop_tables(&mut admin).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn scenario(d: Arc<dyn Driver>, cfg: ConnectionConfig) {
    let mut s = d.connect(&cfg, None).await.expect("connect");
    {
        run(
            &mut s,
            &format!(
                "CREATE TABLE {TABLE} (ID NUMBER PRIMARY KEY, CAT VARCHAR2(10), V VECTOR(3, FLOAT32), \
                 B VECTOR(8, BINARY), SP VECTOR(5, FLOAT32, SPARSE))"
            ),
        )
        .await;
        // B: 10000000, 01000000, 11000000; SP: a 1 at the row's own index
        // (zero-based id - 1).
        for (id, cat, v, b, sp) in [
            (1, "a", "[1,0,0]", "[128]", "[5,[0],[1]]"),
            (2, "b", "[0,1,0]", "[64]", "[5,[1],[1]]"),
            (3, "a", "[0.9,0.1,0]", "[192]", "[5,[2],[1]]"),
        ] {
            run(
                &mut s,
                &format!(
                    "INSERT INTO {TABLE} (ID, CAT, V, B, SP) VALUES ({id}, '{cat}', '{v}', '{b}', '{sp}')"
                ),
            )
            .await;
        }
        run(&mut s, "COMMIT").await;
        checks(&mut s, &*d).await;

        // BINARY: the cell's bits, without a metric (HAMMING), HAMMING
        // and JACCARD.
        let bits = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        for m in [None, Some("hamming"), Some("jaccard")] {
            let mut r = near("B", &bits, 3);
            r.metric = m.map(Into::into);
            assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3, 2], "{m:?}");
        }

        // SPARSE: row 2 has its 1 at index 1.
        let mut r = v(1);
        r.column = "SP".into();
        r.metric = Some("l2".into());
        r.query = VectorQuery::Sparse {
            indices: vec![1],
            values: vec![1.0],
            dims: Some(5),
        };
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [2]);

        // An IVF index of the distance serves the search, with or without
        // the metric and the threshold, with enough rows for the optimizer
        // to take it (the extra ones far from the query).
        run(
            &mut s,
            &format!("CREATE TABLE {IX_TABLE} (ID NUMBER PRIMARY KEY, V VECTOR(3, FLOAT32))"),
        )
        .await;
        run(
            &mut s,
            &format!(
                "INSERT INTO {IX_TABLE} (ID, V) SELECT LEVEL, CASE LEVEL WHEN 1 THEN '[1,0,0]' WHEN 2 THEN '[0,1,0]' \
                 WHEN 3 THEN '[0.9,0.1,0]' ELSE '[-1,' || LEVEL || ',0]' END FROM dual CONNECT BY LEVEL <= 2000"
            ),
        )
        .await;
        run(&mut s, "COMMIT").await;
        run(
            &mut s,
            &format!(
                "CREATE VECTOR INDEX {IX_TABLE}_IVF ON {IX_TABLE} (V) ORGANIZATION NEIGHBOR PARTITIONS DISTANCE COSINE"
            ),
        )
        .await;
        for (metric, threshold) in [(None, None), (Some("cosine"), Some(0.5))] {
            let mut r = v(2);
            r.metric = metric.map(Into::into);
            r.threshold = threshold;
            let script = d.vector_search(&target(IX_TABLE), &r).unwrap();
            run(&mut s, &format!("EXPLAIN PLAN FOR {}", script.text)).await;
            let plan = run(
                &mut s,
                "SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY(format => 'BASIC'))",
            )
            .await;
            let text = format!("{:?}", plan.results);
            assert!(text.contains("IVF_FLAT_CENTROIDS"), "{metric:?}: {text}");
        }
        assert_eq!(found_in(&mut s, &*d, IX_TABLE, &v(1)).await[0].0, 1);
        // Another distance: an exact search.
        let mut r = v(2);
        r.metric = Some("l2".into());
        assert_eq!(ids(&found_in(&mut s, &*d, IX_TABLE, &r).await), [1, 3]);
    }
}
