//! The vector search's queries (`Driver::vector_search`) against a real
//! LanceDB database: like the crate's other tests, in a directory of its
//! own under the system's temp dir (tempfile), removed at the end, so no
//! server is needed.
//!
//! `dbine_e2e_vsearch` holds three rows near `[1,0,0]`, `[0,1,0]` and
//! `[0.9,0.1,0]`; each metric searches near `[1,0,0]` and the order, the
//! `_distance` column, a filter and the threshold are checked.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};

const TABLE: &str = "dbine_e2e_vsearch";

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    if let Some(e) = out.error.take() {
        panic!("{text}: {e}");
    }
    out
}

fn near(metric: Option<&str>, k: u32) -> VectorSearch {
    VectorSearch {
        column: "vec".into(),
        query: VectorQuery::Dense {
            values: vec![1.0, 0.0, 0.0],
        },
        k,
        metric: metric.map(Into::into),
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

/// The ids and distances of a search's result, in order (closest first).
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(i64, f64)> {
    let target = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: TABLE.into(),
    };
    let script = d.vector_search(&target, req).unwrap();
    eprintln!("{}", script.text);
    assert!(!script.higher_is_closer);
    let out = run(s, &script.text).await;
    let r = &out.results[0];
    let at = |n: &str| {
        r.columns
            .iter()
            .position(|c| c.name == n)
            .unwrap_or_else(|| panic!("no column {n}: {:?}", r.columns))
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
    for w in got.windows(2) {
        assert!(w[0].1 <= w[1].1, "{got:?}");
    }
    got
}

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

#[tokio::test]
async fn lancedb_search() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let d = dbine_driver_lancedb::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    eprintln!("{}", s.server_version().await.unwrap());
    run(
        &mut s,
        &format!("CREATE TABLE {TABLE} (id BIGINT NOT NULL, cat VARCHAR, vec FLOAT[3], PRIMARY KEY (id))"),
    )
    .await;
    run(
        &mut s,
        &format!("INSERT INTO {TABLE} VALUES (1, 'a', [1.0, 0.0, 0.0]), (2, 'b', [0.0, 1.0, 0.0]), (3, 'a', [0.9, 0.1, 0.0])"),
    )
    .await;
    for m in [None, Some("l2"), Some("cosine"), Some("ip")] {
        let got = found(&mut s, &*d, &near(m, 2)).await;
        assert_eq!(ids(&got), [1, 3], "{m:?}");
    }
    // L2 is squared: row 2 is at 2.
    let got = found(&mut s, &*d, &near(None, 3)).await;
    assert_eq!(ids(&got), [1, 3, 2]);
    assert!(
        got[0].1.abs() < 1e-6 && (got[2].1 - 2.0).abs() < 1e-5,
        "{got:?}"
    );
    // A filter, applied before the search.
    let mut r = near(Some("cosine"), 3);
    r.filters = vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(&mut s, &*d, &r).await), [2]);
    // The threshold: distances below it (row 3 is at 0.02).
    let mut r = near(None, 3);
    r.threshold = Some(0.05);
    assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
    let mut r = near(Some("cosine"), 3);
    r.threshold = Some(0.001);
    assert_eq!(ids(&found(&mut s, &*d, &r).await), [1]);
}
