//! The vector search's query (`Driver::vector_search`) against a real Db2
//! LUW 12.1.2 or later through IBM's CLI / ODBC driver and the "db2"
//! preset, ignored by default and skipped without its connection (the
//! same variable as `tests/db2.rs`):
//!
//! ```sh
//! DBINE_TEST_ODBC_DB2='host=127.0.0.1;port=25037;database=testdb;user=db2inst1;password=…;odbc_driver=IBM DB2 ODBC DRIVER' \
//!   cargo test -p dbine-driver-odbc --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`), searches near
//! the first and checks the order, the score column, a filter, a threshold
//! and each distance. Its table is dropped first and at the end, also when
//! a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const TABLE: &str = "DBINE_E2E_VSEARCH";

/// The connection from `DBINE_TEST_ODBC_DB2`, or `None` (skipped).
fn cfg() -> Option<ConnectionConfig> {
    let Ok(raw) = std::env::var("DBINE_TEST_ODBC_DB2") else {
        eprintln!("DBINE_TEST_ODBC_DB2 not set; skipping");
        return None;
    };
    let mut c = ConnectionConfig {
        driver: "db2".into(),
        ..Default::default()
    };
    for part in raw.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k.trim() {
            "host" => c.host = v.into(),
            "port" => c.port = v.parse().unwrap_or(0),
            "database" => c.database = v.into(),
            "user" => c.username = Some(v.into()),
            "password" => c.password = Some(v.into()),
            key => {
                c.options.insert(key.into(), v.into());
            }
        }
    }
    Some(c)
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_odbc::drivers()
        .into_iter()
        .find(|d| d.info().id == "db2")
        .expect("db2 preset")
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

async fn drop_table(s: &mut Box<dyn Session>) {
    let mut out = QueryOutcome::default();
    let _ = s.execute(&format!("DROP TABLE {TABLE}"), 0, &mut out).await;
}

fn target() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: TABLE.into(),
    }
}

fn near(k: u32) -> VectorSearch {
    VectorSearch {
        column: "V".into(),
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

/// The `ID`s and distances of a search's result, in order.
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
            .unwrap_or_else(|| panic!("no column {name}: {:?}", r.columns))
    };
    // The table's columns, the vector marked (from the catalog), and the
    // distance.
    assert!(r.columns[at("V")].vector.is_some(), "{:?}", r.columns);
    let (id, score) = (at("ID"), at(&script.score_column));
    let num = |v: &Value| match v {
        Value::Number(n) => n.as_f64().unwrap(),
        Value::String(t) => t.trim().parse().unwrap(),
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

#[tokio::test]
#[ignore]
async fn db2_search() {
    let Some(cfg) = cfg() else { return };
    let d = driver();
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    drop_table(&mut admin).await;
    // In a task: a failed check still drops the table.
    let outcome = tokio::spawn(scenario(d, cfg)).await;
    drop_table(&mut admin).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn scenario(d: Arc<dyn Driver>, cfg: ConnectionConfig) {
    let mut s = d.connect(&cfg, None).await.expect("connect");
    run(
        &mut s,
        &format!(
            "CREATE TABLE {TABLE} (ID INTEGER NOT NULL PRIMARY KEY, CAT VARCHAR(10), V VECTOR(3, FLOAT32))"
        ),
    )
    .await;
    run(
        &mut s,
        &format!(
            "INSERT INTO {TABLE} (ID, CAT, V) VALUES \
             (1, 'a', VECTOR('[1,0,0]', 3, FLOAT32)), \
             (2, 'b', VECTOR('[0,1,0]', 3, FLOAT32)), \
             (3, 'a', VECTOR('[0.9,0.1,0]', 3, FLOAT32))"
        ),
    )
    .await;
    let got = found(&mut s, &*d, &near(2)).await;
    assert_eq!(ids(&got), [1, 3]);
    assert!(got[0].1.abs() < 1e-6, "{got:?}");
    let mut r = near(3);
    r.filters = vec![ColumnFilter {
        column: "CAT".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(&mut s, &*d, &r).await), [2]);
    let mut r = near(3);
    r.threshold = Some(0.001);
    assert_eq!(ids(&found(&mut s, &*d, &r).await), [1]);
    for m in ["cosine", "l2", "euclidean_squared", "ip", "l1"] {
        let mut r = near(3);
        r.metric = Some(m.into());
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3, 2], "{m}");
    }
    // DOT is the negative dot product.
    let mut r = near(1);
    r.metric = Some("ip".into());
    assert!((found(&mut s, &*d, &r).await[0].1 + 1.0).abs() < 1e-6);
    // HAMMING counts the coordinates that differ (FLOAT32 too): rows 2
    // and 3 tie at 2.
    let mut r = near(3);
    r.metric = Some("hamming".into());
    let got = found(&mut s, &*d, &r).await;
    assert_eq!(got[0], (1, 0.0));
    assert!(got[1..].iter().all(|r| r.1 == 2.0), "{got:?}");
}
