//! The server's side against a real Milvus: databases, the monitor, health
//! checks, index usage, permissions, jobs, processes, the profiler,
//! backups, properties, functions, renames and dependencies. Reads
//! `DBINE_TEST_MILVUS_URL`, `DBINE_TEST_MILVUS_ADMIN` (the management
//! port, 9091 inside the container) and, for permissions,
//! `DBINE_TEST_MILVUS_KEY_URL` (authorization on: `root` / `Milvus`).
//! Every collection, database, user and role a test makes is named
//! `dbine_op_*` and is dropped at the end, even when a check fails.
//!
//! ```sh
//! DBINE_TEST_MILVUS_URL=http://127.0.0.1:25065 DBINE_TEST_MILVUS_ADMIN=http://127.0.0.1:25066 \
//! DBINE_TEST_MILVUS_KEY_URL=http://127.0.0.1:25070 \
//!   cargo test -p dbine-driver-milvus --test operations -- --ignored
//! ```

mod support;

use dbine_driver::{ConnectionConfig, Session};
use support::*;

fn admin() -> Option<String> {
    std::env::var("DBINE_TEST_MILVUS_ADMIN").ok()
}

/// The connection with the management port, when the test has one.
fn with_admin(url: &str) -> ConnectionConfig {
    let mut c = cfg(url, false);
    if let Some(a) = admin() {
        c.options.insert("management".into(), a);
    }
    c
}

async fn major(s: &mut Box<dyn Session>) -> u32 {
    let v = s.server_version().await.unwrap();
    v.trim_start_matches("Milvus ")
        .split(['.', '-'])
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0)
}

/// Makes `name` in `db` with `n` entities (`id`, `title`, a 4-dimension
/// vector with an HNSW index): loaded.
async fn seed_n(s: &mut Box<dyn Session>, name: &str, n: usize) {
    assert!(name.starts_with("dbine_op_"), "{name}");
    let rows: Vec<String> = (0..n)
        .map(|i| {
            format!(
                r#"{{"id":{i},"title":"t{}","v":[{},{},0.5,0.25]}}"#,
                i % 3,
                (i % 7) as f32 / 7.0,
                (i % 5) as f32 / 5.0
            )
        })
        .collect();
    run(
        s,
        &format!(
            r#"POST /v2/vectordb/collections/create
{{"collectionName":"{name}","schema":{{"fields":[{{"fieldName":"id","dataType":"Int64","isPrimary":true}},{{"fieldName":"title","dataType":"VarChar","elementTypeParams":{{"max_length":20}}}},{{"fieldName":"v","dataType":"FloatVector","elementTypeParams":{{"dim":4}}}}]}},"indexParams":[{{"fieldName":"v","indexName":"v_hnsw","metricType":"COSINE","indexType":"HNSW","params":{{"M":8,"efConstruction":64}}}}]}}

POST /v2/vectordb/entities/insert
{{"collectionName":"{name}","data":[{}]}}"#,
            rows.join(",")
        ),
    )
    .await
    .expect("seed");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_monitor_with_and_without_the_management_port() {
    let Some(url) = url() else { return };
    let a = "dbine_op_monitor";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed_n(&mut s, a, 50).await;
        let m = |snap: &dbine_driver::MonitorSnapshot, k: &str| {
            snap.metrics
                .iter()
                .find(|x| x.key == k)
                .unwrap_or_else(|| panic!("no {k}"))
                .value
        };
        // The REST API alone: the machine and the collections.
        let snap = s.monitor().await.unwrap();
        assert!(m(&snap, "cpu").is_some(), "{:?}", snap.metrics);
        assert!(m(&snap, "mem_used").unwrap() > 0.0);
        assert!(m(&snap, "collections").unwrap() >= 1.0);
        let t = snap.tables.iter().find(|t| t.key == "collections").unwrap();
        assert!(
            t.rows.iter().any(|r| r[1] == serde_json::json!(a)
                && (r[2] == serde_json::json!("cargada") || r[2] == serde_json::json!("cargando"))),
            "{:?}",
            t.rows
        );
        assert!(
            snap.notes.iter().any(|n| n.contains("9091")),
            "{:?}",
            snap.notes
        );

        // With the management port: requests, components.
        let Some(_) = admin() else { return };
        let mut s = connect(&with_admin(&url), None).await.unwrap();
        run(
            &mut s,
            &format!("POST /v2/vectordb/entities/query\n{{\"collectionName\":\"{a}\",\"filter\":\"id >= 0\",\"limit\":3}}"),
        )
        .await
        .unwrap();
        let snap = s.monitor().await.unwrap();
        assert!(m(&snap, "requests").unwrap() > 0.0, "{:?}", snap.metrics);
        assert!(m(&snap, "uptime").unwrap() > 0.0);
        assert!(m(&snap, "nodes").unwrap() >= 1.0);
        let nodes = snap.tables.iter().find(|t| t.key == "nodes").unwrap();
        assert!(!nodes.rows.is_empty());
        let req = snap.tables.iter().find(|t| t.key == "requests").unwrap();
        assert!(!req.rows.is_empty());
        assert!(
            !snap.notes.iter().any(|n| n.contains("No se pudieron")),
            "{:?}",
            snap.notes
        );
        let _ = major(&mut s).await;
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn databases_are_created_altered_and_dropped() {
    let Some(url) = url() else { return };
    let db = "dbine_op_db";
    let c = "dbine_op_in_db";
    let cleanup = async {
        drop_all(&url, Some(db), &[c], &[]).await;
        if let Ok(mut s) = connect(&cfg(&url, false), None).await {
            let _ = s.drop_database(db).await;
        }
    };
    cleanup.await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        let opts: std::collections::BTreeMap<String, String> = [
            ("database.max.collections", "10"),
            ("timezone", "America/Argentina/Buenos_Aires"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        s.create_database_with(db, &opts).await.unwrap();
        assert!(s.list_databases().await.unwrap().contains(&db.to_string()));
        let p = s.database_properties(db).await.unwrap();
        assert_eq!(
            p.values.get("database.max.collections").map(String::as_str),
            Some("10")
        );
        assert_eq!(
            p.values.get("timezone").map(String::as_str),
            Some("America/Argentina/Buenos_Aires")
        );
        // Set one, drop another, and one of the others.
        let changes: std::collections::BTreeMap<String, String> = [
            ("database.max.collections", ""),
            ("database.force.deny.writing", "false"),
            ("properties", r#"{"dbine.note": "x"}"#),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        s.alter_database(db, &changes).await.unwrap();
        let p = s.database_properties(db).await.unwrap();
        assert_eq!(p.values.get("database.max.collections"), None);
        assert_eq!(
            p.values
                .get("database.force.deny.writing")
                .map(String::as_str),
            Some("false")
        );
        assert!(p.values.get("properties").unwrap().contains("dbine.note"));
        let gone: std::collections::BTreeMap<String, String> = [(
            "properties".to_string(),
            r#"{"dbine.note": null}"#.to_string(),
        )]
        .into();
        s.alter_database(db, &gone).await.unwrap();
        let p = s.database_properties(db).await.unwrap();
        assert!(!p.values.get("properties").unwrap().contains("dbine.note"));
        // A database with a collection isn't dropped: Milvus says why.
        let mut in_db = connect(&cfg(&url, false), Some(db)).await.unwrap();
        seed_n(&mut in_db, c, 3).await;
        let e = s.drop_database(db).await.unwrap_err().to_string();
        assert!(!e.is_empty());
        drop_all(&url, Some(db), &[c], &[]).await;
        // Read-only connections change nothing.
        let mut ro = connect(&cfg(&url, true), None).await.unwrap();
        let e = ro.drop_database(db).await.unwrap_err().to_string();
        assert!(e.contains("solo lectura"), "{e}");
        s.drop_database(db).await.unwrap();
        assert!(!s.list_databases().await.unwrap().contains(&db.to_string()));
    };
    let cleanup = async {
        drop_all(&url, Some(db), &[c], &[]).await;
        if let Ok(mut s) = connect(&cfg(&url, false), None).await {
            let _ = s.drop_database(db).await;
        }
    };
    guarded(test, cleanup).await;
}
