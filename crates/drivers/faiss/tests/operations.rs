//! Operations on a folder of indexes (temporary, removed at the end):
//! properties, health, backups as file copies, index usage, rename, the
//! read-only path the assistant uses, and the methods Faiss doesn't have,
//! each refused with its reason.

use dbine_driver::{
    BackupAction, ConnectionConfig, Driver, Error, ObjectRef, QueryOutcome, RenameRequest,
    RenameTarget, Session,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_faiss::drivers().remove(0)
}

fn cfg(path: &Path) -> ConnectionConfig {
    ConnectionConfig {
        driver: "faiss".into(),
        host: path.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

fn obj(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

fn info_value(out: &QueryOutcome, key: &str) -> String {
    out.results[0]
        .rows
        .iter()
        .find(|r| r[0] == key)
        .map(|r| r[1].as_str().unwrap_or_default().to_string())
        .unwrap_or_default()
}

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// A folder with an untrained IVF, a trained one, an HNSW, a flat index
/// without ids (with a pickle beside it), an index DBine doesn't read and
/// a sidecar with an id the index doesn't have.
fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (f, to) in [
        ("ivf_untrained.faiss", "nuevo.faiss"),
        ("ivf_flat.faiss", "ivf.faiss"),
        ("hnsw_flat.faiss", "grafo.faiss"),
        ("flat_l2.faiss", "plano.faiss"),
        ("lsh.faiss", "lsh.faiss"),
        ("idmap2_flat.faiss", "conids.faiss"),
    ] {
        std::fs::copy(fixtures().join(f), dir.path().join(to)).unwrap();
    }
    std::fs::write(dir.path().join("plano.pkl"), b"\x80\x04").unwrap();
    std::fs::write(
        dir.path().join("conids.jsonl"),
        "{\"id\": 1000, \"t\": \"a\"}\n{\"id\": 5, \"t\": \"huérfano\"}\n",
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn properties_show_each_index_and_change_nprobe_and_ef_search() {
    let dir = folder();
    let mut s = driver().connect(&cfg(dir.path()), None).await.unwrap();
    let p = s.database_properties("default").await.unwrap();
    assert!(p
        .info
        .iter()
        .any(|i| i.group == "grafo" && i.label == "factory" && i.value == "HNSW8,Flat"));
    assert_eq!(p.values.get("nprobe:ivf").map(String::as_str), Some("2"));
    assert_eq!(
        p.values.get("efSearch:grafo").map(String::as_str),
        Some("64")
    );
    let mut ch = BTreeMap::new();
    ch.insert("nprobe:ivf".to_string(), "4".to_string());
    ch.insert("efSearch:grafo".to_string(), "100".to_string());
    s.alter_database("default", &ch).await.unwrap();
    assert_eq!(info_value(&run(&mut s, "info ivf").await, "nprobe"), "4");
    assert_eq!(
        info_value(&run(&mut s, "info grafo").await, "hnsw.efSearch"),
        "100"
    );
    let mut bad = BTreeMap::new();
    bad.insert("nprobe:grafo".to_string(), "4".to_string());
    assert!(s.alter_database("default", &bad).await.is_err());
}

#[tokio::test]
async fn health_names_what_needs_attention() {
    let dir = folder();
    let mut s = driver().connect(&cfg(dir.path()), None).await.unwrap();
    let checks = s.health_checks("default").await.unwrap();
    let objs = |id: &str| -> Vec<String> {
        checks
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("no check {id}"))
            .objects
            .clone()
    };
    assert_eq!(objs("faiss.untrained"), vec!["nuevo"]);
    assert!(objs("faiss.unreadable")[0].starts_with("lsh: "));
    assert!(objs("faiss.positional").contains(&"plano".to_string()));
    assert!(objs("faiss.no_remove").contains(&"grafo".to_string()));
    assert_eq!(objs("faiss.pickle"), vec!["plano"]);
    assert_eq!(objs("faiss.orphans"), vec!["conids (1)"]);
    assert!(objs("faiss.no_storage").is_empty());
}

#[tokio::test]
async fn backups_are_copies_that_restore_and_delete() {
    let dir = folder();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    let mut opts = BTreeMap::new();
    opts.insert("index".to_string(), "conids".to_string());
    let script = d
        .backup_script(&BackupAction::Backup {
            database: None,
            options: opts,
        })
        .unwrap();
    assert_eq!(script, "backup conids");
    let before = std::fs::read(dir.path().join("conids.faiss")).unwrap();
    run(&mut s, &script).await;
    let list = s.backups(None).await.unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].restorable);
    run(&mut s, "remove_ids conids {\"ids\": [1000]}").await;
    assert_ne!(
        std::fs::read(dir.path().join("conids.faiss")).unwrap(),
        before
    );
    let restore = d
        .backup_script(&BackupAction::Restore {
            source: list[0].id.clone(),
            database: None,
            options: BTreeMap::new(),
        })
        .unwrap();
    run(&mut s, &restore).await;
    assert_eq!(
        std::fs::read(dir.path().join("conids.faiss")).unwrap(),
        before
    );
    assert!(std::fs::read_to_string(dir.path().join("conids.jsonl"))
        .unwrap()
        .contains("1000"));
    let del = d
        .backup_script(&BackupAction::Delete {
            source: list[0].id.clone(),
        })
        .unwrap();
    run(&mut s, &del).await;
    assert!(s.backups(None).await.unwrap().is_empty());
    // A backup name is never a path.
    let mut out = QueryOutcome::default();
    assert!(s
        .execute(
            "restore {\"backup\": \"../conids.20261129-103000.faiss\"}",
            10,
            &mut out
        )
        .await
        .is_err());
}

#[tokio::test]
async fn index_usage_rename_estimates_and_catalog() {
    let dir = folder();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    let r = s.index_usage(&obj("ivf")).await.unwrap().unwrap();
    assert!(!r.stats_available);
    let v = r.indexes[0].vector.as_ref().unwrap();
    assert_eq!(v.algorithm.as_deref(), Some("ivf"));
    assert_eq!(v.params.get("lists").map(String::as_str), Some("4"));
    assert!(r.note.unwrap().contains("Listas: 4"));
    let est = s.row_estimates().await.unwrap();
    assert!(est
        .iter()
        .any(|e| e.object.name == "grafo" && e.rows == 200));
    assert!(!s.function_catalog().await.unwrap().is_empty());
    let req = RenameRequest {
        target: RenameTarget::Object {
            object: obj("conids"),
            parent: None,
        },
        new_name: "renombrado".into(),
        table: None,
        definition: None,
    };
    let script = d.rename_script(&req).unwrap();
    for st in &script.statements {
        run(&mut s, st).await;
    }
    assert!(dir.path().join("renombrado.faiss").exists());
    assert!(dir.path().join("renombrado.jsonl").exists());
    assert!(!dir.path().join("conids.faiss").exists());
}

#[tokio::test]
async fn the_read_only_path_reads_and_refuses_writes() {
    let dir = folder();
    let mut s = driver().connect(&cfg(dir.path()), None).await.unwrap();
    let mut out = QueryOutcome::default();
    s.run_read_only(
        "search conids {\"vector\": [0,0,0,0,0,0,0,0], \"k\": 2}",
        10,
        &mut out,
    )
    .await
    .unwrap();
    assert_eq!(out.results[0].rows.len(), 2);
    let mut out = QueryOutcome::default();
    let err = s
        .run_read_only("info conids\n\ndrop conids", 10, &mut out)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("solo lectura"), "{err}");
    assert!(dir.path().join("conids.faiss").exists());
}

#[tokio::test]
async fn what_faiss_lacks_says_why() {
    let dir = folder();
    let mut s = driver().connect(&cfg(dir.path()), None).await.unwrap();
    let reasons: Vec<Error> = vec![
        s.monitor().await.err().unwrap(),
        s.processes().await.err().unwrap(),
        s.blocking().await.err().unwrap(),
        s.principals().await.err().unwrap(),
        s.jobs().await.err().unwrap(),
        s.scheduler_info().await.err().unwrap(),
        s.create_database("x").await.err().unwrap(),
        s.commit().await.err().unwrap(),
        s.explain("search conids {}", false, 10, &mut QueryOutcome::default())
            .await
            .err()
            .unwrap(),
        s.profiler_poll().await.err().unwrap(),
    ];
    for e in reasons {
        match e {
            Error::Unsupported(why) => {
                assert!(why.contains("Faiss") || why.contains("consola"), "{why}")
            }
            other => panic!("{other:?}"),
        }
    }
    s.set_autocommit(true).await.unwrap();
    assert!(s.set_autocommit(false).await.is_err());
    let p = s.permissions(None).await.unwrap();
    assert_eq!(p.backup, dbine_driver::Access::Allowed);
}

/// A link left in the folder under the name a temporary file once had
/// (`.<file>.dbine-<pid>.tmp`, `.dbine-copy-<pid>.tmp`) is never written
/// through: saving an index and its fields, a backup and a restore leave
/// the file it points to as it was, and still do their work.
#[cfg(unix)]
#[tokio::test]
async fn writes_never_follow_a_link_left_in_the_folder() {
    use dbine_driver_faiss::format::read::read_file;
    let dir = folder();
    let outside = tempfile::tempdir().unwrap();
    let canary = outside.path().join("canary");
    std::fs::write(&canary, "canary").unwrap();
    let pid = std::process::id();
    let backups = dir.path().join(".faiss-backups");
    std::fs::create_dir(&backups).unwrap();
    for link in [
        dir.path().join(format!(".conids.faiss.dbine-{pid}.tmp")),
        dir.path().join(format!(".conids.jsonl.dbine-{pid}.tmp")),
        dir.path().join(format!(".dbine-copy-{pid}.tmp")),
        backups.join(format!(".dbine-copy-{pid}.tmp")),
    ] {
        std::os::unix::fs::symlink(&canary, link).unwrap();
    }
    let untouched = || assert_eq!(std::fs::read_to_string(&canary).unwrap(), "canary");
    let index = dir.path().join("conids.faiss");
    let sidecar = dir.path().join("conids.jsonl");
    let before = read_file(&index, false).unwrap().ntotal();

    let mut s = driver().connect(&cfg(dir.path()), None).await.unwrap();
    run(&mut s, "remove_ids conids {\"ids\": [1000]}").await;
    untouched();
    assert_eq!(read_file(&index, false).unwrap().ntotal(), before - 1);
    let fields = std::fs::read_to_string(&sidecar).unwrap();
    assert!(
        !fields.contains("1000") && fields.contains("huérfano"),
        "{fields}"
    );
    let saved = std::fs::read(&index).unwrap();

    run(&mut s, "backup conids").await;
    untouched();
    let list = s.backups(None).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(std::fs::read(backups.join(&list[0].id)).unwrap(), saved);

    run(&mut s, "remove_ids conids {\"ids\": [5]}").await;
    let restore = format!("restore {{\"backup\": \"{}\"}}", list[0].id);
    run(&mut s, &restore).await;
    untouched();
    assert_eq!(std::fs::read(&index).unwrap(), saved);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), fields);
    for f in [&index, &sidecar] {
        assert!(std::fs::symlink_metadata(f).unwrap().file_type().is_file());
    }
}

/// A backups folder that is a link to somewhere else is refused: the
/// copies would land wherever it points.
#[cfg(unix)]
#[tokio::test]
async fn a_backups_folder_that_is_a_link_is_refused() {
    let dir = folder();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), dir.path().join(".faiss-backups")).unwrap();
    let mut s = driver().connect(&cfg(dir.path()), None).await.unwrap();
    let mut out = QueryOutcome::default();
    let err = s
        .execute("backup conids", 10_000, &mut out)
        .await
        .unwrap_err();
    assert!(err.to_string().contains(".faiss-backups"), "{err}");
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}
