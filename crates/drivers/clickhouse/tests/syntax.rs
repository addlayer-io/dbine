//! "Verificar sintaxis" against a real server: `EXPLAIN AST` of each
//! statement, a pure parse (no table is looked up, nothing runs).
//! `DBINE_TEST_CLICKHOUSE_URL` (and `DBINE_TEST_TIMEPLUS_URL` when set);
//! skipped without it:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//!   cargo test -p dbine-driver-clickhouse --test syntax -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

fn cfg(env: &str, id: &str, read_only: bool) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(env).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        read_only,
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_clickhouse::drivers()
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

/// Unit 0 holds `'`, `"`, `\` (escaped, as ClickHouse reads it), `;` and a
/// DELETE inside a string; 1 is the only syntax error; 2–4 write and 5–6
/// are DDL, all parsed and none run; 7 names a missing table, which a
/// parse doesn't look up.
const CHECKED: &str = "SELECT 'it''s \\\\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v;\n\
    SELECT (1 FROM numbers(3);\n\
    INSERT INTO dbine_chk_rows VALUES (2);\n\
    ALTER TABLE dbine_chk_rows DELETE WHERE 1;\n\
    DELETE FROM dbine_chk_rows WHERE 1;\n\
    CREATE TABLE dbine_chk_t (x Int32) ENGINE = Memory;\n\
    DROP TABLE dbine_chk_rows;\n\
    SELECT * FROM dbine_chk_missing";

async fn runs_nothing(env: &str, id: &str) {
    let Some(cfg) = cfg(env, id, false) else {
        eprintln!("{env} not set; skipping {id}");
        return;
    };
    let d = driver(id);
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let drop = "DROP TABLE IF EXISTS dbine_chk_rows; DROP TABLE IF EXISTS dbine_chk_t";
    run(&mut admin, drop).await;
    run(
        &mut admin,
        "CREATE TABLE dbine_chk_rows (x Int32) ENGINE = MergeTree ORDER BY x",
    )
    .await;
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
        "SELECT concat(toString(count()), ':', toString(min(x)), ':', toString(max(x))) FROM dbine_chk_rows",
    )
    .await;
    let created = scalar(&mut admin, "EXISTS TABLE dbine_chk_t").await;
    run(&mut admin, drop).await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{id}: {issues:?}");
    assert_eq!(issues[0].statement_index, 1, "{id}");
    assert!(
        issues[0]
            .offset
            .is_some_and(|o| o <= "SELECT (1 FROM numbers(3)".len()),
        "{id}: {issues:?}"
    );
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 6, 7], "{id}");
    assert_eq!(rows, "1:1:1", "{id}");
    assert_eq!(created, "0", "{id}");
}

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    runs_nothing("DBINE_TEST_CLICKHOUSE_URL", "clickhouse").await;
    runs_nothing("DBINE_TEST_TIMEPLUS_URL", "timeplus").await;
}
