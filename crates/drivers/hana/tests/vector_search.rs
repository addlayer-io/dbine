//! The vector search's query (`Driver::vector_search`) against a real SAP
//! HANA Cloud, ignored by default and skipped without its URL (there's no
//! HANA Cloud image to run locally):
//!
//! ```sh
//! DBINE_TEST_HANA_URL='hana://USER:PASSWORD@xxxx.hana.prod-eu10.hanacloud.ondemand.com:443?tls' \
//!   cargo test -p dbine-driver-hana --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`), searches near
//! the first and checks the order, the score column and its direction, a
//! filter, a threshold and both functions, then again with an HNSW index
//! (whose plan it prints); where the server has `HALF_VECTOR` (QRC 2/2025),
//! the same in a `HALF_VECTOR(3)` column, searched with a `HALF_VECTOR`
//! query vector. A server that isn't HANA Cloud is skipped. Its tables are
//! dropped first and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorElement, VectorMeta, VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const TABLE: &str = "DBINE_E2E_VSEARCH";
/// The `HALF_VECTOR` table.
const HALF_TABLE: &str = "DBINE_E2E_VSEARCH_H";

fn config() -> Option<ConnectionConfig> {
    let Ok(url) = std::env::var("DBINE_TEST_HANA_URL") else {
        eprintln!("DBINE_TEST_HANA_URL not set; skipping");
        return None;
    };
    let rest = url
        .strip_prefix("hana://")
        .expect("hana://user:pass@host:port");
    let (rest, tls) = match rest.split_once('?') {
        Some((r, q)) => (r, q.contains("tls")),
        None => (rest, false),
    };
    let (cred, addr) = rest.rsplit_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (host, port) = addr.rsplit_once(':').unwrap();
    Some(ConnectionConfig {
        driver: "hana".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        encrypt: tls,
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_hana::drivers().remove(0)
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
    for t in [TABLE, HALF_TABLE] {
        let mut out = QueryOutcome::default();
        let _ = s.execute(&format!("DROP TABLE {t}"), 0, &mut out).await;
    }
}

/// The table searched and its column's element.
#[derive(Clone, Copy)]
struct Table {
    name: &'static str,
    element: VectorElement,
}

const REAL: Table = Table {
    name: TABLE,
    element: VectorElement::F32,
};

fn target() -> ObjectRef {
    target_of(REAL)
}

fn target_of(t: Table) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: t.name.into(),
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

/// The `ID`s and scores of a search's result, closest first.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    t: Table,
    req: &VectorSearch,
) -> Vec<(i64, f64)> {
    let mut req = req.clone();
    req.column_type = Some(VectorMeta::dense(Some(3), t.element));
    let script = d.vector_search(&target_of(t), &req).unwrap();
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
            .unwrap_or_else(|| panic!("no column {name}: {:?}", r.columns))
    };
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
        if script.higher_is_closer {
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    got
}

fn ids(rows: &[(i64, f64)]) -> Vec<i64> {
    rows.iter().map(|r| r.0).collect()
}

async fn checks(s: &mut Box<dyn Session>, d: &dyn Driver, t: Table) {
    // Cosine similarity: 1 for the same vector.
    let got = found(s, d, t, &near(2)).await;
    assert_eq!(ids(&got), [1, 3]);
    assert!((got[0].1 - 1.0).abs() < 1e-3, "{got:?}");
    let mut r = near(3);
    r.filters = vec![ColumnFilter {
        column: "CAT".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(s, d, t, &r).await), [2]);
    let mut r = near(3);
    r.threshold = Some(0.999);
    assert_eq!(ids(&found(s, d, t, &r).await), [1]);
    // L2 distance: 0 for the same vector, the threshold the other way.
    let mut r = near(3);
    r.metric = Some("l2".into());
    let got = found(s, d, t, &r).await;
    assert_eq!(ids(&got), [1, 3, 2]);
    assert!(got[0].1.abs() < 1e-3, "{got:?}");
    r.threshold = Some(0.2);
    assert_eq!(ids(&found(s, d, t, &r).await), [1, 3]);
}

#[tokio::test]
#[ignore]
async fn hana_cloud_search() {
    let Some(cfg) = config() else { return };
    let d = driver();
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    let version = run(&mut admin, "SELECT VERSION FROM SYS.M_DATABASE").await;
    let version = version.results[0].rows[0][0]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if !version.starts_with('4') {
        eprintln!("SAP HANA {version} isn't HANA Cloud (no vectors); skipping");
        return;
    }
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
            "CREATE COLUMN TABLE {TABLE} (ID INTEGER PRIMARY KEY, CAT NVARCHAR(10), V REAL_VECTOR(3))"
        ),
    )
    .await;
    for (id, cat, v) in [
        (1, "a", "[1,0,0]"),
        (2, "b", "[0,1,0]"),
        (3, "a", "[0.9,0.1,0]"),
    ] {
        run(
            &mut s,
            &format!("INSERT INTO {TABLE} VALUES ({id}, '{cat}', TO_REAL_VECTOR('{v}'))"),
        )
        .await;
    }
    checks(&mut s, &*d, REAL).await;
    // The same with an HNSW index of the cosine similarity.
    run(
        &mut s,
        &format!(
            "CREATE HNSW VECTOR INDEX {TABLE}_HNSW ON {TABLE} (V) SIMILARITY FUNCTION COSINE_SIMILARITY"
        ),
    )
    .await;
    checks(&mut s, &*d, REAL).await;
    let script = d.vector_search(&target(), &near(2)).unwrap();
    run(
        &mut s,
        &format!(
            "EXPLAIN PLAN SET STATEMENT_NAME = '{TABLE}' FOR {}",
            script.text
        ),
    )
    .await;
    let plan = run(
        &mut s,
        &format!(
            "SELECT OPERATOR_NAME, OPERATOR_DETAILS FROM EXPLAIN_PLAN_TABLE WHERE STATEMENT_NAME = '{TABLE}'"
        ),
    )
    .await;
    eprintln!("{:?}", plan.results);
    run(
        &mut s,
        &format!("DELETE FROM EXPLAIN_PLAN_TABLE WHERE STATEMENT_NAME = '{TABLE}'"),
    )
    .await;
    // HALF_VECTOR, where the server has it.
    let mut out = QueryOutcome::default();
    let made = s
        .execute(
            &format!(
                "CREATE COLUMN TABLE {HALF_TABLE} (ID INTEGER PRIMARY KEY, CAT NVARCHAR(10), V HALF_VECTOR(3))"
            ),
            0,
            &mut out,
        )
        .await;
    if made.is_err() || out.error.is_some() {
        eprintln!("no HALF_VECTOR here (QRC 2/2025): {made:?} {:?}", out.error);
        return;
    }
    for (id, cat, v) in [
        (1, "a", "[1,0,0]"),
        (2, "b", "[0,1,0]"),
        (3, "a", "[0.9,0.1,0]"),
    ] {
        run(
            &mut s,
            &format!("INSERT INTO {HALF_TABLE} VALUES ({id}, '{cat}', TO_HALF_VECTOR('{v}'))"),
        )
        .await;
    }
    let half = Table {
        name: HALF_TABLE,
        element: VectorElement::F16,
    };
    checks(&mut s, &*d, half).await;
}
