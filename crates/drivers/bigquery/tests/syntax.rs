//! "Verificar sintaxis" against bigquery-emulator (or BigQuery): a dry run
//! of each statement, validated and never run.
//!
//! ```sh
//! docker run -d --name dbine-test-bigquery -p 25302:9050 ghcr.io/goccy/bigquery-emulator --project=test --dataset=ds1
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 cargo test -p dbine-driver-bigquery --test syntax -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

async fn open() -> Option<Box<dyn Session>> {
    let url = std::env::var("DBINE_TEST_BIGQUERY_URL").ok()?;
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    Some(
        dbine_driver_bigquery::drivers()
            .pop()
            .unwrap()
            .connect(&c, Some("ds1"))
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

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string (BigQuery
/// escapes with `\`); 1 is the only syntax error; 2–4 write; 5 is DDL, dry
/// run too; 6 names a missing table, which isn't syntax.
const CHECKED: &str = "SELECT 'it\\'s \\\\ ; \"q\"; DELETE FROM ds1.dbine_chk_rows; --' AS v;\n\
    SELECT (1;\n\
    INSERT INTO ds1.dbine_chk_rows VALUES (2);\n\
    UPDATE ds1.dbine_chk_rows SET x = 9 WHERE TRUE;\n\
    DELETE FROM ds1.dbine_chk_rows WHERE TRUE;\n\
    CREATE TABLE ds1.dbine_chk_t (x INT64);\n\
    SELECT * FROM ds1.dbine_chk_missing";

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(mut s) = open().await else {
        eprintln!("DBINE_TEST_BIGQUERY_URL not set; skipping");
        return;
    };
    let mut out = QueryOutcome::default();
    for t in ["dbine_chk_rows", "dbine_chk_t"] {
        let _ = s
            .execute(&format!("DROP TABLE IF EXISTS ds1.{t}"), 10, &mut out)
            .await;
    }
    run(&mut s, "CREATE TABLE ds1.dbine_chk_rows (x INT64)").await;
    run(&mut s, "INSERT INTO ds1.dbine_chk_rows VALUES (1)").await;

    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut s,
        "SELECT CONCAT(CAST(COUNT(*) AS STRING), ':', CAST(MIN(x) AS STRING), ':', CAST(MAX(x) AS STRING)) FROM ds1.dbine_chk_rows",
    )
    .await;
    let made = s.list_objects().await.unwrap();
    for t in ["dbine_chk_rows", "dbine_chk_t"] {
        let _ = s
            .execute(&format!("DROP TABLE IF EXISTS ds1.{t}"), 10, &mut out)
            .await;
    }

    let report = report.unwrap();
    // bigquery-emulator's dry run validates nothing (it takes `SELECT (1`):
    // there, the issue of unit 1 never comes. What it does check: every
    // statement went to a dry run and nothing ran.
    let issues = &report.issues;
    assert!(issues.iter().all(|i| i.statement_index == 1), "{issues:?}");
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(rows, "1:1:1");
    assert!(made.iter().all(|o| o.name != "dbine_chk_t"), "{made:?}");
}
