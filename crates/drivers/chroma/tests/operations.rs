//! The server's side against a real Chroma: the monitor, the health checks,
//! the properties, index usage, functions, rename, permissions,
//! dependencies and backups. Reads `DBINE_TEST_CHROMA_URL` and, for the
//! checks with a key, `DBINE_TEST_CHROMA_KEY_URL` (the recipe is in
//! `integration.rs`). Every collection and database a test makes is named
//! `dbine_ops_*` and is dropped at the end, even when a check fails;
//! nothing else is touched.
//!
//! No test writes a list of booleans into metadata: Chroma 1.4.4 leaves
//! those behind when a collection is dropped, and new records pick them up.
//!
//! ```sh
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 DBINE_TEST_CHROMA_KEY_URL=http://127.0.0.1:25069 \
//!   cargo test -p dbine-driver-chroma --test operations -- --ignored
//! ```

use dbine_driver::health::Severity;
use dbine_driver::{ConnectionConfig, Error, QueryOutcome, Session};
use futures::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;

const DB: &str = "default_database";

fn cfg(url: &str, key: Option<&str>, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "chroma".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    if let Some(k) = key {
        c.options.insert("api_key".into(), k.into());
    }
    c
}

async fn connect(url: &str) -> Box<dyn Session> {
    dbine_driver_chroma::drivers()[0]
        .connect(&cfg(url, None, false), None)
        .await
        .expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

/// Makes `name` (cosine) with three records of dimension 3.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /collections
{{"name":"{name}","configuration":{{"hnsw":{{"space":"cosine","max_neighbors":24,"ef_construction":120}}}}}}

POST /collections/{name}/add
{{"ids":["a","b","c"],"embeddings":[[0.1,0.2,0.3],[0.3,0.2,0.1],[0.2,0.2,0.2]],
  "documents":["uno","dos","tres"],"metadatas":[{{"genre":"essay","n":1}},{{"genre":"novel","n":2}},{{"n":3}}]}}"#
        ),
    )
    .await
    .expect("seed");
}

/// Drops the collections and databases a test made: only `dbine_ops_*`.
async fn clean(url: &str, collections: &[&str], databases: &[&str]) {
    let mut s = connect(url).await;
    for c in collections {
        assert!(c.starts_with("dbine_ops_"), "not a test collection: {c}");
        let _ = run(&mut s, &format!("DELETE /collections/{c}")).await;
    }
    for d in databases {
        assert!(d.starts_with("dbine_ops_"), "not a test database: {d}");
        let _ = run(&mut s, &format!("DELETE /databases/{d}")).await;
    }
}

/// Runs `body` and cleans up after it, whether it passed or not.
async fn with_cleanup<F: Future<Output = ()>>(
    url: &str,
    collections: &[&str],
    databases: &[&str],
    body: F,
) {
    clean(url, collections, databases).await;
    let result = AssertUnwindSafe(body).catch_unwind().await;
    clean(url, collections, databases).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn url() -> Option<String> {
    let url = std::env::var("DBINE_TEST_CHROMA_URL").ok();
    if url.is_none() {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
    }
    url
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_monitor_shows_what_the_api_gives() {
    let Some(url) = url() else { return };
    let c = "dbine_ops_monitor";
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c).await;
        let m = s.monitor().await.expect("monitor");
        let metric = |k: &str| {
            m.metrics
                .iter()
                .find(|x| x.key == k)
                .unwrap_or_else(|| panic!("no {k}: {:?}", m.metrics))
        };
        assert!(metric("heartbeat_ms").value.is_some_and(|v| v > 0.0));
        assert!(metric("collections").value.is_some_and(|v| v >= 1.0));
        assert!(metric("databases").value.is_some_and(|v| v >= 1.0));
        let info = |l: &str| m.info.iter().find(|(k, _)| k == l).map(|(_, v)| v.clone());
        assert_eq!(info("Ejecutor").as_deref(), Some("listo"));
        assert_eq!(info("Registro de escrituras").as_deref(), Some("listo"));
        assert!(info("Registros por pedido, como máximo").is_some());
        let t = &m.tables[0];
        let row = t
            .rows
            .iter()
            .find(|r| r[0] == c)
            .unwrap_or_else(|| panic!("no row for {c}: {:?}", t.rows));
        assert_eq!(row[1], 3, "{row:?}");
        assert_eq!(row[2], 3, "{row:?}");
        assert_eq!(row[3], "hnsw", "{row:?}");
        assert_eq!(row[4], "cosine", "{row:?}");
        // Chroma's own server: nothing unindexed to tell, and why.
        assert!(row[5].is_null());
        assert!(
            m.notes.iter().any(|n| n.contains("/metrics")),
            "{:?}",
            m.notes
        );
        assert!(
            m.notes.iter().any(|n| n.contains("indexing_status")),
            "{:?}",
            m.notes
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_health_checks_find_what_is_there() {
    let Some(url) = url() else { return };
    let (emptied, fresh, off) = ("dbine_ops_emptied", "dbine_ops_fresh", "dbine_ops_keys_off");
    with_cleanup(&url, &[emptied, fresh, off], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, emptied).await;
        run(
            &mut s,
            &format!(
                "POST /collections/{emptied}/delete\n{{\"ids\":[\"a\",\"b\",\"c\"]}}\n\nPOST /collections\n{{\"name\":\"{fresh}\"}}"
            ),
        )
        .await
        .expect("emptied and fresh");
        run(
            &mut s,
            &format!(
                r##"POST /collections
{{"name":"{off}","schema":{{"defaults":{{}},"keys":{{
  "t":{{"string":{{"string_inverted_index":{{"enabled":false,"config":{{}}}}}}}},
  "#document":{{"string":{{"fts_index":{{"enabled":false,"config":{{}}}}}}}}}}}}}}

POST /collections/{off}/add
{{"ids":["x"],"embeddings":[[0.5,0.5]],"metadatas":[{{"t":"hidden","n":1}}]}}"##
            ),
        )
        .await
        .expect("keys off");
        let checks = s.health_checks(DB).await.expect("health");
        let find = |id: &str| {
            checks
                .iter()
                .find(|c| c.id == id)
                .unwrap_or_else(|| panic!("no {id}: {checks:?}"))
        };
        assert_eq!(find("server").severity, Severity::Ok);
        assert_eq!(find("api_key").severity, Severity::Warning);
        let e = find("collections_empty");
        assert!(e.objects.iter().any(|o| o == emptied), "{e:?}");
        assert!(!e.objects.iter().any(|o| o == fresh), "{e:?}");
        assert!(find("collections_unwritten")
            .objects
            .iter()
            .any(|o| o == fresh));
        assert!(find("keys_not_indexed")
            .objects
            .contains(&format!("{off}.t")));
        assert!(find("document_fts_off")
            .objects
            .iter()
            .any(|o| o == off));
        // What the check says, the server does: a where on the key fails.
        let e = run(
            &mut s,
            &format!("POST /collections/{off}/get\n{{\"where\":{{\"t\":\"hidden\"}}}}"),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("indexing is disabled"), "{e}");
        // The fix drops the emptied collection; only ours is run here.
        let fix = e_fix(&checks, emptied);
        run(&mut s, &fix).await.expect("fix");
        let again = s.health_checks(DB).await.expect("health");
        assert!(!again
            .iter()
            .any(|c| c.id == "collections_empty" && c.objects.iter().any(|o| o == emptied)));

        // With a key, to this machine: the key check is fine.
        if let Ok(key_url) = std::env::var("DBINE_TEST_CHROMA_KEY_URL") {
            let mut k = dbine_driver_chroma::drivers()[0]
                .connect(&cfg(&key_url, Some("test-token-123"), false), None)
                .await
                .expect("connect with the key");
            let checks = k.health_checks(DB).await.expect("health with the key");
            let key = checks.iter().find(|c| c.id == "api_key").unwrap();
            assert_eq!(key.severity, Severity::Ok, "{key:?}");
        }
    })
    .await;
}

/// The request of the empty-collections fix that drops `name`.
fn e_fix(checks: &[dbine_driver::health::HealthCheck], name: &str) -> String {
    let fix = checks
        .iter()
        .find(|c| c.id == "collections_empty")
        .and_then(|c| c.fix.clone())
        .expect("a fix");
    fix.split("\n\n")
        .find(|r| r.trim() == format!("DELETE /collections/{name}?dbine_records_first=true"))
        .unwrap_or_else(|| panic!("no request for {name}: {fix}"))
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_properties_say_what_chroma_knows() {
    let Some(url) = url() else { return };
    let db = "dbine_ops_props";
    with_cleanup(&url, &[], &[db], async {
        let mut s = connect(&url).await;
        s.create_database(db).await.expect("create database");
        let p = s.database_properties(db).await.expect("properties");
        let value = |label: &str| {
            p.info
                .iter()
                .find(|i| i.label == label && i.group.is_empty())
                .map(|i| i.value.clone())
        };
        assert_eq!(value("Base de datos").as_deref(), Some(db));
        assert_eq!(value("Tenant").as_deref(), Some("default_tenant"));
        assert_eq!(value("Colecciones").as_deref(), Some("0"));
        assert_eq!(value("Id").map(|v| v.len()), Some(36), "{p:?}");
        assert!(p.fields.is_empty());
        assert!(p
            .info
            .iter()
            .any(|i| i.group == "Clave de API" && i.label == "Bases que alcanza"));
        // A database that isn't there is the server's error.
        assert!(s.database_properties("dbine_ops_nowhere").await.is_err());
        // Nothing to change.
        let e = s.alter_database(db, &Default::default()).await.unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    })
    .await;
}

fn collection(name: &str) -> dbine_driver::ObjectRef {
    dbine_driver::ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn index_usage_lists_the_definitions() {
    let Some(url) = url() else { return };
    let c = "dbine_ops_indexes";
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c).await;
        let r = s
            .index_usage(&collection(c))
            .await
            .expect("index usage")
            .expect("a report");
        let got: Vec<(&str, &str, bool)> = r
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.kind.as_str(), i.disabled))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "id", false),
                ("document", "fts_index", false),
                ("genre", "string_inverted_index", false),
                ("n", "int_inverted_index", false),
                ("embedding", "HNSW", false),
            ],
            "{r:?}"
        );
        let e = r.indexes.last().unwrap().vector.clone().unwrap();
        assert_eq!(e.metric.as_deref(), Some("cosine"));
        assert_eq!(e.params.get("m").map(String::as_str), Some("24"));
        assert_eq!(
            e.params.get("ef_construction").map(String::as_str),
            Some("120")
        );
        assert!(!r.stats_available);
        // Chroma's own server has no indexing_status: the note says only
        // that nothing is counted.
        assert_eq!(
            r.note.as_deref(),
            Some("Chroma no cuenta cuántas veces se usa cada índice.")
        );
        // The completion's catalog.
        let f = s.function_catalog().await.expect("functions");
        assert!(f.iter().any(|x| x.name == "$regex"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_collection_is_renamed_in_place() {
    let Some(url) = url() else { return };
    let (old, new) = ("dbine_ops_rename_old", "dbine_ops_rename_new");
    with_cleanup(&url, &[old, new], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, old).await;
        let id_of = |out: &QueryOutcome| {
            let r = &out.results[0];
            let at = r.columns.iter().position(|c| c.name == "id").unwrap();
            r.rows[0][at].clone()
        };
        let before = id_of(
            &run(&mut s, &format!("GET /collections/{old}"))
                .await
                .unwrap(),
        );
        let d = &dbine_driver_chroma::drivers()[0];
        let req = dbine_driver::RenameRequest {
            target: dbine_driver::RenameTarget::Object {
                object: collection(old),
                parent: None,
            },
            new_name: new.into(),
            table: None,
            definition: None,
        };
        let script = d.rename_script(&req).expect("script");
        // A read-only connection refuses it.
        let mut ro = dbine_driver_chroma::drivers()[0]
            .connect(&cfg(&url, None, true), None)
            .await
            .unwrap();
        let e = run(&mut ro, &script.statements[0]).await.unwrap_err();
        assert!(e.to_string().contains("solo lectura"), "{e}");
        for st in &script.statements {
            run(&mut s, st).await.expect("rename");
        }
        let after = run(&mut s, &format!("GET /collections/{new}"))
            .await
            .unwrap();
        assert_eq!(id_of(&after), before);
        let count = run(&mut s, &format!("GET /collections/{new}/count"))
            .await
            .unwrap();
        assert_eq!(count.results[0].rows[0][0], 3);
        assert!(run(&mut s, &format!("GET /collections/{old}"))
            .await
            .is_err());
        // A metadata key isn't renamed.
        let key = dbine_driver::RenameRequest {
            target: dbine_driver::RenameTarget::Column {
                table: collection(new),
                column: "genre".into(),
            },
            new_name: "kind".into(),
            table: None,
            definition: None,
        };
        assert!(matches!(d.rename_script(&key), Err(Error::Unsupported(_))));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn permissions_on_chromas_own_server() {
    let Some(url) = url() else { return };
    let (c, db) = ("dbine_ops_perms", "dbine_ops_perms_db");
    with_cleanup(&url, &[c], &[db], async {
        let mut s = connect(&url).await;
        seed(&mut s, c).await;
        let p = s.permissions(Some(DB)).await.expect("permissions");
        assert_eq!(p.create_database, dbine_driver::Access::Allowed);
        assert_eq!(p.drop_database, dbine_driver::Access::Allowed);
        assert!(p.backup.is_denied() && p.restore.is_denied(), "{p:?}");
        // A database without collections has nothing to ask about.
        s.create_database(db).await.unwrap();
        let p = s.permissions(Some(db)).await.expect("permissions");
        assert_eq!(p, dbine_driver::Permissions::default());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn dependencies_are_the_indexes() {
    let Some(url) = url() else { return };
    let c = "dbine_ops_deps";
    with_cleanup(&url, &[c], &[], async {
        let mut s = connect(&url).await;
        run(
            &mut s,
            &format!(
                r#"POST /collections
{{"name":"{c}","schema":{{"defaults":{{}},"keys":{{"hidden":{{"string":{{"string_inverted_index":{{"enabled":false,"config":{{}}}}}}}}}}}}}}

POST /collections/{c}/add
{{"ids":["a"],"embeddings":[[0.1,0.2]],"documents":["uno"],"metadatas":[{{"genre":"essay","hidden":"x"}}]}}"#
            ),
        )
        .await
        .expect("seed");
        let d = &dbine_driver_chroma::drivers()[0];
        assert!(d.supports_dependencies());
        let scan = dbine_driver::DependencyScan::new(d.info(), d.script_dialect(), false);
        let on = |column: Option<&str>| dbine_driver::DependencyTarget {
            object: collection(c),
            column: column.map(str::to_string),
        };
        let r = s.dependents(&on(Some("genre")), &scan).await.expect("genre");
        assert_eq!(r.items.len(), 1, "{r:?}");
        assert_eq!(r.items[0].relation, dbine_driver::Relation::Index);
        assert_eq!(
            r.items[0].detail.as_deref(),
            Some("índice string_inverted_index sobre genre")
        );
        let r = s.dependents(&on(Some("hidden")), &scan).await.unwrap();
        assert!(r.items.is_empty(), "{r:?}");
        let r = s.dependents(&on(Some("embedding")), &scan).await.unwrap();
        assert_eq!(r.items[0].detail.as_deref(), Some("índice HNSW (l2) sobre embedding"));
        // Nothing names a collection on Chroma's own server.
        let r = s.dependents(&on(None), &scan).await.unwrap();
        assert!(r.items.is_empty() && r.note.is_none(), "{r:?}");
        let r = s.references(&on(None), &scan).await.unwrap();
        assert!(r.items.is_empty() && r.external.is_empty());
        let g = s
            .lineage_graph(DB, &Default::default(), &scan)
            .await
            .expect("lineage");
        assert!(g.objects.iter().any(|o| o.name == c));
        assert!(g.edges.is_empty() && g.external.is_empty());
        let r = s.job_dependents(DB, &on(None), &scan).await.unwrap();
        assert!(r.jobs.is_empty() && !r.job_notes.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn backups_are_forks_that_chromas_own_server_refuses() {
    let Some(url) = url() else { return };
    let (c, gone) = ("dbine_ops_forked", "dbine_ops_fork_gone");
    with_cleanup(&url, &[c, gone], &[], async {
        let mut s = connect(&url).await;
        seed(&mut s, c).await;
        let d = &dbine_driver_chroma::drivers()[0];
        let spec = d.backup().expect("backups");
        assert!(!spec.history && spec.restore && spec.delete);
        let opts = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let fork = d
            .backup_script(&dbine_driver::BackupAction::Backup {
                database: Some(DB.into()),
                options: opts(&[("collection", c)]),
            })
            .unwrap();
        // Chroma's own server doesn't fork, and says only Chroma Cloud does.
        let e = run(&mut s, &fork).await.unwrap_err();
        assert!(e.to_string().contains("solo Chroma Cloud"), "{e}");
        let restore = d
            .backup_script(&dbine_driver::BackupAction::Restore {
                source: c.into(),
                database: Some(DB.into()),
                options: opts(&[("into", "dbine_ops_restored")]),
            })
            .unwrap();
        let e = run(&mut s, &restore).await.unwrap_err();
        assert!(e.to_string().contains("solo Chroma Cloud"), "{e}");
        // A read-only connection doesn't even send it.
        let mut ro = dbine_driver_chroma::drivers()[0]
            .connect(&cfg(&url, None, true), None)
            .await
            .unwrap();
        let e = run(&mut ro, &fork).await.unwrap_err();
        assert!(e.to_string().contains("solo lectura"), "{e}");
        // Deleting a fork drops its collection.
        run(
            &mut s,
            &format!("POST /collections\n{{\"name\":\"{gone}\"}}"),
        )
        .await
        .unwrap();
        let delete = d
            .backup_script(&dbine_driver::BackupAction::Delete {
                source: gone.into(),
            })
            .unwrap();
        run(&mut s, &delete).await.expect("delete");
        assert!(run(&mut s, &format!("GET /collections/{gone}"))
            .await
            .is_err());
        // Forks aren't listed.
        assert!(matches!(s.backups(None).await, Err(Error::Unsupported(_))));
    })
    .await;
}
