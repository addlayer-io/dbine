//! "Verificar sintaxis": each query and DML statement goes to a protocol
//! Parse (prepared, never run) and DDL is never sent. DSQL has no emulator:
//! this drives the session through the password test hook against a plain
//! PostgreSQL (see tests/integration.rs):
//!
//! ```sh
//! docker run -d --name dbine-test-dsqlpg -e POSTGRES_PASSWORD=dbine -p 25301:5432 postgres:16
//! DBINE_TEST_DSQL_URL=localhost:25301 cargo test -p dbine-driver-dsql --test syntax -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
    out
}

async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> String {
    let out = run(s, sql).await;
    match &out.results[0].rows[0][0] {
        serde_json::Value::String(v) => v.clone(),
        v => v.to_string(),
    }
}

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Ok(url) = std::env::var("DBINE_TEST_DSQL_URL") else {
        eprintln!("DBINE_TEST_DSQL_URL not set; skipping");
        return;
    };
    let (host, port) = url.split_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: "dsql".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some("postgres".into()),
        ..Default::default()
    };
    let mut admin = dbine_driver_dsql::connect_with_password(&cfg, "dbine")
        .await
        .unwrap();
    let drop = "DROP TABLE IF EXISTS dbine_chk_rows; DROP TABLE IF EXISTS dbine_chk_t";
    run(&mut admin, drop).await;
    run(&mut admin, "CREATE TABLE dbine_chk_rows (x int)").await;
    run(&mut admin, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    let mut s = dbine_driver_dsql::connect_with_password(&cfg, "dbine")
        .await
        .unwrap();
    // Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; 1 is the
    // only syntax error; 2–4 write; 6 and 7 are DDL, never sent; 8 names a
    // missing table, which isn't syntax.
    let sql = "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v;\n\
        select a, from pg_class;\n\
        insert into dbine_chk_rows values (2);\n\
        update dbine_chk_rows set x = 9;\n\
        delete from dbine_chk_rows;\n\
        SELECT 1; CREATE TABLE dbine_chk_t (x int);\n\
        create tabel dbine_chk_u (a int);\n\
        insert into dbine_chk_missing values (1)";
    let report = s.check_syntax(sql).await;
    let rows = scalar(
        &mut admin,
        "SELECT COUNT(*)::text || ':' || MIN(x)::text || ':' || MAX(x)::text FROM dbine_chk_rows",
    )
    .await;
    let created = scalar(
        &mut admin,
        "SELECT (to_regclass('dbine_chk_t') IS NULL)::text",
    )
    .await;
    run(&mut admin, drop).await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!((issues[0].statement_index, issues[0].offset), (1, Some(10)));
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 8]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(created, "true");
}
