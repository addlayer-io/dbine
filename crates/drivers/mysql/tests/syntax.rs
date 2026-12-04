//! "Verificar sintaxis" against real servers: each query and DML statement
//! goes to a server prepare (COM_STMT_PREPARE, never run); DDL is never
//! sent. Reads
//! `DBINE_TEST_MYSQL_URL`, `DBINE_TEST_MARIADB_URL` and, when set,
//! `DBINE_TEST_TIDB_URL`; an engine without its URL is skipped:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//!   cargo test -p dbine-driver-mysql --test syntax -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

fn parse_url(driver: &str, url: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostpart
        .rsplit_once(':')
        .map_or((hostpart, 0), |(h, p)| (h, p.parse().unwrap()));
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    }
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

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

/// Unit 0 holds `'`, `"`, `\` (escaped, as MySQL reads it), `;` and a
/// DELETE inside a string; 1 is the only syntax error; 2–4 write; 6 and 7
/// are DDL, never sent; 8 names a missing table, which isn't syntax.
const CHECKED: &str = "SELECT 'it''s \\\\ ; \"q\"; DELETE FROM dbine_chk_rows; -- ' AS v;\n\
    select a, from dual;\n\
    insert into dbine_chk_rows values (2);\n\
    update dbine_chk_rows set x = 9;\n\
    delete from dbine_chk_rows;\n\
    SELECT 1; CREATE TABLE dbine_chk_t (x int);\n\
    create tabel dbine_chk_u (a int);\n\
    select * from dbine_chk_missing";

async fn runs_nothing(id: &str, env: &str) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let cfg = parse_url(id, &url);
    let d = driver(id);
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    run(
        &mut admin,
        "DROP DATABASE IF EXISTS dbine_chk; CREATE DATABASE dbine_chk",
    )
    .await;
    run(
        &mut admin,
        "CREATE TABLE dbine_chk.dbine_chk_rows (x int); INSERT INTO dbine_chk.dbine_chk_rows VALUES (1)",
    )
    .await;

    // As the app checks: a read-only session behind the read-only wrapper.
    let ro = ConnectionConfig {
        read_only: true,
        ..cfg.clone()
    };
    let mut s: Box<dyn Session> = Box::new(ReadOnlySession::with_dialect(
        d.connect(&ro, Some("dbine_chk")).await.unwrap(),
        d.script_dialect(),
    ));
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut admin,
        "SELECT CONCAT(COUNT(*), ':', MIN(x), ':', MAX(x)) FROM dbine_chk.dbine_chk_rows",
    )
    .await;
    let created = scalar(
        &mut admin,
        "SELECT CAST(COUNT(*) AS CHAR) FROM information_schema.tables WHERE table_schema = 'dbine_chk' AND table_name = 'dbine_chk_t'",
    )
    .await;
    // The statements stayed out of the session's statement cache.
    let after = scalar(&mut s, "SELECT CAST(7 AS CHAR)").await;
    run(&mut admin, "DROP DATABASE IF EXISTS dbine_chk").await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{id}: {issues:?}");
    assert_eq!(
        (issues[0].statement_index, issues[0].offset),
        (1, Some(10)),
        "{id}"
    );
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 8], "{id}");
    assert_eq!(rows, "1:1:1", "{id}");
    assert_eq!(created, "0", "{id}");
    assert_eq!(after, "7", "{id}");
}

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    runs_nothing("mysql", "DBINE_TEST_MYSQL_URL").await;
    runs_nothing("mariadb", "DBINE_TEST_MARIADB_URL").await;
    runs_nothing("tidb", "DBINE_TEST_TIDB_URL").await;
}
