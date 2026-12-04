//! The function catalog (#97) against a real workspace (there's no
//! emulator). Skipped without the variables:
//!
//! ```sh
//! DBINE_TEST_DATABRICKS_HOST=dbc-….cloud.databricks.com \
//! DBINE_TEST_DATABRICKS_WAREHOUSE=abcdef1234567890 \
//! DBINE_TEST_DATABRICKS_TOKEN=dapi… DBINE_TEST_DATABRICKS_CATALOG=main \
//!   cargo test -p dbine-driver-databricks --test functions -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, FunctionKind, ObjectRef, ParamMode, QueryOutcome};

fn env(k: &str) -> Option<String> {
    std::env::var(format!("DBINE_TEST_DATABRICKS_{k}"))
        .ok()
        .filter(|v| !v.is_empty())
}

fn cfg() -> Option<ConnectionConfig> {
    let mut c = ConnectionConfig {
        driver: "databricks".into(),
        host: env("HOST")?,
        database: env("CATALOG")?,
        ..Default::default()
    };
    c.options.insert("warehouse".into(), env("WAREHOUSE")?);
    c.options.insert("token".into(), env("TOKEN")?);
    c.options.insert(
        "schema".into(),
        env("SCHEMA").unwrap_or_else(|| "default".into()),
    );
    Some(c)
}

#[tokio::test]
#[ignore]
async fn databricks_lists_its_functions() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_databricks::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    let mut out = QueryOutcome::default();
    s.execute(
        "CREATE OR REPLACE TEMPORARY FUNCTION dbine_fn_it(x INT) RETURNS INT RETURN x * 2",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let list = s.function_catalog().await.unwrap();
    let _ = s
        .execute(
            "DROP TEMPORARY FUNCTION IF EXISTS dbine_fn_it",
            10,
            &mut out,
        )
        .await;
    assert!(list.len() > 300, "{}", list.len());
    let find = |name: &str| list.iter().find(|f| f.name == name);
    assert_eq!(
        find("approx_count_distinct").unwrap().kind,
        FunctionKind::Aggregate
    );
    assert_eq!(find("row_number").unwrap().kind, FunctionKind::Window);
    assert_eq!(find("explode").unwrap().kind, FunctionKind::Table);
    assert!(find("dbine_fn_it").is_some());
    for absent in ["approx_distinct", "uniq", "toStartOfDay"] {
        assert!(find(absent).is_none(), "{absent}");
    }
}

/// A SQL function with a default, read through the catalog's own names;
/// dropped before anything is asserted.
#[tokio::test]
#[ignore]
async fn databricks_routine_parameters() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_databricks::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    let mut out = QueryOutcome::default();
    s.execute(
        "CREATE OR REPLACE FUNCTION dbine_rp_f(a INT, b STRING DEFAULT 'x') RETURNS INT RETURN a",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let c = s.function_catalog().await;
    let entry = c
        .as_ref()
        .ok()
        .and_then(|c| c.iter().find(|f| f.name == "dbine_rp_f").cloned());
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
    let mut done = QueryOutcome::default();
    s.execute("DROP FUNCTION IF EXISTS dbine_rp_f", 10, &mut done)
        .await
        .unwrap();

    c.unwrap();
    assert!(entry.is_some(), "dbine_rp_f missing");
    let f = params.unwrap().unwrap();
    assert_eq!(
        f[0].params
            .iter()
            .map(|p| (p.name.as_str(), p.data_type.as_str(), p.mode, p.has_default))
            .collect::<Vec<_>>(),
        [
            ("a", "INT", ParamMode::In, false),
            ("b", "STRING", ParamMode::In, true)
        ]
    );
}
