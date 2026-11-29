//! The server's side against Pinecone Local, Pinecone's emulator: monitor,
//! health checks, processes, jobs, backups, dependencies, the namespaces as
//! databases and their properties, the catalog and what Pinecone has not.
//! Reads `DBINE_TEST_PINECONE_URL`. The emulator speaks no backups,
//! schedules, imports, collections nor the namespaces API (API 2025-10),
//! so here those answer what a server without them answers; their requests
//! are checked against Pinecone's spec in tests/spec.rs. Each test makes
//! its own `dbine-it-ops-*` index (one at a time: the emulator holds three)
//! and deletes it at the end, even when a check fails.
//!
//! ```sh
//! docker run -d --name dbine-test-pinecone --platform linux/amd64 \
//!   -e PORT=25076 -e PINECONE_HOST=127.0.0.1 \
//!   -p 127.0.0.1:25076-25079:25076-25079 ghcr.io/pinecone-io/pinecone-local:latest
//! DBINE_TEST_PINECONE_URL=http://127.0.0.1:25076 \
//!   cargo test -p dbine-driver-pinecone --test operations -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, Error, ObjectRef, QueryOutcome, Session};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "pinecone".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    c.options.insert("api_key".into(), "test-key".into());
    c
}

async fn connect(url: &str, read_only: bool, ns: Option<&str>) -> Box<dyn Session> {
    dbine_driver_pinecone::drivers()[0]
        .connect(&cfg(url, read_only), ns)
        .await
        .expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn url() -> Option<String> {
    let u = std::env::var("DBINE_TEST_PINECONE_URL").ok();
    if u.is_none() {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
    }
    u
}

/// A dense index with records in the default namespace and in `en`.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /indexes
{{"name":"{name}","dimension":3,"metric":"cosine","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}}}}

POST /indexes/{name}/vectors/upsert
{{"vectors":[{{"id":"a","values":[1,0,0],"metadata":{{"genre":"drama"}}}},{{"id":"b","values":[0,1,0]}}]}}

POST /indexes/{name}/vectors/upsert
{{"namespace":"en","vectors":[{{"id":"e1","values":[0.5,0.5,0]}},{{"id":"e2","values":[0,0.5,0.5]}},{{"id":"e3","values":[0,0,1]}}]}}"#
        ),
    )
    .await
    .expect("seed");
}

/// Runs `body` with index `name` made, and deletes it after, whatever happens.
async fn with_index<F>(url: &str, name: &str, body: F)
where
    F: FnOnce(Box<dyn Session>) -> futures::future::BoxFuture<'static, ()>,
{
    let mut s = connect(url, false, None).await;
    let _ = run(&mut s, &format!("DELETE /indexes/{name}")).await;
    seed(&mut s, name).await;
    let result = AssertUnwindSafe(body(s)).catch_unwind().await;
    let mut s = connect(url, false, None).await;
    let _ = run(&mut s, &format!("DELETE /indexes/{name}")).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn index(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_monitor_the_health_checks_and_the_processes() {
    let Some(url) = url() else { return };
    let _one = LOCK.lock().await;
    let name = "dbine-it-ops-monitor";
    with_index(&url, name, move |mut s| {
        async move {
            let m = s.monitor().await.unwrap();
            let metric = |k: &str| m.metrics.iter().find(|x| x.key == k).and_then(|x| x.value);
            assert!(metric("indexes").unwrap() >= 1.0);
            assert!(metric("records").unwrap() >= 5.0);
            let ns = m.tables.iter().find(|t| t.key == "namespaces").unwrap();
            let mine: Vec<(String, u64)> = ns
                .rows
                .iter()
                .filter(|r| r[0] == serde_json::json!(name))
                .map(|r| (r[1].as_str().unwrap().to_string(), r[2].as_u64().unwrap()))
                .collect();
            assert_eq!(
                mine,
                [("__default__".to_string(), 2), ("en".to_string(), 3)]
            );
            assert!(m.notes.iter().any(|n| n.contains("ID del proyecto")));

            let checks = s.health_checks("__default__").await.unwrap();
            let dp = checks
                .iter()
                .find(|c| c.id == "deletion_protection")
                .unwrap();
            assert!(dp.objects.iter().any(|o| o == name), "{dp:?}");
            assert!(dp
                .fix
                .as_deref()
                .unwrap()
                .contains(&format!("PATCH /indexes/{name}")));
            // Pinecone Local, on this machine, isn't a TLS problem.
            assert!(!checks.iter().any(|c| c.id == "plain_http"));
            // The emulator lists no backups: nothing said about them.
            assert!(!checks.iter().any(|c| c.id == "no_backup"));
            // The fix runs: the index is protected, and the check says so.
            run(&mut s, dp.fix.as_deref().unwrap()).await.unwrap();
            let checks = s.health_checks("__default__").await.unwrap();
            assert!(!checks
                .iter()
                .any(|c| c.id == "deletion_protection" && c.objects.iter().any(|o| o == name)));
            run(
                &mut s,
                &format!("PATCH /indexes/{name}\n{{\"deletion_protection\":\"disabled\"}}"),
            )
            .await
            .unwrap();

            // No imports, restores or indexes in the making.
            let p = s.processes().await.unwrap();
            assert!(p.iter().all(|p| !p.id.contains(name)), "{p:?}");
            let e = s.cancel_query(&format!("index:{name}")).await.unwrap_err();
            assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        }
        .boxed()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn namespaces_are_databases_with_their_properties() {
    let Some(url) = url() else { return };
    let _one = LOCK.lock().await;
    let name = "dbine-it-ops-ns";
    let u = url.clone();
    with_index(&url, name, move |mut s| {
        async move {
            let dbs = s.list_databases().await.unwrap();
            assert!(dbs.iter().any(|d| d == "en") && dbs[0] == "__default__");
            let p = s.database_properties("en").await.unwrap();
            assert!(
                p.info
                    .iter()
                    .any(|i| i.group == format!("Índice «{name}»") && i.value == "3"),
                "{:?}",
                p.info
            );
            assert!(matches!(
                s.alter_database("en", &Default::default()).await,
                Err(Error::Unsupported(_))
            ));
            // The emulator has no namespaces API: an empty one can't be made.
            let e = s.create_database("fr").await.unwrap_err();
            assert!(
                matches!(e, Error::Unsupported(ref m) if m.contains("primer registro")),
                "{e:?}"
            );
            // Read-only refuses; the default one isn't dropped.
            let mut ro = connect(&u, true, None).await;
            assert!(ro.drop_database("en").await.is_err());
            assert!(s.drop_database("__default__").await.is_err());
            // Dropping deletes its records (the emulator's way: it has no
            // DELETE /namespaces). Pinecone drops an emptied serverless
            // namespace; the emulator keeps it listed, empty.
            s.drop_database("en").await.unwrap();
            let mut empty = false;
            for _ in 0..20 {
                let out = run(
                    &mut s,
                    &format!("POST /indexes/{name}/describe_index_stats\n{{}}"),
                )
                .await
                .unwrap();
                let en = out.results[0]
                    .rows
                    .iter()
                    .find(|r| r[0] == serde_json::json!("en"))
                    .map(|r| r[1].as_u64().unwrap_or(0));
                if en.unwrap_or(0) == 0 {
                    empty = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            assert!(empty, "en still has records");
            // The default namespace's records are still there.
            let out = run(&mut s, &format!("GET /indexes/{name}/vectors/fetch?ids=a"))
                .await
                .unwrap();
            assert_eq!(out.results[0].rows.len(), 1);
        }
        .boxed()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn jobs_backups_and_dependencies_on_a_server_without_them() {
    let Some(url) = url() else { return };
    let _one = LOCK.lock().await;
    let name = "dbine-it-ops-jobs";
    with_index(&url, name, move |mut s| {
        async move {
            let jobs = s.jobs().await.unwrap();
            assert!(jobs.jobs.is_empty());
            assert_eq!(jobs.notes.len(), 3, "{:?}", jobs.notes);
            let e = s.backups(None).await.unwrap_err();
            assert!(
                matches!(e, Error::Unsupported(ref m) if m.contains("Pinecone Local")),
                "{e:?}"
            );
            let driver = dbine_driver_pinecone::drivers().remove(0);
            let scan =
                dbine_driver::DependencyScan::new(driver.info(), driver.script_dialect(), false);
            let target = dbine_driver::DependencyTarget {
                object: index(name),
                column: None,
            };
            let r = s.references(&target, &scan).await.unwrap();
            assert!(r.items.is_empty() && r.external.is_empty() && r.note.is_some());
            let r = s.dependents(&target, &scan).await.unwrap();
            assert!(r.items.is_empty() && r.external_users.is_empty());
            let g = s
                .lineage_graph("__default__", &Default::default(), &scan)
                .await
                .unwrap();
            assert!(g.objects.iter().any(|o| o.name == name));
            assert!(g.edges.is_empty() && !g.notes.is_empty());
            let r = s
                .job_dependents("__default__", &target, &scan)
                .await
                .unwrap();
            assert!(r.jobs.is_empty() && !r.job_notes.is_empty());
        }
        .boxed()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_catalog_and_what_pinecone_has_not() {
    let Some(url) = url() else { return };
    let _one = LOCK.lock().await;
    let mut s = connect(&url, false, None).await;
    let catalog = s.function_catalog().await.unwrap();
    assert!(catalog.iter().any(|f| f.name == "$in"));
    let mut out = QueryOutcome::default();
    let refused = [
        s.index_usage(&index("x")).await.map(|_| ()).unwrap_err(),
        s.permissions(None).await.map(|_| ()).unwrap_err(),
        s.principals().await.map(|_| ()).unwrap_err(),
        s.profiler_start(&Default::default())
            .await
            .map(|_| ())
            .unwrap_err(),
        s.explain("GET /indexes", false, 10, &mut out)
            .await
            .unwrap_err(),
        s.run_read_only("GET /indexes", 10, &mut out)
            .await
            .unwrap_err(),
        s.blocking().await.map(|_| ()).unwrap_err(),
        s.kill_session("1").await.unwrap_err(),
        s.scheduler_info().await.map(|_| ()).unwrap_err(),
    ];
    for e in refused {
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.starts_with("Pinecone")),
            "{e:?}"
        );
    }
}
