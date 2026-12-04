//! "Verificar sintaxis" against a real server (`DBINE_TEST_SQLSERVER_URL`,
//! `mssql://user:pass@host:port`, see tests/integration.rs); skipped
//! without it:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver --test syntax -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_SQLSERVER_URL").ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "sqlserver".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        trust_server_certificate: true,
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_sqlserver::drivers()
        .into_iter()
        .find(|d| d.info().id == "sqlserver")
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

const DROP: &str = "DROP TABLE IF EXISTS dbine_chk_rows; DROP TABLE IF EXISTS dbine_chk_t";

/// Batch 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; 1 is the
/// only syntax error; 2 writes and 3 is DDL, parsed and never run; 4 would
/// switch PARSEONLY off and create a table: never sent.
const CHECKED: &str = "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v\nGO\n\
    SELECT *\nFROM WHERE\nGO\n\
    INSERT INTO dbine_chk_rows VALUES (2)\nUPDATE dbine_chk_rows SET x = 9\nDELETE FROM dbine_chk_rows\nGO\n\
    CREATE TABLE dbine_chk_t (x int)\nDROP TABLE dbine_chk_rows\nGO\n\
    SET PARSEONLY OFF\nCREATE TABLE dbine_chk_t (x int)";

#[tokio::test]
#[ignore]
async fn parse_only_checks_without_running() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let d = driver();
    let mut admin = d.connect(&cfg, Some("tempdb")).await.unwrap();
    run(&mut admin, DROP).await;
    run(&mut admin, "CREATE TABLE dbine_chk_rows (x int)").await;
    run(&mut admin, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    let mut s = d.connect(&cfg, Some("tempdb")).await.unwrap();
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut admin,
        "SELECT CONCAT(COUNT(*), ':', MIN(x), ':', MAX(x)) FROM dbine_chk_rows",
    )
    .await;
    let created = scalar(
        &mut admin,
        "SELECT COUNT(*) FROM sys.tables WHERE name = 'dbine_chk_t'",
    )
    .await;
    // The session is out of PARSEONLY: a query gives its row.
    let after = scalar(&mut s, "SELECT 7").await;
    run(&mut admin, DROP).await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!((issues[0].statement_index, issues[0].offset), (1, Some(14)));
    assert!(issues[0].message.contains("WHERE"), "{issues:?}");
    assert_eq!(report.checked, [0, 1, 2, 3]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(created, "0");
    assert_eq!(after, "7");
}

/// A batch that could switch PARSEONLY off is never sent, also when the
/// server would read it differently from DBine: a `--` comment ended by a
/// lone CR (the server ends it there, DBine's scanner at LF), NBSPs
/// between the words, or an invisible character the server skips inside
/// the keyword (U+2060, U+200D). On a read-write session, as a driver host or a
/// gateway session checks: the table those batches would drop is still
/// there, and each comes back skipped with why.
#[tokio::test]
#[ignore]
async fn hidden_parse_mode_switches_never_run() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let d = driver();
    let mut admin = d.connect(&cfg, Some("tempdb")).await.unwrap();
    let drop = "DROP TABLE IF EXISTS dbo.dbine_chk_guard";
    run(&mut admin, drop).await;
    run(&mut admin, "CREATE TABLE dbo.dbine_chk_guard (x int)").await;

    let mut s = d.connect(&cfg, Some("tempdb")).await.unwrap();
    let text = "SELECT 1 --x\rSET PARSEONLY OFF\rDROP TABLE dbo.dbine_chk_guard\nGO\n\
        SELECT 1\nSET PARSEONLY OFF\nDROP TABLE dbo.dbine_chk_guard\nGO\n\
        SET\u{a0}PARSEONLY\u{a0}OFF\nDROP TABLE dbo.dbine_chk_guard\nGO\n\
        SELECT 1\nSET PARSE\u{2060}ONLY OFF\nDROP TABLE dbo.dbine_chk_guard\nGO\n\
        SELECT 1\nSET PARSE\u{200d}ONLY OFF\nDROP TABLE dbo.dbine_chk_guard\nGO\n\
        SELECT 2";
    let report = s.check_syntax(text).await;
    let left = scalar(
        &mut admin,
        "SELECT COUNT(*) FROM sys.tables WHERE name = 'dbine_chk_guard'",
    )
    .await;
    run(&mut admin, drop).await;

    assert_eq!(left, "1", "a batch ran: {report:?}");
    let report = report.unwrap();
    assert_eq!(report.checked, [5]);
    let skipped: Vec<usize> = report.skipped.iter().map(|u| u.statement_index).collect();
    assert_eq!(skipped, [0, 1, 2, 3, 4]);
    assert!(report.skipped.iter().all(|u| !u.reason.is_empty()));
}

/// What the check relies on: under `SET PARSEONLY ON` (alone in its batch)
/// the probe gives no result, so nothing runs.
#[tokio::test]
#[ignore]
async fn the_server_honours_parse_only() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let mut s = driver().connect(&cfg, None).await.unwrap();
    run(&mut s, "SET PARSEONLY ON").await;
    let probe = run(&mut s, "SELECT 1 AS dbine_parse_only_probe").await;
    run(&mut s, "SET PARSEONLY OFF").await;
    assert!(
        probe.results.iter().all(|r| r.rows.is_empty()),
        "{:?}",
        probe.results
    );
    assert_eq!(scalar(&mut s, "SELECT 7").await, "7");
}
