//! "Verificar sintaxis" against a real SAP HANA (there's no container
//! here): each query and DML statement is prepared and dropped, never
//! executed; DDL isn't sent. Reads `DBINE_TEST_HANA_URL` and skips without
//! it:
//!
//! ```sh
//! DBINE_TEST_HANA_URL='hana://USER:PASSWORD@host:443?tls' \
//!   cargo test -p dbine-driver-hana --test syntax -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_HANA_URL").ok()?;
    let rest = url.strip_prefix("hana://")?;
    let (rest, tls) = match rest.split_once('?') {
        Some((r, q)) => (r, q.contains("tls")),
        None => (rest, false),
    };
    let (cred, addr) = rest.split_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (host, port) = addr.split_once(':')?;
    Some(ConnectionConfig {
        driver: "hana".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        encrypt: tls,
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
const CHECKED: &str =
    "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v FROM dummy;\n\
    SELECT (1 FROM dummy;\n\
    INSERT INTO dbine_chk_rows VALUES (2);\n\
    UPDATE dbine_chk_rows SET x = 9;\n\
    DELETE FROM dbine_chk_rows;\n\
    CREATE TABLE dbine_chk_t (x INTEGER);\n\
    SELECT * FROM dbine_chk_missing";

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_HANA_URL not set; skipping");
        return;
    };
    let d = dbine_driver_hana::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    let drop = "DO BEGIN DECLARE n INT; SELECT COUNT(*) INTO n FROM tables WHERE schema_name = CURRENT_SCHEMA AND table_name = 'DBINE_CHK_ROWS'; IF :n > 0 THEN EXEC 'DROP TABLE dbine_chk_rows'; END IF; END";
    run(&mut s, drop).await;
    run(&mut s, "CREATE TABLE dbine_chk_rows (x INTEGER)").await;
    run(&mut s, "INSERT INTO dbine_chk_rows VALUES (1)").await;
    let report = s.check_syntax(CHECKED).await;
    let rows = scalar(
        &mut s,
        "SELECT COUNT(*) || ':' || MIN(x) || ':' || MAX(x) FROM dbine_chk_rows",
    )
    .await;
    let made = scalar(
        &mut s,
        "SELECT COUNT(*) FROM tables WHERE schema_name = CURRENT_SCHEMA AND table_name = 'DBINE_CHK_T'",
    )
    .await;
    run(&mut s, "DROP TABLE dbine_chk_rows").await;

    let report = report.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].statement_index, 1);
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 6]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(made, "0");
}
