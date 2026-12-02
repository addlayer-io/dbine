//! What MySQL and MariaDB report about how long a statement takes (#231),
//! against real servers. Each test reads `DBINE_TEST_<ENGINE>_URL`
//! (`mysql://user:pass@host:port`, see tests/integration.rs) and is skipped
//! without it:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//!   cargo test -p dbine-driver-mysql --test statement_eta -- --ignored --test-threads=1
//! ```
//!
//! The user creates (and drops) a database of its own, and on MySQL turns
//! performance_schema's `events_stages_current` consumer on for the test,
//! putting it back as it was after.

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session, StatementProgress};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.trim_end_matches('/').rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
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

/// performance_schema's consumer of the threads' current stages.
const CONSUMER: &str = "performance_schema.setup_consumers";
const STAGES: &str = "NAME = 'events_stages_current'";

/// A table rebuild (ALTER TABLE) reports its stage and percent, read from
/// the Monitor's session by the worker's id; nothing before or after it.
async fn alter_progress(id: &str, env: &str) {
    let Some(cfg) = cfg(id, env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let d = driver(id);
    assert!(d.capabilities().statement_progress);
    let mysql = id == "mysql";
    let db = tag();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    // Read before anything changes, so it's put back whatever fails.
    let consumer = if mysql {
        Some(
            scalar(
                &mut admin,
                &format!("SELECT ENABLED FROM {CONSUMER} WHERE {STAGES}"),
            )
            .await,
        )
    } else {
        None
    };
    let outcome = tokio::spawn(rebuild(d, cfg, db.clone(), mysql)).await;
    if let Some(was) = consumer {
        run(
            &mut admin,
            &format!("UPDATE {CONSUMER} SET ENABLED = '{was}' WHERE {STAGES}"),
        )
        .await
        .unwrap();
    }
    run(&mut admin, &format!("DROP DATABASE IF EXISTS {db}"))
        .await
        .unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn rebuild(d: Arc<dyn Driver>, cfg: ConnectionConfig, db: String, mysql: bool) {
    let mut worker = d.connect(&cfg, None).await.unwrap();
    run(&mut worker, &format!("CREATE DATABASE {db}"))
        .await
        .unwrap();
    if mysql {
        run(
            &mut worker,
            &format!("UPDATE {CONSUMER} SET ENABLED = 'YES' WHERE {STAGES}"),
        )
        .await
        .unwrap();
    }
    let id = worker.own_process_id().await.unwrap().expect("an id");
    assert_eq!(id, scalar(&mut worker, "SELECT CONNECTION_ID()").await);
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

    let depth = if mysql {
        "SET SESSION cte_max_recursion_depth = 1000000"
    } else {
        "SET SESSION max_recursive_iterations = 1000000"
    };
    run(&mut worker, depth).await.unwrap();
    run(
        &mut worker,
        &format!("CREATE TABLE {db}.t (id INT PRIMARY KEY, v VARCHAR(200)) ENGINE=InnoDB"),
    )
    .await
    .unwrap();
    run(
        &mut worker,
        &format!(
            "INSERT INTO {db}.t (id, v) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400000)
             SELECT i, REPEAT('x', 150) FROM n"
        ),
    )
    .await
    .unwrap();
    // Fresh statistics: InnoDB estimates a rebuild's work from them.
    run(&mut worker, &format!("ANALYZE TABLE {db}.t"))
        .await
        .unwrap();
    // InnoDB's in-place rebuild has stages with work estimates; MariaDB
    // reports the copy of an ALGORITHM=COPY one.
    let alter = if mysql {
        format!("ALTER TABLE {db}.t ENGINE=InnoDB, ALGORITHM=INPLACE")
    } else {
        format!("ALTER TABLE {db}.t ENGINE=InnoDB, ALGORITHM=COPY")
    };
    let mut seen: Vec<StatementProgress> = Vec::new();
    // A fast machine may rebuild it between two reads: again, a few times.
    for _ in 0..3 {
        let sql = alter.clone();
        let running = tokio::spawn(async move {
            let r = run(&mut worker, &sql).await;
            (r, worker)
        });
        while !running.is_finished() {
            if let Some(p) = monitor.statement_progress(&id).await.unwrap() {
                seen.push(p);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (r, w) = running.await.unwrap();
        r.unwrap();
        worker = w;
        if !seen.is_empty() {
            break;
        }
    }
    eprintln!("progress: {seen:?}");
    assert!(!seen.is_empty(), "the rebuild reports its progress");
    for p in &seen {
        let percent = p.percent.expect("a percent");
        assert!((0.0..=100.0).contains(&percent), "{p:?}");
        assert_eq!(p.remaining_ms, None);
    }
    let copying = |p: &&StatementProgress| {
        let phase = p.phase.as_deref().unwrap_or_default();
        (0.0..100.0).contains(&p.percent.unwrap_or(0.0))
            && p.percent > Some(0.0)
            && if mysql {
                p.source == "events_stages_current" && phase.starts_with("stage/innodb/alter table")
            } else {
                p.source == "information_schema.PROCESSLIST"
                    && phase.starts_with("copy to tmp table (1/")
            }
    };
    assert!(seen.iter().any(|p| copying(&p)), "{seen:?}");
    if !mysql {
        // Stages count alike: it only goes forward.
        let percents: Vec<f64> = seen.iter().filter_map(|p| p.percent).collect();
        assert!(percents.windows(2).all(|w| w[0] <= w[1]), "{percents:?}");
    }
    assert_eq!(monitor.statement_progress(&id).await.unwrap(), None, "done");
    assert!(monitor.statement_progress("1; KILL 1").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn progress_of_an_alter_table_mysql() {
    alter_progress("mysql", "DBINE_TEST_MYSQL_URL").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn progress_of_an_alter_table_mariadb() {
    alter_progress("mariadb", "DBINE_TEST_MARIADB_URL").await;
}

/// A statement run a few times shows up in the digest summary, read from
/// another session, also with other constants and blanks. What never ran
/// reports nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn stats_from_statement_digests_mysql() {
    let Some(cfg) = cfg("mysql", "DBINE_TEST_MYSQL_URL") else {
        eprintln!("DBINE_TEST_MYSQL_URL not set; skipping");
        return;
    };
    let d = driver("mysql");
    assert!(d.capabilities().statement_stats);
    let mut runner = d.connect(&cfg, None).await.unwrap();
    let mut stats = d.connect(&cfg, None).await.unwrap();
    let t = tag();
    assert_eq!(
        stats
            .statement_stats(&format!("SELECT 1 AS {t}_never"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(stats.statement_stats(" ; ").await.unwrap(), None);
    // Not SQL: the server can't digest it, nothing (no error).
    assert_eq!(stats.statement_stats("SELEC FROM").await.unwrap(), None);

    let sql = format!("SELECT COUNT(*) AS {t} FROM information_schema.ENGINES WHERE ENGINE <> 'x'");
    for _ in 0..3 {
        run(&mut runner, &sql).await.unwrap();
    }
    for text in [
        sql.clone(),
        format!("{sql};"),
        format!(
            "select count(*) as {t}\n  from information_schema.ENGINES where ENGINE <> 'other'"
        ),
    ] {
        let s = stats
            .statement_stats(&text)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("stats of {text:?}"));
        eprintln!("{text:?}: {s:?}");
        assert_eq!(s.source, "events_statements_summary_by_digest");
        assert_eq!(s.executions, 3);
        assert!(s.mean_ms < 10_000, "{s:?}");
    }
}

/// MariaDB keeps no digest it can be matched by: nothing, not an error.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn no_stats_on_mariadb() {
    let Some(cfg) = cfg("mariadb", "DBINE_TEST_MARIADB_URL") else {
        eprintln!("DBINE_TEST_MARIADB_URL not set; skipping");
        return;
    };
    let d = driver("mariadb");
    assert!(!d.capabilities().statement_stats);
    let mut s = d.connect(&cfg, None).await.unwrap();
    run(&mut s, "SELECT 1").await.unwrap();
    assert_eq!(s.statement_stats("SELECT 1").await.unwrap(), None);
}
