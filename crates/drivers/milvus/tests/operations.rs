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

fn scan() -> dbine_driver::DependencyScan {
    let d = &dbine_driver_milvus::drivers()[0];
    dbine_driver::DependencyScan::new(d.info(), d.script_dialect(), false)
}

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

fn key_cfg(user: &str, password: &str) -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_MILVUS_KEY_URL").ok()?;
    let mut c = cfg(&url, false);
    c.username = Some(user.into());
    c.password = Some(password.into());
    Some(c)
}

async fn security(s: &mut Box<dyn Session>, a: dbine_driver::SecurityAction) {
    let script = dbine_driver_milvus::drivers()[0]
        .security_script(&a)
        .unwrap();
    run(s, &script)
        .await
        .unwrap_or_else(|e| panic!("{script}: {e}"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn users_roles_grants_and_what_a_user_may_do() {
    use dbine_driver::{Access, ObjectRef, PrincipalKind, SecurityAction as A};
    let Some(root) = key_cfg("root", "Milvus") else {
        eprintln!("DBINE_TEST_MILVUS_KEY_URL not set; skipping");
        return;
    };
    let (user, role, coll) = ("dbine_op_user", "dbine_op_role", "dbine_op_sec");
    let cleanup = || async {
        if let Ok(mut s) = dbine_driver_milvus::drivers()[0].connect(&root, None).await {
            for p in ["ClusterReadOnly", "DatabaseReadOnly", "Query"] {
                for (db, c) in [("*", "*"), ("default", "*"), ("default", coll)] {
                    let _ = run(&mut s, &format!("POST /v2/vectordb/roles/revoke_privilege_v2\n{{\"roleName\":\"{role}\",\"privilege\":\"{p}\",\"dbName\":\"{db}\",\"collectionName\":\"{c}\"}}")).await;
                }
            }
            let _ = run(&mut s, &format!("POST /v2/vectordb/users/revoke_role\n{{\"userName\":\"{user}\",\"roleName\":\"{role}\"}}")).await;
            let _ = run(
                &mut s,
                &format!("POST /v2/vectordb/roles/drop\n{{\"roleName\":\"{role}\"}}"),
            )
            .await;
            let _ = run(
                &mut s,
                &format!("POST /v2/vectordb/users/drop\n{{\"userName\":\"{user}\"}}"),
            )
            .await;
            let _ = run(
                &mut s,
                &format!("POST /v2/vectordb/collections/drop\n{{\"collectionName\":\"{coll}\"}}"),
            )
            .await;
        }
    };
    cleanup().await;
    let test = async {
        let mut s = dbine_driver_milvus::drivers()[0]
            .connect(&root, None)
            .await
            .unwrap();
        let p = s.principals().await.unwrap();
        let root_p = p.iter().find(|x| x.name == "root").unwrap();
        assert!(root_p.system && root_p.superuser == Some(true));
        assert!(p
            .iter()
            .any(|x| x.name == "admin" && x.kind == PrincipalKind::Role));
        assert_eq!(
            s.permissions(None).await.unwrap().manage_security,
            Access::Allowed
        );
        seed_n(&mut s, coll, 2).await;

        security(
            &mut s,
            A::CreateUser {
                name: user.into(),
                password: Some("Secreto123".into()),
            },
        )
        .await;
        security(&mut s, A::CreateRole { name: role.into() }).await;
        security(
            &mut s,
            A::AddMember {
                role: role.into(),
                member: user.into(),
            },
        )
        .await;
        security(
            &mut s,
            A::Grant {
                privileges: vec!["ClusterReadOnly".into()],
                object: None,
                to: role.into(),
                grantable: false,
            },
        )
        .await;
        security(
            &mut s,
            A::Grant {
                privileges: vec!["DatabaseReadOnly".into()],
                object: Some(ObjectRef {
                    kind: "database".into(),
                    schema: None,
                    name: "default".into(),
                }),
                to: role.into(),
                grantable: false,
            },
        )
        .await;
        // A collection from the explorer: the tab's database.
        security(
            &mut s,
            A::Grant {
                privileges: vec!["Query".into()],
                object: Some(ObjectRef {
                    kind: "collection".into(),
                    schema: None,
                    name: coll.into(),
                }),
                to: role.into(),
                grantable: false,
            },
        )
        .await;

        let p = s.principals().await.unwrap();
        let u = p.iter().find(|x| x.name == user).unwrap();
        assert_eq!(u.member_of, [role.to_string()]);
        let g = s.grants(role).await.unwrap();
        let find = |priv_: &str| g.iter().find(|x| x.privilege == priv_).cloned().unwrap();
        assert_eq!(find("ClusterReadOnly").object, None);
        assert_eq!(find("DatabaseReadOnly").object.as_deref(), Some("default"));
        assert_eq!(
            find("Query").object.as_deref(),
            Some(format!("default.{coll}").as_str())
        );
        let via = s.grants(user).await.unwrap();
        assert!(
            via.iter().all(|x| x.via.as_deref() == Some(role)),
            "{via:?}"
        );
        assert_eq!(via.len(), 3);
        let privs = s.privileges().await.unwrap();
        assert!(privs.iter().any(|p| p.name == "CollectionReadOnly"));

        // What the new user may do: ClusterReadOnly lets it read its
        // roles' privileges, which hold no database creation.
        let mut as_user = dbine_driver_milvus::drivers()[0]
            .connect(&key_cfg(user, "Secreto123").unwrap(), None)
            .await
            .unwrap();
        let perms = as_user.permissions(None).await.unwrap();
        assert!(perms.create_database.is_denied(), "{perms:?}");
        assert!(perms.manage_security.is_denied());
        run(&mut as_user, &format!("POST /v2/vectordb/entities/query\n{{\"collectionName\":\"{coll}\",\"filter\":\"id >= 0\",\"limit\":1}}")).await.expect("its Query grant");

        // The revoke the UI writes from a grant it read back.
        let q = find("Query");
        let (db, name) = q.object.as_deref().unwrap().split_once('.').unwrap();
        security(
            &mut s,
            A::Revoke {
                privileges: vec!["Query".into()],
                object: Some(ObjectRef {
                    kind: "collection".into(),
                    schema: Some(db.into()),
                    name: name.into(),
                }),
                from: role.into(),
            },
        )
        .await;
        assert!(!s
            .grants(role)
            .await
            .unwrap()
            .iter()
            .any(|x| x.privilege == "Query"));
        let e = dbine_driver_milvus::drivers()[0]
            .security_script(&A::SetPassword {
                name: user.into(),
                password: "x".into(),
            })
            .unwrap_err()
            .to_string();
        assert!(e.contains("update_password"), "{e}");
    };
    guarded(test, cleanup()).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn health_checks_and_their_fixes_and_index_usage() {
    let Some(url) = url() else { return };
    let (loaded, released, bare) = (
        "dbine_op_health_a",
        "dbine_op_health_b",
        "dbine_op_health_c",
    );
    drop_all(&url, None, &[loaded, released, bare], &[]).await;
    let test = async {
        let mut s = connect(&with_admin(&url), None).await.unwrap();
        seed_n(&mut s, loaded, 20).await;
        seed_n(&mut s, released, 5).await;
        run(
            &mut s,
            &format!(
                "POST /v2/vectordb/collections/release\n{{\"collectionName\":\"{released}\"}}"
            ),
        )
        .await
        .unwrap();
        run(&mut s, &format!(r#"POST /v2/vectordb/collections/create
{{"collectionName":"{bare}","schema":{{"fields":[{{"fieldName":"id","dataType":"Int64","isPrimary":true}},{{"fieldName":"v","dataType":"FloatVector","elementTypeParams":{{"dim":2}}}}]}}}}"#)).await.unwrap();
        let checks = s.health_checks("default").await.unwrap();
        let by = |id: &str| checks.iter().find(|c| c.id == id).cloned();
        let nl = by("collections_not_loaded").expect("not loaded");
        assert!(
            nl.objects.contains(&released.to_string()),
            "{:?}",
            nl.objects
        );
        assert!(!nl.objects.contains(&loaded.to_string()));
        let ni = by("vectors_without_index").expect("no index");
        assert_eq!(ni.objects, [bare.to_string()]);
        // The server checks no credentials here.
        assert!(by("no_auth").is_some());
        // The fixes run as they are.
        run(&mut s, ni.fix.as_deref().unwrap())
            .await
            .expect("index fix");
        run(&mut s, nl.fix.as_deref().unwrap())
            .await
            .expect("load fix");
        let again = s.health_checks("default").await.unwrap();
        assert!(
            !again.iter().any(|c| c.id == "vectors_without_index"),
            "{again:?}"
        );
        if let Some(nl) = again.iter().find(|c| c.id == "collections_not_loaded") {
            assert!(
                !nl.objects.contains(&released.to_string()),
                "{:?}",
                nl.objects
            );
        }

        // Index usage: the key and the vector index with its build.
        let r = s
            .index_usage(&object("collection", loaded))
            .await
            .unwrap()
            .unwrap();
        assert!(!r.stats_available);
        assert_eq!(r.indexes[0].name, "id");
        let v = r.indexes.iter().find(|i| i.name == "v_hnsw").unwrap();
        assert_eq!(v.vector.as_ref().unwrap().metric.as_deref(), Some("cosine"));
        assert!(r.note.unwrap().contains("Milvus no cuenta"));
    };
    guarded(test, drop_all(&url, None, &[loaded, released, bare], &[])).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn roots_factory_password_is_critical() {
    let Some(root) = key_cfg("root", "Milvus") else {
        return;
    };
    let mut s = dbine_driver_milvus::drivers()[0]
        .connect(&root, None)
        .await
        .unwrap();
    let checks = s.health_checks("default").await.unwrap();
    let c = checks
        .iter()
        .find(|c| c.id == "root_factory_password")
        .expect("factory password");
    assert_eq!(c.severity, dbine_driver::health::Severity::Critical);
    assert!(checks.iter().any(|c| c.id == "plain_http"));
    assert!(!checks.iter().any(|c| c.id == "no_auth"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn jobs_load_release_compact_and_flush() {
    let Some(url) = url() else { return };
    let a = "dbine_op_jobs";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        let mut s = connect(&with_admin(&url), None).await.unwrap();
        seed_n(&mut s, a, 30).await;
        let list = s.jobs().await.unwrap();
        let ids: Vec<&str> = list.jobs.iter().map(|j| j.id.as_str()).collect();
        for k in ["load", "compaction", "flush", "indexes"] {
            assert!(ids.contains(&format!("{k}:{a}").as_str()), "{ids:?}");
        }
        let load_id = format!("load:{a}");
        // Disabling the load releases the collection; enabling loads it.
        s.set_job_enabled(&load_id, false).await.unwrap();
        let d = s.job_detail(&load_id).await.unwrap();
        assert!(!d.job.enabled, "{:?}", d.job);
        s.set_job_enabled(&load_id, true).await.unwrap();
        for _ in 0..30 {
            if s.job_detail(&load_id).await.unwrap().job.enabled {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        assert!(s.job_detail(&load_id).await.unwrap().job.enabled);
        // Run now: reload, compact, flush.
        s.run_job(&load_id).await.unwrap();
        s.run_job(&format!("compaction:{a}")).await.unwrap();
        s.run_job(&format!("flush:{a}")).await.unwrap();
        // Automatic compaction off and on again.
        let comp = format!("compaction:{a}");
        s.set_job_enabled(&comp, false).await.unwrap();
        assert!(!s.job_detail(&comp).await.unwrap().job.enabled);
        s.set_job_enabled(&comp, true).await.unwrap();
        assert!(s.job_detail(&comp).await.unwrap().job.enabled);
        // The index builds, with the management port.
        let idx = format!("indexes:{a}");
        let d = s.job_detail(&idx).await.unwrap();
        assert_eq!(d.steps.len(), 1, "{:?}", d.steps);
        if admin().is_some() {
            s.job_runs(&comp, 10).await.unwrap();
            s.job_runs(&idx, 10).await.unwrap();
        }
        assert!(s.job_script(&idx).await.unwrap().contains("v_hnsw"));
        let e = s.stop_job(&comp).await.unwrap_err().to_string();
        assert!(e.contains("no detiene"), "{e}");
        let refs = s.job_references("default", &comp, &scan()).await.unwrap();
        assert_eq!(refs.items[0].name, a);
        // Read only: no job runs.
        let mut ro = connect(&cfg(&url, true), None).await.unwrap();
        assert!(ro.run_job(&format!("flush:{a}")).await.is_err());
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn processes_and_the_profiler_from_the_slow_query_log() {
    let Some(url) = url() else { return };
    let a = "dbine_op_profiler";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        // Without the management port the profiler says what it needs.
        let mut plain = connect(&cfg(&url, false), None).await.unwrap();
        let e = plain
            .profiler_start(&Default::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("9091"), "{e}");
        plain
            .processes()
            .await
            .expect("processes from the REST API");
        let e = plain.cancel_query("load:x").await.unwrap_err().to_string();
        assert!(e.contains("no cancela"), "{e}");

        let Some(_) = admin() else { return };
        let mut s = connect(&with_admin(&url), None).await.unwrap();
        let started = s.profiler_start(&Default::default()).await.unwrap();
        assert!(started
            .note
            .unwrap()
            .contains("proxy.slowQuerySpanInSeconds"));
        seed_n(&mut s, a, 20).await;
        // The first query of a collection just loaded waits for it: over
        // a second, in the log.
        let mut seen = Vec::new();
        for _ in 0..10 {
            run(&mut s, &format!("POST /v2/vectordb/entities/query\n{{\"collectionName\":\"{a}\",\"filter\":\"id >= 0\",\"limit\":2,\"consistencyLevel\":\"Strong\"}}")).await.unwrap();
            seen.extend(s.profiler_poll().await.unwrap());
            if seen.iter().any(|x| x.text.contains(a)) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        let q = seen.iter().find(|x| x.text.contains(a));
        if let Some(q) = q {
            assert!(q.duration_ms.unwrap() >= 1000.0, "{q:?}");
            assert_eq!(q.database.as_deref(), Some("default"));
        } else {
            eprintln!("no slow query this time: {seen:?}");
        }
        // What was seen isn't seen again.
        let again = s.profiler_poll().await.unwrap();
        assert!(!again
            .iter()
            .any(|x| q.is_some_and(|q| q.time == x.time && q.text == x.text)));
        s.profiler_stop().await.unwrap();
        assert!(s.profiler_poll().await.is_err());
        s.processes().await.unwrap();
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn snapshots_on_3_0_and_the_reason_on_2_x() {
    use dbine_driver::BackupAction;
    let Some(url) = url() else { return };
    let (a, restored) = ("dbine_op_snap", "dbine_op_snap_back");
    drop_all(&url, None, &[a, restored], &[]).await;
    let d = &dbine_driver_milvus::drivers()[0];
    let opts = |pairs: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let backup = d
        .backup_script(&BackupAction::Backup {
            database: None,
            options: opts(&[("collection", a), ("name", "dbine_op_s1")]),
        })
        .unwrap();
    let mut s = connect(&cfg(&url, false), None).await.unwrap();
    if major(&mut s).await < 3 {
        let e = s.backups(Some("default")).await.unwrap_err().to_string();
        assert!(e.contains("milvus-backup") && e.contains("3.0"), "{e}");
        let e = run(&mut s, &backup).await.unwrap_err().to_string();
        assert!(e.contains("llegaron en Milvus 3.0"), "{e}");
        return;
    }
    let test = async {
        seed_n(&mut s, a, 10).await;
        run(
            &mut s,
            &format!("POST /v2/vectordb/collections/flush\n{{\"collectionName\":\"{a}\"}}"),
        )
        .await
        .unwrap();
        run(&mut s, &backup).await.expect("snapshot");
        let list = s.backups(Some("default")).await.unwrap();
        let e = list
            .iter()
            .find(|e| e.id == format!("{a}/dbine_op_s1"))
            .unwrap_or_else(|| panic!("{list:?}"));
        assert!(e.restorable && e.started.is_some());
        let restore = d
            .backup_script(&BackupAction::Restore {
                source: e.id.clone(),
                database: None,
                options: opts(&[("target", restored)]),
            })
            .unwrap();
        run(&mut s, &restore).await.expect("restore");
        let mut found = false;
        for _ in 0..40 {
            let out = run(&mut s, "POST /v2/vectordb/collections/list")
                .await
                .unwrap();
            if out
                .results
                .iter()
                .flat_map(|r| r.rows.iter())
                .any(|r| r.iter().any(|c| c == &serde_json::json!(restored)))
            {
                found = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert!(found, "the restored collection");
        let drop = d
            .backup_script(&BackupAction::Delete {
                source: e.id.clone(),
            })
            .unwrap();
        // The restore pins the snapshot until it ends.
        let mut dropped = Err(dbine_driver::Error::Query(String::new()));
        for _ in 0..40 {
            dropped = run(&mut s, &drop).await;
            if dropped.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        dropped.expect("drop snapshot");
        assert!(!s
            .backups(Some("default"))
            .await
            .unwrap()
            .iter()
            .any(|x| x.id == e.id));
    };
    let cleanup = async {
        if let Ok(mut s) = connect(&cfg(&url, false), None).await {
            for _ in 0..40 {
                let r = run(&mut s, &format!("POST /v2/vectordb/snapshots/drop\n{{\"collectionName\":\"{a}\",\"snapshotName\":\"dbine_op_s1\"}}")).await;
                if r.is_ok() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        drop_all(&url, None, &[a, restored], &[]).await;
    };
    guarded(test, cleanup).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_function_catalog_follows_the_version() {
    let Some(url) = url() else { return };
    let mut s = connect(&cfg(&url, false), None).await.unwrap();
    let three = major(&mut s).await >= 3;
    let f = s.function_catalog().await.unwrap();
    assert!(f.iter().any(|x| x.name == "json_contains"));
    assert!(f.iter().any(|x| x.name == "ST_DWITHIN"));
    assert_eq!(f.iter().any(|x| x.name == "orderByFields"), three);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn renames_and_dependencies() {
    use dbine_driver::rename::{RenameRequest, RenameTarget};
    let Some(url) = url() else { return };
    let (a, b, alias, alias2, db) = (
        "dbine_op_rn",
        "dbine_op_rn2",
        "dbine_op_rn_alias",
        "dbine_op_rn_alias2",
        "dbine_op_rn_db",
    );
    let cleanup = || async {
        drop_all(&url, None, &[a, b], &[alias, alias2]).await;
        drop_all(&url, Some(db), &[a, b], &[]).await;
        if let Ok(mut s) = connect(&cfg(&url, false), None).await {
            let _ = s.drop_database(db).await;
        }
    };
    cleanup().await;
    let test = async {
        let d = &dbine_driver_milvus::drivers()[0];
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed_n(&mut s, a, 3).await;
        run(&mut s, &format!("POST /v2/vectordb/aliases/create\n{{\"aliasName\":\"{alias}\",\"collectionName\":\"{a}\"}}")).await.unwrap();
        let t = |kind: &str, name: &str, column: Option<&str>| dbine_driver::DependencyTarget {
            object: object(kind, name),
            column: column.map(str::to_string),
        };
        // A collection's alias, an alias's collection, a field's index.
        let deps = s
            .dependents(&t("collection", a, None), &scan())
            .await
            .unwrap();
        assert_eq!(
            deps.items
                .iter()
                .map(|x| x.name.as_str())
                .collect::<Vec<_>>(),
            [alias]
        );
        let uses = s
            .references(&t("alias", alias, None), &scan())
            .await
            .unwrap();
        assert_eq!(uses.items[0].name, a);
        let v = s
            .dependents(&t("collection", a, Some("v")), &scan())
            .await
            .unwrap();
        assert!(
            v.items[0].detail.as_deref().unwrap().contains("v_hnsw"),
            "{v:?}"
        );
        let g = s
            .lineage_graph("default", &Default::default(), &scan())
            .await
            .unwrap();
        assert!(g
            .edges
            .iter()
            .any(|e| e.from.name == a && e.to.name == alias));

        // The alias: made again, the old one dropped.
        let def = s.definition(&object("alias", alias)).await.unwrap();
        let req = RenameRequest {
            target: RenameTarget::Object {
                object: object("alias", alias),
                parent: None,
            },
            new_name: alias2.into(),
            table: None,
            definition: def,
        };
        for stmt in d.rename_script(&req).unwrap().statements {
            run(&mut s, &stmt).await.expect(&stmt);
        }
        let uses = s
            .references(&t("alias", alias2, None), &scan())
            .await
            .unwrap();
        assert_eq!(uses.items[0].name, a);
        // The collection, here (the alias follows it)…
        let req = RenameRequest {
            target: RenameTarget::Object {
                object: object("collection", a),
                parent: None,
            },
            new_name: b.into(),
            table: None,
            definition: None,
        };
        for stmt in d.rename_script(&req).unwrap().statements {
            run(&mut s, &stmt).await.expect(&stmt);
        }
        let uses = s
            .references(&t("alias", alias2, None), &scan())
            .await
            .unwrap();
        assert_eq!(uses.items[0].name, b);
        // …and into another database, once its alias is gone.
        run(
            &mut s,
            &format!("POST /v2/vectordb/aliases/drop\n{{\"aliasName\":\"{alias2}\"}}"),
        )
        .await
        .unwrap();
        s.create_database(db).await.unwrap();
        let req = RenameRequest {
            target: RenameTarget::Object {
                object: object("collection", b),
                parent: None,
            },
            new_name: format!("{db}.{a}"),
            table: None,
            definition: None,
        };
        for stmt in d.rename_script(&req).unwrap().statements {
            run(&mut s, &stmt).await.expect(&stmt);
        }
        let mut in_db = connect(&cfg(&url, false), Some(db)).await.unwrap();
        let names: Vec<String> = in_db
            .list_objects()
            .await
            .unwrap()
            .into_iter()
            .map(|o| o.name)
            .collect();
        assert!(names.contains(&a.to_string()), "{names:?}");
        // What Milvus doesn't rename.
        assert!(d
            .rename_database_script(db, "otra", &[])
            .unwrap_err()
            .to_string()
            .contains("no renombra bases"));
    };
    guarded(test, cleanup()).await;
}
