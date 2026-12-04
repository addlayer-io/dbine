//! "Verificar sintaxis" against a real libSQL server (sqld): each query and
//! DML statement goes to the server's `describe` (prepared, never stepped);
//! DDL and PRAGMAs are never sent.
//!
//! ```sh
//! docker run -d --name dbine-test-libsql -p 25880:8080 ghcr.io/tursodatabase/libsql-server:latest
//! DBINE_TEST_LIBSQL_URL=http://localhost:25880 cargo test -p dbine-driver-libsql --test syntax -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_LIBSQL_URL").ok()?;
    let mut cfg = ConnectionConfig {
        driver: "libsql".into(),
        host: url,
        ..Default::default()
    };
    if let Ok(t) = std::env::var("DBINE_TEST_LIBSQL_TOKEN") {
        cfg.options.insert("auth_token".into(), t);
    }
    Some(cfg)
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
/// only syntax error; 2–5 write; 7 is DDL and 8 a PRAGMA, never sent; 9
/// names a missing table, which isn't syntax.
const CHECKED: &str = "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v;\n\
    select a, from t;\n\
    insert into dbine_chk_rows values (2);\n\
    update dbine_chk_rows set x = 9;\n\
    delete from dbine_chk_rows;\n\
    replace into dbine_chk_rows values (3);\n\
    SELECT 1; CREATE TABLE dbine_chk_t (x int);\n\
    PRAGMA recursive_triggers = ON;\n\
    select * from dbine_chk_missing";

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_LIBSQL_URL not set; skipping");
        return;
    };
    let d = dbine_driver_libsql::drivers().remove(0);
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let drop = "DROP TABLE IF EXISTS dbine_chk_rows; DROP TABLE IF EXISTS dbine_chk_t";
    run(&mut admin, drop).await;
    run(&mut admin, "CREATE TABLE dbine_chk_rows (x int)").await;
    run(&mut admin, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    let mut s = d.connect(&cfg, None).await.unwrap();
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut admin,
        "SELECT COUNT(*) || ':' || MIN(x) || ':' || MAX(x) FROM dbine_chk_rows",
    )
    .await;
    let created = scalar(
        &mut admin,
        "SELECT COUNT(*) FROM sqlite_master WHERE name = 'dbine_chk_t'",
    )
    .await;
    run(&mut admin, drop).await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].statement_index, 1);
    assert!(issues[0].message.contains("syntax error"), "{issues:?}");
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 6, 9]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(created, "0");
}
