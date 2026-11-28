//! The server's side against a real Qdrant: monitor, health checks,
//! backups (snapshots), index usage, dependencies, permissions, processes,
//! jobs, the profiler and the properties. Reads `DBINE_TEST_QDRANT_URL`.
//! Every collection and snapshot a test makes is named `dbine_p3_*` and is
//! dropped at the end, even when a check fails; nothing else is touched.
//!
//! ```sh
//! DBINE_TEST_QDRANT_URL=http://127.0.0.1:25061 \
//!   cargo test -p dbine-driver-qdrant --test operations -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, Error, QueryOutcome, Session};
use futures::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "qdrant".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    }
}

async fn connect(url: &str) -> Box<dyn Session> {
    dbine_driver_qdrant::drivers()[0]
        .connect(&cfg(url, false), None)
        .await
        .expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

/// Makes `name`: a 4-dimension cosine vector, a keyword index on `city`
/// and `points` points.
async fn seed(s: &mut Box<dyn Session>, name: &str, points: usize) {
    let body: Vec<String> = (0..points)
        .map(|i| {
            format!(
                r#"{{"id":{i},"vector":[{},{},0.5,0.25],"payload":{{"city":"{}","n":{i}}}}}"#,
                (i % 7) as f32 / 7.0,
                (i % 3) as f32 / 3.0,
                ["a", "b", "c"][i % 3]
            )
        })
        .collect();
    run(
        s,
        &format!(
            "PUT /collections/{name}\n{{\"vectors\":{{\"size\":4,\"distance\":\"Cosine\"}}}}\n\nPUT /collections/{name}/index?wait=true\n{{\"field_name\":\"city\",\"field_schema\":\"keyword\"}}\n\nPUT /collections/{name}/points?wait=true\n{{\"points\":[{}]}}",
            body.join(",")
        ),
    )
    .await
    .expect("seed");
}

/// Drops the collections (with their snapshots: Qdrant deletes a
/// collection's snapshots with it only in some versions, so they go first),
/// the full snapshots and the aliases a test made. Only `dbine_p3_*` names.
async fn clean(url: &str, collections: &[&str], aliases: &[&str], full_snapshots: &[String]) {
    let mut s = connect(url).await;
    for c in collections {
        assert!(c.starts_with("dbine_p3_"), "not a test collection: {c}");
        if let Ok(out) = run(&mut s, &format!("GET /collections/{c}/snapshots")).await {
            for row in out
                .results
                .first()
                .map(|r| r.rows.clone())
                .unwrap_or_default()
            {
                if let Some(name) = row.first().and_then(|v| v.as_str()) {
                    let _ = run(
                        &mut s,
                        &format!("DELETE /collections/{c}/snapshots/{name}?wait=true"),
                    )
                    .await;
                }
            }
        }
    }
    for a in aliases {
        assert!(a.starts_with("dbine_p3_"), "not a test alias: {a}");
        let _ = run(
            &mut s,
            &format!("POST /collections/aliases\n{{\"actions\":[{{\"delete_alias\":{{\"alias_name\":\"{a}\"}}}}]}}"),
        )
        .await;
    }
    for c in collections {
        let _ = run(&mut s, &format!("DELETE /collections/{c}")).await;
    }
    for snap in full_snapshots {
        let _ = run(&mut s, &format!("DELETE /snapshots/{snap}?wait=true")).await;
    }
}

/// Runs `body` and cleans up after it, whether it passed or not.
async fn with_cleanup<F: Future<Output = ()>>(
    url: &str,
    collections: &[&str],
    aliases: &[&str],
    full_snapshots: impl Fn() -> Vec<String>,
    body: F,
) {
    clean(url, collections, aliases, &[]).await;
    let result = AssertUnwindSafe(body).catch_unwind().await;
    clean(url, collections, aliases, &full_snapshots()).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn url() -> Option<String> {
    let url = std::env::var("DBINE_TEST_QDRANT_URL").ok();
    if url.is_none() {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
    }
    url
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_monitor() {
    let Some(url) = url() else { return };
    let c = "dbine_p3_monitor";
    with_cleanup(&url, &[c], &[], Vec::new, async {
        let mut s = connect(&url).await;
        seed(&mut s, c, 50).await;
        let snap = s.monitor().await.expect("monitor");
        let metric = |k: &str| {
            snap.metrics
                .iter()
                .find(|m| m.key == k)
                .unwrap_or_else(|| panic!("no {k}"))
                .clone()
        };
        assert!(metric("collections").value.unwrap() >= 1.0);
        assert!(metric("points").value.unwrap() >= 50.0);
        assert!(metric("mem_used").value.unwrap() > 0.0);
        assert!(metric("mem_used").max.unwrap() > 0.0);
        assert!(metric("requests").value.unwrap() > 0.0);
        assert!(metric("uptime").value.unwrap() >= 0.0);
        assert!(metric("threads").value.unwrap() > 0.0);
        let cpu = metric("cpu").value.expect("cpu");
        assert!((0.0..=100.0).contains(&cpu), "{cpu}");
        let collections = snap.tables.iter().find(|t| t.key == "collections").unwrap();
        let row = collections
            .rows
            .iter()
            .find(|r| r[0] == serde_json::json!(c))
            .expect("the collection is listed");
        assert_eq!(row[2], serde_json::json!(50));
        assert!(snap
            .tables
            .iter()
            .any(|t| t.key == "requests" && !t.rows.is_empty()));
        assert!(snap
            .info
            .iter()
            .any(|(k, v)| k == "Versión" && v.starts_with("Qdrant 1.")));
        assert!(snap.notes.is_empty(), "{:?}", snap.notes);
    })
    .await;
}
