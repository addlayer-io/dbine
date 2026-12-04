//! "Verificar sintaxis" against the Cloud Spanner emulator's REST gateway
//! (or Spanner): each query in `queryMode: PLAN` in a single-use read-only
//! transaction, planned and never run; DML and DDL aren't sent.
//!
//! ```sh
//! docker run -d --name dbine-test-spanner -p 25303:9020 gcr.io/cloud-spanner-emulator/emulator
//! DBINE_TEST_SPANNER_URL=http://localhost:25303 cargo test -p dbine-driver-spanner --test syntax -- --ignored
//! ```
//! The test creates instance `i1` and database `db1` in project `test` if missing.

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use serde_json::json;

async fn open() -> Option<Box<dyn Session>> {
    let url = std::env::var("DBINE_TEST_SPANNER_URL").ok()?;
    let http = reqwest::Client::new();
    let _ = http
        .post(format!("{url}/v1/projects/test/instances"))
        .json(&json!({ "instanceId": "i1", "instance": { "config": "projects/test/instanceConfigs/emulator-config", "displayName": "i1", "nodeCount": 1 } }))
        .send()
        .await;
    let _ = http
        .post(format!("{url}/v1/projects/test/instances/i1/databases"))
        .json(&json!({ "createStatement": "CREATE DATABASE `db1`" }))
        .send()
        .await;
    let mut cfg = ConnectionConfig {
        driver: "spanner".into(),
        database: "db1".into(),
        ..Default::default()
    };
    for (k, v) in [
        ("project_id", "test"),
        ("instance", "i1"),
        ("endpoint_url", url.as_str()),
    ] {
        cfg.options.insert(k.into(), v.into());
    }
    Some(
        dbine_driver_spanner::drivers()
            .pop()
            .unwrap()
            .connect(&cfg, None)
            .await
            .unwrap(),
    )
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

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string
/// (GoogleSQL escapes with `\`); 1 is the only syntax error; 2 writes and 3
/// is DDL, never sent; 4 names a missing table, which isn't syntax.
const CHECKED: &str =
    "SELECT 'it\\'s \\\\ ; \"q\"; DELETE FROM dbine_chk_rows WHERE TRUE; --' AS v;\n\
    SELECT (1;\n\
    INSERT INTO dbine_chk_rows (x) VALUES (2);\n\
    CREATE TABLE dbine_chk_t (x INT64 NOT NULL) PRIMARY KEY (x);\n\
    SELECT * FROM dbine_chk_missing";

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(mut s) = open().await else {
        eprintln!("DBINE_TEST_SPANNER_URL not set; skipping");
        return;
    };
    let mut out = QueryOutcome::default();
    for t in ["dbine_chk_rows", "dbine_chk_t"] {
        let _ = s.execute(&format!("DROP TABLE {t}"), 10, &mut out).await;
    }
    run(
        &mut s,
        "CREATE TABLE dbine_chk_rows (x INT64 NOT NULL) PRIMARY KEY (x)",
    )
    .await;
    run(&mut s, "INSERT INTO dbine_chk_rows (x) VALUES (1)").await;

    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut s,
        "SELECT CONCAT(CAST(COUNT(*) AS STRING), ':', CAST(MIN(x) AS STRING), ':', CAST(MAX(x) AS STRING)) FROM dbine_chk_rows",
    )
    .await;
    let made = scalar(
        &mut s,
        "SELECT CAST(COUNT(*) AS STRING) FROM information_schema.tables WHERE table_name = 'dbine_chk_t'",
    )
    .await;
    for t in ["dbine_chk_rows", "dbine_chk_t"] {
        let _ = s.execute(&format!("DROP TABLE {t}"), 10, &mut out).await;
    }

    let report = report.unwrap();
    // The emulator's REST gateway can't marshal GoogleSQL's syntax errors
    // (it answers `code 13, "failed to marshal error message"`, in PLAN
    // mode and when running alike): there, the issue of unit 1 never
    // comes. What it does check: the queries were planned and nothing ran.
    let issues = &report.issues;
    assert!(issues.iter().all(|i| i.statement_index == 1), "{issues:?}");
    assert_eq!(report.checked, [0, 1, 4]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(made, "0");
}
