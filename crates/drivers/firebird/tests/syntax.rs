//! "Verificar sintaxis" against a real server: each query and DML
//! statement is prepared and freed, never executed; DDL isn't sent.
//! Reads `DBINE_TEST_FIREBIRD_URL` and skips without it:
//!
//! ```sh
//! DBINE_TEST_FIREBIRD_URL=firebird://dbine:dbine@localhost:25602//var/lib/firebird/data/test.fdb \
//!   cargo test -p dbine-driver-firebird --test syntax -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_FIREBIRD_URL").ok()?;
    let rest = url.strip_prefix("firebird://")?;
    let (cred, addr) = rest.split_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (hostport, path) = addr.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    Some(ConnectionConfig {
        driver: "firebird".into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: path.into(),
        username: Some(user.into()),
        password: Some(pass.into()),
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
        serde_json::Value::String(v) => v.trim().to_string(),
        v => v.to_string(),
    }
}

/// Each test table dropped, if it's there.
async fn drop_tables(s: &mut Box<dyn Session>) {
    for t in ["dbine_chk_rows", "dbine_chk_t"] {
        let mut out = QueryOutcome::default();
        let _ = s.execute(&format!("DROP TABLE {t}"), 10, &mut out).await;
    }
}

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; 1 is the
/// only syntax error; 2–4 write; 5 is DDL, never sent; 6 names a missing
/// table, which isn't syntax.
const CHECKED: &str =
    "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v FROM rdb$database;\n\
    SELECT (1 FROM rdb$database;\n\
    INSERT INTO dbine_chk_rows VALUES (2);\n\
    UPDATE dbine_chk_rows SET x = 9;\n\
    DELETE FROM dbine_chk_rows;\n\
    CREATE TABLE dbine_chk_t (x INTEGER);\n\
    SELECT * FROM dbine_chk_missing";

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_FIREBIRD_URL not set; skipping");
        return;
    };
    let d = dbine_driver_firebird::drivers().remove(0);
    let mut admin = d.connect(&cfg, None).await.unwrap();
    drop_tables(&mut admin).await;
    run(&mut admin, "CREATE TABLE dbine_chk_rows (x INTEGER)").await;
    run(&mut admin, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    let mut s = d.connect(&cfg, None).await.unwrap();
    let report = s.check_syntax(CHECKED).await;
    drop(s);
    let rows = scalar(
        &mut admin,
        "SELECT COUNT(*) || ':' || MIN(x) || ':' || MAX(x) FROM dbine_chk_rows",
    )
    .await;
    let made = scalar(
        &mut admin,
        "SELECT COUNT(*) FROM rdb$relations WHERE rdb$relation_name = 'DBINE_CHK_T'",
    )
    .await;
    drop_tables(&mut admin).await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].statement_index, 1);
    assert!(issues[0].offset.is_some(), "{issues:?}");
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 6]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(made, "0");
}
