//! What Oracle reports about how long a statement takes (#231), against a
//! real server. Reading V$SESSION_LONGOPS and V$SQL takes the admin URL
//! (SYSTEM on the test container), which also creates (and drops) a user
//! without those grants:
//!
//! ```sh
//! DBINE_TEST_ORACLE_ADMIN_URL=oracle://system:Secret123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test statement_eta -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;
use std::time::Duration;

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_ORACLE_ADMIN_URL").ok()?;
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

async fn run(s: &mut Box<dyn Session>, sql: &str) -> dbine_driver::Result<QueryOutcome> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out).await.map(|_| out)
}

async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> String {
    let o = run(s, sql).await.unwrap();
    let v = &o.results.last().unwrap().rows[0][0];
    v.as_str()
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string())
}

const SESSION_ID: &str =
    "SELECT SYS_CONTEXT('USERENV', 'SID') || ',' || (SELECT serial# FROM v$session WHERE sid = SYS_CONTEXT('USERENV', 'SID')) FROM dual";

/// A name no other run uses.
fn tag() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("dbine_eta_{t}_{}", std::process::id())
}

/// `steps` calls of SET_SESSION_LONGOPS on one operation of 8 units:
/// (units done, seconds to sleep after).
fn longops(steps: &[(u32, u32)]) -> String {
    let body: Vec<String> = steps
        .iter()
        .map(|(done, nap)| {
            let mut s = format!(
                "DBMS_APPLICATION_INFO.SET_SESSION_LONGOPS(r, n, 'dbine_eta_test', 0, 0, {done}, 8, 'dbine_eta_target', 'pasos');"
            );
            if *nap > 0 {
                s.push_str(&format!(" DBMS_SESSION.SLEEP({nap});"));
            }
            s
        })
        .collect();
    format!(
        "DECLARE r BINARY_INTEGER := DBMS_APPLICATION_INFO.SET_SESSION_LONGOPS_NOHINT; n BINARY_INTEGER;
         BEGIN {} END;",
        body.join("\n")
    )
}

/// An operation reported with SET_SESSION_LONGOPS shows its percent, the
/// server's estimate of what's left and its name, read from the Monitor's
/// session by the worker's id; nothing once it's done, nor for one an
/// earlier call left unfinished.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn progress_of_a_long_operation() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORACLE_ADMIN_URL not set; skipping");
        return;
    };
    let d = driver();
    let caps = d.capabilities();
    assert!(caps.statement_progress && caps.statement_stats);
    let mut worker = d.connect(&cfg, None).await.unwrap();
    let id = worker.own_process_id().await.unwrap().expect("an id");
    assert_eq!(id, scalar(&mut worker, SESSION_ID).await);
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

    // 2 of 8 after 2 s: 25 %, and 6 s left by the server's reckoning.
    let block = longops(&[(0, 2), (2, 6), (8, 0)]);
    let running = tokio::spawn(async move {
        let r = run(&mut worker, &block).await;
        (r, worker)
    });
    let mut seen = Vec::new();
    for _ in 0..40 {
        if let Some(p) = monitor.statement_progress(&id).await.unwrap() {
            let done = p.percent == Some(25.0);
            seen.push(p);
            if done {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    eprintln!("progress: {seen:?}");
    let p = seen.last().expect("the operation reports its progress");
    assert_eq!(p.source, "v$session_longops");
    assert_eq!(p.phase.as_deref(), Some("dbine_eta_test: dbine_eta_target"));
    assert_eq!(p.percent, Some(25.0));
    let left = p.remaining_ms.expect("the server's estimate");
    assert!((3_000..=12_000).contains(&left), "{left}");
    let (r, mut worker) = tokio::time::timeout(Duration::from_secs(30), running)
        .await
        .unwrap()
        .unwrap();
    r.unwrap();
    assert_eq!(monitor.statement_progress(&id).await.unwrap(), None, "done");

    // Left at 1 of 8 by a call that ended: not the next call's.
    run(&mut worker, &longops(&[(1, 0)])).await.unwrap();
    let running = tokio::spawn(async move {
        let r = run(&mut worker, "BEGIN DBMS_SESSION.SLEEP(4); END;").await;
        (r, worker)
    });
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        monitor.statement_progress(&id).await.unwrap(),
        None,
        "stale"
    );
    let (r, _worker) = running.await.unwrap();
    r.unwrap();
    assert!(monitor.statement_progress("1; DROP").await.is_err());
}

/// A statement run a few times shows up in V$SQL, read from another
/// session, with or without its final `;`. What never ran reports nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn stats_from_v_sql() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORACLE_ADMIN_URL not set; skipping");
        return;
    };
    let d = driver();
    let mut runner = d.connect(&cfg, None).await.unwrap();
    let mut stats = d.connect(&cfg, None).await.unwrap();
    let t = tag();
    assert_eq!(
        stats
            .statement_stats(&format!("SELECT 1 AS {t}_never FROM dual"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(stats.statement_stats(" ; ").await.unwrap(), None);

    let sql = format!("SELECT COUNT(*) AS {t} FROM all_objects WHERE ROWNUM <= 50");
    for _ in 0..3 {
        run(&mut runner, &sql).await.unwrap();
    }
    for text in [sql.clone(), format!("{sql};"), format!("  {sql}\n")] {
        let s = stats
            .statement_stats(&text)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("stats of {text:?}"));
        eprintln!("{text:?}: {s:?}");
        assert_eq!(s.source, "v$sql");
        assert_eq!(s.executions, 3);
        assert!(s.mean_ms < 10_000, "{s:?}");
    }
    // Another text is another cursor.
    assert_eq!(
        stats
            .statement_stats(&sql.replace("<= 50", "<= 51"))
            .await
            .unwrap(),
        None
    );
}

/// A user without the V$ views gets nothing, not an error.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn nothing_without_the_grants() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORACLE_ADMIN_URL not set; skipping");
        return;
    };
    let d = driver();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let user = tag();
    let password = "Dbine_eta_1";
    run(
        &mut admin,
        &format!("CREATE USER {user} IDENTIFIED BY \"{password}\""),
    )
    .await
    .unwrap();
    run(&mut admin, &format!("GRANT CREATE SESSION TO {user}"))
        .await
        .unwrap();
    let plain = ConnectionConfig {
        username: Some(user.clone()),
        password: Some(password.into()),
        ..cfg
    };
    let outcome = tokio::spawn(async move {
        let mut s = d.connect(&plain, None).await.unwrap();
        let id = s.own_process_id().await.unwrap().expect("known without V$");
        assert_eq!(s.statement_progress(&id).await.unwrap(), None);
        assert_eq!(s.statement_stats("SELECT 1 FROM dual").await.unwrap(), None);
    })
    .await;
    // Its session may take a moment to go (ORA-01940 meanwhile).
    let mut dropped = Err(dbine_driver::Error::Query(String::new()));
    for _ in 0..10 {
        dropped = run(&mut admin, &format!("DROP USER {user} CASCADE")).await;
        if dropped.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    dropped.unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
