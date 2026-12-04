//! The function catalog (#97) against a real Snowflake account (there's no
//! emulator):
//!
//! ```sh
//! DBINE_TEST_SNOWFLAKE_ACCOUNT=miorg-micuenta DBINE_TEST_SNOWFLAKE_USER=JDOE DBINE_TEST_SNOWFLAKE_TOKEN=<PAT> \
//! DBINE_TEST_SNOWFLAKE_WAREHOUSE=COMPUTE_WH \
//!   cargo test -p dbine-driver-snowflake --test functions -- --ignored
//! ```
//!
//! The routines' test needs `DBINE_TEST_SNOWFLAKE_DATABASE` (a database it
//! may create a function and a procedure in, and drops them).

use dbine_driver::{ConnectionConfig, FunctionKind, ObjectRef, QueryOutcome};

fn config() -> Option<ConnectionConfig> {
    let var = |k: &str| std::env::var(format!("DBINE_TEST_SNOWFLAKE_{k}")).ok();
    let mut options = std::collections::HashMap::from([
        ("account".to_string(), var("ACCOUNT")?),
        ("token".to_string(), var("TOKEN")?),
    ]);
    if let Some(w) = var("WAREHOUSE") {
        options.insert("warehouse".into(), w);
    }
    Some(ConnectionConfig {
        driver: "snowflake".into(),
        username: var("USER"),
        database: var("DATABASE").unwrap_or_default(),
        options: options.into_iter().collect(),
        ..Default::default()
    })
}

#[tokio::test]
#[ignore]
async fn snowflake_lists_its_functions() {
    let Some(c) = config() else { return };
    let d = dbine_driver_snowflake::drivers().remove(0);
    let mut s = d.connect(&c, None).await.expect("connect");
    let list = s.function_catalog().await.unwrap();
    assert!(list.len() > 500, "{}", list.len());
    let find = |name: &str| list.iter().find(|f| f.name == name);
    let f = find("APPROX_COUNT_DISTINCT").expect("APPROX_COUNT_DISTINCT");
    assert_eq!(f.kind, FunctionKind::Aggregate);
    assert!(f.args.starts_with('('), "{f:?}");
    assert!(!f.description.is_empty());
    assert_eq!(find("FLATTEN").unwrap().kind, FunctionKind::Table);
    assert_eq!(find("ROW_NUMBER").unwrap().kind, FunctionKind::Window);
    for absent in ["APPROX_DISTINCT", "UNIQ", "TOSTARTOFDAY"] {
        assert!(find(absent).is_none(), "{absent}");
    }
}

/// A function and a procedure in the current schema, read through the
/// catalog's own names; both dropped before anything is asserted.
#[tokio::test]
#[ignore]
async fn snowflake_routine_parameters() {
    let Some(c) = config() else { return };
    if c.database.is_empty() {
        eprintln!("DBINE_TEST_SNOWFLAKE_DATABASE not set; skipping");
        return;
    }
    let d = dbine_driver_snowflake::drivers().remove(0);
    let mut s = d.connect(&c, None).await.expect("connect");
    for sql in [
        "CREATE OR REPLACE FUNCTION DBINE_RP_F(A NUMBER, B VARCHAR) RETURNS NUMBER AS 'A'",
        "CREATE OR REPLACE PROCEDURE DBINE_RP_P(A NUMBER) RETURNS VARCHAR LANGUAGE SQL AS 'BEGIN RETURN ''ok''; END'",
    ] {
        let mut out = QueryOutcome::default();
        s.execute(sql, 10, &mut out).await.expect(sql);
    }
    let list = s.function_catalog().await;
    let mut read = Vec::new();
    for name in ["DBINE_RP_F", "DBINE_RP_P"] {
        let entry = list
            .as_ref()
            .ok()
            .and_then(|l| l.iter().find(|f| f.name == name).cloned());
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
        read.push((entry, params));
    }
    for sql in [
        "DROP FUNCTION IF EXISTS DBINE_RP_F(NUMBER, VARCHAR)",
        "DROP PROCEDURE IF EXISTS DBINE_RP_P(NUMBER)",
    ] {
        let mut out = QueryOutcome::default();
        s.execute(sql, 10, &mut out).await.expect(sql);
    }

    list.unwrap();
    let (f_entry, f) = &read[0];
    assert!(f_entry.is_some(), "DBINE_RP_F missing");
    let f = f.as_ref().unwrap().as_ref().unwrap();
    let pairs = |i: usize, sig: &[dbine_driver::RoutineSignature]| -> Vec<(String, String)> {
        sig[i]
            .params
            .iter()
            .map(|p| (p.name.clone(), p.data_type.clone()))
            .collect()
    };
    let t = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(pairs(0, f), [t("A", "NUMBER"), t("B", "VARCHAR")]);
    assert!(f[0].returns.starts_with("NUMBER"), "{:?}", f[0]);
    let (p_entry, p) = &read[1];
    assert_eq!(
        p_entry.as_ref().expect("DBINE_RP_P missing").kind,
        FunctionKind::Procedure
    );
    let p = p.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(pairs(0, p), [t("A", "NUMBER")]);
    assert!(p[0].returns.starts_with("VARCHAR"), "{:?}", p[0]);
}
