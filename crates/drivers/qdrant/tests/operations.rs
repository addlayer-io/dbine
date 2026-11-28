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

/// Makes `name` big enough that building its HNSW index takes a while:
/// `points` 256-dimension vectors and an indexing threshold of 1 KB.
async fn seed_heavy(s: &mut Box<dyn Session>, name: &str, points: usize) {
    run(
        s,
        &format!("PUT /collections/{name}\n{{\"vectors\":{{\"size\":256,\"distance\":\"Cosine\"}},\"optimizers_config\":{{\"indexing_threshold\":1,\"default_segment_number\":1}}}}"),
    )
    .await
    .expect("create");
    let mut x: u64 = 7;
    for chunk in (0..points).collect::<Vec<_>>().chunks(1000) {
        let body: Vec<String> = chunk
            .iter()
            .map(|i| {
                let v: Vec<String> = (0..256)
                    .map(|_| {
                        x = x
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        format!("{:.4}", (x >> 33) as f64 / (1u64 << 31) as f64)
                    })
                    .collect();
                format!(r#"{{"id":{i},"vector":[{}]}}"#, v.join(","))
            })
            .collect();
        run(
            s,
            &format!(
                "PUT /collections/{name}/points?wait=true\n{{\"points\":[{}]}}",
                body.join(",")
            ),
        )
        .await
        .expect("points");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_processes_are_the_servers_work() {
    let Some(url) = url() else { return };
    let c = "dbine_p3_processes";
    with_cleanup(&url, &[c], &[], Vec::new, async {
        let mut s = connect(&url).await;
        for p in s.processes().await.expect("processes") {
            assert!(p.system, "{p:?}");
        }
        seed_heavy(&mut s, c, 20_000).await;
        // Its index is built now: the optimization shows while it runs.
        let mut seen = None;
        for _ in 0..200 {
            let list = s.processes().await.expect("processes");
            if let Some(p) = list.into_iter().find(|p| p.database.as_deref() == Some(c)) {
                seen = Some(p);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let p = seen.expect("the optimization was listed");
        assert!(p.active && p.system);
        assert!(
            p.sql.as_deref().unwrap().starts_with("Optimización"),
            "{p:?}"
        );
        // An optimization can't be stopped; a transfer that isn't there is
        // the server's error.
        let e = s.cancel_query(&p.id).await.unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        let e = s
            .cancel_query(&format!("transfer:{c}:0:1:2"))
            .await
            .unwrap_err();
        assert!(matches!(e, Error::Query(_)), "{e:?}");
    })
    .await;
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
        // Only what Qdrant never reports: nothing was refused.
        assert_eq!(snap.notes.len(), 1, "{:?}", snap.notes);
        assert!(snap.notes[0].contains("conexiones"), "{:?}", snap.notes);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_permissions() {
    let Some(url) = url() else { return };
    // No key: the server asks for none, so everything is allowed.
    let mut s = connect(&url).await;
    let p = s.permissions(Some("default")).await.unwrap();
    assert_eq!(p.backup, dbine_driver::Access::Allowed);
    assert_eq!(p.restore, dbine_driver::Access::Allowed);
    assert_eq!(p.profiler, dbine_driver::Access::Allowed);
    assert_eq!(p.create_database, dbine_driver::Access::Unknown);
    // A key the server doesn't check: the manage probe answers.
    let mut c = cfg(&url, false);
    c.options.insert("api_key".into(), "unchecked".into());
    let mut s = dbine_driver_qdrant::drivers()[0]
        .connect(&c, None)
        .await
        .unwrap();
    let p = s.permissions(None).await.unwrap();
    assert_eq!(p.restore, dbine_driver::Access::Allowed);
}

/// Against a server started with `QDRANT__SERVICE__API_KEY=test-key-123`
/// and `QDRANT__SERVICE__READ_ONLY_API_KEY=read-key-456`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_permissions_of_each_key() {
    let Ok(url) = std::env::var("DBINE_TEST_QDRANT_KEY_URL") else {
        eprintln!("DBINE_TEST_QDRANT_KEY_URL not set; skipping");
        return;
    };
    let with = |key: &str| {
        let mut c = cfg(&url, false);
        c.options.insert("api_key".into(), key.into());
        c
    };
    let driver = &dbine_driver_qdrant::drivers()[0];
    let mut admin = driver.connect(&with("test-key-123"), None).await.unwrap();
    let p = admin.permissions(None).await.unwrap();
    assert_eq!(
        (p.backup, p.restore),
        (dbine_driver::Access::Allowed, dbine_driver::Access::Allowed)
    );
    let mut ro = driver.connect(&with("read-key-456"), None).await.unwrap();
    let p = ro.permissions(None).await.unwrap();
    assert!(
        p.backup.is_denied() && p.restore.is_denied() && p.profiler.is_denied(),
        "{p:?}"
    );
}

/// The blocks of a fix script that name `collection`: a test runs only its own.
fn own_blocks(fix: &str, collection: &str) -> String {
    fix.split("\n\n")
        .filter(|b| {
            b.contains(&format!("/collections/{collection}/"))
                || b.contains(&format!("/collections/{collection}\n"))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_health_checks_and_their_fixes() {
    let Some(url) = url() else { return };
    let (big, off) = ("dbine_p3_health", "dbine_p3_health_off");
    with_cleanup(&url, &[big, off], &[], Vec::new, async {
        let mut s = connect(&url).await;
        // Big enough for the payload advice, with an index on a field no point has.
        seed(&mut s, big, 10_000).await;
        run(&mut s, &format!("PUT /collections/{big}/index?wait=true\n{{\"field_name\":\"ghost\",\"field_schema\":\"keyword\"}}"))
            .await
            .unwrap();
        // The optimizer turned off.
        run(&mut s, &format!("PUT /collections/{off}\n{{\"vectors\":{{\"size\":2,\"distance\":\"Dot\"}},\"optimizers_config\":{{\"max_optimization_threads\":0}}}}"))
            .await
            .unwrap();

        let checks = s.health_checks("default").await.expect("health");
        let find = |id: &str| {
            checks
                .iter()
                .find(|c| c.id == id)
                .unwrap_or_else(|| panic!("no {id}: {:?}", checks.iter().map(|c| &c.id).collect::<Vec<_>>()))
                .clone()
        };
        // What Qdrant reports: nothing, or its issues.
        assert!(checks.iter().any(|c| c.id == "issues" || c.id.starts_with("issue:")));
        let unindexed = find("unindexed_fields");
        assert!(unindexed.objects.contains(&format!("{big}.n")), "{:?}", unindexed.objects);
        assert!(!unindexed.objects.contains(&format!("{big}.city")));
        let empty = find("empty_indexes");
        assert!(empty.objects.contains(&format!("{big}.ghost")), "{:?}", empty.objects);
        let optimizer = find("optimizer_off");
        assert!(optimizer.objects.contains(&off.to_string()));
        // No key on the test server.
        assert_eq!(find("api_key").severity, dbine_driver::health::Severity::Warning);

        // The fixes run, and the findings go away.
        for check in [&unindexed, &empty, &optimizer] {
            let fix = check.fix.as_deref().expect("a fix");
            for c in [big, off] {
                let own = own_blocks(fix, c);
                if !own.is_empty() {
                    run(&mut s, &own).await.unwrap_or_else(|e| panic!("{}: {e}\n{own}", check.id));
                }
            }
        }
        let again = s.health_checks("default").await.unwrap();
        let mentions = |id: &str, what: &str| {
            again
                .iter()
                .any(|c| c.id == id && c.objects.iter().any(|o| o == what))
        };
        assert!(!mentions("unindexed_fields", &format!("{big}.n")));
        assert!(!mentions("empty_indexes", &format!("{big}.ghost")));
        assert!(!mentions("optimizer_off", off));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_index_usage() {
    let Some(url) = url() else { return };
    let (c, alias) = ("dbine_p3_indexes", "dbine_p3_indexes_live");
    with_cleanup(&url, &[c], &[alias], Vec::new, async {
        let mut s = connect(&url).await;
        assert!(dbine_driver_qdrant::drivers()[0].supports_index_usage());
        seed(&mut s, c, 20).await;
        run(&mut s, &format!("POST /collections/aliases\n{{\"actions\":[{{\"create_alias\":{{\"collection_name\":\"{c}\",\"alias_name\":\"{alias}\"}}}}]}}"))
            .await
            .unwrap();
        for (kind, name) in [("collection", c), ("alias", alias)] {
            let obj = dbine_driver::ObjectRef { kind: kind.into(), schema: None, name: name.into() };
            let r = s.index_usage(&obj).await.unwrap().expect("a report").derived();
            let names: Vec<&str> = r.indexes.iter().map(|i| i.name.as_str()).collect();
            assert_eq!(names, ["id", "city", "vector"], "{kind}");
            assert_eq!(r.indexes[1].kind, "keyword");
            let v = r.indexes[2].vector.clone().unwrap();
            assert_eq!((v.algorithm.as_deref(), v.metric.as_deref()), (Some("hnsw"), Some("cosine")));
            assert!(r.note.as_deref().unwrap().contains("city 20 de 20 puntos"), "{:?}", r.note);
            assert!(r.indexes.iter().all(|i| !i.unused && i.read_share.is_none()));
        }
    })
    .await;
}

fn options(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn count(s: &mut Box<dyn Session>, c: &str) -> serde_json::Value {
    run(
        s,
        &format!("POST /collections/{c}/points/count\n{{\"exact\":true}}"),
    )
    .await
    .unwrap()
    .results[0]
        .rows[0][0]
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn snapshots_made_listed_restored_and_deleted() {
    let Some(url) = url() else { return };
    let (c, copy, from_url) = (
        "dbine_p3_backup",
        "dbine_p3_backup_restored",
        "dbine_p3_backup_url",
    );
    with_cleanup(&url, &[c, copy, from_url], &[], Vec::new, async {
        let driver = &dbine_driver_qdrant::drivers()[0];
        let spec = driver.backup().expect("snapshots");
        assert!(spec.server_wide && spec.restore && spec.delete && spec.history);
        let mut s = connect(&url).await;
        seed(&mut s, c, 5).await;
        // A snapshot of the collection, as the Backups tab runs it.
        let make = driver
            .backup_script(&dbine_driver::BackupAction::Backup {
                database: None,
                options: options(&[("collection", c), ("wait", "true")]),
            })
            .unwrap();
        run(&mut s, &make).await.expect("snapshot");
        let list = s.backups(Some("default")).await.unwrap();
        let entry = list
            .iter()
            .find(|e| e.database.as_deref() == Some(c))
            .expect("the snapshot is listed")
            .clone();
        assert!(entry.id.starts_with(&format!("{c}/{c}-")), "{entry:?}");
        assert!(entry.restorable && entry.size.unwrap() > 0 && entry.started.is_some());
        // The full snapshots list too (none of them is this test's).
        assert!(list.iter().all(|e| e.database.is_some() || !e.restorable));

        // Restored into a new collection, from the snapshots folder.
        let restore = driver
            .backup_script(&dbine_driver::BackupAction::Restore {
                source: entry.id.clone(),
                database: Some(copy.into()),
                options: options(&[]),
            })
            .unwrap();
        run(&mut s, &restore).await.expect("restore");
        assert_eq!(count(&mut s, copy).await, serde_json::json!(5));
        // From a typed location: the server fetches its own snapshot.
        let name = entry.id.split_once('/').unwrap().1;
        let restore = driver
            .backup_script(&dbine_driver::BackupAction::Restore {
                source: format!("http://localhost:6333/collections/{c}/snapshots/{name}"),
                database: Some(from_url.into()),
                options: options(&[]),
            })
            .unwrap();
        run(&mut s, &restore).await.expect("restore from a URL");
        assert_eq!(count(&mut s, from_url).await, serde_json::json!(5));

        // Deleted.
        let delete = driver
            .backup_script(&dbine_driver::BackupAction::Delete {
                source: entry.id.clone(),
            })
            .unwrap();
        run(&mut s, &delete).await.expect("delete");
        let list = s.backups(None).await.unwrap();
        assert!(!list.iter().any(|e| e.id == entry.id));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn aliases_and_indexes_are_the_dependencies() {
    let Some(url) = url() else { return };
    let (c, alias) = ("dbine_p3_deps", "dbine_p3_deps_live");
    with_cleanup(&url, &[c], &[alias], Vec::new, async {
        let driver = &dbine_driver_qdrant::drivers()[0];
        assert!(driver.supports_dependencies());
        let mut s = connect(&url).await;
        seed(&mut s, c, 3).await;
        run(&mut s, &format!("POST /collections/aliases\n{{\"actions\":[{{\"create_alias\":{{\"collection_name\":\"{c}\",\"alias_name\":\"{alias}\"}}}}]}}"))
            .await
            .unwrap();
        let scan = dbine_driver::DependencyScan::new(driver.info(), driver.script_dialect(), false);
        let target = |kind: &str, name: &str, column: Option<&str>| dbine_driver::DependencyTarget {
            object: dbine_driver::ObjectRef { kind: kind.into(), schema: None, name: name.into() },
            column: column.map(str::to_string),
        };
        let r = s.dependents(&target("collection", c, None), &scan).await.unwrap();
        assert_eq!(r.items.len(), 1);
        assert_eq!((r.items[0].kind.as_str(), r.items[0].name.as_str()), ("alias", alias));
        assert_eq!(r.items[0].confidence, dbine_driver::Confidence::Confirmed);
        let r = s.dependents(&target("collection", c, Some("city")), &scan).await.unwrap();
        assert_eq!(r.items[0].relation, dbine_driver::Relation::Index);
        let r = s.references(&target("alias", alias, None), &scan).await.unwrap();
        assert_eq!((r.items[0].kind.as_str(), r.items[0].name.as_str()), ("collection", c));
        let g = s
            .lineage_graph("default", &Default::default(), &scan)
            .await
            .unwrap();
        assert!(g.edges.iter().any(|e| e.from.name == c && e.to.name == alias));
        assert!(g.objects.iter().any(|o| o.name == c) && g.objects.iter().any(|o| o.name == alias));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn each_collection_has_its_optimizer_as_a_job() {
    let Some(url) = url() else { return };
    let c = "dbine_p3_jobs";
    with_cleanup(&url, &[c], &[], Vec::new, async {
        let mut s = connect(&url).await;
        seed_heavy(&mut s, c, 3000).await;
        let id = format!("optimizer:{c}");
        let list = s.jobs().await.expect("jobs");
        let job = list
            .jobs
            .iter()
            .find(|j| j.id == id)
            .expect("listed")
            .clone();
        assert!(job.system && job.enabled && job.has_history && job.can_run);
        // Its runs: the optimizations Qdrant just made, with their steps.
        let mut runs = Vec::new();
        for _ in 0..100 {
            runs = s.job_runs(&id, 50).await.unwrap();
            if runs
                .iter()
                .any(|r| r.outcome == dbine_driver::JobOutcome::Succeeded)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let done = runs
            .iter()
            .find(|r| r.outcome == dbine_driver::JobOutcome::Succeeded)
            .expect("a finished optimization");
        assert!(
            done.started.is_some() && done.duration_ms.is_some() && !done.steps.is_empty(),
            "{done:?}"
        );
        let detail = s.job_detail(&id).await.unwrap();
        assert_eq!(detail.steps.len(), 4);
        assert!(detail
            .properties
            .iter()
            .any(|p| p.label == "indexing_threshold (KB)" && p.value == "1"));
        // Off, then on again; run now; the script sets what it shows.
        s.set_job_enabled(&id, false).await.unwrap();
        let off = s
            .jobs()
            .await
            .unwrap()
            .jobs
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert!(!off.enabled);
        s.set_job_enabled(&id, true).await.unwrap();
        s.run_job(&id).await.unwrap();
        let on = s.job_detail(&id).await.unwrap();
        assert!(on.job.enabled);
        let script = s.job_script(&id).await.unwrap();
        run(&mut s, &script).await.expect("the script runs");
        assert!(matches!(s.stop_job(&id).await, Err(Error::Unsupported(_))));
        // A read-only connection can't change it.
        let mut ro = dbine_driver_qdrant::drivers()[0]
            .connect(&cfg(&url, true), None)
            .await
            .unwrap();
        // Each refusal is a whole sentence, so it's translated as is.
        let refusal = |r: Result<(), Error>| r.unwrap_err().to_string();
        assert_eq!(
            refusal(ro.set_job_enabled(&id, false).await),
            "Conexión de solo lectura: no se puede deshabilitar el optimizador."
        );
        assert_eq!(
            refusal(ro.set_job_enabled(&id, true).await),
            "Conexión de solo lectura: no se puede habilitar el optimizador."
        );
        assert_eq!(
            refusal(ro.run_job(&id).await),
            "Conexión de solo lectura: no se puede arrancar el optimizador."
        );
        let ro_job = ro
            .jobs()
            .await
            .unwrap()
            .jobs
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert!(!ro_job.can_run && !ro_job.can_enable);
        // An id that isn't an optimizer is refused.
        assert!(s.job_detail("optimizer:../x").await.is_err());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_profiler_sees_slow_requests() {
    let Some(url) = url() else { return };
    let c = "dbine_p3_profiler";
    with_cleanup(&url, &[c], &[], Vec::new, async {
        assert!(dbine_driver_qdrant::drivers()[0].supports_profiler());
        let mut s = connect(&url).await;
        // 20,000 points with a 30-word text: indexing it takes well over 50 ms.
        run(&mut s, &format!("PUT /collections/{c}\n{{\"vectors\":{{\"size\":2,\"distance\":\"Dot\"}}}}"))
            .await
            .unwrap();
        let words = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"];
        for chunk in (0..20_000usize).collect::<Vec<_>>().chunks(5000) {
            let points: Vec<String> = chunk
                .iter()
                .map(|i| {
                    let text: Vec<&str> = (0..30).map(|k| words[(i * 7 + k * 3) % words.len()]).collect();
                    format!(r#"{{"id":{i},"vector":[0.1,0.2],"payload":{{"t":"{}"}}}}"#, text.join(" "))
                })
                .collect();
            run(&mut s, &format!("PUT /collections/{c}/points?wait=true\n{{\"points\":[{}]}}", points.join(",")))
                .await
                .unwrap();
        }
        let mut watcher = connect(&url).await;
        assert!(matches!(watcher.profiler_poll().await, Err(Error::State(_))));
        let started = watcher
            .profiler_start(&dbine_driver::ProfilerOptions { database: "default".into(), change_server: false })
            .await
            .expect("start");
        assert_eq!(started.mode, dbine_driver::ProfilerMode::Sampled);
        run(&mut s, &format!("PUT /collections/{c}/index?wait=true\n{{\"field_name\":\"t\",\"field_schema\":\"text\"}}"))
            .await
            .unwrap();
        let mut seen = Vec::new();
        for _ in 0..50 {
            seen.extend(watcher.profiler_poll().await.unwrap());
            if seen.iter().any(|p| p.database.as_deref() == Some(c)) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let mine = seen
            .iter()
            .find(|p| p.database.as_deref() == Some(c))
            .unwrap_or_else(|| panic!("the index build was seen: {seen:?}"));
        assert!(mine.duration_ms.unwrap() >= 50.0, "{mine:?}");
        assert!(mine.text.starts_with("points-update "), "{mine:?}");
        assert!(mine.text.contains("create_index"), "{mine:?}");
        watcher.profiler_stop().await.unwrap();
        assert!(matches!(watcher.profiler_poll().await, Err(Error::State(_))));
    })
    .await;
}

/// Changes a quota while `enabled` stays off (nothing is enforced, so the
/// shared server keeps accepting every write) and puts back what was there.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_properties_and_the_quotas() {
    let Some(url) = url() else { return };
    let mut s = connect(&url).await;
    let driver = &dbine_driver_qdrant::drivers()[0];
    assert!(driver.capabilities().database_properties);
    let p = s.database_properties("default").await.expect("properties");
    assert!(p.info.iter().any(|i| i.label == "Versión"));
    let before = p.values.get("quotas").expect("the quotas").clone();
    let original: serde_json::Value = serde_json::from_str(&before).unwrap();
    if original.get("enabled").and_then(|e| e.as_bool()) == Some(true) {
        eprintln!("quotas are on in this server: not touching them");
        return;
    }
    let changed = serde_json::json!({"enabled": false, "max_disk_usage_percent": 97}).to_string();
    let changes: std::collections::BTreeMap<String, String> =
        [("quotas".to_string(), changed)].into_iter().collect();
    let script = driver.alter_database_script("default", &changes).unwrap();
    assert!(script.starts_with("PUT /quotas\n"), "{script}");
    let result = AssertUnwindSafe(async {
        s.alter_database("default", &changes).await.expect("alter");
        let after = s.database_properties("default").await.unwrap();
        let now: serde_json::Value = serde_json::from_str(&after.values["quotas"]).unwrap();
        assert_eq!(now["max_disk_usage_percent"], 97);
        // The script runs as the console request it shows.
        run(&mut s, &script).await.expect("the script runs");
    })
    .catch_unwind()
    .await;
    let back: std::collections::BTreeMap<String, String> =
        [("quotas".to_string(), before)].into_iter().collect();
    s.alter_database("default", &back).await.expect("put back");
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
    // Qdrant has no other database.
    assert!(s.database_properties("demo").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn an_alias_is_renamed_in_place() {
    let Some(url) = url() else { return };
    let (c, old, new) = (
        "dbine_p3_rename",
        "dbine_p3_rename_old",
        "dbine_p3_rename_new",
    );
    with_cleanup(&url, &[c], &[old, new], Vec::new, async {
        let driver = &dbine_driver_qdrant::drivers()[0];
        assert_eq!(driver.rename_spec().unwrap().kinds, ["alias"]);
        let mut s = connect(&url).await;
        seed(&mut s, c, 2).await;
        run(&mut s, &format!("POST /collections/aliases\n{{\"actions\":[{{\"create_alias\":{{\"collection_name\":\"{c}\",\"alias_name\":\"{old}\"}}}}]}}"))
            .await
            .unwrap();
        let object = |kind: &str, name: &str| dbine_driver::ObjectRef { kind: kind.into(), schema: None, name: name.into() };
        let script = driver
            .rename_script(&dbine_driver::RenameRequest {
                target: dbine_driver::RenameTarget::Object { object: object("alias", old), parent: None },
                new_name: new.into(),
                table: None,
                definition: None,
            })
            .unwrap();
        for st in &script.statements {
            run(&mut s, st).await.expect("rename");
        }
        let objects = s.list_objects().await.unwrap();
        assert!(objects.iter().any(|o| o.kind == "alias" && o.name == new));
        assert!(!objects.iter().any(|o| o.name == old));
        assert_eq!(count(&mut s, new).await, serde_json::json!(2));
        // A collection can't be renamed.
        let e = driver
            .rename_script(&dbine_driver::RenameRequest {
                target: dbine_driver::RenameTarget::Object { object: object("collection", c), parent: None },
                new_name: "x".into(),
                table: None,
                definition: None,
            })
            .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_catalog_and_what_qdrant_has_not() {
    let Some(url) = url() else { return };
    let mut s = connect(&url).await;
    let catalog = s.function_catalog().await.unwrap();
    // The live server is 1.20: every key is there.
    for name in ["must", "prefix", "formula", "has_vector", "nearest"] {
        assert!(catalog.iter().any(|f| f.name == name), "{name}");
    }
    let unsupported = |r: Result<(), Error>| matches!(r, Err(Error::Unsupported(_)));
    let mut out = QueryOutcome::default();
    assert!(unsupported(s.create_database("dbine_p3_db").await));
    assert!(unsupported(s.drop_database("default").await));
    assert!(unsupported(
        s.explain("GET /collections", false, 10, &mut out).await
    ));
    assert!(unsupported(
        s.run_read_only("GET /collections", 10, &mut out).await
    ));
    assert!(unsupported(s.kill_session("1").await));
    assert!(matches!(s.principals().await, Err(Error::Unsupported(_))));
    assert!(matches!(s.blocking().await, Err(Error::Unsupported(_))));
    assert!(matches!(
        s.scheduler_info().await,
        Err(Error::Unsupported(_))
    ));
    let bound = dbine_driver::BoundStatement {
        parts: Vec::new(),
        values: Vec::new(),
    };
    assert!(unsupported(s.execute_bound(&bound, 10, &mut out).await));
    assert!(out.results.is_empty(), "nothing ran");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_explorer_pages() {
    let Some(url) = url() else { return };
    let names = ["dbine_p3_page_a", "dbine_p3_page_b", "dbine_p3_page_c"];
    let alias = "dbine_p3_page_live";
    with_cleanup(&url, &names, &[alias], Vec::new, async {
        let mut s = connect(&url).await;
        for n in names {
            run(&mut s, &format!("PUT /collections/{n}\n{{\"vectors\":{{\"size\":2,\"distance\":\"Dot\"}}}}"))
                .await
                .unwrap();
        }
        run(&mut s, &format!("POST /collections/aliases\n{{\"actions\":[{{\"create_alias\":{{\"collection_name\":\"{}\",\"alias_name\":\"{alias}\"}}}}]}}", names[0]))
            .await
            .unwrap();
        // A folder of more than one page, searched for this test's names.
        let mut q = dbine_driver::ObjectQuery {
            kind: Some("collection".into()),
            pattern: Some("dbine_p3_page".into()),
            limit: 2,
            ..Default::default()
        };
        let first = s.list_objects_page(&q).await.unwrap();
        assert_eq!(first.objects.len(), 2);
        assert!(first.next.is_some());
        q.after = first.next.clone();
        let second = s.list_objects_page(&q).await.unwrap();
        let mut got: Vec<String> = first.objects.iter().chain(&second.objects).map(|o| o.name.clone()).collect();
        got.sort();
        assert_eq!(got, names);
        assert!(second.next.is_none());
        // The aliases' folder.
        let aliases = s
            .list_objects_page(&dbine_driver::ObjectQuery { kind: Some("alias".into()), name: Some(alias.to_uppercase()), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(aliases.objects.len(), 1);
        assert_eq!(aliases.objects[0].name, alias);
    })
    .await;
}
