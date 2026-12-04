//! "Verificar sintaxis" against a real Snowflake account (there's no
//! emulator): `EXPLAIN USING JSON` of each query and DML statement,
//! compiled and never run; DDL isn't sent. The database (`_DATABASE`) must
//! be one the user may create a table in; skipped without the variables:
//!
//! ```sh
//! DBINE_TEST_SNOWFLAKE_ACCOUNT=miorg-micuenta DBINE_TEST_SNOWFLAKE_USER=JDOE DBINE_TEST_SNOWFLAKE_TOKEN=<PAT> \
//! DBINE_TEST_SNOWFLAKE_WAREHOUSE=COMPUTE_WH DBINE_TEST_SNOWFLAKE_DATABASE=DBINE_TEST \
//!   cargo test -p dbine-driver-snowflake --test syntax -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn config() -> Option<ConnectionConfig> {
    let var = |k: &str| std::env::var(format!("DBINE_TEST_SNOWFLAKE_{k}")).ok();
    let mut options: std::collections::HashMap<String, String> = [
        ("account".to_string(), var("ACCOUNT")?),
        ("token".to_string(), var("TOKEN")?),
    ]
    .into();
    if let Some(w) = var("WAREHOUSE") {
        options.insert("warehouse".into(), w);
    }
    Some(ConnectionConfig {
        driver: "snowflake".into(),
        username: var("USER"),
        database: var("DATABASE").unwrap_or_default(),
        options: options.into_iter().collect(),
        ..Default::default()
    })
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

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; 1 is the
/// only syntax error; 2–4 write; 5 is DDL, never sent; 6 names a missing
/// table, which isn't syntax.
const CHECKED: &str = "SELECT 'it''s \\\\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v;\n\
    SELECT (1;\n\
    INSERT INTO dbine_chk_rows VALUES (2);\n\
    UPDATE dbine_chk_rows SET x = 9;\n\
    DELETE FROM dbine_chk_rows;\n\
    CREATE TABLE dbine_chk_t (x INT);\n\
    SELECT * FROM dbine_chk_missing";

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_SNOWFLAKE_* not set; skipping");
        return;
    };
    let d = dbine_driver_snowflake::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    let drop = "DROP TABLE IF EXISTS dbine_chk_rows; DROP TABLE IF EXISTS dbine_chk_t";
    run(&mut s, drop).await;
    run(
        &mut s,
        "CREATE TABLE dbine_chk_rows (x INT); INSERT INTO dbine_chk_rows VALUES (1)",
    )
    .await;
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut s,
        "SELECT COUNT(*) || ':' || MIN(x) || ':' || MAX(x) FROM dbine_chk_rows",
    )
    .await;
    let made = scalar(
        &mut s,
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_name = 'DBINE_CHK_T'",
    )
    .await;
    run(&mut s, drop).await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].statement_index, 1);
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 6]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(made, "0");
}
