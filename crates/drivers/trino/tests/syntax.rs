//! "Verificar sintaxis" against a real server: `EXPLAIN (TYPE VALIDATE)` of
//! each query and DML statement (analysed, never run); DDL is never sent.
//! `DBINE_TEST_TRINO_URL` (and `DBINE_TEST_PRESTO_URL` when set); skipped
//! without it:
//!
//! ```sh
//! docker run -d --name dbine-test-trino -p 25180:8080 trinodb/trino
//! DBINE_TEST_TRINO_URL=http://localhost:25180 cargo test -p dbine-driver-trino --test syntax -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn cfg(env: &str, id: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(env).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("dbine".into()),
        database: "memory".into(),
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
/// only syntax error; 2 and 3 write; 4 is DDL, never sent; 5 names a
/// missing table, which isn't syntax.
const CHECKED: &str =
    "SELECT 'it''s \\ ; \"q\"; DELETE FROM memory.default.dbine_chk_rows; --' AS v;\n\
    SELECT (1 FROM (VALUES 1) t(x);\n\
    INSERT INTO memory.default.dbine_chk_rows VALUES (2);\n\
    DELETE FROM memory.default.dbine_chk_rows;\n\
    CREATE TABLE memory.default.dbine_chk_t (x integer);\n\
    SELECT * FROM memory.default.dbine_chk_missing";

async fn runs_nothing(env: &str, id: &str) {
    let Some(cfg) = cfg(env, id) else {
        eprintln!("{env} not set; skipping {id}");
        return;
    };
    let d = dbine_driver_trino::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let drop = [
        "DROP TABLE IF EXISTS memory.default.dbine_chk_rows",
        "DROP TABLE IF EXISTS memory.default.dbine_chk_t",
    ];
    for q in drop {
        run(&mut admin, q).await;
    }
    run(
        &mut admin,
        "CREATE TABLE memory.default.dbine_chk_rows (x integer)",
    )
    .await;
    run(
        &mut admin,
        "INSERT INTO memory.default.dbine_chk_rows VALUES (1)",
    )
    .await;

    let mut s = d.connect(&cfg, None).await.unwrap();
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut admin,
        "SELECT CAST(COUNT(*) AS varchar) || ':' || CAST(MIN(x) AS varchar) || ':' || CAST(MAX(x) AS varchar) FROM memory.default.dbine_chk_rows",
    )
    .await;
    let created = scalar(
        &mut admin,
        "SELECT CAST(COUNT(*) AS varchar) FROM memory.information_schema.tables WHERE table_name = 'dbine_chk_t'",
    )
    .await;
    for q in drop {
        run(&mut admin, q).await;
    }

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{id}: {issues:?}");
    assert_eq!(issues[0].statement_index, 1, "{id}");
    assert!(
        issues[0]
            .offset
            .is_some_and(|o| o <= "SELECT (1 FROM (VALUES 1) t(x)".len()),
        "{id}: {issues:?}"
    );
    assert_eq!(report.checked, [0, 1, 2, 3, 5], "{id}");
    assert_eq!(rows, "1:1:1", "{id}");
    assert_eq!(created, "0", "{id}");
}

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    runs_nothing("DBINE_TEST_TRINO_URL", "trino").await;
    runs_nothing("DBINE_TEST_PRESTO_URL", "presto").await;
}
