//! Value search ("Buscar en la base" › Datos) against a real etcd, ignored
//! by default. Container as in `tests/integration.rs`:
//!
//! ```sh
//! DBINE_TEST_ETCD_URL=http://localhost:25379 \
//!   cargo test -p dbine-driver-etcd --test value_search -- --ignored
//! ```

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{ValueMatch, ValueSearch, ValueSearchReport};
use dbine_driver::{ConnectionConfig, Session};
use serde_json::json;
use std::collections::BTreeSet;

fn cfg(url: &str) -> ConnectionConfig {
    let url = reqwest::Url::parse(url).expect("URL");
    ConnectionConfig {
        driver: "etcd".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    }
}

/// A raw gateway call, to write what the read-only session can't.
async fn call(url: &str, path: &str, body: serde_json::Value) {
    let r = reqwest::Client::new()
        .post(format!("{}{path}", url.trim_end_matches('/')))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{path}: {}", r.status());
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

fn hits(r: &ValueSearchReport) -> BTreeSet<String> {
    r.hits
        .iter()
        .map(|h| h.table.as_ref().unwrap().name.clone())
        .collect()
}

async fn finds(url: &str, prefix: &str) -> Result<(), String> {
    let d = dbine_driver_etcd::drivers().remove(0);
    let s = d
        .connect(&cfg(url), None)
        .await
        .map_err(|e| e.to_string())?;
    let mut s: Box<dyn Session> = Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
    let r = search(&mut s, prefix, "acme", 0).await?;
    let want: BTreeSet<String> = [format!("{prefix}s1"), format!("{prefix}h1")]
        .into_iter()
        .collect();
    if hits(&r) != want || r.scanned != 3 || r.truncated || r.timed_out {
        return Err(format!("contains acme: {r:?}"));
    }
    if r.hits.iter().any(|h| !h.column.is_empty()) {
        return Err(format!("a key's value has no column: {r:?}"));
    }
    // Hostile values are data.
    let r = search(&mut s, prefix, "*'\"\\;--", 0).await?;
    if !r.hits.is_empty() {
        return Err(format!("hostile: {r:?}"));
    }
    // One hit at most: the first, and `truncated`.
    let one = ValueSearch {
        value: "acme".into(),
        key_pattern: prefix.into(),
        limit: 1,
        ..Default::default()
    };
    let r = s
        .search_values(&one)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("no key search")?;
    if r.hits.len() != 1 || !r.truncated {
        return Err(format!("limit 1: {r:?}"));
    }
    // A time limit stops the walk with what it found, never an error.
    let r = search(&mut s, prefix, "acme", 1).await?;
    if !r.timed_out && hits(&r).len() != 2 {
        return Err(format!("1 ms: {r:?}"));
    }
    Ok(())
}

#[tokio::test]
#[ignore]
async fn finds_values_in_keys() {
    let Ok(url) = std::env::var("DBINE_TEST_ETCD_URL") else {
        return;
    };
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let prefix = format!("/dbine/vs/{}{n}/", std::process::id());
    let put = |k: &str, v: &[u8]| json!({"key": B64.encode(format!("{prefix}{k}")), "value": B64.encode(v)});
    call(&url, "/v3/kv/put", put("s1", b"Acme Corp")).await;
    call(&url, "/v3/kv/put", put("h1", b"name=acme")).await;
    call(&url, "/v3/kv/put", put("b1", &[0xff, 0xfe])).await;
    let result = finds(&url, &prefix).await;
    let end = {
        let mut e = prefix.as_bytes().to_vec();
        *e.last_mut().unwrap() += 1;
        e
    };
    call(
        &url,
        "/v3/kv/deleterange",
        json!({"key": B64.encode(&prefix), "range_end": B64.encode(end)}),
    )
    .await;
    result.unwrap();
}
