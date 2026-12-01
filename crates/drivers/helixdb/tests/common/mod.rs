//! Shared by the live tests: connecting, running, seeding and cleaning up.
//! Every test makes its own labels (`dbine_it_*`) and removes their
//! elements and indexes at the end, even when a check fails.

#![allow(dead_code)]

use dbine_driver::{ConnectionConfig, Error, ObjectRef, QueryOutcome, Session};
use std::time::{Duration, Instant};

pub fn url() -> Option<String> {
    match std::env::var("DBINE_TEST_HELIXDB_URL") {
        Ok(u) => Some(u),
        Err(_) => {
            eprintln!("DBINE_TEST_HELIXDB_URL not set; skipping");
            None
        }
    }
}

pub fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "helixdb".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    }
}

pub async fn connect(c: &ConnectionConfig) -> Result<Box<dyn Session>, Error> {
    dbine_driver_helixdb::drivers()[0].connect(c, None).await
}

pub async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

pub fn names(out: &QueryOutcome, i: usize) -> Vec<String> {
    out.results[i]
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

pub fn object(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

/// `$label = name`.
pub fn label_is(name: &str) -> String {
    format!(
        r#"{{"eq":{{"left":{{"property":"$label"}},"right":{{"constant":{{"string":"{name}"}}}}}}}}"#
    )
}

/// A native write of one entry.
pub fn write(name: &str, root: &str) -> String {
    format!(
        r#"POST /v2/query
{{"request_type":"write","query":{{"write":{{"entries":[{{"query":{{"name":"{name}","root":{root}}}}}],"returns":["{name}"]}}}}}}"#
    )
}

/// A native index spec.
pub fn create_index(spec: &str) -> String {
    write(
        "index",
        &format!(r#"{{"create_index":{{"spec":{spec},"if_not_exists":true}}}}"#),
    )
}

/// Drops every element with these labels (nodes take their edges along)
/// and these indexes, ignoring what isn't there.
pub async fn clean(url: &str, nodes: &[&str], edges: &[&str], index_specs: &[&str]) {
    let Ok(mut s) = connect(&cfg(url, false)).await else {
        return;
    };
    for e in edges {
        let _ = run(
            &mut s,
            &write(
                "d",
                &format!(
                    r#"{{"drop":{{"input":{{"edges_where":{{"predicate":{}}}}}}}}}"#,
                    label_is(e)
                ),
            ),
        )
        .await;
    }
    for n in nodes {
        let _ = run(
            &mut s,
            &write(
                "d",
                &format!(
                    r#"{{"drop":{{"input":{{"nodes_where":{{"predicate":{}}}}}}}}}"#,
                    label_is(n)
                ),
            ),
        )
        .await;
    }
    for spec in index_specs {
        let _ = run(
            &mut s,
            &write("d", &format!(r#"{{"drop_index":{{"spec":{spec}}}}}"#)),
        )
        .await;
    }
}

/// Waits (up to 20 s) until `check` holds: index builds are asynchronous.
pub async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while !check().await {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
