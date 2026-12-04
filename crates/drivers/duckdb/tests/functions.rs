//! The function catalog (issue #97) on an in-memory database: DuckDB's own
//! list, the window functions and the user's macros.

use dbine_driver::{ConnectionConfig, FunctionKind, ObjectRef, QueryOutcome};

#[tokio::test]
async fn the_catalog_is_duckdbs_list() {
    let cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: ":memory:".into(),
        ..Default::default()
    };
    let d = dbine_driver_duckdb::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    let mut out = QueryOutcome::default();
    s.execute(
        "CREATE SCHEMA dbine_fn;
         CREATE MACRO dbine_fn.twice(a) AS a * 2;
         CREATE MACRO dbine_fn.upto(n) AS TABLE SELECT * FROM range(n);",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let c = s.function_catalog().await.unwrap();
    eprintln!("duckdb: {} entries", c.len());
    for f in c.iter().filter(|f| {
        ["string_split", "count", "read_csv", "concat", "row_number"].contains(&f.name.as_str())
    }) {
        eprintln!("{f:?}");
    }
    let kind = |n: &str| c.iter().find(|f| f.name == n).map(|f| f.kind);
    assert_eq!(kind("string_split"), Some(FunctionKind::Scalar));
    assert_eq!(kind("approx_count_distinct"), Some(FunctionKind::Aggregate));
    assert_eq!(kind("read_csv"), Some(FunctionKind::Table));
    assert_eq!(kind("row_number"), Some(FunctionKind::Window));
    assert_eq!(kind("lag"), Some(FunctionKind::Window));
    assert!(c
        .iter()
        .any(|f| f.name == "string_split" && f.schema.is_empty() && !f.description.is_empty()));
    let twice = c.iter().find(|f| f.name == "twice").unwrap();
    assert_eq!(
        (twice.kind, twice.schema.as_str(), twice.args.as_str()),
        (FunctionKind::Scalar, "dbine_fn", "(a)")
    );
    assert_eq!(kind("upto"), Some(FunctionKind::Table));
    // Another engine's, operators, internals.
    for n in ["approx_distinct", "->>", "+", "~~", "date_add_months"] {
        assert!(kind(n).is_none(), "{n}");
    }
    assert!(!c.iter().any(|f| f.name.starts_with("__")));

    s.execute("DROP SCHEMA dbine_fn CASCADE", 10, &mut out)
        .await
        .unwrap();
}

/// A macro with a default parameter, read through the catalog's own names;
/// dropped before anything is asserted. `duckdb_functions()` doesn't say
/// which parameters have defaults.
#[tokio::test]
async fn routine_parameters_of_macros() {
    let cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: ":memory:".into(),
        ..Default::default()
    };
    let d = dbine_driver_duckdb::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    let mut out = QueryOutcome::default();
    s.execute(
        "CREATE OR REPLACE MACRO dbine_rp_m(a, b := 1) AS a + b",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let c = s.function_catalog().await;
    let entry = c
        .as_ref()
        .ok()
        .and_then(|c| c.iter().find(|f| f.name == "dbine_rp_m").cloned());
    let params = match &entry {
        Some(e) => Some(
            s.routine_parameters(&ObjectRef {
                kind: if e.kind == FunctionKind::Procedure {
                    "procedure"
                } else {
                    "function"
                }
                .into(),
                schema: (!e.schema.is_empty()).then(|| e.schema.clone()),
                name: e.name.clone(),
            })
            .await,
        ),
        None => None,
    };
    let missing = s
        .routine_parameters(&ObjectRef {
            kind: "function".into(),
            schema: None,
            name: "dbine_rp_missing".into(),
        })
        .await;
    s.execute("DROP MACRO dbine_rp_m", 10, &mut out)
        .await
        .unwrap();

    c.unwrap();
    let entry = entry.expect("dbine_rp_m listed");
    assert_eq!(entry.schema, "main");
    let p = params.unwrap().unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(
        p[0].params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(missing.unwrap().is_empty());
}
