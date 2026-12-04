//! Value search ("Buscar en la base" › Datos) against real servers, ignored
//! by default:
//!
//! ```sh
//! DBINE_TEST_REDIS_URL=redis://localhost:25400 DBINE_TEST_VALKEY_URL=redis://localhost:25401 \
//!   cargo test -p dbine-driver-redis --test value_search -- --ignored
//! ```
//! `DBINE_TEST_DRAGONFLY_URL` runs it against Dragonfly too.

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{ValueMatch, ValueSearch, ValueSearchReport};
use dbine_driver::{ConnectionConfig, Session};
use std::collections::BTreeSet;

fn cfg(driver: &str, url: &str) -> ConnectionConfig {
    let rest = url.trim_start_matches("redis://");
    let (host, port) = rest.split_once(':').unwrap_or((rest, "6379"));
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().unwrap(),
        ..Default::default()
    }
}

/// The session the app searches on: read-only.
async fn open(driver: &str, url: &str) -> Box<dyn Session> {
    let d = dbine_driver_redis::drivers()
        .into_iter()
        .find(|d| d.info().id == driver)
        .unwrap();
    let s = d.connect(&cfg(driver, url), Some("0")).await.unwrap();
    Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()))
}

async fn search(
    s: &mut Box<dyn Session>,
    pattern: &str,
    value: &str,
    time_limit_ms: u64,
) -> Result<ValueSearchReport, String> {
    let search = ValueSearch {
        table: None,
        value: value.into(),
        mode: ValueMatch::Contains,
        key_pattern: pattern.into(),
        time_limit_ms,
        ..Default::default()
    };
    s.search_values(&search)
        .await
        .map_err(|e| format!("{value}: {e}"))?
        .ok_or_else(|| "no key search".to_string())
}

fn hits(r: &ValueSearchReport) -> BTreeSet<(String, String)> {
    r.hits
        .iter()
        .map(|h| (h.table.as_ref().unwrap().name.clone(), h.column.clone()))
        .collect()
}

async fn finds(driver: &str, url: &str, prefix: &str) -> Result<(), String> {
    let mut s = open(driver, url).await;
    let pattern = format!("{prefix}*");
    let k = |n: &str| format!("{prefix}{n}");
    let r = search(&mut s, &pattern, "acme", 0).await?;
    let want: BTreeSet<(String, String)> = [(k("s1"), String::new()), (k("h1"), "name".into())]
        .into_iter()
        .collect();
    if hits(&r) != want {
        return Err(format!("{driver} contains acme: {:?}", hits(&r)));
    }
    // Strings and hashes only: the list holding "acme" was never read.
    if r.scanned != 3 || r.truncated || r.timed_out {
        return Err(format!("{driver}: {r:?}"));
    }
    // Plain text in the pattern finds the keys that contain it.
    let r = search(&mut s, &k("h"), "rosario", 0).await?;
    let want: BTreeSet<(String, String)> = [(k("h1"), "city".into())].into_iter().collect();
    if hits(&r) != want {
        return Err(format!("{driver} rosario: {:?}", hits(&r)));
    }
    // A hostile value is data.
    let r = search(&mut s, &pattern, "*'\"\\;--", 0).await?;
    if !r.hits.is_empty() {
        return Err(format!("{driver} hostile: {:?}", hits(&r)));
    }
    // A time limit stops the walk with what it found, never an error.
    let r = search(&mut s, &pattern, "acme", 1).await?;
    if !r.timed_out && hits(&r).len() != 2 {
        return Err(format!("{driver} 1 ms: {r:?}"));
    }
    Ok(())
}

async fn finds_values_on(driver: &str, url: &str) {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let prefix = format!("dbine:vs:{}{n}:", std::process::id());
    let client = redis::Client::open(format!("{}/0", url.trim_end_matches('/'))).unwrap();
    let mut c = client.get_multiplexed_async_connection().await.unwrap();
    let keys: Vec<String> = ["s1", "h1", "b1", "l1"]
        .iter()
        .map(|k| format!("{prefix}{k}"))
        .collect();
    let mut pipe = redis::pipe();
    pipe.cmd("SET")
        .arg(&keys[0])
        .arg("Acme Corp")
        .cmd("HSET")
        .arg(&keys[1])
        .arg("name")
        .arg("acme")
        .arg("city")
        .arg("Rosario")
        .cmd("SET")
        .arg(&keys[2])
        .arg(&[0xffu8, 0xfe][..])
        .cmd("RPUSH")
        .arg(&keys[3])
        .arg("acme");
    let _: Vec<redis::Value> = pipe.query_async(&mut c).await.unwrap();
    let result = finds(driver, url, &prefix).await;
    let _: i64 = redis::cmd("DEL")
        .arg(&keys)
        .query_async(&mut c)
        .await
        .unwrap();
    result.unwrap();
}

#[tokio::test]
#[ignore]
async fn finds_values_in_keys() {
    for (driver, var) in [
        ("redis", "DBINE_TEST_REDIS_URL"),
        ("valkey", "DBINE_TEST_VALKEY_URL"),
        ("dragonfly", "DBINE_TEST_DRAGONFLY_URL"),
    ] {
        if let Ok(url) = std::env::var(var) {
            finds_values_on(driver, &url).await;
        }
    }
}
