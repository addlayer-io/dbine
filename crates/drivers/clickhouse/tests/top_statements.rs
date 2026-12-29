//! "Consultas costosas" from `system.query_log`, against real servers, each
//! skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//! DBINE_TEST_CLICKHOUSE_22_URL=http://dbine:dbine@localhost:25124 \
//! DBINE_TEST_TIMEPLUS_URL=http://localhost:25119 \
//!   cargo test -p dbine-driver-clickhouse --test top_statements -- --ignored
//! ```
//!
//! Each test drops the database (and the user) it makes.

use dbine_driver::{
    ConnectionConfig, Driver, QueryOutcome, Session, StatementPlanRef, TopStatementsOptions,
};
use std::sync::Arc;

fn cfg(env: &str, id: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(env).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    s.execute(sql, 100, &mut QueryOutcome::default())
        .await
        .unwrap_or_else(|e| panic!("{e}\n{sql}"));
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// In a database of its own, except on Proton: its default user can't make one.
async fn statement_with_its_runs_and_its_plan(env: &str, id: &str) {
    let Some(cfg) = cfg(env, id) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let d = driver(id);
    let support = d.capabilities().top_statements.unwrap();
    assert!(support.window && support.plans);
    let start = now();
    let name = format!("dbine_top_{start}");
    // The server's normalized text hides names with many digits.
    let table = "dbine_top_ventas";
    let proton = id == "timeplus";
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let (db, create, drop) = if proton {
        (
            "default".to_string(),
            format!("CREATE STREAM {table} (id uint32, s string)"),
            format!("DROP STREAM {table}"),
        )
    } else {
        run(&mut admin, &format!("CREATE DATABASE {name}")).await;
        (
            name.clone(),
            format!("CREATE TABLE {table} (id UInt32, s String) ENGINE = MergeTree ORDER BY id"),
            format!("DROP DATABASE {name}"),
        )
    };
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    run(&mut s, &create).await;
    for n in 0..7 {
        run(
            &mut s,
            &format!("SELECT count() FROM {table} WHERE id = {n} AND s != 'clave{n}'"),
        )
        .await;
    }
    run(&mut admin, "SYSTEM FLUSH LOGS").await;

    let opts = |from, to| TopStatementsOptions {
        from,
        to,
        database: Some(db.clone()),
        ..Default::default()
    };
    let top = s
        .top_statements(&opts(Some(start - 5_000), None))
        .await
        .unwrap();
    let t = top
        .statements
        .iter()
        .find(|t| t.text.contains("count()") && t.text.contains(table))
        .unwrap_or_else(|| panic!("{top:?}"));
    assert_eq!(t.runs, 7, "{t:?}");
    assert!(!t.text.contains("clave"), "{}", t.text);
    assert_eq!(t.database.as_deref(), Some(db.as_str()));
    assert!(t.total_ms >= t.max_ms.unwrap() && t.p95_ms.is_some() && t.cpu_ms.is_some());
    assert!(t.last_run.unwrap() >= start - 1_000);
    assert!(top.since.unwrap() <= start && top.read_at.unwrap() >= start - 1_000);
    assert!(top.notes.is_empty(), "{:?}", top.notes);

    // Before it ran, it isn't there.
    let before = s
        .top_statements(&opts(None, Some(start - 5_000)))
        .await
        .unwrap();
    assert!(before.statements.iter().all(|t| !t.text.contains(table)));

    let which = StatementPlanRef {
        statement: t.id.clone(),
        database: t.database.clone(),
        plan: None,
    };
    // Also from a session on another database.
    let plan = admin.statement_plan(&which).await.unwrap();
    assert!(plan.estimated_now);
    assert!(!plan.plan.statement.contains("clave"));
    let bad = StatementPlanRef {
        statement: "1 OR 1".into(),
        ..which
    };
    assert!(s.statement_plan(&bad).await.is_err());

    run(&mut admin, &drop).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn clickhouse() {
    statement_with_its_runs_and_its_plan("DBINE_TEST_CLICKHOUSE_URL", "clickhouse").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn clickhouse_22() {
    statement_with_its_runs_and_its_plan("DBINE_TEST_CLICKHOUSE_22_URL", "clickhouse").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn timeplus() {
    statement_with_its_runs_and_its_plan("DBINE_TEST_TIMEPLUS_URL", "timeplus").await;
}

/// A user who can't read the log gets a note, not an error.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn without_permission() {
    let Some(mut cfg) = cfg("DBINE_TEST_CLICKHOUSE_URL", "clickhouse") else {
        eprintln!("DBINE_TEST_CLICKHOUSE_URL not set; skipping");
        return;
    };
    let d = driver("clickhouse");
    let user = format!("dbine_top_{}", now());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(
        &mut admin,
        &format!("CREATE USER {user} IDENTIFIED BY 'dbine'"),
    )
    .await;
    cfg.username = Some(user.clone());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let top = s.top_statements(&Default::default()).await;
    run(&mut admin, &format!("DROP USER {user}")).await;
    let top = top.unwrap();
    assert!(top.statements.is_empty() && top.notes[0].contains("SELECT"));
}
