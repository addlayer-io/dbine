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

/// A check cut short (the app's time limit, a closed tab: the call is
/// dropped after `SET PARSEONLY ON` and before the reset) or a reset that
/// didn't go through leaves the connection only parsing: every statement
/// "succeeds" without running. Through DBine Enterprise the session stays,
/// so the next call has to replace the connection first: a SELECT then
/// gives its row back.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_check_cut_short_never_leaves_the_session_parsing_only() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let mut s = driver().connect(&c, Some("master")).await.unwrap();
    // Many batches, so the check is still going when it's cut.
    let script = "SELECT 1\nGO\n".repeat(3000);
    let mut cut = 0;
    for wait in [1u64, 2, 5, 10, 20, 50, 100] {
        let check = tokio::time::timeout(
            std::time::Duration::from_millis(wait),
            s.check_syntax(&script),
        )
        .await;
        if check.is_err() {
            cut += 1;
        }
        // A connection the cut left broken mid-answer is replaced by the
        // first call, which says so; the one after it runs.
        let mut out = QueryOutcome::default();
        if s.execute("SELECT 7 AS v", 10, &mut out).await.is_err() || out.error.is_some() {
            out = QueryOutcome::default();
            s.execute("SELECT 7 AS v", 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("after {wait} ms: {e}"));
        }
        assert!(out.error.is_none(), "after {wait} ms: {:?}", out.error);
        assert_eq!(
            out.results
                .first()
                .and_then(|r| r.rows.first())
                .map(|r| r[0].to_string()),
            Some("7".to_string()),
            "after {wait} ms the session only parses: {out:?}"
        );
    }
    assert!(cut > 0, "no check was cut short; nothing was checked");
    // A whole check still resets the session as before.
    let r = s.check_syntax("SELECT 1").await.unwrap();
    assert!(r.issues.is_empty(), "{r:?}");
    assert_eq!(scalar(&mut s, "SELECT 8 AS v").await, "8");
}
