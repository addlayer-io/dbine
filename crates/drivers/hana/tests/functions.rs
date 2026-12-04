//! The function catalog against a real SAP HANA (`DBINE_TEST_HANA_URL`; no
//! practical Docker image), skipped without it: the built-ins, a scalar and
//! a table function of the test schema with their parameters, its
//! procedures, and the routines' parameters.
//!
//! ```sh
//! DBINE_TEST_HANA_URL=hana://USER:PASSWORD@host:39041 \
//!   cargo test -p dbine-driver-hana --test functions -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, FunctionKind, ObjectRef, ParamMode, QueryOutcome, Session};

const SCHEMA: &str = "DBINE_FN";

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_HANA_URL").ok()?;
    let rest = url.strip_prefix("hana://")?;
    let (rest, tls) = match rest.split_once('?') {
        Some((r, q)) => (r, q.contains("tls")),
        None => (rest, false),
    };
    let (cred, addr) = rest.split_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (host, port) = addr.split_once(':')?;
    Some(ConnectionConfig {
        driver: "hana".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        encrypt: tls,
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out).await.unwrap();
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
}

#[tokio::test]
#[ignore]
async fn builtins_and_the_schemas_functions() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_HANA_URL not set; skipping");
        return;
    };
    let d = dbine_driver_hana::drivers().remove(0);
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(SCHEMA).await;
    admin.create_database(SCHEMA).await.unwrap();
    let mut s = d.connect(&cfg, Some(SCHEMA)).await.unwrap();
    run(
        &mut s,
        "CREATE FUNCTION add_tax(amount DECIMAL(18,2), rate DECIMAL(9,2) DEFAULT 0.21) \
         RETURNS result DECIMAL(18,2) AS BEGIN result := :amount * (1 + :rate); END",
    )
    .await;
    run(
        &mut s,
        "CREATE FUNCTION first_n(n INTEGER) RETURNS TABLE (id INTEGER) AS \
         BEGIN RETURN SELECT TOP 1 1 AS id FROM DUMMY; END",
    )
    .await;
    run(&mut s, "CREATE PROCEDURE cleanup AS BEGIN END").await;

    let version = s.server_version().await.unwrap();
    let c = s.function_catalog().await.unwrap();
    eprintln!("{} entries ({version})", c.len());
    let has = |n: &str| c.iter().any(|f| f.name == n);
    for n in [
        "ADD_DAYS",
        "STRING_AGG",
        "TO_NVARCHAR",
        "ROW_NUMBER",
        "JSON_VALUE",
    ] {
        assert!(has(n), "{n} missing ({version})");
    }
    for n in ["NVL2", "APPROX_DISTINCT", "GROUP_CONCAT"] {
        assert!(!has(n), "{n} offered");
    }
    let cleanup = c.iter().find(|f| f.name == "CLEANUP").expect("procedure");
    assert_eq!(cleanup.kind, FunctionKind::Procedure);
    let tax = c
        .iter()
        .find(|f| f.name == "ADD_TAX")
        .expect("scalar function");
    assert_eq!(tax.schema, SCHEMA);
    assert_eq!(tax.kind, FunctionKind::Scalar);
    assert!(
        tax.args.starts_with("(amount DECIMAL(18,2)"),
        "{}",
        tax.args
    );
    let first = c
        .iter()
        .find(|f| f.name == "FIRST_N")
        .expect("table function");
    assert_eq!(first.kind, FunctionKind::Table);
    assert_eq!(first.args, "(n INTEGER)");

    drop(s);
    admin.drop_database(SCHEMA).await.unwrap();
}

/// A function and a procedure with a default and an OUT parameter in a
/// schema of their own, read through the catalog's own names; the schema is
/// dropped before anything is asserted.
#[tokio::test]
#[ignore]
async fn routine_parameters_of_functions_and_procedures() {
    const RP: &str = "DBINE_RP";
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_HANA_URL not set; skipping");
        return;
    };
    let d = dbine_driver_hana::drivers().remove(0);
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(RP).await;
    admin.create_database(RP).await.unwrap();
    let mut s = d.connect(&cfg, Some(RP)).await.unwrap();
    run(
        &mut s,
        "CREATE FUNCTION DBINE_RP_F (A INTEGER) RETURNS R INTEGER AS BEGIN R := :A; END",
    )
    .await;
    run(
        &mut s,
        "CREATE PROCEDURE DBINE_RP_P (IN A INTEGER DEFAULT 1, OUT B INTEGER) AS BEGIN B := :A; END",
    )
    .await;
    let c = s.function_catalog().await;
    let mut read = Vec::new();
    for name in ["DBINE_RP_F", "DBINE_RP_P"] {
        let entry = c
            .as_ref()
            .ok()
            .and_then(|c| c.iter().find(|f| f.name == name).cloned());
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
    drop(s);
    admin.drop_database(RP).await.unwrap();

    c.unwrap();
    let mut read = read.into_iter();
    let (f_entry, f) = read.next().unwrap();
    let (p_entry, p) = read.next().unwrap();
    assert!(f_entry.is_some(), "DBINE_RP_F missing");
    let f = f.unwrap().unwrap();
    assert_eq!(f[0].returns, "INTEGER");
    assert_eq!(
        p_entry.expect("DBINE_RP_P missing").kind,
        FunctionKind::Procedure
    );
    let p = p.unwrap().unwrap();
    assert_eq!(
        p[0].params
            .iter()
            .map(|p| (p.name.as_str(), p.data_type.as_str(), p.mode, p.has_default))
            .collect::<Vec<_>>(),
        [
            ("A", "INTEGER", ParamMode::In, true),
            ("B", "INTEGER", ParamMode::Out, false)
        ]
    );
}
