//! What the server reports about how long a statement takes (#231), against
//! a real PostgreSQL: the session's own id, the progress of a running
//! command read from another session, and pg_stat_statements' record of a
//! statement. Reads `DBINE_TEST_POSTGRES_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//!   cargo test -p dbine-driver-postgres --test statement_eta -- --ignored
//! ```
//!
//! The stats test needs `shared_preload_libraries = pg_stat_statements` (as
//! the dbine-test-postgres container and CI start it) and a superuser: it
//! creates the extension when the database hasn't got it, and drops it
//! after.

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_POSTGRES_URL").ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "postgres".into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
        .into_iter()
        .find(|d| d.info().id == "postgres")
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> dbine_driver::Result<QueryOutcome> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out).await.map(|_| out)
}

async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> String {
    let o = run(s, sql).await.unwrap();
    match &o.results.last().unwrap().rows[0][0] {
        Value::String(v) => v.clone(),
        v => v.to_string(),
    }
}

/// A name no other run uses.
fn tag() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("dbine_eta_{t}_{}", std::process::id())
}

/// A CREATE INDEX CONCURRENTLY waiting for a writer's transaction stays in
/// a reported phase: the Monitor's session reads it by the worker's id.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn progress_of_a_concurrent_index_build() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_POSTGRES_URL not set; skipping");
        return;
    };
    let d = driver();
    let caps = d.capabilities();
    assert!(caps.statement_progress && caps.statement_stats);
    let table = tag();
    let mut setup = d.connect(&cfg, None).await.unwrap();
    run(&mut setup, &format!("CREATE TABLE {table} (id int)"))
        .await
        .unwrap();
    // The table goes even when an assertion fails. A failed run leaves the
    // build and the writer behind: end their sessions first, or the DROP
    // and the build wait for each other (deadlock detected).
    let outcome = tokio::spawn(index_build(d, cfg, table.clone())).await;
    run(
        &mut setup,
        &format!(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
             WHERE pid <> pg_backend_pid() AND query LIKE '%{table}%'"
        ),
    )
    .await
    .unwrap();
    run(&mut setup, &format!("DROP TABLE IF EXISTS {table}"))
        .await
        .unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn index_build(d: Arc<dyn Driver>, cfg: ConnectionConfig, table: String) {
    // A writer's open transaction holds the build in its first wait.
    let mut writer = d.connect(&cfg, None).await.unwrap();
    run(&mut writer, "BEGIN").await.unwrap();
    run(&mut writer, &format!("INSERT INTO {table} VALUES (1)"))
        .await
        .unwrap();

    let mut worker = d.connect(&cfg, None).await.unwrap();
    let id = worker.own_process_id().await.unwrap().expect("a pid");
    assert_eq!(
        id,
        scalar(&mut worker, "SELECT pg_backend_pid()::text").await
    );
    let mut monitor = d.connect(&cfg, None).await.unwrap();
    assert!(
        monitor
            .processes()
            .await
            .unwrap()
            .iter()
            .any(|p| p.id == id),
        "processes lists the session by that id"
    );
    assert_eq!(monitor.statement_progress(&id).await.unwrap(), None, "idle");

    let build = format!("CREATE INDEX CONCURRENTLY {table}_ix ON {table} (id)");
    let running = tokio::spawn(async move {
        let r = run(&mut worker, &build).await;
        (r, worker)
    });
    // It goes through "initializing" first. The server sets the phase
    // before it counts the writers to wait for: until then the percent is
    // unknown, so wait for both.
    const WAITING: &str = "CREATE INDEX CONCURRENTLY: waiting for writers before build";
    let mut seen = Vec::new();
    for _ in 0..50 {
        if let Some(p) = monitor.statement_progress(&id).await.unwrap() {
            let waiting = p.phase.as_deref() == Some(WAITING) && p.percent.is_some();
            seen.push(p);
            if waiting {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    eprintln!("progress: {seen:?}");
    let p = seen.last().expect("the build reports its progress");
    assert_eq!(p.source, "pg_stat_progress_create_index");
    assert_eq!(p.phase.as_deref(), Some(WAITING));
    // One writer to wait for, none gone yet.
    assert_eq!(p.percent, Some(0.0));
    assert_eq!(p.remaining_ms, None);
    // Still there two seconds later: the writer holds it.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        monitor.statement_progress(&id).await.unwrap().as_ref(),
        Some(p)
    );
    // The Monitor's own session runs nothing worth reporting.
    let own = monitor.own_process_id().await.unwrap().unwrap();
    assert_eq!(monitor.statement_progress(&own).await.unwrap(), None);
    assert!(monitor.statement_progress("1; SELECT 1").await.is_err());

    run(&mut writer, "ROLLBACK").await.unwrap();
    let (r, _worker) = tokio::time::timeout(Duration::from_secs(30), running)
        .await
        .expect("the build ends once the writer is gone")
        .unwrap();
    r.unwrap();
    assert_eq!(monitor.statement_progress(&id).await.unwrap(), None, "done");
}

/// A statement run a few times shows up in pg_stat_statements, read from
/// another session: as written, with other constants, and written
/// otherwise. What it never ran reports nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn stats_from_pg_stat_statements() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_POSTGRES_URL not set; skipping");
        return;
    };
    let d = driver();
    let mut runner = d.connect(&cfg, None).await.unwrap();
    let created = scalar(
        &mut runner,
        "SELECT count(*)::text FROM pg_extension WHERE extname = 'pg_stat_statements'",
    )
    .await
        == "0";
    if created {
        run(&mut runner, "CREATE EXTENSION pg_stat_statements")
            .await
            .unwrap();
    }
    let t = tag();
    let outcome = tokio::spawn(stats_of(d, cfg, t.clone())).await;
    // Its entries go, and the extension if this test made it.
    run(
        &mut runner,
        &format!(
            "SELECT count(pg_stat_statements_reset(0, 0, queryid)) FROM pg_stat_statements WHERE query LIKE '%{t}%'"
        ),
    )
    .await
    .unwrap();
    if created {
        run(&mut runner, "DROP EXTENSION pg_stat_statements")
            .await
            .unwrap();
    }
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn stats_of(d: Arc<dyn Driver>, cfg: ConnectionConfig, t: String) {
    let mut runner = d.connect(&cfg, None).await.unwrap();
    let mut stats = d.connect(&cfg, None).await.unwrap();

    // Never run: nothing.
    assert_eq!(
        stats
            .statement_stats(&format!("SELECT 1 AS {t}_never"))
            .await
            .unwrap(),
        None
    );
    // Not SQL at all: nothing, no error.
    assert_eq!(stats.statement_stats("  ;  ").await.unwrap(), None);

    // With constants: kept normalized.
    for _ in 0..3 {
        run(&mut runner, &format!("SELECT pg_sleep(0.1) AS {t}"))
            .await
            .unwrap();
    }
    for sql in [
        format!("SELECT pg_sleep(0.1) AS {t}"),
        format!("SELECT pg_sleep(2.5) AS {t};"),
        format!(
            "select pg_sleep( 0.3 )\n  as {}  -- other",
            t.to_uppercase()
        ),
    ] {
        let s = stats
            .statement_stats(&sql)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("stats of {sql}"));
        eprintln!("{sql:?}: {s:?}");
        assert_eq!(s.source, "pg_stat_statements");
        assert_eq!(s.executions, 3, "{sql}");
        assert!((90..2000).contains(&s.mean_ms), "{s:?}");
    }

    // Without constants: kept as written.
    let plain = format!("SELECT count(*) AS {t}_plain FROM pg_class");
    for _ in 0..2 {
        run(&mut runner, &plain).await.unwrap();
    }
    let s = stats.statement_stats(&plain).await.unwrap().unwrap();
    eprintln!("{plain}: {s:?}");
    assert_eq!(s.executions, 2);
}
