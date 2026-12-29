//! "Consultas costosas" of ScyllaDB's slow query log, against a real server.
//! The log is only turned on through the node's REST API, from inside its
//! container (the variable names it):
//!
//! ```sh
//! DBINE_TEST_SCYLLADB_URL=localhost:25413 DBINE_TEST_SCYLLADB_CONTAINER=dbine-test-scylladb \
//!   cargo test -p dbine-driver-cassandra --test top_statements -- --ignored
//! ```
//!
//! The test puts the log back as it was, and creates nothing.

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, TopStatementsOptions};
use std::process::Command;

const RUNS: u64 = 6;

fn slow_log(container: &str, args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(["exec", container, "curl", "-sf"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

async fn body(s: &mut Box<dyn Session>) -> Result<(), String> {
    // A name of its own: the log outlives the test.
    let ms = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let alias = format!("top_{ms}");
    for i in 0..RUNS {
        let cql = format!(
            "SELECT key AS {alias} FROM system.local WHERE key = 'local' AND cluster_name = 'ana{i}' ALLOW FILTERING"
        );
        s.execute(&cql, 10, &mut QueryOutcome::default())
            .await
            .map_err(|e| e.to_string())?;
    }
    // The log is written after the answer.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let mut opts = TopStatementsOptions {
        limit: 500,
        database: Some("system".into()),
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
    let now = top.read_at.unwrap();
    let t = top
        .statements
        .iter()
        .find(|t| t.text.contains(&alias))
        .ok_or(format!("the query isn't there: {:?}", top.notes))?;
    let ok = !t.text.contains("ana")
        && t.runs == RUNS
        && t.total_ms > 0.0
        && t.p95_ms.is_some()
        && t.database.as_deref() == Some("system")
        && (now - t.last_run.unwrap_or(0)).abs() < 60_000;
    if !ok {
        return Err(format!("{t:?}"));
    }
    opts.to = Some(now - 3_600_000);
    let old = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
    match old.statements.iter().any(|t| t.text.contains(&alias)) {
        true => Err("the period isn't honoured".into()),
        false => Ok(()),
    }
}

#[tokio::test]
#[ignore]
async fn a_logged_query_with_its_runs() {
    let (Ok(url), Ok(container)) = (
        std::env::var("DBINE_TEST_SCYLLADB_URL"),
        std::env::var("DBINE_TEST_SCYLLADB_CONTAINER"),
    ) else {
        eprintln!("DBINE_TEST_SCYLLADB_URL or _CONTAINER not set; skipping");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "scylladb".into(),
        host: url,
        ..Default::default()
    };
    let d = dbine_driver_cassandra::drivers()
        .into_iter()
        .find(|d| d.info().id == "scylladb")
        .unwrap();
    let mut s = d.connect(&cfg, None).await.unwrap();
    const API: &str = "http://localhost:10000/storage_service/slow_query";
    let was: serde_json::Value = serde_json::from_str(&slow_log(&container, &[API])).unwrap();
    slow_log(
        &container,
        &["-XPOST", &format!("{API}?enable=true&threshold=1")],
    );
    let done = body(&mut s).await;
    let back = format!(
        "{API}?enable={}&threshold={}",
        was["enable"], was["threshold"]
    );
    slow_log(&container, &["-XPOST", &back]);
    done.unwrap();
}
