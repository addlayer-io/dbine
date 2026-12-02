//! The server's side against a real `ahnlich-db`: the monitor, the
//! processes (its clients), the health checks, index usage, the
//! properties, the function catalog, and what Ahnlich doesn't have (each
//! with its reason). Reads `DBINE_TEST_AHNLICH_URL` (a server without
//! authentication). Every store a test makes is named `dbine_ops_*` and is
//! dropped at the end, even when a check fails; nothing else is touched.
//!
//! ```sh
//! docker run -d --name dbine-test-ahnlich --platform linux/amd64 \
//!   -p 127.0.0.1:25080:1369 ghcr.io/deven96/ahnlich-db:latest \
//!   "ahnlich-db run --host 0.0.0.0 --port 1369"
//! DBINE_TEST_AHNLICH_URL=127.0.0.1:25080 \
//!   cargo test -p dbine-driver-ahnlich --test operations -- --ignored
//! ```

use dbine_driver::health::Severity;
use dbine_driver::{
    kinds, ConnectionConfig, Error, FunctionKind, ObjectRef, QueryOutcome, Session,
};
use futures::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant};

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich".into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

async fn connect(url: &str) -> Box<dyn Session> {
    dbine_driver_ahnlich::drivers()[0]
        .connect(&cfg(url), None)
        .await
        .expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn store(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: Some("public".into()),
        name: name.into(),
    }
}

/// Makes `name`: dimension 2, a predicate on `city`, `entries` entries.
async fn seed(s: &mut Box<dyn Session>, name: &str, entries: usize, indexes: &str) {
    run(
        s,
        &format!("CREATESTORE {name} DIMENSION 2 PREDICATES (city){indexes}"),
    )
    .await
    .expect("create");
    let mut last = String::new();
    for chunk in (0..entries).collect::<Vec<_>>().chunks(5_000) {
        let rows: Vec<String> = chunk
            .iter()
            .map(|i| {
                format!(
                    "([{}, {}], {{city: {}}})",
                    *i as f32 / 7.0,
                    (*i % 13) as f32,
                    ["a", "b", "c"][i % 3]
                )
            })
            .collect();
        last = format!("SET ({}) IN {name}", rows.join(", "));
        run(s, &last).await.expect("set");
    }
    counted(s, name, entries, &last).await;
}

/// Waits until the server counts `entries` in `name`. Ahnlich recounts a
/// written store in the background (every 60 ms, its
/// `--size-calculation-interval`) and LISTSTORES and GETSTORE answer with
/// the last count: while a recount runs, a store just written shows the
/// count from before it (seen: 80,000 of 100,000, for about 10 ms). The
/// tests check that count (the monitor's, a store big enough for the
/// health check), so it must hold every entry, and still a recount later:
/// one that began before the last SET can store its short count after a
/// read had the right one, and then only another write has the server
/// count again, so `last` (the last SET) is written again, unchanged.
async fn counted(s: &mut Box<dyn Session>, name: &str, entries: usize, last: &str) {
    let until = Instant::now() + Duration::from_secs(10);
    let mut right = 0;
    loop {
        let out = run(s, &format!("GETSTORE {name}")).await.expect("getstore");
        let len = out.results[0].rows[0][1].clone();
        if len == serde_json::json!(entries) {
            right += 1;
            if right == 2 {
                return;
            }
        } else {
            eprintln!("{name}: the server counts {len} entries, not {entries} yet");
            assert!(
                Instant::now() < until,
                "{name}: the server still counts {len} entries, not {entries}"
            );
            if right > 0 {
                run(s, last).await.expect("set again");
            }
            right = 0;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn with_cleanup<F: Future<Output = ()>>(url: &str, stores: &[&str], f: F) {
    let clean = || async {
        let mut s = connect(url).await;
        for n in stores {
            let _ = run(&mut s, &format!("DROPSTORE {n} IF EXISTS")).await;
        }
    };
    clean().await;
    let r = AssertUnwindSafe(f).catch_unwind().await;
    clean().await;
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
}

fn url() -> Option<String> {
    let u = std::env::var("DBINE_TEST_AHNLICH_URL").ok();
    if u.is_none() {
        eprintln!("DBINE_TEST_AHNLICH_URL not set; skipping");
    }
    u
}

fn unsupported<T: std::fmt::Debug>(r: Result<T, Error>, says: &str) {
    match r {
        Err(Error::Unsupported(m)) => assert!(m.contains(says), "{m}"),
        other => panic!("expected Unsupported ({says}): {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_monitor_and_the_processes() {
    let Some(url) = url() else { return };
    let name = "dbine_ops_monitor";
    with_cleanup(&url, &[name], async {
        let mut s = connect(&url).await;
        seed(&mut s, name, 30, "").await;
        // A second client, so the list has someone else.
        let _other = connect(&url).await;
        let m = s.monitor().await.unwrap();
        let metric = |k: &str| {
            m.metrics
                .iter()
                .find(|x| x.key == k)
                .unwrap_or_else(|| panic!("no metric {k}: {:?}", m.metrics))
        };
        let used = metric("mem_used");
        assert!(used.value.unwrap() > 0.0 && used.max.unwrap() > used.value.unwrap());
        assert!(metric("clients").value.unwrap() >= 2.0);
        assert!(metric("entries").value.unwrap() >= 30.0);
        assert!(metric("stores").value.unwrap() >= 1.0);
        assert!(metric("store_bytes").value.unwrap() > 0.0);
        let table = |k: &str| {
            m.tables
                .iter()
                .find(|t| t.key == k)
                .unwrap_or_else(|| panic!("no table {k}"))
        };
        let stores = table("stores");
        let row = stores
            .rows
            .iter()
            .find(|r| r[1] == serde_json::json!(name))
            .expect("the store");
        assert_eq!(row[0], serde_json::json!("public"));
        assert_eq!(row[2], serde_json::json!(30));
        assert!(table("clients").rows.len() >= 2);
        // A standalone server: one node, the leader.
        let nodes = table("cluster");
        assert_eq!(nodes.rows.len(), 1, "{:?}", nodes.rows);
        assert_eq!(nodes.rows[0][2], serde_json::json!("líder"));
        assert!(m.info.iter().any(|(l, v)| l == "Versión" && !v.is_empty()));
        assert!(m.notes.iter().any(|n| n.contains("CPU")), "{:?}", m.notes);

        // The processes are the connected clients, each with since when.
        let p = s.processes().await.unwrap();
        assert!(p.len() >= 2, "{p:?}");
        assert!(p.iter().all(|x| x.host.is_some() && !x.system));
        assert!(p.iter().any(|x| x.elapsed_ms.is_some()), "{p:?}");
        unsupported(s.cancel_query(&p[0].id).await, "desconectar");
        unsupported(s.kill_session(&p[0].id).await, "desconectar");
        unsupported(s.blocking().await, "bloqueos");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_health_checks_and_their_fix() {
    let Some(url) = url() else { return };
    let big = "dbine_ops_big";
    with_cleanup(&url, &[big], async {
        let mut s = connect(&url).await;
        let checks = s.health_checks("default").await.unwrap();
        let check = |checks: &[dbine_driver::health::HealthCheck], id: &str| {
            checks
                .iter()
                .find(|c| c.id == id)
                .cloned()
                .unwrap_or_else(|| panic!("no check {id}: {checks:?}"))
        };
        assert_eq!(check(&checks, "ping").severity, Severity::Ok);
        let memory = check(&checks, "memory");
        assert_eq!(memory.severity, Severity::Ok, "{memory:?}");
        assert!(memory.title.contains('%'), "{}", memory.title);
        // No user: the server asks for none.
        assert_eq!(check(&checks, "auth").severity, Severity::Warning);

        // A big store searched without an index: the fix makes one.
        seed(&mut s, big, 100_000, "").await;
        let checks = s.health_checks("default").await.unwrap();
        let slow = check(&checks, "linear_search");
        assert_eq!(slow.severity, Severity::Info);
        assert_eq!(slow.objects, [big]);
        let fix = slow.fix.clone().expect("a fix");
        assert!(
            fix.contains(&format!("CREATENONLINEARALGORITHMINDEX (hnsw) IN {big}")),
            "{fix}"
        );
        run(&mut s, &fix).await.expect("the fix runs");
        let checks = s.health_checks("default").await.unwrap();
        assert!(checks
            .iter()
            .find(|c| c.id == "linear_search")
            .is_none_or(|c| c.severity == Severity::Ok && c.objects.is_empty()));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_index_usage_and_the_properties() {
    let Some(url) = url() else { return };
    let name = "dbine_ops_indexes";
    with_cleanup(&url, &[name], async {
        let mut s = connect(&url).await;
        seed(
            &mut s,
            name,
            10,
            " NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine, maximum_connections: 24})",
        )
        .await;
        let r = s
            .index_usage(&store(name))
            .await
            .unwrap()
            .expect("a report");
        let names: Vec<&str> = r.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["key", "city", "kdtree", "hnsw"]);
        assert!(r.indexes[0].primary_key && r.indexes[0].unique);
        assert_eq!(r.indexes[1].key_columns, ["city"]);
        let h = r.indexes[3].vector.clone().unwrap();
        assert_eq!(h.metric.as_deref(), Some("cosine"));
        assert_eq!(h.params.get("m").map(String::as_str), Some("24"));
        assert!(!r.stats_available && !r.seek_scan_split && !r.writes_counted);
        assert!(r.note.unwrap().contains("10 entradas"));

        let p = s.database_properties("default").await.unwrap();
        assert!(p.fields.is_empty(), "read-only");
        let fact = |l: &str| {
            p.info
                .iter()
                .find(|i| i.label == l)
                .map(|i| i.value.clone())
                .unwrap_or_else(|| panic!("no {l}: {:?}", p.info))
        };
        assert!(!fact("Versión").is_empty());
        assert!(fact("Límite de memoria").contains("GiB"));
        assert!(!fact("Memoria libre").is_empty());
        assert!(fact("Almacenes").parse::<u64>().unwrap() >= 1);
        assert!(fact("Autenticación").contains("no"));
        assert!(s.database_properties("otra").await.is_err());
        let changes = [("x".to_string(), "1".to_string())].into_iter().collect();
        unsupported(s.alter_database("default", &changes).await, "arrancar");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn what_ahnlich_does_not_have_says_why() {
    let Some(url) = url() else { return };
    let mut s = connect(&url).await;
    // Completion: its commands and their words.
    let f = s.function_catalog().await.unwrap();
    assert!(f
        .iter()
        .any(|x| x.name == "GETSIMN" && x.kind == FunctionKind::Command));
    assert!(f
        .iter()
        .any(|x| x.name == "cosinesimilarity" && x.kind == FunctionKind::Operator));
    // What only a reason answers.
    unsupported(s.backups(None).await, "--enable-persistence");
    unsupported(s.jobs().await, "tareas");
    unsupported(
        s.profiler_start(&dbine_driver::ProfilerOptions::default())
            .await,
        "comandos de otros clientes",
    );
    unsupported(s.principals().await, "--auth-config");
    unsupported(s.grants("ana").await, "--auth-config");
    unsupported(s.privileges().await, "--auth-config");
    unsupported(s.scheduler_info().await, "planificador");
    let target = dbine_driver::DependencyTarget {
        object: store("x"),
        column: None,
    };
    let d = &dbine_driver_ahnlich::drivers()[0];
    let scan = dbine_driver::DependencyScan::new(d.info(), d.script_dialect(), false);
    unsupported(s.dependents(&target, &scan).await, "depende");
    unsupported(s.references(&target, &scan).await, "depende");
    let mut out = QueryOutcome::default();
    unsupported(
        s.explain("GETSTORE x", false, 10, &mut out).await,
        "explain",
    );
    // Permissions: no roles; what exists is allowed.
    let p = s.permissions(None).await.unwrap();
    assert_eq!(p.create_schema, dbine_driver::Access::Allowed);
    assert_eq!(p.backup, dbine_driver::Access::Unknown);
    assert!(d.backup().is_none() && d.rename_spec().is_none() && !d.supports_profiler());
    assert!(d.supports_index_usage());
    let caps = d.capabilities();
    assert!(caps.monitor && caps.processes && caps.database_properties);
    assert!(!caps.jobs && !caps.cancel_query && !caps.kill_session && !caps.blocking);
}
