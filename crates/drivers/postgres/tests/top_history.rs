//! "Consultas costosas" on the engines of the family with a record of their
//! own; each test is skipped without its variable:
//!
//! ```sh
//! DBINE_TEST_COCKROACH_URL=postgres://root@localhost:26014/defaultdb \
//! DBINE_TEST_CRATEDB_URL=postgres://crate@localhost:25021/doc \
//! DBINE_TEST_OPENGAUSS_URL='postgres://gaussdb:Dbine@1234@localhost:25020/postgres' \
//! DBINE_TEST_H2_URL=postgres://sa:sa@localhost:25025/test \
//! DBINE_TEST_MATERIALIZE_URL=postgres://materialize@localhost:25024/materialize \
//!   cargo test -p dbine-driver-postgres --test top_history -- --ignored
//! ```
//!
//! Materialize only records statements with
//! `statement_logging_max_sample_rate` and
//! `statement_logging_default_sample_rate` at 1; with the first at 0 the
//! test checks that the note says so. Every test drops what it creates.

use dbine_driver::{
    ConnectionConfig, Driver, Error, QueryOutcome, Session, StatementPlanRef, TopStatement,
    TopStatements, TopStatementsOptions, TopStatementsOrder,
};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn cfg(id: &str, var: &str) -> Option<ConnectionConfig> {
    let Ok(url) = std::env::var(var) else {
        eprintln!("{var} not set; skipping");
        return None;
    };
    let (auth, hostpart) = url.split_once("://")?.1.rsplit_once('@')?;
    let (user, pass) = match auth.split_once(':') {
        Some((u, p)) => (u, Some(p.to_string())),
        None => (auth, None),
    };
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: id.into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: db.into(),
        username: Some(user.into()),
        password: pass,
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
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
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// A table name no other run used.
fn table() -> String {
    format!("dbine_top_{}_{}", now(), std::process::id())
}

fn last_hour() -> TopStatementsOptions {
    TopStatementsOptions {
        from: Some(now() - 3_600_000),
        to: Some(now() + 60_000),
        limit: 500,
        ..Default::default()
    }
}

fn find<'a>(top: &'a TopStatements, table: &str) -> Option<&'a TopStatement> {
    top.statements
        .iter()
        .find(|q| q.text.to_lowercase().starts_with("select") && q.text.contains(table))
}

/// Six runs with other values are one statement, whose text has none.
async fn six_runs(s: &mut Box<dyn Session>, table: &str) -> TopStatement {
    for i in 0..6 {
        let sql = format!(
            "SELECT k FROM {table} WHERE id = {} AND n <> 'secreto {i}'",
            4000 + i
        );
        run(s, &sql).await;
    }
    for _ in 0..30 {
        let top = s.top_statements(&last_hour()).await.unwrap();
        if let Some(q) = find(&top, table).filter(|q| q.runs >= 6) {
            assert_eq!(q.runs, 6);
            assert!(q.total_ms >= 0.0 && q.max_ms.unwrap() <= q.total_ms + 0.001);
            assert!(
                !q.text.contains("secreto") && !q.text.contains("400"),
                "{}",
                q.text
            );
            assert!((top.read_at.unwrap() - now()).abs() < 120_000);
            for order_by in [
                TopStatementsOrder::Mean,
                TopStatementsOrder::Cpu,
                TopStatementsOrder::Reads,
                TopStatementsOrder::Runs,
            ] {
                let opts = TopStatementsOptions {
                    order_by,
                    limit: TopStatementsOptions::MAX_LIMIT,
                    ..last_hour()
                };
                let by = s.top_statements(&opts).await.unwrap();
                // On a busy server a cheap statement may not reach the list.
                let full = by.statements.len() >= TopStatementsOptions::MAX_LIMIT as usize;
                assert!(
                    full || find(&by, table).is_some(),
                    "{order_by:?} {:?}",
                    by.notes
                );
            }
            return q.clone();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let top = s.top_statements(&last_hour()).await.unwrap();
    panic!("not found; notes: {:?}", top.notes);
}

fn which(q: &TopStatement) -> StatementPlanRef {
    StatementPlanRef {
        statement: q.id.clone(),
        database: q.database.clone(),
        plan: q.plans.first().map(|p| p.id.clone()),
    }
}

/// Whether a period in the past leaves the statement out.
async fn long_ago_has_nothing(s: &mut Box<dyn Session>, table: &str) {
    let opts = TopStatementsOptions {
        from: Some(1_600_000_000_000),
        to: Some(1_600_003_600_000),
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    assert!(find(&top, table).is_none());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cockroach() {
    let Some(cfg) = cfg("cockroachdb", "DBINE_TEST_COCKROACH_URL") else {
        return;
    };
    let mut s = driver("cockroachdb").connect(&cfg, None).await.unwrap();
    let t = table();
    run(&mut s, &format!("CREATE TABLE {t} (id INT PRIMARY KEY, k INT, n STRING); INSERT INTO {t} SELECT g, g % 7, 'x' FROM generate_series(1, 5000) g")).await;
    let q = six_runs(&mut s, &t).await;
    assert_eq!(q.rows, Some(6.0));
    assert!(q.last_run.unwrap() > now() - 120_000);
    assert_eq!(q.plans.iter().map(|p| p.runs).sum::<u64>(), 6);
    let sp = s.statement_plan(&which(&q)).await.unwrap();
    assert!(!sp.estimated_now);
    assert!(sp.plan.raw.contains(&t), "{}", sp.plan.raw);
    long_ago_has_nothing(&mut s, &t).await;
    run(&mut s, &format!("DROP TABLE {t}")).await;
    // The session is left without the internals it opened.
    assert!(s
        .execute(
            "SELECT count(*) FROM crdb_internal.statement_statistics_persisted",
            1,
            &mut QueryOutcome::default()
        )
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cratedb() {
    let Some(cfg) = cfg("cratedb", "DBINE_TEST_CRATEDB_URL") else {
        return;
    };
    let mut s = driver("cratedb").connect(&cfg, None).await.unwrap();
    let t = table();
    run(
        &mut s,
        &format!("CREATE TABLE {t} (id INT PRIMARY KEY, k INT, n TEXT)"),
    )
    .await;
    let q = six_runs(&mut s, &t).await;
    assert!(q.p95_ms.unwrap() <= q.max_ms.unwrap());
    let sp = s.statement_plan(&which(&q)).await.unwrap();
    assert!(
        sp.estimated_now && sp.plan.raw.contains(&t),
        "{}",
        sp.plan.raw
    );
    long_ago_has_nothing(&mut s, &t).await;
    run(&mut s, &format!("DROP TABLE {t}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn opengauss() {
    let Some(cfg) = cfg("opengauss", "DBINE_TEST_OPENGAUSS_URL") else {
        return;
    };
    let mut s = driver("opengauss").connect(&cfg, None).await.unwrap();
    let t = table();
    run(
        &mut s,
        &format!("CREATE TABLE {t} (id INT PRIMARY KEY, k INT, n TEXT)"),
    )
    .await;
    run(
        &mut s,
        &format!("INSERT INTO {t} SELECT g, g % 7, 'x' FROM generate_series(1, 5000) g"),
    )
    .await;
    let q = six_runs(&mut s, &t).await;
    assert_eq!(q.rows, Some(6.0));
    assert!(q.cpu_ms.unwrap() > 0.0 && q.logical_reads.unwrap() > 0.0);
    assert!(matches!(
        s.statement_plan(&which(&q)).await,
        Err(Error::Unsupported(_))
    ));
    run(&mut s, &format!("DROP TABLE {t}")).await;

    let role = format!("{t}_r");
    run(&mut s, &format!("CREATE USER {role} PASSWORD 'Dbine@1234'")).await;
    run(&mut s, &format!("SET ROLE {role} PASSWORD 'Dbine@1234'")).await;
    let top = s.top_statements(&Default::default()).await.unwrap();
    run(&mut s, "RESET ROLE").await;
    assert!(
        top.statements.is_empty() && top.notes[0].contains("monadmin"),
        "{:?}",
        top.notes
    );
    run(&mut s, &format!("DROP USER {role} CASCADE")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn h2() {
    let Some(cfg) = cfg("h2", "DBINE_TEST_H2_URL") else {
        return;
    };
    let mut s = driver("h2").connect(&cfg, None).await.unwrap();
    let top = s.top_statements(&Default::default()).await.unwrap();
    assert!(top.notes[0].contains("QUERY_STATISTICS"), "{:?}", top.notes);
    let t = table();
    run(&mut s, "SET QUERY_STATISTICS TRUE").await;
    run(
        &mut s,
        &format!("CREATE TABLE {t} (id INT PRIMARY KEY, k INT, n VARCHAR(20))"),
    )
    .await;
    let q = six_runs(&mut s, &t).await;
    let sp = s.statement_plan(&which(&q)).await.unwrap();
    assert!(sp.estimated_now && sp.plan.raw.to_lowercase().contains(&t));
    run(&mut s, &format!("DROP TABLE {t}")).await;
    run(&mut s, "SET QUERY_STATISTICS FALSE").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn materialize() {
    let Some(cfg) = cfg("materialize", "DBINE_TEST_MATERIALIZE_URL") else {
        return;
    };
    let mut s = driver("materialize").connect(&cfg, None).await.unwrap();
    let top = s.top_statements(&last_hour()).await.unwrap();
    assert_eq!(top.notes.len(), 1, "{:?}", top.notes);
    if top.notes[0].contains("no está guardando") {
        assert!(top.statements.is_empty());
        return;
    }
    let t = table();
    run(&mut s, &format!("CREATE TABLE {t} (id INT, k INT, n TEXT)")).await;
    six_runs(&mut s, &t).await;
    long_ago_has_nothing(&mut s, &t).await;
    run(&mut s, &format!("DROP TABLE {t}")).await;
}
