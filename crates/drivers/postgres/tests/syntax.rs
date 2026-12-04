//! "Verificar sintaxis" against real servers: each query and DML statement
//! goes to a protocol Parse (prepared, never run) and DDL is never sent.
//! Reads `DBINE_TEST_POSTGRES_URL`, and `DBINE_TEST_COCKROACH_URL`,
//! `DBINE_TEST_YUGABYTE_URL` or `DBINE_TEST_REDSHIFT_URL` when set; an engine
//! without its URL is skipped:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//!   cargo test -p dbine-driver-postgres --test syntax -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

fn cfg(env: &str, driver: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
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

/// The first cell of the first result, as text.
async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> String {
    let out = run(s, sql).await;
    match &out.results[0].rows[0][0] {
        serde_json::Value::String(v) => v.clone(),
        v => v.to_string(),
    }
}

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; 1 is the
/// only syntax error; 2–4 write; 6 and 7 are DDL (7 misspelt), never sent;
/// 8 names a missing table, which isn't syntax.
const CHECKED: &str = "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v;\n\
    select a, from pg_class;\n\
    insert into dbine_chk_rows values (2);\n\
    update dbine_chk_rows set x = 9;\n\
    delete from dbine_chk_rows;\n\
    SELECT 1; CREATE TABLE dbine_chk_t (x int);\n\
    create tabel dbine_chk_u (a int);\n\
    insert into dbine_chk_missing values (1)";

async fn drop_tables(s: &mut Box<dyn Session>) {
    run(s, "DROP TABLE IF EXISTS dbine_chk_rows").await;
    run(s, "DROP TABLE IF EXISTS dbine_chk_t").await;
}

/// `exact`: the engine reports where (PostgreSQL's error position).
async fn runs_nothing(env: &str, id: &str, exact: bool) {
    let Some(cfg) = cfg(env, id) else {
        eprintln!("{env} not set; skipping {id}");
        return;
    };
    let d = driver(id);
    let mut admin = d.connect(&cfg, None).await.unwrap();
    drop_tables(&mut admin).await;
    run(&mut admin, "CREATE TABLE dbine_chk_rows (x int)").await;
    run(&mut admin, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    // As the app checks: a read-only session behind the read-only wrapper.
    let ro = ConnectionConfig {
        read_only: true,
        ..cfg.clone()
    };
    let mut s: Box<dyn Session> = Box::new(ReadOnlySession::with_dialect(
        d.connect(&ro, None).await.unwrap(),
        d.script_dialect(),
    ));
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut admin,
        "SELECT CAST(COUNT(*) AS text) || ':' || CAST(MIN(x) AS text) || ':' || CAST(MAX(x) AS text) FROM dbine_chk_rows",
    )
    .await;
    let created = scalar(
        &mut admin,
        "SELECT CAST(COUNT(*) AS text) FROM information_schema.tables WHERE table_name = 'dbine_chk_t'",
    )
    .await;
    drop_tables(&mut admin).await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{id}: {issues:?}");
    assert_eq!(issues[0].statement_index, 1, "{id}");
    if exact {
        assert_eq!(issues[0].offset, Some(10), "{id}");
    }
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 8], "{id}");
    // Nothing ran: the row is there, alone and unchanged; no table was made.
    assert_eq!(rows, "1:1:1", "{id}");
    assert_eq!(created, "0", "{id}");
    // The session still works after the check.
    assert_eq!(scalar(&mut s, "SELECT CAST(7 AS text)").await, "7");
}

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    runs_nothing("DBINE_TEST_POSTGRES_URL", "postgres", true).await;
    runs_nothing("DBINE_TEST_COCKROACH_URL", "cockroachdb", false).await;
    runs_nothing("DBINE_TEST_YUGABYTE_URL", "yugabytedb", true).await;
    runs_nothing("DBINE_TEST_REDSHIFT_URL", "redshift", false).await;
}
