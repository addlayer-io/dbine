//! The function catalog through a real ODBC driver, with the generic "odbc"
//! preset in front of SQL Server (the only ODBC driver the test machines
//! carry): the engine is known by the DBMS name, so the built-ins are SQL
//! Server's shared catalog for the server's version (none of the ODBC
//! escape-only names such as `UCASE`, which T-SQL lacks), and the user's
//! functions come from `sys.objects` with their arguments from
//! SQLProcedureColumns. The test creates two functions and drops them.
//!
//! ```sh
//! DBINE_TEST_ODBC_CONN='DRIVER={ODBC Driver 18 for SQL Server};SERVER=127.0.0.1,25013;UID=sa;PWD={Pw_12345!};TrustServerCertificate=yes' \
//!   cargo test -p dbine-driver-odbc --test functions -- --ignored --nocapture
//! ```
//!
//! On macOS, where Homebrew's `openssl` is 4 and the SQL Server driver
//! loads only 1.x or 3, run the test binary itself (cargo drops `DYLD_`
//! variables) with `DYLD_LIBRARY_PATH=/opt/homebrew/opt/openssl@3/lib`.

use dbine_driver::{ConnectionConfig, FunctionKind, ObjectRef, ParamMode, QueryOutcome, Session};

const DROP: &str = "DROP FUNCTION IF EXISTS dbo.dbine_fn_add_tax; \
                    DROP FUNCTION IF EXISTS dbo.dbine_fn_top";

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out).await.unwrap();
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_generic_preset_names_the_engines_functions() {
    let Ok(conn) = std::env::var("DBINE_TEST_ODBC_CONN") else {
        eprintln!("DBINE_TEST_ODBC_CONN not set; skipping");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "odbc".into(),
        options: [("connection_string".to_string(), conn)].into(),
        ..Default::default()
    };
    let d = dbine_driver_odbc::drivers()
        .into_iter()
        .find(|d| d.info().id == "odbc")
        .unwrap();
    let mut s = d.connect(&cfg, None).await.expect("connect");
    run(&mut s, DROP).await;
    run(
        &mut s,
        "CREATE FUNCTION dbo.dbine_fn_add_tax(@amount decimal(18,2), @rate decimal(9,2) = 0.21) \
         RETURNS decimal(18,2) AS BEGIN RETURN @amount * (1 + @rate); END",
    )
    .await;
    run(
        &mut s,
        "CREATE FUNCTION dbo.dbine_fn_top(@n int) RETURNS TABLE AS RETURN SELECT @n AS id",
    )
    .await;

    let c = s.function_catalog().await.unwrap();
    let version = s.server_version().await.unwrap();
    eprintln!("{} entries ({version})", c.len());
    run(&mut s, DROP).await;

    let has = |n: &str| c.iter().any(|f| f.name.eq_ignore_ascii_case(n));
    for n in ["COUNT", "UPPER", "COALESCE", "DATEADD", "ISNULL"] {
        assert!(has(n), "{n} missing");
    }
    // Not T-SQL: other engines' names and the ODBC escape-only ones.
    for n in [
        "APPROX_DISTINCT",
        "NVL",
        "TO_CHAR",
        "GROUP_CONCAT",
        "UCASE",
        "IFNULL",
        "DAYOFWEEK",
        "CURDATE",
    ] {
        assert!(!has(n), "{n} offered");
    }
    let count = c
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case("COUNT"))
        .unwrap();
    assert_eq!(count.kind, FunctionKind::Aggregate);
    // The test servers are SQL Server 2017 or later.
    assert!(has("STRING_AGG"), "SQL Server's catalog for its version");

    let tax = c
        .iter()
        .find(|f| f.name == "dbine_fn_add_tax")
        .expect("the user's scalar function");
    assert_eq!(
        (tax.kind, tax.schema.as_str(), tax.returns.as_str()),
        (FunctionKind::Scalar, "dbo", "decimal")
    );
    assert_eq!(tax.args, "(@amount decimal, @rate decimal)");
    let top = c
        .iter()
        .find(|f| f.name == "dbine_fn_top")
        .expect("the user's table function");
    assert_eq!(
        (top.kind, top.args.as_str(), top.returns.as_str()),
        (FunctionKind::Table, "(@n int)", "TABLE")
    );
}

/// A function and a procedure with an `OUTPUT` parameter, read through the
/// catalog's own names behind the generic preset (SQL Server's
/// `sys.all_parameters`); both dropped before anything is asserted.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn routine_parameters_of_functions_and_procedures() {
    const DROP_RP: &str = "DROP FUNCTION IF EXISTS dbo.dbine_rp_f; \
                           DROP PROCEDURE IF EXISTS dbo.dbine_rp_p";
    let Ok(conn) = std::env::var("DBINE_TEST_ODBC_CONN") else {
        eprintln!("DBINE_TEST_ODBC_CONN not set; skipping");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "odbc".into(),
        options: [("connection_string".to_string(), conn)].into(),
        ..Default::default()
    };
    let d = dbine_driver_odbc::drivers()
        .into_iter()
        .find(|d| d.info().id == "odbc")
        .unwrap();
    let mut s = d.connect(&cfg, None).await.expect("connect");
    run(&mut s, DROP_RP).await;
    run(
        &mut s,
        "CREATE FUNCTION dbo.dbine_rp_f(@a int, @b nvarchar(10) = N'x') RETURNS int AS BEGIN RETURN @a END",
    )
    .await;
    run(
        &mut s,
        "CREATE PROCEDURE dbo.dbine_rp_p @a int, @b int OUTPUT AS SET @b = @a",
    )
    .await;
    let c = s.function_catalog().await;
    let mut read = Vec::new();
    for name in ["dbine_rp_f", "dbine_rp_p"] {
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
    run(&mut s, DROP_RP).await;

    c.unwrap();
    let mut read = read.into_iter();
    let (f_entry, f) = read.next().unwrap();
    let (p_entry, p) = read.next().unwrap();
    assert_eq!(
        f_entry.expect("dbine_rp_f listed").kind,
        FunctionKind::Scalar
    );
    let f = f.unwrap().unwrap();
    eprintln!("{f:?}");
    assert_eq!(
        f[0].params
            .iter()
            .map(|p| (p.name.as_str(), p.data_type.as_str()))
            .collect::<Vec<_>>(),
        [("@a", "int"), ("@b", "nvarchar(10)")]
    );
    assert_eq!(f[0].returns, "int");
    let p_entry = p_entry.expect("dbine_rp_p listed");
    assert_eq!(
        (p_entry.kind, p_entry.returns.as_str()),
        (FunctionKind::Procedure, "")
    );
    let p = p.unwrap().unwrap();
    assert_eq!(
        p[0].params.iter().map(|p| p.mode).collect::<Vec<_>>(),
        [ParamMode::In, ParamMode::InOut]
    );
    assert_eq!(p[0].returns, "");
}
