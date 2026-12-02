//! The vector search's queries (`Driver::vector_search`) against a real
//! sqld (`dbine-test-libsql`), ignored by default and skipped without its
//! URL:
//!
//! ```sh
//! DBINE_LIBSQL_URL=http://localhost:25880 \
//!   cargo test -p dbine-driver-libsql --test vector_search -- --ignored --nocapture
//! ```
//!
//! Three rows (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) in `F32_BLOB(3)`,
//! `F64_BLOB(3)` and `F16_BLOB(3)` columns (the first with a cosine vector
//! index, the third with a euclidean one) are searched near `[1,0,0]`,
//! checking the order, the distance, a filter, a threshold and both
//! metrics; a `F1BIT_BLOB(3)` column ranks by the Hamming distance. Then
//! again naming each index in the request: its metric is searched through
//! it (`vector_top_k`, a virtual table in the plan), the other metric and
//! the filtered searches exactly. The table is dropped first and at the
//! end, also when a check fails.

use dbine_driver::{
    kinds, ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, SearchIndex,
    Session, VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const TABLE: &str = "dbine_e2e_vsearch_items";

fn driver() -> Arc<dyn Driver> {
    dbine_driver_libsql::drivers().pop().unwrap()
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
    let script = d.vector_search(target, req).unwrap();
    eprintln!("{}", script.text);
    // Through the index where the request names it, searches with its
    // metric and has no filters: `vector_top_k`'s virtual table in the
    // plan, else a scan of the table.
    let indexed = req.index.as_ref().is_some_and(|i| {
        req.filters.is_empty()
            && req
                .metric
                .as_deref()
                .is_none_or(|m| Some(m) == i.metric.as_deref())
    });
    assert_eq!(
        script.text.contains("vector_top_k("),
        indexed,
        "{}",
        script.text
    );
    let plan = run(s, &format!("EXPLAIN QUERY PLAN {}", script.text)).await;
    let plan = format!("{:?}", plan.results);
    // The index's rows by rowid, or the table scanned.
    assert_eq!(plan.contains("SCAN knn VIRTUAL TABLE"), indexed, "{plan}");
    assert_eq!(
        plan.contains(&format!("String(\"SCAN {}\")", target.name)),
        !indexed,
        "{plan}"
    );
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

/// The column searched and the index the request names for it (as the
/// describe reads it: name and metric).
#[derive(Clone, Copy)]
struct Col {
    name: &'static str,
    index: Option<(&'static str, &'static str)>,
}

fn near(c: Col, k: u32) -> VectorSearch {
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
        column_type: None,
        index: c.index.map(|(name, metric)| SearchIndex {
            name: Some(format!("{TABLE}_{name}")),
            metric: Some(metric.into()),
            algorithm: None,
        }),
        columns: vec![],
        column_types: vec![],
        keywords_column: None,
        server_version: None,
    }
}

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

async fn checks(s: &mut Box<dyn Session>, d: &dyn Driver, target: &ObjectRef, c: Col) {
    let column = c.name;
    let got = found(s, d, target, &near(c, 2)).await;
    assert_eq!(ids(&got), [1, 3], "{column}");
    assert!(got[0].1.abs() < 1e-3, "{got:?}");
    let mut r = near(c, 3);
    r.filters = vec![ColumnFilter {
        column: "cat".into(),
        op: FilterOp::Eq,
        values: vec![json!("b")],
        sql: None,
    }];
    assert_eq!(ids(&found(s, d, target, &r).await), [2], "{column}");
    let mut r = near(c, 3);
    r.threshold = Some(0.001);
    assert_eq!(ids(&found(s, d, target, &r).await), [1], "{column}");
    for m in ["cosine", "l2"] {
        let mut r = near(c, 3);
        r.metric = Some(m.into());
        assert_eq!(
            ids(&found(s, d, target, &r).await),
            [1, 3, 2],
            "{column} {m}"
        );
    }
}

#[tokio::test]
#[ignore]
async fn libsql_search() {
    let Ok(url) = std::env::var("DBINE_LIBSQL_URL") else {
        eprintln!("DBINE_LIBSQL_URL not set; skipping");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "libsql".into(),
        host: url,
        ..Default::default()
    };
    let drop_table = format!("DROP TABLE IF EXISTS {TABLE}");
    let mut s = driver().connect(&cfg, None).await.expect("connect");
    run(&mut s, &drop_table).await;
    // In a task of its own, so the table is dropped also when a check fails.
    let body = tokio::spawn(async move {
        let d = driver();
        run(
            &mut s,
            &format!(
                "CREATE TABLE {TABLE} (id INTEGER PRIMARY KEY, cat TEXT, v F32_BLOB(3), d F64_BLOB(3), h F16_BLOB(3), b F1BIT_BLOB(3))"
            ),
        )
        .await;
        run(
            &mut s,
            &format!("CREATE INDEX {TABLE}_v ON {TABLE} (libsql_vector_idx(v, 'metric=cosine'))"),
        )
        .await;
        run(
            &mut s,
            &format!("CREATE INDEX {TABLE}_h ON {TABLE} (libsql_vector_idx(h, 'metric=l2'))"),
        )
        .await;
        run(
            &mut s,
            &format!(
                "INSERT INTO {TABLE} VALUES
                 (1, 'a', vector32('[1,0,0]'), vector64('[1,0,0]'), vector16('[1,0,0]'), vector1bit('[1,0,0]')),
                 (2, 'b', vector32('[0,1,0]'), vector64('[0,1,0]'), vector16('[0,1,0]'), vector1bit('[0,1,1]')),
                 (3, 'a', vector32('[0.9,0.1,0]'), vector64('[0.9,0.1,0]'), vector16('[0.9,0.1,0]'), vector1bit('[1,1,0]'))"
            ),
        )
        .await;
        let t = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: None,
            name: TABLE.into(),
        };
        for name in ["v", "d", "h"] {
            checks(&mut s, &*d, &t, Col { name, index: None }).await;
        }
        // Naming the indexes: each one's metric through it.
        for (name, metric) in [("v", "cosine"), ("h", "l2")] {
            let c = Col {
                name,
                index: Some((name, metric)),
            };
            checks(&mut s, &*d, &t, c).await;
        }
        // Bits: the cosine distance is the Hamming distance (row 2 differs
        // in three bits, row 3 in one).
        let bits = Col {
            name: "b",
            index: None,
        };
        let got = found(&mut s, &*d, &t, &near(bits, 3)).await;
        assert_eq!(ids(&got), [1, 3, 2], "{got:?}");
    });
    let res = body.await;
    let mut s = driver().connect(&cfg, None).await.expect("connect");
    let mut out = QueryOutcome::default();
    let _ = s.execute(&drop_table, 0, &mut out).await;
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}
