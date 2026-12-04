//! "Verificar sintaxis" against a real server: `EXPLAIN PLAN` of each query
//! and DML statement (parsed and planned, never run), its PLAN_TABLE rows
//! removed; DDL and PL/SQL are never sent (on Oracle, parsing DDL runs it).
//! Reads `DBINE_TEST_ORACLE_URL` and skips without it:
//!
//! ```sh
//! DBINE_TEST_ORACLE_URL=oracle://dbine:dbine@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test syntax -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_ORACLE_URL").ok()?;
    let rest = url.strip_prefix("oracle://")?;
    let (cred, addr) = rest.rsplit_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (hostport, service) = addr.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    Some(cfg)
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_oracle::drivers().remove(0)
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
    let o = run(s, sql).await;
    let v = &o.results.last().unwrap().rows[0][0];
    v.as_str()
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string())
}

async fn drop_tables(s: &mut Box<dyn Session>) {
    for t in ["dbine_chk_rows", "dbine_chk_t"] {
        run(
            s,
            &format!(
                "BEGIN EXECUTE IMMEDIATE 'DROP TABLE {t} PURGE'; EXCEPTION WHEN OTHERS THEN IF SQLCODE != -942 THEN RAISE; END IF; END;"
            ),
        )
        .await;
    }
}

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; 1 and 10
/// are the syntax errors; 2–4 write; 5 and 6 are DDL and 7 PL/SQL, never
/// sent; 8 names a missing table (ORA-00942, not syntax); 9 and 10 hold
/// bind-like names, so they go through the anonymous block (9 with quotes,
/// `\` and `;` in a string).
const CHECKED: &str = "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v FROM dual;\n\
    SELECT a, FROM dual;\n\
    INSERT INTO dbine_chk_rows VALUES (2);\n\
    UPDATE dbine_chk_rows SET x = 9;\n\
    DELETE FROM dbine_chk_rows;\n\
    CREATE TABLE dbine_chk_t (x NUMBER);\n\
    CREATE TABL dbine_chk_u (x NUMBER);\n\
    BEGIN DELETE FROM dbine_chk_rows; END;\n\
    /\n\
    SELECT * FROM dbine_chk_missing;\n\
    SELECT 'a''b \\ ; \"q\"; DELETE FROM dbine_chk_rows' AS v FROM dbine_chk_rows WHERE x = :x;\n\
    SELECT a, FROM dual WHERE 1 = :y";

#[tokio::test]
#[ignore]
async fn check_syntax_runs_nothing() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return;
    };
    let d = driver();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    drop_tables(&mut admin).await;
    run(&mut admin, "CREATE TABLE dbine_chk_rows (x NUMBER)").await;
    run(&mut admin, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    // As the app checks: a read-only session behind the read-only wrapper.
    let ro = ConnectionConfig {
        read_only: true,
        ..cfg.clone()
    };
    let mut s: Box<dyn Session> = Box::new(ReadOnlySession::with_dialect(
        d.connect(&ro, None).await.unwrap(),
        d.script_dialect(),
    ));
    let before = scalar(&mut s, "SELECT COUNT(*) FROM plan_table").await;
    let report = s.check_syntax(CHECKED).await;
    let plans = scalar(&mut s, "SELECT COUNT(*) FROM plan_table").await;
    let rows = scalar(
        &mut admin,
        "SELECT COUNT(*) || ':' || MIN(x) || ':' || MAX(x) FROM dbine_chk_rows",
    )
    .await;
    let created = scalar(
        &mut admin,
        "SELECT COUNT(*) FROM user_tables WHERE table_name = 'DBINE_CHK_T'",
    )
    .await;
    drop_tables(&mut admin).await;

    let report = report.unwrap();
    let issues = &report.issues;
    let found: Vec<_> = issues
        .iter()
        .map(|i| (i.statement_index, i.offset))
        .collect();
    // ORA-00936 twice; the anonymous block's offset isn't the statement's.
    assert_eq!(found, [(1, Some(10)), (10, None)], "{issues:?}");
    assert!(issues.iter().all(|i| i.message.contains("ORA-00936")));
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 8, 9, 10]);
    assert_eq!(rows, "1:1:1");
    assert_eq!(created, "0");
    assert_eq!(plans, before, "PLAN_TABLE keeps no rows of the check");
}
