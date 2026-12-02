//! What SQL Server reports about how long a statement takes (#231), against
//! a real server (`DBINE_TEST_SQLSERVER_URL`, `mssql://user:pass@host:port`,
//! see tests/integration.rs); skipped without it:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver --test statement_eta -- --ignored
//! ```
//!
//! The login needs VIEW SERVER STATE (sa has it) and, to drop the plans the
//! test made, ALTER SERVER STATE.

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;
use std::time::Duration;

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_SQLSERVER_URL").ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "sqlserver".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        trust_server_certificate: true,
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_sqlserver::drivers()
        .into_iter()
        .find(|d| d.info().id == "sqlserver")
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> dbine_driver::Result<QueryOutcome> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out).await.map(|_| out)
}

async fn spid(s: &mut Box<dyn Session>) -> String {
    let o = run(s, "SELECT CAST(@@SPID AS varchar(10))").await.unwrap();
    o.results[0].rows[0][0].as_str().unwrap().to_string()
}

/// A name no other run uses.
fn tag() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("dbine_eta_{t}_{}", std::process::id())
}

/// The session's id is the one `processes` lists; a request that reports
/// no percent (a WAITFOR) reports no progress, while it runs and after.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn progress_of_a_request_without_percent() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let d = driver();
    let caps = d.capabilities();
    assert!(caps.statement_progress && caps.statement_stats);
    let mut worker = d.connect(&cfg, None).await.unwrap();
    let id = worker.own_process_id().await.unwrap().expect("an id");
    assert_eq!(id, spid(&mut worker).await);
    let mut monitor = d.connect(&cfg, None).await.unwrap();

    let running = tokio::spawn(async move {
        let r = run(&mut worker, "WAITFOR DELAY '00:00:04'").await;
        (r, worker)
    });
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let listed = monitor.processes().await.unwrap();
    let w = listed
        .iter()
        .find(|p| p.id == id)
        .expect("processes lists the session by that id");
    assert!(w.active, "{w:?}");
    for _ in 0..3 {
        assert_eq!(monitor.statement_progress(&id).await.unwrap(), None);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let (r, _worker) = tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .unwrap()
        .unwrap();
    r.unwrap();
    assert_eq!(monitor.statement_progress(&id).await.unwrap(), None);
    assert!(monitor.statement_progress("1; KILL 1").await.is_err());
}

/// Statements run a few times show up in dm_exec_query_stats, read from
/// another session: as written, with other constants, and as the server
/// parameterized them on its own. What never ran reports nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn stats_from_dm_exec_query_stats() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let d = driver();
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

    // Kept as written (a view: no simple parameterization).
    let plain = format!("SELECT COUNT(*) AS {t} FROM sys.all_objects WHERE object_id > 5");
    for _ in 0..3 {
        run(&mut runner, &plain).await.unwrap();
    }
    for sql in [
        plain.clone(),
        format!("{plain};"),
        format!(
            "select count(*) as {} from SYS.ALL_OBJECTS where object_id > 7 -- other",
            t.to_uppercase()
        ),
    ] {
        let s = stats
            .statement_stats(&sql)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("stats of {sql}"));
        eprintln!("{sql}: {s:?}");
        assert_eq!(s.source, "sys.dm_exec_query_stats");
        assert_eq!(s.executions, 3, "{sql}");
        assert!(s.mean_ms < 10_000, "{s:?}");
    }

    // Parameterized by the server: `[name] [alias] … [object_id]=@1`.
    for n in [3, 5] {
        run(
            &mut runner,
            &format!("SELECT name AS {t}_p FROM sys.objects WHERE object_id = {n}"),
        )
        .await
        .unwrap();
    }
    let s = stats
        .statement_stats(&format!(
            "SELECT name AS {t}_p FROM sys.objects WHERE object_id = 9"
        ))
        .await
        .unwrap()
        .expect("the parameterized statement");
    eprintln!("parameterized: {s:?}");
    assert_eq!(s.executions, 2);

    // The plans this test made go.
    run(
        &mut runner,
        &format!(
            "DECLARE @h varbinary(64);
             DECLARE c CURSOR LOCAL FAST_FORWARD FOR
               SELECT DISTINCT qs.plan_handle FROM sys.dm_exec_query_stats qs
               CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st
               WHERE st.text LIKE '%{t}%' AND st.text NOT LIKE '%dm_exec_query_stats%';
             OPEN c; FETCH NEXT FROM c INTO @h;
             WHILE @@FETCH_STATUS = 0 BEGIN DBCC FREEPROCCACHE(@h) WITH NO_INFOMSGS; FETCH NEXT FROM c INTO @h; END;
             CLOSE c; DEALLOCATE c;"
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        stats.statement_stats(&plain).await.unwrap(),
        None,
        "plans dropped"
    );
}
