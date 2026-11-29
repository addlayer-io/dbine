//! The database's upkeep against real LanceDB folders: the console's
//! maintenance statements, backups (versions and tags), jobs (optimize,
//! compaction, pruning, index updates), health checks, the monitor, the
//! properties, index usage, renames, dependencies (shallow clones), plans,
//! the function catalog, permissions and what LanceDB has not. Each test
//! makes its own temp dir and it goes at the end.

// Namespaces and the MCP read path, in this binary: each test file links
// all of LanceDB and DataFusion, which CI's runner pays in time and disk.
#[path = "ops/namespaces.rs"]
mod namespaces;
#[path = "ops/read_only.rs"]
mod read_only;

use dbine_driver::{
    health::Severity, BackupAction, ConnectionConfig, Error, ObjectRef, QueryOutcome, Session,
};
use serde_json::Value;
use std::collections::BTreeMap;

fn cfg(dir: &std::path::Path, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.to_string_lossy().into_owned(),
        read_only,
        ..Default::default()
    }
}

fn driver() -> std::sync::Arc<dyn dbine_driver::Driver> {
    dbine_driver_lancedb::drivers().remove(0)
}

async fn connect(dir: &std::path::Path) -> Box<dyn Session> {
    driver().connect(&cfg(dir, false), None).await.unwrap()
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

async fn ok(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    run(s, text).await.unwrap_or_else(|e| panic!("{text}: {e}"))
}

async fn count(s: &mut Box<dyn Session>, table: &str) -> Value {
    ok(s, &format!("SELECT count(*) FROM {table}"))
        .await
        .results[0]
        .rows[0][0]
        .clone()
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: name.into(),
    }
}

fn scan() -> dbine_driver::DependencyScan {
    let d = driver();
    dbine_driver::DependencyScan::new(d.info(), d.script_dialect(), false)
}

fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// `docs`: a key, a title with a BTREE index and a 4-dimension vector, in
/// four inserts (four fragments) and a delete that leaves one deleted row in
/// the first.
async fn docs(s: &mut Box<dyn Session>) {
    for q in [
        "CREATE TABLE docs (id BIGINT NOT NULL, title VARCHAR, vec FLOAT[4], PRIMARY KEY (id))",
        "INSERT INTO docs VALUES (1, 'a cat', [1, 0, 0, 0]), (2, 'a dog', [0, 1, 0, 0])",
        "CREATE INDEX title_idx ON docs (title) USING BTREE",
        "INSERT INTO docs VALUES (3, 'a bird', [0, 0, 1, 0])",
        "INSERT INTO docs VALUES (4, 'a fish', [0, 0, 0, 1])",
        "INSERT INTO docs VALUES (5, 'a cow', [1, 1, 0, 0])",
        "DELETE FROM docs WHERE id = 2",
    ] {
        ok(s, q).await;
    }
}

async fn fragments(s: &mut Box<dyn Session>, t: &str) -> f64 {
    let m = s.monitor().await.unwrap();
    let tables = m.tables.iter().find(|t| t.key == "tables").unwrap();
    let i = tables
        .columns
        .iter()
        .position(|c| c == "Fragmentos")
        .unwrap();
    let row = tables.rows.iter().find(|r| r[0] == t).unwrap();
    row[i].as_f64().unwrap()
}

#[tokio::test]
async fn the_console_keeps_the_table_up() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    let before = fragments(&mut s, "docs").await;
    assert!(before >= 3.0);
    let out = ok(&mut s, "OPTIMIZE docs COMPACT").await;
    assert!(
        out.messages.iter().any(|m| m.contains("Compactación")),
        "{:?}",
        out.messages
    );
    // Lance compacts the fragments an index covers apart from the others.
    assert!(fragments(&mut s, "docs").await < before);
    assert_eq!(count(&mut s, "docs").await, Value::from(4));
    ok(&mut s, "OPTIMIZE docs INDEX").await;
    // Once the index covers every row, they all merge.
    ok(&mut s, "OPTIMIZE docs COMPACT").await;
    assert_eq!(fragments(&mut s, "docs").await, 1.0);
    ok(&mut s, "OPTIMIZE docs INDEX title_idx RETRAIN").await;
    assert!(run(&mut s, "OPTIMIZE docs INDEX nope").await.is_err());
    ok(&mut s, "OPTIMIZE docs PRUNE OLDER THAN 1 MINUTES").await;
    ok(&mut s, "OPTIMIZE docs").await;

    // Tags and restores.
    ok(&mut s, "CREATE TAG 'four' ON docs").await;
    ok(&mut s, "DELETE FROM docs").await;
    assert_eq!(count(&mut s, "docs").await, Value::from(0));
    ok(&mut s, "RESTORE TABLE docs TO TAG 'four'").await;
    assert_eq!(count(&mut s, "docs").await, Value::from(4));
    assert!(run(&mut s, "CREATE TAG 'four' ON docs").await.is_err());
    ok(&mut s, "DROP TAG 'four' ON docs").await;
    assert!(run(&mut s, "DROP TAG 'four' ON docs").await.is_err());
    // Version 1 is the empty table LanceDB made.
    ok(&mut s, "RESTORE TABLE docs TO VERSION 1").await;
    assert_eq!(count(&mut s, "docs").await, Value::from(0));

    // Configuration and metadata, by key.
    ok(&mut s, "ALTER TABLE docs SET CONFIG ('a' = '1', 'b' = '2')").await;
    ok(&mut s, "ALTER TABLE docs UNSET CONFIG ('a')").await;
    ok(
        &mut s,
        "ALTER TABLE docs SET METADATA ('owner' = 'ana', 'x' = 'y')",
    )
    .await;
    ok(&mut s, "ALTER TABLE docs UNSET METADATA ('x')").await;
    let p = s.database_properties("default").await.unwrap();
    let cfg_json: Value = serde_json::from_str(&p.values["config:docs"]).unwrap();
    assert_eq!(cfg_json, serde_json::json!({ "b": "2" }));
    let md: Value = serde_json::from_str(&p.values["metadata:docs"]).unwrap();
    assert_eq!(md, serde_json::json!({ "owner": "ana" }));
    ok(&mut s, "ALTER TABLE docs REPLACE CONFIG ('c' = '3')").await;
    let p = s.database_properties("default").await.unwrap();
    let cfg_json: Value = serde_json::from_str(&p.values["config:docs"]).unwrap();
    assert_eq!(cfg_json, serde_json::json!({ "c": "3" }));

    // A read-only connection refuses them all.
    let mut ro = driver()
        .connect(&cfg(dir.path(), true), None)
        .await
        .unwrap();
    for w in [
        "OPTIMIZE docs",
        "CREATE TAG 't' ON docs",
        "DROP TAG 't' ON docs",
        "RESTORE TABLE docs TO VERSION 1",
        "ALTER TABLE docs SET CONFIG ('a' = '1')",
    ] {
        let e = run(&mut ro, w).await.unwrap_err().to_string();
        assert!(e.contains("solo lectura"), "{w}: {e}");
    }
}

#[tokio::test]
async fn backups_are_versions_and_tags() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    let d = driver();
    let spec = d.backup().expect("backups");
    assert!(spec.history && spec.restore && spec.delete && !spec.server_wide);
    let keys: Vec<&str> = spec.backup_options.iter().map(|f| f.key).collect();
    assert_eq!(keys, ["table", "tag", "version"]);
    let keys: Vec<&str> = spec.restore_options.iter().map(|f| f.key).collect();
    assert_eq!(keys, ["target"]);
    assert!(!spec.note.is_empty());

    // A tag on the current version, made by the script the tab runs.
    let tag = d
        .backup_script(&BackupAction::Backup {
            database: Some("default".into()),
            options: opts(&[("table", "docs"), ("tag", "before-cleanup")]),
        })
        .unwrap();
    assert_eq!(tag, "CREATE TAG 'before-cleanup' ON \"docs\";\n");
    ok(&mut s, &tag).await;
    let at = d
        .backup_script(&BackupAction::Backup {
            database: None,
            options: opts(&[("table", "docs"), ("tag", "v2"), ("version", "2")]),
        })
        .unwrap();
    assert_eq!(at, "CREATE TAG 'v2' ON \"docs\" AT VERSION 2;\n");
    ok(&mut s, &at).await;
    for bad in [
        opts(&[("tag", "x")]),
        opts(&[("table", "docs")]),
        opts(&[("table", "docs"), ("tag", "x"), ("version", "two")]),
    ] {
        assert!(d
            .backup_script(&BackupAction::Backup {
                database: None,
                options: bad
            })
            .is_err());
    }

    let list = s.backups(Some("default")).await.unwrap();
    let ids: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
    assert!(ids.contains(&"docs#before-cleanup"), "{ids:?}");
    assert!(ids.contains(&"docs#v2"), "{ids:?}");
    assert!(ids.contains(&"docs@1"), "{ids:?}");
    let tag = list.iter().find(|e| e.id == "docs#v2").unwrap();
    assert_eq!(tag.database.as_deref(), Some("docs"));
    assert_eq!(tag.kind.as_deref(), Some("etiqueta"));
    assert!(tag.restorable);
    assert!(tag.details.iter().any(|(k, v)| k == "Versión" && v == "2"));
    let latest = list
        .iter()
        .filter(|e| e.kind.as_deref() == Some("versión"))
        .max_by_key(|e| e.id.rsplit('@').next().unwrap().parse::<u64>().unwrap())
        .unwrap();
    assert_eq!(latest.status.as_deref(), Some("actual"));
    assert!(latest.size.is_some() && latest.started.is_some());
    assert!(latest.details.iter().any(|(k, v)| k == "Filas" && v == "4"));
    assert!(latest.details.iter().any(|(k, _)| k == "Operación"));

    // Restore in place, from a version and from a tag.
    ok(&mut s, "DELETE FROM docs").await;
    let r = d
        .backup_script(&BackupAction::Restore {
            source: "docs#before-cleanup".into(),
            database: Some("default".into()),
            options: opts(&[]),
        })
        .unwrap();
    assert_eq!(r, "RESTORE TABLE \"docs\" TO TAG 'before-cleanup';\n");
    ok(&mut s, &r).await;
    assert_eq!(count(&mut s, "docs").await, Value::from(4));
    let r = d
        .backup_script(&BackupAction::Restore {
            source: "docs@2".into(),
            database: None,
            options: opts(&[("target", "")]),
        })
        .unwrap();
    assert_eq!(r, "RESTORE TABLE \"docs\" TO VERSION 2;\n");
    // Into a new table: a shallow clone at that version.
    let r = d
        .backup_script(&BackupAction::Restore {
            source: "docs#before-cleanup".into(),
            database: None,
            options: opts(&[("target", "docs_then")]),
        })
        .unwrap();
    assert_eq!(
        r,
        "CREATE TABLE \"docs_then\" CLONE \"docs\" AT TAG 'before-cleanup';\n"
    );
    ok(&mut s, &r).await;
    assert_eq!(count(&mut s, "docs_then").await, Value::from(4));
    for bad in ["docs", "docs@x", "@3", "docs#", "docs@1@2"] {
        assert!(
            d.backup_script(&BackupAction::Restore {
                source: bad.into(),
                database: None,
                options: opts(&[]),
            })
            .is_err(),
            "{bad}"
        );
    }

    // Deleting: a tag is dropped; a version alone isn't.
    let del = d
        .backup_script(&BackupAction::Delete {
            source: "docs#v2".into(),
        })
        .unwrap();
    assert_eq!(del, "DROP TAG 'v2' ON \"docs\";\n");
    ok(&mut s, &del).await;
    let e = d
        .backup_script(&BackupAction::Delete {
            source: "docs@2".into(),
        })
        .unwrap_err();
    assert!(
        matches!(&e, Error::Unsupported(m) if m.contains("PRUNE")),
        "{e:?}"
    );
    let ids: Vec<String> = s
        .backups(None)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert!(!ids.contains(&"docs#v2".to_string()), "{ids:?}");
}

#[tokio::test]
async fn each_table_has_its_upkeep_as_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    assert!(driver().capabilities().jobs);
    let list = s.jobs().await.unwrap();
    let ids: Vec<&str> = list.jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(
        ids,
        ["optimize:docs", "compact:docs", "prune:docs", "index:docs"]
    );
    assert!(!list.notes.is_empty());
    let compact = &list.jobs[1];
    assert!(compact.can_run && !compact.can_stop && !compact.can_enable);
    assert!(compact.has_history && compact.has_script);
    assert_eq!(compact.group.as_deref(), Some("docs"));
    assert!(compact.schedule.is_none() && compact.enabled);
    let prune = &list.jobs[2];
    assert!(prune.can_enable && !prune.enabled && prune.schedule.is_none());

    // The script, the detail and a run.
    assert_eq!(
        s.job_script("compact:docs").await.unwrap(),
        "OPTIMIZE \"docs\" COMPACT;"
    );
    assert_eq!(
        s.job_script("prune:docs").await.unwrap(),
        "OPTIMIZE \"docs\" PRUNE OLDER THAN 7 DAYS;"
    );
    assert_eq!(
        s.job_script("index:docs").await.unwrap(),
        "OPTIMIZE \"docs\" INDEX;"
    );
    assert_eq!(
        s.job_script("optimize:docs").await.unwrap(),
        "OPTIMIZE \"docs\";"
    );
    let d = s.job_detail("compact:docs").await.unwrap();
    assert_eq!(d.steps.len(), 1);
    assert_eq!(
        d.steps[0].command.as_deref(),
        Some("OPTIMIZE \"docs\" COMPACT;")
    );
    assert!(d.properties.iter().any(|p| p.label == "Fragmentos"));
    assert!(!d.notes.is_empty());
    assert!(s.job_runs("compact:docs", 10).await.unwrap().is_empty());
    let before = fragments(&mut s, "docs").await;
    s.run_job("compact:docs").await.unwrap();
    assert!(fragments(&mut s, "docs").await < before);
    let runs = s.job_runs("compact:docs", 10).await.unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].outcome, dbine_driver::JobOutcome::Succeeded);
    assert!(runs[0].started.is_some());
    let j = s
        .jobs()
        .await
        .unwrap()
        .jobs
        .into_iter()
        .find(|j| j.id == "compact:docs")
        .unwrap();
    assert_eq!(j.last_outcome, Some(dbine_driver::JobOutcome::Succeeded));
    // The index job's history is the index builds.
    assert!(!s.job_runs("index:docs", 10).await.unwrap().is_empty());
    s.run_job("index:docs").await.unwrap();
    s.run_job("optimize:docs").await.unwrap();
    s.run_job("prune:docs").await.unwrap();
    assert!(s.job_runs("prune:docs", 10).await.unwrap().is_empty());

    // The prune job's schedule is Lance's auto cleanup.
    s.set_job_enabled("prune:docs", true).await.unwrap();
    let j = s.job_detail("prune:docs").await.unwrap().job;
    assert!(j.enabled);
    assert!(
        j.schedule.as_deref().is_some_and(|s| s.contains("20")),
        "{:?}",
        j.schedule
    );
    let p = s.database_properties("default").await.unwrap();
    let c: Value = serde_json::from_str(&p.values["config:docs"]).unwrap();
    assert_eq!(c["lance.auto_cleanup.interval"], "20");
    s.set_job_enabled("prune:docs", false).await.unwrap();
    assert!(!s.job_detail("prune:docs").await.unwrap().job.enabled);
    for e in [
        s.set_job_enabled("compact:docs", false).await.unwrap_err(),
        s.stop_job("compact:docs").await.unwrap_err(),
        s.run_job_from("compact:docs", "1").await.unwrap_err(),
        s.clear_job_history("compact:docs").await.unwrap_err(),
    ] {
        assert!(
            matches!(&e, Error::Unsupported(m) if m.contains("LanceDB")),
            "{e:?}"
        );
    }
    for bad in ["compact:", "vacuum:docs", "compact:nope", "docs"] {
        assert!(s.job_detail(bad).await.is_err(), "{bad}");
        assert!(s.run_job(bad).await.is_err(), "{bad}");
    }
    // A job and its table, both ways.
    let deps = s
        .job_dependents(
            "default",
            &dbine_driver::DependencyTarget {
                object: table("docs"),
                column: None,
            },
            &scan(),
        )
        .await
        .unwrap();
    assert_eq!(deps.jobs.len(), 4);
    let refs = s
        .job_references("default", "compact:docs", &scan())
        .await
        .unwrap();
    assert_eq!(refs.items.len(), 1);
    assert_eq!(refs.items[0].name, "docs");
    // Read-only: nothing runs.
    let mut ro = driver()
        .connect(&cfg(dir.path(), true), None)
        .await
        .unwrap();
    let j = ro.jobs().await.unwrap();
    assert!(j.jobs.iter().all(|j| !j.can_run && !j.can_enable));
    assert!(ro.run_job("compact:docs").await.is_err());
    assert!(ro.set_job_enabled("prune:docs", true).await.is_err());
}

#[tokio::test]
async fn the_health_checks_point_to_their_fixes() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    // A fifth fragment; the third goes whole (a fragment with every row
    // deleted is dropped), the first keeps its deleted row.
    ok(&mut s, "INSERT INTO docs VALUES (6, 'x', [0, 0, 0, 0])").await;
    ok(&mut s, "DELETE FROM docs WHERE id = 3").await;
    let checks = s.health_checks("default").await.unwrap();
    let get = |id: &str| {
        checks
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("no {id}: {checks:?}"))
            .clone()
    };
    for id in ["small_files", "deleted_rows", "unindexed_rows"] {
        let c = get(id);
        assert!(c.severity > Severity::Ok, "{c:?}");
        assert!(!c.title.is_empty() && !c.detail.is_empty());
        assert!(c.objects.iter().any(|o| o.starts_with("docs")), "{c:?}");
        let fix = c.fix.unwrap_or_else(|| panic!("{id} has no fix"));
        ok(&mut s, &fix).await;
    }
    assert_eq!(get("fragments").severity, Severity::Ok);
    // After the fixes they're fine.
    let checks = s.health_checks("default").await.unwrap();
    for id in ["small_files", "deleted_rows", "unindexed_rows", "fragments"] {
        let c = checks.iter().find(|c| c.id == id).unwrap();
        assert_eq!(c.severity, Severity::Ok, "{c:?}");
    }
    assert_eq!(count(&mut s, "docs").await, Value::from(4));
}

#[tokio::test]
async fn the_monitor_shows_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    assert!(driver().capabilities().monitor);
    let m = s.monitor().await.unwrap();
    let metric = |k: &str| {
        m.metrics
            .iter()
            .find(|x| x.key == k)
            .unwrap_or_else(|| panic!("no {k}"))
            .value
    };
    assert_eq!(metric("tables"), Some(1.0));
    assert_eq!(metric("rows"), Some(4.0));
    assert_eq!(metric("deleted_rows"), Some(1.0));
    assert!(metric("bytes").unwrap() > 0.0);
    assert!(metric("fragments").unwrap() >= 3.0);
    assert!(metric("unindexed_rows").unwrap() >= 1.0);
    let t = m.tables.iter().find(|t| t.key == "tables").unwrap();
    assert_eq!(t.rows.len(), 1);
    assert_eq!(t.rows[0][0], Value::from("docs"));
    assert!(m.info.iter().any(|(k, _)| k == "Ubicación"));
    assert!(!m.notes.is_empty());
    // Nothing of a server's: processes, sessions, the profiler.
    for e in [
        s.processes().await.map(|_| ()).unwrap_err(),
        s.cancel_query("1").await.unwrap_err(),
        s.blocking().await.map(|_| ()).unwrap_err(),
        s.kill_session("1").await.unwrap_err(),
        s.profiler_start(&Default::default())
            .await
            .map(|_| ())
            .unwrap_err(),
        s.profiler_poll().await.map(|_| ()).unwrap_err(),
    ] {
        assert!(
            matches!(&e, Error::Unsupported(m) if m.contains("LanceDB")),
            "{e:?}"
        );
    }
    assert!(!driver().supports_profiler());
}

#[tokio::test]
async fn the_properties_read_and_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    assert!(driver().capabilities().database_properties);
    let p = s.database_properties("default").await.unwrap();
    let info = |label: &str| {
        p.info
            .iter()
            .find(|i| i.label == label)
            .map(|i| i.value.clone())
    };
    assert_eq!(info("Tablas").as_deref(), Some("1"));
    assert!(info("Ubicación").is_some());
    let fact = |group: &str, label: &str| {
        p.info
            .iter()
            .find(|i| i.group == group && i.label == label)
            .map(|i| i.value.clone())
    };
    assert!(fact("docs", "Versión").is_some());
    assert!(fact("docs", "Formato de archivo").is_some_and(|f| f.contains("2.")));
    assert_eq!(fact("docs", "Filas").as_deref(), Some("4"));
    let keys: Vec<&str> = p.fields.iter().map(|f| f.key).collect();
    assert_eq!(keys, ["config:docs", "metadata:docs"]);
    assert_eq!(p.values["config:docs"], "{}");
    assert!(p.warnings.contains_key("config:docs"));

    // The script, then the change itself.
    let changes = opts(&[
        (
            "config:docs",
            r#"{"lance.auto_cleanup.interval": "10", "lance.auto_cleanup.older_than": "7days"}"#,
        ),
        ("metadata:docs", r#"{"owner": "ana"}"#),
    ]);
    let script = driver().alter_database_script("default", &changes).unwrap();
    assert_eq!(
        script,
        "ALTER TABLE \"docs\" REPLACE CONFIG ('lance.auto_cleanup.interval' = '10', 'lance.auto_cleanup.older_than' = '7days');\nALTER TABLE \"docs\" REPLACE METADATA ('owner' = 'ana');\n"
    );
    s.alter_database("default", &changes).await.unwrap();
    let p = s.database_properties("default").await.unwrap();
    let c: Value = serde_json::from_str(&p.values["config:docs"]).unwrap();
    assert_eq!(c["lance.auto_cleanup.interval"], "10");
    let m: Value = serde_json::from_str(&p.values["metadata:docs"]).unwrap();
    assert_eq!(m, serde_json::json!({ "owner": "ana" }));
    // The prune job follows it.
    let j = s.job_detail("prune:docs").await.unwrap().job;
    assert!(j.enabled && j.schedule.is_some_and(|s| s.contains("10")));
    for bad in [
        opts(&[("config:docs", "[1]")]),
        opts(&[("config:docs", r#"{"a": 1}"#)]),
        opts(&[("config:docs", "nope")]),
        opts(&[("other", "{}")]),
    ] {
        assert!(driver().alter_database_script("default", &bad).is_err());
    }
    let mut ro = driver()
        .connect(&cfg(dir.path(), true), None)
        .await
        .unwrap();
    assert!(ro.alter_database("default", &changes).await.is_err());
}

#[tokio::test]
async fn the_index_usage_counts_rows_not_hits() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    ok(
        &mut s,
        "INSERT INTO docs SELECT value + 10, 'n', [random(), random(), random(), random()] FROM generate_series(1, 256)",
    )
    .await;
    ok(
        &mut s,
        "CREATE INDEX vec_idx ON docs (vec) USING IVF_FLAT WITH (metric = 'cosine', num_partitions = 2)",
    )
    .await;
    ok(
        &mut s,
        "INSERT INTO docs VALUES (1000, 'late', [1, 1, 1, 1])",
    )
    .await;
    assert!(driver().supports_index_usage());
    let r = s
        .index_usage(&table("docs"))
        .await
        .unwrap()
        .expect("a report");
    assert!(!r.stats_available && !r.seek_scan_split && !r.writes_counted);
    let note = r.note.clone().unwrap();
    assert!(note.contains("no cuenta"), "{note}");
    assert!(
        note.contains("title_idx") && note.contains("vec_idx"),
        "{note}"
    );
    let names: Vec<&str> = r.indexes.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["title_idx", "vec_idx"]);
    let v = &r.indexes[1];
    assert_eq!(v.kind, "IVF_FLAT");
    assert_eq!(v.key_columns, ["vec"]);
    assert!(v.size_kb.is_some());
    let vi = v.vector.as_ref().unwrap();
    assert_eq!(vi.metric.as_deref(), Some("cosine"));
}

#[tokio::test]
async fn columns_are_renamed_and_local_tables_are_not() {
    use dbine_driver::rename::{RenameRequest, RenameTarget};
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    let d = driver();
    let spec = d.rename_spec().expect("rename");
    assert!(spec.columns && !spec.indexes && spec.kinds == ["table"]);
    assert!(spec.note.as_deref().is_some_and(|n| n.contains("Cloud")));
    let col = d
        .rename_script(&RenameRequest {
            target: RenameTarget::Column {
                table: table("docs"),
                column: "title".into(),
            },
            new_name: "Name".into(),
            table: None,
            definition: None,
        })
        .unwrap();
    assert_eq!(
        col.statements,
        ["ALTER TABLE \"docs\" RENAME COLUMN \"title\" TO \"Name\""]
    );
    ok(&mut s, &col.statements[0]).await;
    let cols: Vec<String> = s
        .columns(&table("docs"))
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(cols, ["id", "Name", "vec"]);
    let t = d
        .rename_script(&RenameRequest {
            target: RenameTarget::Object {
                object: table("docs"),
                parent: None,
            },
            new_name: "docs2".into(),
            table: None,
            definition: None,
        })
        .unwrap();
    assert_eq!(t.statements, ["ALTER TABLE \"docs\" RENAME TO \"docs2\""]);
    assert!(!t.warnings.is_empty());
    // In a folder LanceDB refuses it, and says so.
    let e = run(&mut s, &t.statements[0]).await.unwrap_err();
    assert!(
        matches!(&e, Error::Unsupported(m) if m.contains("Cloud")),
        "{e:?}"
    );
    assert!(d
        .rename_script(&RenameRequest {
            target: RenameTarget::Index {
                table: table("docs"),
                index: "title_idx".into(),
            },
            new_name: "x".into(),
            table: None,
            definition: None,
        })
        .is_err());
}

#[tokio::test]
async fn a_shallow_clone_depends_on_its_source() {
    use dbine_driver::DependencyTarget;
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    ok(&mut s, "CREATE TABLE copy CLONE docs").await;
    ok(&mut s, "CREATE TABLE other (id BIGINT)").await;
    assert!(driver().supports_dependencies());
    let on = |name: &str| DependencyTarget {
        object: table(name),
        column: None,
    };
    let deps = s.dependents(&on("docs"), &scan()).await.unwrap();
    let names: Vec<&str> = deps.items.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["copy"]);
    assert_eq!(
        deps.items[0].confidence,
        dbine_driver::Confidence::Confirmed
    );
    let refs = s.references(&on("copy"), &scan()).await.unwrap();
    let names: Vec<&str> = refs.items.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["docs"]);
    assert!(s
        .dependents(&on("other"), &scan())
        .await
        .unwrap()
        .items
        .is_empty());
    let g = s
        .lineage_graph("default", &Default::default(), &scan())
        .await
        .unwrap();
    assert_eq!(g.objects.len(), 3);
    assert_eq!(g.edges.len(), 1);
    assert_eq!(
        (g.edges[0].from.name.as_str(), g.edges[0].to.name.as_str()),
        ("docs", "copy")
    );
}

#[tokio::test]
async fn plans_are_datafusions_or_lancedbs() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    assert!(driver().supports_explain());
    let mut out = QueryOutcome::default();
    s.explain("SELECT id FROM docs WHERE id > 1", false, 100, &mut out)
        .await
        .unwrap();
    assert_eq!(out.plans.len(), 1);
    assert!(!out.plans[0].actual);
    assert!(!out.plans[0].raw.is_empty());
    let mut out = QueryOutcome::default();
    s.explain("SELECT id FROM docs WHERE id > 1", true, 100, &mut out)
        .await
        .unwrap();
    assert!(out.plans[0].actual);
    assert!(out.plans[0].raw.contains("metrics"), "{}", out.plans[0].raw);
    // A vector search: LanceDB's own plan.
    let mut out = QueryOutcome::default();
    s.explain(
        "SELECT id FROM docs ORDER BY distance(vec, [1, 0, 0, 0]) LIMIT 2",
        false,
        100,
        &mut out,
    )
    .await
    .unwrap();
    assert!(out.plans[0].raw.contains("KNN"), "{}", out.plans[0].raw);
    // A write has no plan and doesn't run without analyze.
    let mut out = QueryOutcome::default();
    s.explain("DELETE FROM docs", false, 100, &mut out)
        .await
        .unwrap();
    assert!(out.plans.is_empty());
    assert!(!out.messages.is_empty());
    assert_eq!(count(&mut s, "docs").await, Value::from(4));
}

#[tokio::test]
async fn the_function_catalog_is_datafusions_and_lancedbs() {
    use dbine_driver::FunctionKind;
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    let cat = s.function_catalog().await.unwrap();
    let kind = |n: &str| cat.iter().find(|f| f.name == n).map(|f| f.kind);
    assert_eq!(kind("distance"), Some(FunctionKind::Scalar));
    assert_eq!(kind("cosine_distance"), Some(FunctionKind::Scalar));
    assert_eq!(kind("fts"), Some(FunctionKind::Table));
    assert_eq!(kind("date_trunc"), Some(FunctionKind::Scalar));
    assert_eq!(
        kind("approx_percentile_cont"),
        Some(FunctionKind::Aggregate)
    );
    assert_eq!(kind("row_number"), Some(FunctionKind::Window));
    // DataFusion has it as a table function and as a scalar one.
    assert!(cat
        .iter()
        .any(|f| f.name == "generate_series" && f.kind == FunctionKind::Table));
    let d = cat.iter().find(|f| f.name == "distance").unwrap();
    assert!(!d.args.is_empty() && !d.description.is_empty());
}

#[tokio::test]
async fn permissions_and_what_lancedb_has_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s).await;
    let p = s.permissions(Some("default")).await.unwrap();
    assert_eq!(p.backup, dbine_driver::Access::Allowed);
    assert_eq!(p.restore, dbine_driver::Access::Allowed);
    assert_eq!(p.create_database, dbine_driver::Access::Allowed);
    let mut ro = driver()
        .connect(&cfg(dir.path(), true), None)
        .await
        .unwrap();
    let p = ro.permissions(Some("default")).await.unwrap();
    assert!(p.backup.is_denied() && p.restore.is_denied());
    assert!(p.create_database.is_denied() && p.drop_database.is_denied());
    for e in [
        s.principals().await.map(|_| ()).unwrap_err(),
        s.grants("x").await.map(|_| ()).unwrap_err(),
        s.privileges().await.map(|_| ()).unwrap_err(),
        s.unmapped_logins().await.map(|_| ()).unwrap_err(),
        s.scheduler_info().await.map(|_| ()).unwrap_err(),
        s.scheduler_logs().await.map(|_| ()).unwrap_err(),
        s.key_range(&table("docs"), "id")
            .await
            .map(|_| ())
            .unwrap_err(),
        s.set_autocommit(false).await.unwrap_err(),
        s.commit().await.unwrap_err(),
        s.rollback().await.unwrap_err(),
        s.scan_keys(&dbine_driver::KeyScan {
            pattern: String::new(),
            key_type: None,
            cursor: None,
            count: 10,
        })
        .await
        .map(|_| ())
        .unwrap_err(),
        s.execute_bound(
            &dbine_driver::BoundStatement {
                parts: Vec::new(),
                values: Vec::new(),
            },
            10,
            &mut QueryOutcome::default(),
        )
        .await
        .unwrap_err(),
    ] {
        assert!(
            matches!(&e, Error::Unsupported(m) if m.contains("LanceDB")),
            "{e:?}"
        );
    }
    // The explorer pages from LanceDB's list.
    let page = s
        .list_objects_page(&dbine_driver::ObjectQuery {
            kind: Some("table".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.objects.len(), 1);
}
