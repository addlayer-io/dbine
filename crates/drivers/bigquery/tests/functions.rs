//! The function catalog (#97) against bigquery-emulator:
//!
//! ```sh
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 \
//!   cargo test -p dbine-driver-bigquery --test functions -- --ignored
//! ```
//!
//! The emulator has no `INFORMATION_SCHEMA.ROUTINES`: the built-ins come
//! from the static catalog and the user's functions are left out, as on a
//! project whose region view can't be read.

use dbine_driver::{ConnectionConfig, FunctionKind, ObjectRef, QueryOutcome};

#[tokio::test]
#[ignore]
async fn bigquery_lists_its_functions() {
    let Ok(url) = std::env::var("DBINE_TEST_BIGQUERY_URL") else {
        return;
    };
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    let mut s = dbine_driver_bigquery::drivers()
        .pop()
        .unwrap()
        .connect(&c, Some("ds1"))
        .await
        .unwrap();
    let list = s.function_catalog().await.unwrap();
    assert!(list.len() > 300, "{}", list.len());
    let find = |name: &str| list.iter().find(|f| f.name == name);
    assert_eq!(
        find("APPROX_COUNT_DISTINCT").unwrap().kind,
        FunctionKind::Aggregate
    );
    assert_eq!(find("ROW_NUMBER").unwrap().kind, FunctionKind::Window);
    assert_eq!(find("HOST").unwrap().schema, "NET");
    // The conditional expressions written as calls, and no examples.
    for name in [
        "COALESCE",
        "IF",
        "IFNULL",
        "NULLIF",
        "FLOAT64",
        "LAX_FLOAT64",
    ] {
        assert!(find(name).is_some(), "{name}");
    }
    assert_eq!(list.iter().filter(|f| f.name == "RANGE_BUCKET").count(), 1);
    assert_eq!(find("ST_UNION_AGG").unwrap().kind, FunctionKind::Aggregate);
    for absent in [
        "approx_distinct",
        "PENDING_COMMIT_TIMESTAMP",
        "toStartOfDay",
    ] {
        assert!(find(absent).is_none(), "{absent}");
    }
}

/// A function and a procedure in `ds1`, read by name; both dropped before
/// anything is asserted. Where the server refuses the routines or
/// `INFORMATION_SCHEMA.PARAMETERS` (the emulator), it prints why and
/// returns.
#[tokio::test]
#[ignore]
async fn bigquery_routine_parameters() {
    let Ok(url) = std::env::var("DBINE_TEST_BIGQUERY_URL") else {
        return;
    };
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    let mut s = dbine_driver_bigquery::drivers()
        .pop()
        .unwrap()
        .connect(&c, Some("ds1"))
        .await
        .unwrap();
    let mut made = Vec::new();
    for sql in [
        "CREATE OR REPLACE FUNCTION ds1.dbine_rp_f(a INT64, b STRING) RETURNS INT64 AS (a)",
        "CREATE OR REPLACE PROCEDURE ds1.dbine_rp_p(a INT64, OUT b INT64) BEGIN SET b = a; END",
    ] {
        let mut out = QueryOutcome::default();
        made.push(
            s.execute(sql, 10, &mut out)
                .await
                .map_err(|e| e.to_string())
                .and_then(|_| out.error.map_or(Ok(()), |e| Err(format!("{e:?}")))),
        );
    }
    let routine = |kind: &str, name: &str| ObjectRef {
        kind: kind.into(),
        schema: Some("ds1".into()),
        name: name.into(),
    };
    let f = s
        .routine_parameters(&routine("function", "dbine_rp_f"))
        .await;
    let p = s
        .routine_parameters(&routine("procedure", "dbine_rp_p"))
        .await;
    for sql in [
        "DROP FUNCTION IF EXISTS ds1.dbine_rp_f",
        "DROP PROCEDURE IF EXISTS ds1.dbine_rp_p",
    ] {
        let mut out = QueryOutcome::default();
        let _ = s.execute(sql, 10, &mut out).await;
    }
    if let Some(Err(e)) = made.iter().find(|m| m.is_err()) {
        eprintln!("the server refuses the routines: {e}");
        return;
    }
    let (f, p) = match (f, p) {
        (Ok(f), Ok(p)) => (f, p),
        (f, p) => {
            eprintln!("INFORMATION_SCHEMA.PARAMETERS refused: {f:?} {p:?}");
            return;
        }
    };
    assert_eq!(
        f[0].params
            .iter()
            .map(|p| (p.name.as_str(), p.data_type.as_str()))
            .collect::<Vec<_>>(),
        [("a", "INT64"), ("b", "STRING")]
    );
    assert_eq!(f[0].returns, "INT64");
    assert_eq!(
        p[0].params.iter().map(|p| p.mode).collect::<Vec<_>>(),
        [dbine_driver::ParamMode::In, dbine_driver::ParamMode::Out]
    );
}
