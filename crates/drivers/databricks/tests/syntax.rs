//! "Verificar sintaxis" against a real Databricks SQL warehouse (there's
//! no emulator): `EXPLAIN` of each query and DML statement, analysed and
//! never run; DDL isn't sent. Needs a catalog the user may create a schema
//! in; skipped without the variables:
//!
//! ```sh
//! DBINE_TEST_DATABRICKS_HOST=adb-….azuredatabricks.net DBINE_TEST_DATABRICKS_TOKEN=dapi… \
//! DBINE_TEST_DATABRICKS_WAREHOUSE=<id> DBINE_TEST_DATABRICKS_CATALOG=main \
//!   cargo test -p dbine-driver-databricks --test syntax -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn env(k: &str) -> Option<String> {
    std::env::var(format!("DBINE_TEST_DATABRICKS_{k}")).ok()
}

fn cfg() -> Option<ConnectionConfig> {
    let mut c = ConnectionConfig {
        driver: "databricks".into(),
        host: env("HOST")?,
        database: env("CATALOG")?,
        ..Default::default()
    };
    c.options.insert("warehouse".into(), env("WAREHOUSE")?);
    c.options.insert("token".into(), env("TOKEN")?);
    Some(c)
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

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string (Spark SQL
/// escapes with `\`); 1 is the only syntax error; 2–4 write; 5 is DDL,
/// never sent; 6 names a missing table, which isn't syntax.
const CHECKED: &str = "SELECT 'it\\'s \\\\ ; \"q\"; DELETE FROM dbine_chk.rows_t; --' AS v;\n\
    SELECT (1;\n\
    INSERT INTO dbine_chk.rows_t VALUES (2);\n\
    UPDATE dbine_chk.rows_t SET x = 9;\n\
    DELETE FROM dbine_chk.rows_t;\n\
    CREATE TABLE dbine_chk.made_t (x INT);\n\
    SELECT * FROM dbine_chk.missing_t";

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_DATABRICKS_* not set; skipping");
        return;
    };
    let d = dbine_driver_databricks::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    run(&mut s, "DROP SCHEMA IF EXISTS dbine_chk CASCADE").await;
    run(&mut s, "CREATE SCHEMA dbine_chk").await;
    run(&mut s, "CREATE TABLE dbine_chk.rows_t (x INT)").await;
    run(&mut s, "INSERT INTO dbine_chk.rows_t VALUES (1)").await;
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut s,
        "SELECT CONCAT(COUNT(*), ':', MIN(x), ':', MAX(x)) FROM dbine_chk.rows_t",
    )
    .await;
    let made = scalar(
        &mut s,
        "SELECT CAST(COUNT(*) AS STRING) FROM information_schema.tables WHERE table_schema = 'dbine_chk' AND table_name = 'made_t'",
    )
    .await;
    run(&mut s, "DROP SCHEMA IF EXISTS dbine_chk CASCADE").await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].statement_index, 1);
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 6]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(made, "0");
}
