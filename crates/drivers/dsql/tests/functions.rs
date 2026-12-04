//! The function catalog (issue #97). DSQL has no emulator: this reads
//! `pg_proc` through the password test hook against a plain PostgreSQL 16.
//!   docker run -d --name dbine-test-dsqlpg -e POSTGRES_PASSWORD=dbine -p 25301:5432 postgres:16
//!   DBINE_TEST_DSQL_URL=localhost:25301 cargo test -p dbine-driver-dsql --test functions -- --ignored
//! (user postgres, password dbine; `DBINE_TEST_DSQL_PASSWORD` for another).

use dbine_driver::{
    ConnectionConfig, FunctionKind, ObjectRef, ParamMode, QueryOutcome, RoutineParameter,
    RoutineSignature,
};

async fn connect() -> Option<Box<dyn dbine_driver::Session>> {
    let url = std::env::var("DBINE_TEST_DSQL_URL").ok()?;
    let password = std::env::var("DBINE_TEST_DSQL_PASSWORD").unwrap_or_else(|_| "dbine".into());
    let (host, port) = url.split_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: "dsql".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some("postgres".into()),
        ..Default::default()
    };
    Some(
        dbine_driver_dsql::connect_with_password(&cfg, &password)
            .await
            .unwrap(),
    )
}

#[tokio::test]
#[ignore]
async fn routine_parameters_of_functions() {
    let Some(mut s) = connect().await else {
        return;
    };
    let mut out = QueryOutcome::default();
    s.execute(
        "DROP FUNCTION IF EXISTS public.dbine_rp_f(integer, text)",
        10,
        &mut out,
    )
    .await
    .unwrap();
    s.execute(
        "CREATE FUNCTION public.dbine_rp_f(a integer, b text DEFAULT 'x') RETURNS integer LANGUAGE sql AS 'SELECT a'",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let routine = ObjectRef {
        kind: "function".into(),
        schema: Some("public".into()),
        name: "dbine_rp_f".into(),
    };
    // Dropped before anything can fail.
    let f = s.routine_parameters(&routine).await;
    s.execute(
        "DROP FUNCTION public.dbine_rp_f(integer, text)",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let p = |name: &str, data_type: &str, has_default| RoutineParameter {
        name: name.into(),
        data_type: data_type.into(),
        mode: ParamMode::In,
        has_default,
    };
    assert_eq!(
        f.unwrap(),
        vec![RoutineSignature {
            params: vec![p("a", "integer", false), p("b", "text", true)],
            returns: "integer".into()
        }]
    );
}

#[tokio::test]
#[ignore]
async fn the_catalog_is_pg_proc() {
    let Some(mut s) = connect().await else {
        return;
    };
    let mut out = QueryOutcome::default();
    s.execute(
        "DROP SCHEMA IF EXISTS dbine_fn CASCADE;
         CREATE SCHEMA dbine_fn;
         CREATE FUNCTION dbine_fn.net_price(x numeric) RETURNS numeric LANGUAGE sql AS 'SELECT x * 2';",
        10,
        &mut out,
    )
    .await
    .unwrap();
    // Dropped before anything can fail.
    let c = s.function_catalog().await;
    s.execute("DROP SCHEMA dbine_fn CASCADE", 10, &mut out)
        .await
        .unwrap();
    let c = c.unwrap();
    eprintln!("dsql: {} entries", c.len());
    let kind = |n: &str| {
        c.iter()
            .find(|f| f.name == n && f.schema.is_empty())
            .map(|f| f.kind)
    };
    assert_eq!(kind("lower"), Some(FunctionKind::Scalar));
    assert_eq!(kind("string_agg"), Some(FunctionKind::Aggregate));
    assert_eq!(kind("row_number"), Some(FunctionKind::Window));
    assert_eq!(kind("generate_series"), Some(FunctionKind::Table));
    let agg = c.iter().find(|f| f.name == "string_agg").unwrap();
    assert!(!agg.description.is_empty());
    for n in [
        "approx_distinct",
        "int4pl",
        "boolin",
        "pg_stat_get_numscans",
        "int4_avg_combine",
        "int8dec",
        "int4range_canonical",
    ] {
        assert!(kind(n).is_none(), "{n}");
    }
    let mine = c.iter().find(|f| f.name == "net_price").unwrap();
    assert_eq!(
        (mine.schema.as_str(), mine.args.as_str()),
        ("dbine_fn", "(x numeric)")
    );
}
