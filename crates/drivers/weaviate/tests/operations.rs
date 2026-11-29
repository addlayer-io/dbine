//! The server's side against a real Weaviate: monitor, properties, the
//! function catalog, health checks, backups, index usage, permissions,
//! dependencies and what Weaviate doesn't have. Reads
//! `DBINE_TEST_WEAVIATE_URL`; `DBINE_TEST_WEAVIATE_METRICS_PORT` for the
//! Prometheus port (the server started with
//! `PROMETHEUS_MONITORING_ENABLED=true`); `DBINE_TEST_WEAVIATE_KEY_URL` for
//! the server with API keys and RBAC (see `integration.rs`); and
//! `DBINE_TEST_WEAVIATE_CONTAINER` (default `dbine-test-weaviate`), whose
//! backup folder the backup test empties of its own backups at the end:
//! Weaviate's API can't delete a finished backup. `DBINE_TEST_WEAVIATE_GRPC_PORT`
//! and `DBINE_TEST_WEAVIATE_KEY_GRPC_PORT` are the servers' gRPC ports,
//! which the driver reads through (without them it tries 50051, then
//! gRPC-Web on the REST port). The same suite runs against a server with
//! GraphQL off (`-e DISABLE_GRAPHQL=true`, as new Weaviate Cloud clusters
//! come): the GraphQL tests check what it answers instead.
//!
//! Every collection, alias, role, user and backup a test makes is named
//! `DbineOps*` / `dbine-ops-*` and is removed at the end, even when a check
//! fails; nothing else is touched.
//!
//! ```sh
//! docker run -d --name dbine-test-weaviate -p 127.0.0.1:25067:8080 -p 127.0.0.1:25068:50051 \
//!   -p 127.0.0.1:25075:2112 -e PROMETHEUS_MONITORING_ENABLED=true \
//!   -e AUTHENTICATION_ANONYMOUS_ACCESS_ENABLED=true -e DEFAULT_VECTORIZER_MODULE=none \
//!   -e PERSISTENCE_DATA_PATH=/var/lib/weaviate -e ENABLE_MODULES=backup-filesystem \
//!   -e BACKUP_FILESYSTEM_PATH=/tmp/backups -e CLUSTER_HOSTNAME=node1 \
//!   cr.weaviate.io/semitechnologies/weaviate:latest
//! DBINE_TEST_WEAVIATE_URL=http://127.0.0.1:25067 DBINE_TEST_WEAVIATE_GRPC_PORT=25068 \
//! DBINE_TEST_WEAVIATE_METRICS_PORT=25075 DBINE_TEST_WEAVIATE_KEY_URL=http://127.0.0.1:25074 \
//! DBINE_TEST_WEAVIATE_KEY_GRPC_PORT=25092 \
//!   cargo test -p dbine-driver-weaviate --test operations -- --ignored
//! ```
//!
//! Without GraphQL: `dbine-test-weaviate-nogql`, the first server's
//! settings plus `-e DISABLE_GRAPHQL=true`, on 25093 (REST), 25094 (gRPC)
//! and 25095 (metrics), with `DBINE_TEST_WEAVIATE_CONTAINER` naming it.

use dbine_driver::{ConnectionConfig, Error, QueryOutcome, Session};
use futures::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;

fn cfg(url: &str, key: Option<&str>, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "weaviate".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    if let Some(k) = key {
        c.options.insert("api_key".into(), k.into());
    }
    if let Some(p) = grpc_port(url) {
        c.options.insert("grpc_port".into(), p);
    }
    c
}

/// The gRPC port of the server at `url`, when the environment names it
/// (`DBINE_TEST_WEAVIATE_GRPC_PORT`, `DBINE_TEST_WEAVIATE_KEY_GRPC_PORT`):
/// without it the driver tries 50051 and then gRPC-Web on the REST port.
fn grpc_port(url: &str) -> Option<String> {
    let of = |u: &str, p: &str| {
        (std::env::var(u).ok().as_deref() == Some(url))
            .then(|| std::env::var(p).ok())
            .flatten()
    };
    of("DBINE_TEST_WEAVIATE_URL", "DBINE_TEST_WEAVIATE_GRPC_PORT").or_else(|| {
        of(
            "DBINE_TEST_WEAVIATE_KEY_URL",
            "DBINE_TEST_WEAVIATE_KEY_GRPC_PORT",
        )
    })
}

async fn connect_with(c: &ConnectionConfig) -> Box<dyn Session> {
    dbine_driver_weaviate::drivers()[0]
        .connect(c, None)
        .await
        .expect("connect")
}

async fn connect(url: &str) -> Box<dyn Session> {
    connect_with(&cfg(url, None, false)).await
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn url() -> Option<String> {
    let url = std::env::var("DBINE_TEST_WEAVIATE_URL").ok();
    if url.is_none() {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
    }
    url
}

/// Makes `name`: a text and an int property, one named cosine vector `v`
/// and `objects` objects.
async fn seed(s: &mut Box<dyn Session>, name: &str, objects: usize) {
    let body: Vec<String> = (0..objects)
        .map(|i| {
            format!(
                r#"{{"class":"{name}","id":"00000000-0000-0000-0000-{i:012}","properties":{{"title":"t{i}","n":{i}}},"vectors":{{"v":[{},{},0.5]}}}}"#,
                (i % 7) as f32 / 7.0,
                (i % 3) as f32 / 3.0
            )
        })
        .collect();
    run(
        s,
        &format!(
            r#"POST /v1/schema
{{"class":"{name}","properties":[{{"name":"title","dataType":["text"]}},{{"name":"n","dataType":["int"]}}],
 "vectorConfig":{{"v":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw","vectorIndexConfig":{{"distance":"cosine"}}}}}}}}

POST /v1/batch/objects
{{"objects":[{}]}}"#,
            body.join(",")
        ),
    )
    .await
    .expect("seed");
}

/// Drops the aliases and the collections a test made. Only `DbineOps*`.
async fn clean(url: &str, collections: &[&str], aliases: &[&str]) {
    let mut s = connect(url).await;
    for a in aliases {
        assert!(a.starts_with("DbineOps"), "not a test alias: {a}");
        let _ = run(&mut s, &format!("DELETE /v1/aliases/{a}")).await;
    }
    for c in collections {
        assert!(c.starts_with("DbineOps"), "not a test collection: {c}");
        let _ = run(&mut s, &format!("DELETE /v1/schema/{c}")).await;
    }
}

/// Runs `body` and cleans up after it, whether it passed or not.
async fn with_cleanup<F: Future<Output = ()>>(
    url: &str,
    collections: &[&str],
    aliases: &[&str],
    body: F,
) {
    clean(url, collections, aliases).await;
    let result = AssertUnwindSafe(body).catch_unwind().await;
    clean(url, collections, aliases).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_monitor_reads_the_nodes_the_cluster_and_prometheus() {
    let Some(url) = url() else { return };
    let c = "DbineOpsMonitor";
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c, 5).await;
        run(
            &mut s,
            &format!("SEARCH {{\"collection\": \"{c}\", \"limit\": 2}}"),
        )
        .await
        .expect("query");
        let snap = s.monitor().await.expect("monitor");
        let metric = |k: &str| snap.metrics.iter().find(|m| m.key == k);
        assert_eq!(metric("nodes_healthy").and_then(|m| m.value), Some(1.0));
        assert!(metric("shards").and_then(|m| m.value).unwrap() >= 1.0);
        let shards = snap.tables.iter().find(|t| t.key == "shards").unwrap();
        assert!(
            shards.rows.iter().any(|r| r[1] == serde_json::json!(c)),
            "{shards:?}"
        );
        assert!(snap.tables.iter().any(|t| t.key == "raft"));
        // No metrics port: the note says how to get the rest.
        assert!(metric("cpu").is_none());
        assert!(
            snap.notes
                .iter()
                .any(|n| n.contains("PROMETHEUS_MONITORING_ENABLED")),
            "{:?}",
            snap.notes
        );

        // With the port: memory, CPU, requests and queries.
        let Ok(port) = std::env::var("DBINE_TEST_WEAVIATE_METRICS_PORT") else {
            eprintln!("DBINE_TEST_WEAVIATE_METRICS_PORT not set; Prometheus not checked");
            return;
        };
        let mut c2 = cfg(&url, None, false);
        c2.options.insert("metrics_port".into(), port);
        let mut m = connect_with(&c2).await;
        let snap = m.monitor().await.expect("monitor with metrics");
        let metric = |k: &str| snap.metrics.iter().find(|m| m.key == k);
        assert!(
            metric("mem_resident").and_then(|m| m.value).unwrap() > 0.0,
            "{:?}",
            snap.notes
        );
        assert!(metric("cpu").and_then(|m| m.value).is_some());
        assert!(metric("requests").and_then(|m| m.value).unwrap() > 0.0);
        assert!(metric("queries").and_then(|m| m.value).unwrap() >= 1.0);
        assert!(snap.tables.iter().any(|t| t.key == "requests"));
        let q = snap.tables.iter().find(|t| t.key == "queries").unwrap();
        assert!(q.rows.iter().any(|r| r[0] == serde_json::json!(c)), "{q:?}");
        assert!(
            snap.notes.iter().all(|n| !n.contains("PROMETHEUS")),
            "{:?}",
            snap.notes
        );

        // A port nobody serves: a note, the rest of the snapshot all the same.
        let mut c3 = cfg(&url, None, false);
        c3.options.insert("metrics_port".into(), "1".into());
        let mut bad = connect_with(&c3).await;
        let snap = bad.monitor().await.expect("monitor without metrics");
        assert!(
            snap.notes[0].contains("http://127.0.0.1:1/metrics")
                || snap.notes[0].contains(":1/metrics"),
            "{:?}",
            snap.notes
        );
        assert!(snap.tables.iter().any(|t| t.key == "nodes"));
        // Not a port: refused when connecting.
        let mut c4 = cfg(&url, None, false);
        c4.options.insert("metrics_port".into(), "abc".into());
        let e = dbine_driver_weaviate::drivers()[0]
            .connect(&c4, None)
            .await
            .err()
            .expect("a bad port is refused");
        assert!(e.to_string().contains("abc"), "{e}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_properties_and_the_function_catalog() {
    let Some(url) = url() else { return };
    let mut s = connect(&url).await;
    let p = s.database_properties("default").await.expect("properties");
    let fact = |l: &str| {
        p.info
            .iter()
            .find(|i| i.label == l)
            .map(|i| i.value.clone())
    };
    assert!(fact("Versión").unwrap().starts_with("1."), "{p:?}");
    assert_eq!(
        fact("backup-filesystem").as_deref(),
        Some("backupsPath: /tmp/backups")
    );
    assert!(p.fields.is_empty());
    let e = s
        .alter_database("default", &Default::default())
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Unsupported(_)), "{e:?}");

    let f = s.function_catalog().await.expect("catalog");
    for n in [
        "Get",
        "nearVector",
        "hybrid",
        "ContainsAny",
        "backup-filesystem",
    ] {
        assert!(f.iter().any(|x| x.name == n), "{n}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn what_weaviate_doesnt_have_says_why() {
    let Some(url) = url() else { return };
    let mut s = connect(&url).await;
    let unsupported = |r: Result<(), Error>, what: &str| match r {
        Err(Error::Unsupported(m)) => assert!(m.contains("Weaviate"), "{what}: {m}"),
        other => panic!("{what}: {other:?}"),
    };
    unsupported(s.create_database("x").await, "create_database");
    unsupported(s.drop_database("x").await, "drop_database");
    unsupported(s.processes().await.map(|_| ()), "processes");
    unsupported(s.cancel_query("x").await, "cancel_query");
    unsupported(s.jobs().await.map(|_| ()), "jobs");
    unsupported(s.blocking().await.map(|_| ()), "blocking");
    unsupported(s.scheduler_info().await.map(|_| ()), "scheduler");
    unsupported(
        s.profiler_start(&Default::default()).await.map(|_| ()),
        "profiler",
    );
    unsupported(s.commit().await, "commit");
    unsupported(
        s.explain(
            "{ Get { X { a } } }",
            false,
            10,
            &mut QueryOutcome::default(),
        )
        .await,
        "explain",
    );
    assert!(s.set_autocommit(true).await.is_ok());
    assert!(s.transaction_state().await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_read_only_shard_is_found_and_its_fix_puts_it_back() {
    use dbine_driver::health::Severity;
    let Some(url) = url() else { return };
    let c = "DbineOpsHealth";
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c, 3).await;
        let checks = s.health_checks("default").await.expect("health");
        let one = |list: &[dbine_driver::health::HealthCheck], id: &str| {
            list.iter()
                .find(|x| x.id == id)
                .cloned()
                .unwrap_or_else(|| panic!("no {id}: {list:?}"))
        };
        assert_eq!(one(&checks, "ready").severity, Severity::Ok);
        assert_eq!(one(&checks, "nodes").severity, Severity::Ok);
        assert_eq!(one(&checks, "readonly_shards").severity, Severity::Ok);
        // The test server lets anyone in.
        assert_eq!(one(&checks, "anonymous").severity, Severity::Warning);

        // A shard goes read-only, as Weaviate does when its disk fills up.
        let shards = run(&mut s, &format!("GET /v1/schema/{c}/shards"))
            .await
            .expect("shards");
        let col = shards.results[0]
            .columns
            .iter()
            .position(|x| x.name == "name")
            .expect("name column");
        let shard = shards.results[0].rows[0][col].as_str().unwrap().to_string();
        run(
            &mut s,
            &format!("PUT /v1/schema/{c}/shards/{shard}\n{{\"status\": \"READONLY\"}}"),
        )
        .await
        .expect("readonly");
        let checks = s.health_checks("default").await.expect("health");
        let ro = one(&checks, "readonly_shards");
        assert_eq!(ro.severity, Severity::Critical, "{ro:?}");
        assert_eq!(ro.objects, [format!("{c}/{shard}")]);
        // Writes fail meanwhile.
        let e = run(
            &mut s,
            &format!("POST /v1/objects\n{{\"class\":\"{c}\",\"properties\":{{\"title\":\"x\"}}}}"),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().to_lowercase().contains("read"), "{e}");
        // The fix, as the app runs it.
        run(&mut s, ro.fix.as_deref().unwrap()).await.expect("fix");
        let checks = s.health_checks("default").await.expect("health");
        assert_eq!(one(&checks, "readonly_shards").severity, Severity::Ok);
        run(
            &mut s,
            &format!("POST /v1/objects\n{{\"class\":\"{c}\",\"properties\":{{\"title\":\"x\"}}}}"),
        )
        .await
        .expect("writes again");

        // A key over plain HTTP is a warning.
        if let Ok(key_url) = std::env::var("DBINE_TEST_WEAVIATE_KEY_URL") {
            let mut k = connect_with(&cfg(&key_url, Some("admin-key-123"), false)).await;
            let checks = k.health_checks("default").await.expect("health");
            assert_eq!(one(&checks, "plain_http").severity, Severity::Warning);
            assert!(checks.iter().all(|x| x.id != "anonymous"));
        }
    })
    .await;
}

/// Empties the test server's backup folder of this test's backups:
/// Weaviate's API can't delete a finished backup.
fn remove_backups(prefix: &str) {
    assert!(
        prefix.starts_with("dbine-ops-"),
        "not a test backup: {prefix}"
    );
    let container = std::env::var("DBINE_TEST_WEAVIATE_CONTAINER")
        .unwrap_or_else(|_| "dbine-test-weaviate".into());
    let _ = std::process::Command::new("docker")
        .args([
            "exec",
            &container,
            "sh",
            "-c",
            &format!("rm -rf /tmp/backups/{prefix}*"),
        ])
        .status();
}

/// The status of a backup as the history lists it, once it ends.
async fn backup_done(s: &mut Box<dyn Session>, id: &str) -> dbine_driver::BackupEntry {
    for _ in 0..150 {
        let list = s.backups(None).await.expect("backups");
        if let Some(e) = list.into_iter().find(|e| e.id == id) {
            if !matches!(
                e.status.as_deref(),
                Some("STARTED" | "TRANSFERRING" | "TRANSFERRED")
            ) {
                return e;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    panic!("backup {id} didn't end");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_collection_is_backed_up_restored_and_a_running_backup_cancelled() {
    use dbine_driver::BackupAction;
    let Some(url) = url() else { return };
    let c = "DbineOpsBackup";
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S%3f").to_string();
    let prefix = format!("dbine-ops-{stamp}");
    let (one, two) = (format!("{prefix}-a"), format!("{prefix}-b"));
    let driver = dbine_driver_weaviate::drivers().remove(0);
    let spec = driver.backup().expect("backups");
    assert!(spec.server_wide && spec.history && spec.restore && spec.delete);
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c, 5).await;
        let opts = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let backup = driver
            .backup_script(&BackupAction::Backup {
                database: None,
                options: opts(&[("id", &one), ("include", c)]),
            })
            .unwrap();
        run(&mut s, &backup).await.expect("backup");
        let e = backup_done(&mut s, &format!("filesystem/{one}")).await;
        assert_eq!(e.status.as_deref(), Some("SUCCESS"), "{e:?}");
        assert!(e.restorable && e.size.is_some());
        assert_eq!(e.location, Some(format!("/tmp/backups/{one}")));

        // Gone, then back from the backup with its objects.
        run(&mut s, &format!("DELETE /v1/schema/{c}"))
            .await
            .expect("drop");
        let restore = driver
            .backup_script(&BackupAction::Restore {
                source: e.id.clone(),
                database: Some("default".into()),
                options: opts(&[("include", c)]),
            })
            .unwrap();
        run(&mut s, &restore).await.expect("restore");
        let mut restored = false;
        for _ in 0..150 {
            let out = run(&mut s, &format!("GET /v1/backups/filesystem/{one}/restore"))
                .await
                .expect("restore status");
            let r = &out.results[0];
            let col = r.columns.iter().position(|x| x.name == "status").unwrap();
            match r.rows[0][col].as_str() {
                Some("SUCCESS") => {
                    restored = true;
                    break;
                }
                Some("FAILED") => panic!("restore failed: {:?}", r.rows),
                _ => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
            }
        }
        assert!(restored, "the restore didn't end");
        let out = run(
            &mut s,
            &format!("AGGREGATE {{\"collection\": \"{c}\", \"objectsCount\": true}}"),
        )
        .await
        .expect("count");
        assert_eq!(
            out.results[0].rows[0][0],
            serde_json::json!(5),
            "{:?}",
            out.results[0]
        );
        // Restoring over a collection that exists is the server's error.
        let mut out = QueryOutcome::default();
        let _ = s.execute(&restore, 100, &mut out).await;

        // A running backup is cancelled; one that already ended can't be.
        let backup = driver
            .backup_script(&BackupAction::Backup {
                database: None,
                // Only this test's collection: the others run in parallel.
                options: opts(&[("id", &two), ("include", c)]),
            })
            .unwrap();
        run(&mut s, &backup).await.expect("second backup");
        let cancel = driver
            .backup_script(&BackupAction::Delete {
                source: format!("filesystem/{two}"),
            })
            .unwrap();
        match run(&mut s, &cancel).await {
            Ok(_) => {
                let e = backup_done(&mut s, &format!("filesystem/{two}")).await;
                assert!(
                    matches!(e.status.as_deref(), Some("CANCELED" | "SUCCESS")),
                    "{e:?}"
                );
            }
            Err(e) => assert!(e.to_string().contains("already"), "{e}"),
        }
        let e = run(
            &mut s,
            &driver
                .backup_script(&BackupAction::Delete {
                    source: format!("filesystem/{one}"),
                })
                .unwrap(),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("already succeeded"), "{e}");
    })
    .await;
    remove_backups(&prefix);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn index_usage_is_the_structure_and_the_shards_state() {
    let Some(url) = url() else { return };
    let c = "DbineOpsIndexes";
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c, 4).await;
        let driver = dbine_driver_weaviate::drivers().remove(0);
        assert!(driver.supports_index_usage());
        let obj = dbine_driver::ObjectRef {
            kind: dbine_driver::kinds::COLLECTION.into(),
            schema: None,
            name: c.into(),
        };
        let r = s
            .index_usage(&obj)
            .await
            .expect("index usage")
            .expect("a report");
        let names: Vec<&str> = r.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "id",
                "title (indexFilterable)",
                "title (indexSearchable)",
                "n (indexFilterable)",
                "v"
            ],
            "{r:?}"
        );
        let v = r.indexes[4].vector.as_ref().unwrap();
        assert_eq!(
            (v.algorithm.as_deref(), v.metric.as_deref()),
            (Some("hnsw"), Some("cosine"))
        );
        assert!(v.params.contains_key("m"), "{v:?}");
        assert!(!r.stats_available);
        assert!(
            r.note
                .as_deref()
                .unwrap()
                .contains("objetos, índice vectorial READY."),
            "{:?}",
            r.note
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn rbac_roles_users_grants_and_what_each_key_may_do() {
    use dbine_driver::{Access, PrincipalKind, SecurityAction};
    let Some(url) = url() else { return };
    // Without RBAC: the reason, and nothing denied.
    let mut anon = connect(&url).await;
    match anon.principals().await {
        Err(Error::Unsupported(m)) => assert!(m.contains("RBAC"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        anon.permissions(None).await.unwrap(),
        dbine_driver::Permissions::default()
    );
    let Ok(key_url) = std::env::var("DBINE_TEST_WEAVIATE_KEY_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_KEY_URL not set; RBAC not checked");
        return;
    };
    let role = "dbine-ops-editors";
    let driver = dbine_driver_weaviate::drivers().remove(0);
    let script = |a: SecurityAction| driver.security_script(&a).expect("script");
    let mut admin = connect_with(&cfg(&key_url, Some("admin-key-123"), false)).await;
    let cleanup = |mut s: Box<dyn Session>| async move {
        let _ = run(
            &mut s,
            "POST /v1/authz/users/reader/revoke\n{\"roles\":[\"dbine-ops-editors\"],\"userType\":\"db\"}",
        )
        .await;
        let _ = run(&mut s, "DELETE /v1/authz/roles/dbine-ops-editors").await;
    };
    cleanup(connect_with(&cfg(&key_url, Some("admin-key-123"), false)).await).await;
    let result = AssertUnwindSafe(async {
        let p = admin.permissions(None).await.unwrap();
        assert_eq!(
            (p.backup, p.restore, p.manage_security),
            (Access::Allowed, Access::Allowed, Access::Allowed)
        );
        let list = admin.principals().await.expect("principals");
        let role_of = |n: &str| {
            list.iter()
                .find(|p| p.name == n && p.kind == PrincipalKind::Role)
        };
        assert!(role_of("root").unwrap().system && role_of("viewer").unwrap().system);
        let me = list
            .iter()
            .find(|p| p.name == "admin" && p.kind == PrincipalKind::User)
            .expect("the connection's own user");
        assert_eq!(me.member_of, ["root"]);
        assert!(!admin.privileges().await.unwrap().is_empty());

        // A role with a permission, given to reader.
        for a in [
            SecurityAction::CreateRole { name: role.into() },
            SecurityAction::Grant {
                privileges: vec!["read_data".into(), "read_collections".into()],
                object: Some(dbine_driver::ObjectRef {
                    kind: dbine_driver::kinds::COLLECTION.into(),
                    schema: None,
                    name: "DbineOpsPerm".into(),
                }),
                to: role.into(),
                grantable: false,
            },
            SecurityAction::AddMember {
                role: role.into(),
                member: "reader".into(),
            },
        ] {
            run(&mut admin, &script(a)).await.expect("security script");
        }
        let list = admin.principals().await.unwrap();
        let reader = list
            .iter()
            .find(|p| p.name == "reader" && p.kind == PrincipalKind::User)
            .expect("reader");
        assert!(reader.member_of.iter().any(|r| r == role), "{reader:?}");
        let g = admin.grants("reader").await.unwrap();
        assert!(
            g.iter().any(|x| x.privilege == "read_data"
                && x.object.as_deref() == Some("DbineOpsPerm")
                && x.via.as_deref() == Some(role)),
            "{g:?}"
        );
        let g = admin.grants(role).await.unwrap();
        assert_eq!(g.len(), 2, "{g:?}");
        // The reader may not back up, restore or manage security.
        let mut reader = connect_with(&cfg(&key_url, Some("read-key-456"), false)).await;
        let p = reader.permissions(None).await.unwrap();
        assert!(
            p.backup.is_denied() && p.restore.is_denied() && p.manage_security.is_denied(),
            "{p:?}"
        );

        // And back.
        for a in [
            SecurityAction::Revoke {
                privileges: vec!["read_data".into()],
                object: Some(dbine_driver::ObjectRef {
                    kind: dbine_driver::kinds::COLLECTION.into(),
                    schema: None,
                    name: "DbineOpsPerm".into(),
                }),
                from: role.into(),
            },
            SecurityAction::RemoveMember {
                role: role.into(),
                member: "reader".into(),
            },
        ] {
            run(&mut admin, &script(a)).await.expect("security script");
        }
        assert_eq!(admin.grants(role).await.unwrap().len(), 1);
        run(
            &mut admin,
            &script(SecurityAction::Drop {
                name: role.into(),
                kind: PrincipalKind::Role,
            }),
        )
        .await
        .expect("drop");
        assert!(admin
            .principals()
            .await
            .unwrap()
            .iter()
            .all(|p| p.name != role));
    })
    .catch_unwind()
    .await;
    cleanup(connect_with(&cfg(&key_url, Some("admin-key-123"), false)).await).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn aliases_references_dependencies_rename_and_the_jump_along_a_reference() {
    use dbine_driver::dependencies::LineageScope;
    use dbine_driver::{kinds, DependencyScan, DependencyTarget, FilterOp, ObjectRef, Relation};
    let Some(url) = url() else { return };
    let (author, book) = ("DbineOpsAuthor", "DbineOpsBook");
    let (live, current) = ("DbineOpsLive", "DbineOpsCurrent");
    const ANA: &str = "00000000-0000-0000-0000-00000000000a";
    const BO: &str = "00000000-0000-0000-0000-00000000000b";
    let obj = |kind: &str, name: &str| ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    };
    with_cleanup(&url, &[book, author], &[live, current], async {
        let mut s = connect(&url).await;
        run(
            &mut s,
            &format!(
                r#"POST /v1/schema
{{"class":"{author}","properties":[{{"name":"name","dataType":["text"]}}]}}

POST /v1/schema
{{"class":"{book}","properties":[{{"name":"title","dataType":["text"]}},{{"name":"by","dataType":["{author}"]}}]}}

POST /v1/batch/objects
{{"objects":[{{"class":"{author}","id":"{ANA}","properties":{{"name":"Ana"}}}},{{"class":"{author}","id":"{BO}","properties":{{"name":"Bo"}}}}]}}

POST /v1/batch/objects
{{"objects":[
 {{"class":"{book}","id":"00000000-0000-0000-0000-000000000001","properties":{{"title":"uno","by":[{{"beacon":"weaviate://localhost/{author}/{ANA}"}}]}}}},
 {{"class":"{book}","id":"00000000-0000-0000-0000-000000000002","properties":{{"title":"dos","by":[{{"beacon":"weaviate://localhost/{author}/{BO}"}}]}}}}]}}

POST /v1/aliases
{{"alias":"{live}","class":"{book}"}}"#
            ),
        )
        .await
        .expect("seed");

        // The alias in the tree, answering for its collection.
        let all = s.list_objects().await.unwrap();
        assert!(all.iter().any(|o| o.kind == "alias" && o.name == live), "{all:?}");
        let page = s
            .list_objects_page(&dbine_driver::ObjectQuery {
                kind: Some("alias".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(page.objects.iter().any(|o| o.name == live));
        let alias = obj("alias", live);
        let def = s.definition(&alias).await.unwrap().unwrap();
        assert!(def.starts_with("POST /v1/aliases") && def.contains(book), "{def}");
        let names = |c: Vec<dbine_driver::ColumnInfo>| c.into_iter().map(|x| x.name).collect::<Vec<_>>();
        assert_eq!(
            names(s.columns(&alias).await.unwrap()),
            names(s.columns(&obj(kinds::COLLECTION, book)).await.unwrap())
        );
        let q = s.browse_query(&alias, 10);
        let out = run(&mut s, &q).await.expect("browse the alias");
        assert_eq!(out.results[0].rows.len(), 2);

        // References are foreign keys to the target's id.
        let schema = s.database_schema().await.unwrap();
        let b = schema.iter().find(|t| t.name == book).unwrap();
        assert_eq!(b.foreign_keys.len(), 1);
        assert_eq!(
            (b.foreign_keys[0].columns[0].as_str(), b.foreign_keys[0].ref_table.as_str()),
            ("by", author)
        );
        let driver = dbine_driver_weaviate::drivers().remove(0);
        assert!(driver.capabilities().foreign_keys && driver.supports_dependencies());
        let scan = DependencyScan::new(driver.info(), driver.script_dialect(), true);

        // Dependencies, both ways, and the lineage.
        let target = |o: ObjectRef| DependencyTarget { object: o, column: None };
        let d = s.dependents(&target(obj(kinds::COLLECTION, author)), &scan).await.unwrap();
        assert!(d.items.iter().any(|x| x.name == book && x.relation == Relation::ForeignKey), "{d:?}");
        let d = s.dependents(&target(obj(kinds::COLLECTION, book)), &scan).await.unwrap();
        assert!(d.items.iter().any(|x| x.name == live && x.kind == "alias"), "{d:?}");
        let r = s.references(&target(obj(kinds::COLLECTION, book)), &scan).await.unwrap();
        assert!(r.items.iter().any(|x| x.name == author), "{r:?}");
        let r = s.references(&target(alias.clone()), &scan).await.unwrap();
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.items[0].name, book);
        let g = s.lineage_graph("default", &LineageScope::default(), &scan).await.unwrap();
        assert!(g.edges.iter().any(|e| e.from.name == author && e.to.name == book));
        assert!(g.edges.iter().any(|e| e.from.name == book && e.to.name == live));

        // The jump: from a book's reference to its author, and back.
        let browse_books = s.browse_query(&obj(kinds::COLLECTION, book), 10);
        let out = run(&mut s, &browse_books).await.unwrap();
        let r = &out.results[0];
        let by = r.columns.iter().position(|c| c.name == "by").unwrap();
        let title = r.columns.iter().position(|c| c.name == "title").unwrap();
        let uno = r.rows.iter().find(|row| row[title] == serde_json::json!("uno")).unwrap();
        let filter = |column: &str, v: serde_json::Value| dbine_driver::ColumnFilter {
            column: column.into(),
            op: FilterOp::Eq,
            values: vec![v],
            sql: None,
        };
        let to_author = driver
            .filtered_browse(
                &s.browse_query(&obj(kinds::COLLECTION, author), 10),
                &[filter("id", uno[by].clone())],
            )
            .unwrap();
        let out = run(&mut s, &to_author).await.unwrap();
        let rows = &out.results[0].rows;
        assert_eq!(rows.len(), 1, "{to_author}");
        let name = out.results[0].columns.iter().position(|c| c.name == "name").unwrap();
        assert_eq!(rows[0][name], serde_json::json!("Ana"));
        let back = driver
            .filtered_browse(&browse_books, &[filter("by", serde_json::json!(ANA))])
            .unwrap();
        let out = run(&mut s, &back).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1, "{back}");
        assert_eq!(out.results[0].rows[0][title], serde_json::json!("uno"));

        // Rename the alias: the new one first, then the old one goes.
        let spec = driver.rename_spec().unwrap();
        assert_eq!(spec.kinds, ["alias"]);
        let script = driver
            .rename_script(&dbine_driver::RenameRequest {
                target: dbine_driver::RenameTarget::Object {
                    object: alias.clone(),
                    parent: None,
                },
                new_name: current.into(),
                table: None,
                definition: Some(def),
            })
            .unwrap();
        for st in &script.statements {
            run(&mut s, st).await.expect("rename step");
        }
        let out = run(&mut s, "GET /v1/aliases").await.unwrap();
        let text = format!("{:?}", out.results[0].rows);
        assert!(text.contains(current) && !text.contains(live), "{text}");
        let e = driver
            .rename_script(&dbine_driver::RenameRequest {
                target: dbine_driver::RenameTarget::Object {
                    object: obj(kinds::COLLECTION, book),
                    parent: None,
                },
                new_name: "DbineOpsNovel".into(),
                table: None,
                definition: None,
            })
            .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)));
    })
    .await;
}

/// A GraphQL query to `url` (anonymous server), its `data`.
async fn graphql_data(url: &str, query: &str) -> serde_json::Value {
    let v: serde_json::Value = reqwest::Client::new()
        .post(format!("{url}/v1/graphql"))
        .json(&serde_json::json!({ "query": query }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["errors"].is_null(), "{v}");
    v["data"].clone()
}

/// The names of a type's fields (or of an input type's fields).
async fn type_fields(url: &str, ty: &str) -> std::collections::BTreeSet<String> {
    let d = graphql_data(
        url,
        &format!("{{ __type(name: \"{ty}\") {{ fields {{ name }} inputFields {{ name }} }} }}"),
    )
    .await;
    let t = &d["__type"];
    let list = if t["fields"].is_array() {
        &t["fields"]
    } else {
        &t["inputFields"]
    };
    list.as_array()
        .unwrap_or_else(|| panic!("{ty}: {d}"))
        .iter()
        .map(|f| f["name"].as_str().unwrap().to_string())
        .collect()
}

/// A field's arguments under `parent`: each name and its input type's
/// name (lists and non-nulls unwrapped).
async fn field_args(
    url: &str,
    parent: &str,
    field: &str,
) -> std::collections::BTreeMap<String, String> {
    let d = graphql_data(
        url,
        &format!("{{ __type(name: \"{parent}\") {{ fields {{ name args {{ name type {{ name ofType {{ name ofType {{ name ofType {{ name }} }} }} }} }} }} }} }}"),
    )
    .await;
    let f = d["__type"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == field)
        .unwrap_or_else(|| panic!("{parent}.{field}: {d}"))
        .clone();
    f["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let mut t = &a["type"];
            while t["name"].is_null() {
                t = &t["ofType"];
            }
            (
                a["name"].as_str().unwrap().to_string(),
                t["name"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn names(list: &[&str]) -> std::collections::BTreeSet<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// MCP runs a GraphQL read without approval only when every argument,
/// input key and `_additional` field it uses is on the app's lists
/// (`src-tauri/src/mcp/reads/graphql.rs`); the rest call a model module and
/// ask. These are every name the server offers for a collection with a
/// vectorizer, a multimodal vectorizer, a generative and a reranker module
/// and multi-tenancy (API-based modules are on by default). A name Weaviate
/// adds fails here: classify it there (listed only if it reads stored data
/// and calls no module) and add it here.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn graphql_names_are_the_ones_mcp_classifies() {
    let Some(url) = url() else { return };
    if !graphql_on(&url).await {
        eprintln!("the server has no GraphQL (DISABLE_GRAPHQL): nothing to classify");
        return;
    }
    let c = "DbineOpsGqlNames";
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        run(
            &mut s,
            &format!(
                r#"POST /v1/schema
{{"class":"{c}","multiTenancyConfig":{{"enabled":true}},
 "properties":[{{"name":"title","dataType":["text"]}},{{"name":"img","dataType":["blob"]}}],
 "vectorConfig":{{
   "text":{{"vectorizer":{{"text2vec-openai":{{"properties":["title"]}}}},"vectorIndexType":"hnsw"}},
   "media":{{"vectorizer":{{"multi2vec-google":{{"imageFields":["img"],"projectId":"p","location":"us-central1"}}}},"vectorIndexType":"hnsw"}},
   "own":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw"}}}},
 "moduleConfig":{{"generative-openai":{{}},"reranker-cohere":{{}}}}}}"#
            ),
        )
        .await
        .expect("the collection");
        // Listed in the app: read stored data, call nothing.
        let free_get = [
            "after",
            "autocut",
            "bm25",
            "group",
            "groupBy",
            "limit",
            "nearObject",
            "nearVector",
            "offset",
            "sort",
            "tenant",
            "where",
        ];
        let free_aggregate = [
            "groupBy",
            "limit",
            "nearObject",
            "nearVector",
            "objectLimit",
            "tenant",
            "where",
        ];
        // Not listed: they vectorize a text, an image… with a model.
        let modules = ["hybrid", "nearAudio", "nearImage", "nearText", "nearVideo"];
        let get = field_args(&url, "GetObjectsObj", c).await;
        let all: Vec<&str> = free_get.iter().chain(&modules).copied().collect();
        assert_eq!(get.keys().cloned().collect::<std::collections::BTreeSet<_>>(), names(&all));
        let aggregate = field_args(&url, "AggregateObjectsObj", c).await;
        let all: Vec<&str> = free_aggregate.iter().chain(&modules).copied().collect();
        assert_eq!(
            aggregate.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
            names(&all)
        );
        // The keys of the listed arguments' input objects: all of them on
        // the app's lists (`Shape`).
        let near_vector = [
            "certainty",
            "distance",
            "targetVectors",
            "targets",
            "vector",
            "vectorPerTarget",
        ];
        let near_object = [
            "beacon",
            "certainty",
            "distance",
            "id",
            "targetVectors",
            "targets",
        ];
        let filter = [
            "operands",
            "operator",
            "path",
            "valueBoolean",
            "valueDate",
            "valueGeoRange",
            "valueInt",
            "valueNumber",
            "valueString",
            "valueText",
        ];
        for (arg, keys) in [
            ("nearVector", &near_vector[..]),
            ("nearObject", &near_object[..]),
            ("where", &filter[..]),
            ("bm25", &["properties", "query", "searchOperator"][..]),
            ("sort", &["order", "path"][..]),
            ("groupBy", &["groups", "objectsPerGroup", "path"][..]),
            ("group", &["force", "type"][..]),
        ] {
            assert_eq!(type_fields(&url, &get[arg]).await, names(keys), "Get {arg}");
        }
        // Aggregate's take no `targets`.
        for (arg, keys) in [
            (
                "nearVector",
                &["certainty", "distance", "targetVectors", "vector", "vectorPerTarget"][..],
            ),
            (
                "nearObject",
                &["beacon", "certainty", "distance", "id", "targetVectors"][..],
            ),
            ("where", &filter[..]),
        ] {
            assert_eq!(
                type_fields(&url, &aggregate[arg]).await,
                names(keys),
                "Aggregate {arg}"
            );
        }
        // `_additional`: stored or from the search itself (`group` is
        // groupBy's), and what modules compute.
        let additional = type_fields(&url, &format!("{c}Additional")).await;
        let free = [
            "certainty",
            "creationTimeUnix",
            "distance",
            "explainScore",
            "group",
            "id",
            "lastUpdateTimeUnix",
            "score",
            "vector",
            "vectors",
        ];
        let computed = [
            "classification",
            "featureProjection",
            "generate",
            "queryProfile",
            "rerank",
        ];
        let all: Vec<&str> = free.iter().chain(&computed).copied().collect();
        assert_eq!(additional, names(&all));
    })
    .await;
}

/// `__schema`'s mutation and subscription types, as the server answers.
async fn root_types(url: &str, key: Option<&str>) -> serde_json::Value {
    let mut rb = reqwest::Client::new()
        .post(format!("{url}/v1/graphql"))
        .json(&serde_json::json!({
            "query": "{ __schema { queryType { name } mutationType { name } subscriptionType { name } } }"
        }));
    if let Some(k) = key {
        rb = rb.bearer_auth(k);
    }
    let v: serde_json::Value = rb.send().await.unwrap().json().await.unwrap();
    v["data"]["__schema"].clone()
}

/// Whether the server at `url` has its GraphQL API (`DISABLE_GRAPHQL`
/// off): without it, it answers 422 "graphql api is disabled".
async fn graphql_on(url: &str) -> bool {
    let body = reqwest::Client::new()
        .post(format!("{url}/v1/graphql"))
        .json(&serde_json::json!({"query": "{ __typename }"}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // (A server with no collection yet has no GraphQL schema: another error.)
    !body.contains("graphql api is disabled")
}

/// The fields of `message` in a `.proto` file's text.
fn proto_fields(proto: &str, message: &str) -> std::collections::BTreeSet<String> {
    let start = proto
        .find(&format!("message {message} {{"))
        .unwrap_or_else(|| panic!("no {message} in the .proto"));
    let mut depth = 0;
    let mut out = std::collections::BTreeSet::new();
    for line in proto[start..].lines() {
        let line = line.split("//").next().unwrap_or_default().trim();
        if depth == 1 && !line.starts_with("message") && !line.starts_with("enum") {
            // `[optional|repeated] <type> <name> = <number> …;`
            if let Some((left, _)) = line.split_once('=') {
                if let Some(name) = left.split_whitespace().last() {
                    if line.ends_with(';') || line.contains(';') {
                        out.insert(name.to_string());
                    }
                }
            }
        }
        depth += line.matches('{').count() as i32;
        depth -= line.matches('}').count() as i32;
        if depth == 0 && line.contains('}') {
            break;
        }
    }
    out
}

/// MCP runs a `SEARCH` without approval only when every field of its
/// `SearchRequest` is on the app's list (`src-tauri/src/mcp/reads/graphql.rs`,
/// `SEARCH_FREE`, and the driver's own in `readonly.rs`); the rest call a
/// model or nobody reviewed them, and ask. These are every field of the
/// `SearchRequest` the server's version serves (its `.proto` at its release
/// tag, as Weaviate has no gRPC reflection): one Weaviate adds fails here
/// until it is classified there and here.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn search_fields_are_the_ones_mcp_classifies() {
    let Some(url) = url() else { return };
    let meta: serde_json::Value = reqwest::Client::new()
        .get(format!("{url}/v1/meta"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let version = meta["version"].as_str().unwrap().to_string();
    let proto = reqwest::Client::new()
        .get(format!(
            "https://raw.githubusercontent.com/weaviate/weaviate/v{version}/grpc/proto/v1/search_get.proto"
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let free = [
        "after",
        "autocut",
        "bm25_search",
        "collection",
        "consistency_level",
        "filters",
        "group_by",
        "limit",
        "metadata",
        "near_object",
        "near_vector",
        "offset",
        "properties",
        "sort_by",
        "tenant",
        "uses_123_api",
        "uses_125_api",
        "uses_127_api",
    ];
    let asks = [
        "boost",
        "generative",
        "hybrid_search",
        "near_audio",
        "near_depth",
        "near_image",
        "near_imu",
        "near_text",
        "near_thermal",
        "near_video",
        "rerank",
    ];
    let all: Vec<&str> = free.iter().chain(&asks).copied().collect();
    assert_eq!(
        proto_fields(&proto, "SearchRequest"),
        names(&all),
        "Weaviate {version}'s SearchRequest"
    );
    // The messages under the free fields hold no model's search: their
    // fields are these.
    for (message, fields) in [
        (
            "NearVector",
            &[
                "certainty",
                "distance",
                "selection",
                "target_vectors",
                "targets",
                "vector",
                "vector_bytes",
                "vector_for_targets",
                "vector_per_target",
                "vectors",
            ][..],
        ),
        (
            "NearObject",
            &[
                "certainty",
                "distance",
                "id",
                "selection",
                "target_vectors",
                "targets",
            ][..],
        ),
        ("BM25", &["properties", "query", "search_operator"][..]),
    ] {
        let base = reqwest::Client::new()
            .get(format!(
                "https://raw.githubusercontent.com/weaviate/weaviate/v{version}/grpc/proto/v1/base_search.proto"
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(proto_fields(&base, message), names(fields), "{message}");
    }
    assert_eq!(
        proto_fields(&proto, "GroupBy"),
        names(&["number_of_groups", "objects_per_group", "path"])
    );
    assert_eq!(
        proto_fields(&proto, "SortBy"),
        names(&["ascending", "path"])
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn reads_are_enforced_by_the_server_and_rest_needs_approval() {
    let Some(url) = url() else { return };
    let c = "DbineOpsReadOnly";
    let gql = graphql_on(&url).await;
    // On the server with keys and RBAC too, with a collection of its own
    // (without one, Weaviate has no GraphQL schema at all).
    if let Some(key_url) = std::env::var("DBINE_TEST_WEAVIATE_KEY_URL")
        .ok()
        .filter(|_| gql)
    {
        let mut k = connect_with(&cfg(&key_url, Some("admin-key-123"), false)).await;
        let _ = run(&mut k, &format!("DELETE /v1/schema/{c}")).await;
        seed(&mut k, c, 1).await;
        let types = root_types(&key_url, Some("admin-key-123")).await;
        let _ = run(&mut k, &format!("DELETE /v1/schema/{c}")).await;
        assert_eq!(types["queryType"]["name"], "WeaviateObj", "{types}");
        assert!(
            types["mutationType"].is_null() && types["subscriptionType"].is_null(),
            "{types}"
        );
    }
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c, 3).await;
        // The reads MCP runs without approval (the app's
        // `mcp::reads::graphql`): a SEARCH sent to gRPC's Search, which has
        // no way to write: a similarity search over a given vector with a
        // filter, keyword search, groups.
        let mut out = QueryOutcome::default();
        s.run_read_only(
            &format!(
                "SEARCH\n{{\"collection\": \"{c}\", \"limit\": 5, \"nearVector\": {{\"vector\": [1, 0, 0.5], \"targets\": {{\"targetVectors\": [\"v\"]}}}},\n \"filters\": {{\"operator\": \"OPERATOR_GREATER_THAN\", \"target\": {{\"property\": \"n\"}}, \"valueInt\": 0}}, \"metadata\": {{\"distance\": true}}}}"
            ),
            100,
            &mut out,
        )
        .await
        .expect("a similarity search");
        assert_eq!(out.results[0].rows.len(), 2);
        let mut out = QueryOutcome::default();
        s.run_read_only(
            &format!("SEARCH {{\"collection\": \"{c}\", \"bm25Search\": {{\"query\": \"t1\"}}, \"groupBy\": {{\"path\": [\"n\"], \"numberOfGroups\": 1, \"objectsPerGroup\": 1}}}}"),
            100,
            &mut out,
        )
        .await
        .expect("keyword search, grouped");
        // One that would call a model, an aggregate, lines around the
        // search: approved first.
        for text in [
            format!("SEARCH {{\"collection\": \"{c}\", \"nearText\": {{\"query\": [\"x\"]}}}}"),
            format!("SEARCH {{\"collection\": \"{c}\", \"hybridSearch\": {{\"query\": \"x\"}}}}"),
            format!("AGGREGATE {{\"collection\": \"{c}\", \"objectsCount\": true}}"),
            format!("# the books\nSEARCH {{\"collection\": \"{c}\"}}"),
        ] {
            let e = s
                .run_read_only(&text, 100, &mut QueryOutcome::default())
                .await
                .unwrap_err();
            assert!(matches!(e, Error::Unsupported(_)), "{text}: {e:?}");
        }
        if gql {
            // The proof the GraphQL path rests on: Weaviate's GraphQL has
            // queries only.
            let types = root_types(&url, None).await;
            assert_eq!(types["queryType"]["name"], "WeaviateObj", "{types}");
            assert!(types["mutationType"].is_null(), "{types}");
            assert!(types["subscriptionType"].is_null(), "{types}");
            let mut out = QueryOutcome::default();
            s.run_read_only(&format!("{{ Get {{ {c} {{ title n }} }} }}"), 100, &mut out)
                .await
                .expect("a GraphQL read");
            assert_eq!(out.results[0].rows.len(), 3);
            let mut out = QueryOutcome::default();
            s.run_read_only(
                &format!(
                    "{{ Get {{ {c}(nearVector: {{vector: [1, 0, 0.5], targetVectors: [\"v\"]}}, where: {{path: [\"n\"], operator: GreaterThan, valueInt: 0}}, limit: 5) {{ title n _additional {{ id distance }} }} }} }}"
                ),
                100,
                &mut out,
            )
            .await
            .expect("a similarity search");
            assert_eq!(out.results[0].rows.len(), 2);
            let mut out = QueryOutcome::default();
            s.run_read_only(
                &format!(
                    "query Near {{\n  # objects near a vector\n  Aggregate {{ {c}(nearVector: {{vector: [1, 0, 0.5], targetVectors: [\"v\"]}}, objectLimit: 2) {{ meta {{ count }} }} }}\n}}"
                ),
                100,
                &mut out,
            )
            .await
            .expect("an aggregate over a similarity search");
            assert_eq!(out.results[0].rows[0][0], serde_json::json!(2));
            // A mutation is the server's error: it has none.
            let e = s
                .run_read_only(
                    "mutation { Delete { X } }",
                    100,
                    &mut QueryOutcome::default(),
                )
                .await
                .unwrap_err();
            assert!(e.to_string().to_lowercase().contains("mutation"), "{e}");
        } else {
            // Without GraphQL its read fails, saying what to write.
            let e = s
                .run_read_only(&format!("{{ Get {{ {c} {{ title }} }} }}"), 100, &mut QueryOutcome::default())
                .await
                .unwrap_err();
            assert!(e.to_string().contains("SEARCH {"), "{e}");
        }
        // The server gets the text the app checked, or nothing: a comment
        // line around the query (which the console leaves out of it) is
        // approved first.
        let e = s
            .run_read_only(
                &format!("# the books\n{{ Get {{ {c} {{ title }} }} }}"),
                100,
                &mut QueryOutcome::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        // REST, writes and reads alike, goes through approval.
        for rest in [
            format!("DELETE /v1/schema/{c}"),
            "GET /v1/schema".to_string(),
            format!("POST /v1/graphql\n{{\"query\": \"{{ Get {{ {c} {{ title }} }} }}\"}}"),
            format!("POST /v1/search/{c}/near-vector\n{{\"vector\": [1, 0, 0.5], \"limit\": 1}}"),
        ] {
            let e = s
                .run_read_only(&rest, 100, &mut QueryOutcome::default())
                .await
                .unwrap_err();
            assert!(matches!(e, Error::Unsupported(_)), "{rest}: {e:?}");
        }
        // Nothing was written: the collection is whole.
        let out = run(
            &mut s,
            &format!("AGGREGATE {{\"collection\": \"{c}\", \"objectsCount\": true}}"),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows[0][0], serde_json::json!(3));
    })
    .await;
}
