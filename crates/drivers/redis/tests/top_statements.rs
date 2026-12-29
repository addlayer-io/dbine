//! "Consultas costosas" of the Redis family, from `INFO commandstats`,
//! against real servers, each skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_REDIS_URL=redis://localhost:25400 DBINE_TEST_VALKEY_URL=redis://localhost:25401 \
//! DBINE_TEST_DRAGONFLY_URL=redis://localhost:25407 \
//!   cargo test -p dbine-driver-redis --test top_statements -- --ignored
//! ```
//!
//! It only reads: `GETRANGE` of a key that isn't there.

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, TopStatementsOptions};

const RUNS: u64 = 6;

async fn runs(s: &mut Box<dyn Session>) -> u64 {
    let opts = TopStatementsOptions {
        limit: 500,
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    assert!(!top.support.window && top.counters_since < top.read_at);
    let found = top.statements.iter().find(|t| t.text == "GETRANGE");
    found.map_or(0, |t| {
        assert!(t.total_ms > 0.0);
        t.runs
    })
}

async fn counted(id: &str, env: &str) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let (host, port) = url.trim_start_matches("redis://").rsplit_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: id.into(),
        host: host.into(),
        port: port.parse().unwrap(),
        ..Default::default()
    };
    let d = dbine_driver_redis::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    let mut s = d.connect(&cfg, None).await.unwrap();
    let before = runs(&mut s).await;
    for i in 0..RUNS {
        let get = format!("GETRANGE dbine_t_top_{i} 0 1");
        s.execute(&get, 10, &mut QueryOutcome::default())
            .await
            .unwrap();
    }
    assert_eq!(runs(&mut s).await - before, RUNS);
}

#[tokio::test]
#[ignore]
async fn redis_command_with_its_calls() {
    counted("redis", "DBINE_TEST_REDIS_URL").await;
}

#[tokio::test]
#[ignore]
async fn valkey_command_with_its_calls() {
    counted("valkey", "DBINE_TEST_VALKEY_URL").await;
}

#[tokio::test]
#[ignore]
async fn dragonfly_command_with_its_calls() {
    counted("dragonfly", "DBINE_TEST_DRAGONFLY_URL").await;
}
