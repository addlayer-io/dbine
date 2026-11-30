//! The driver against index files in temporary folders (removed at the
//! end): connect, tree, columns, definition, browse, the console's search,
//! range search, reconstruct, add, update, remove and info, the sidecar of
//! fields, and read-only connections. No server: they run in the normal
//! test job.

use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_faiss::drivers().remove(0)
}

fn cfg(path: &Path, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "faiss".into(),
        host: path.to_string_lossy().into_owned(),
        read_only,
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

async fn fails(s: &mut Box<dyn Session>, text: &str) -> String {
    let mut out = QueryOutcome::default();
    match s.execute(text, 10_000, &mut out).await {
        Ok(()) => panic!("{text} should fail"),
        Err(e) => e.to_string(),
    }
}

fn names(out: &QueryOutcome) -> Vec<String> {
    out.results[0]
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

fn col(out: &QueryOutcome, name: &str) -> Vec<Value> {
    let r = &out.results[0];
    let i = r
        .columns
        .iter()
        .position(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"));
    r.rows.iter().map(|row| row[i].clone()).collect()
}

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

#[tokio::test]
async fn a_folder_of_python_faiss_indexes_is_the_tree() {
    let dir = tempfile::tempdir().unwrap();
    for f in [
        "flat_l2.faiss",
        "idmap2_flat.faiss",
        "hnsw_flat.faiss",
        "bin_flat.faiss",
        "lsh.faiss",
    ] {
        std::fs::copy(fixtures().join(f), dir.path().join(f)).unwrap();
    }
    std::fs::write(dir.path().join("notas.txt"), "no es un índice").unwrap();
    let mut s = driver()
        .connect(&cfg(dir.path(), false), None)
        .await
        .unwrap();
    assert!(s.server_version().await.unwrap().contains("Faiss"));
    assert_eq!(
        s.list_databases().await.unwrap(),
        vec!["default".to_string()]
    );
    let objs: Vec<String> = s
        .list_objects()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.name)
        .collect();
    assert_eq!(
        objs,
        vec!["bin_flat", "flat_l2", "hnsw_flat", "idmap2_flat", "lsh"]
    );
    let cols = s.columns(&obj("idmap2_flat")).await.unwrap();
    assert_eq!(cols[0].name, "id");
    assert!(cols[0].primary_key);
    assert_eq!(cols[1].name, "vector");
    assert_eq!(cols[1].data_type, "vector(8)");
    let bin = s.columns(&obj("bin_flat")).await.unwrap();
    assert_eq!(bin[1].data_type, "bit(64)");
    let def = s.definition(&obj("hnsw_flat")).await.unwrap().unwrap();
    assert!(def.contains("\"factory\": \"HNSW8,Flat\""), "{def}");
    assert!(
        def.contains("faiss.index_factory(8, \"HNSW8,Flat\", faiss.METRIC_L2)"),
        "{def}"
    );
    // Browse: the stored vectors with their ids.
    let browse = s.browse_query(&obj("idmap2_flat"), 5);
    let out = run(&mut s, &browse).await;
    assert_eq!(names(&out), vec!["id", "vector"]);
    assert_eq!(
        col(&out, "id"),
        vec![
            Value::from(1000),
            Value::from(1003),
            Value::from(1006),
            Value::from(1009),
            Value::from(1012)
        ]
    );
    let v = &out.results[0].columns[1];
    let meta = v.vector.as_ref().expect("vector column marked");
    assert_eq!(meta.dims, Some(8));
    // An index DBine doesn't read says why, by its class.
    let lsh = s.browse_query(&obj("lsh"), 5);
    let err = fails(&mut s, &lsh).await;
    assert!(err.contains("IndexLSH"), "{err}");
}

#[tokio::test]
async fn console_search_add_update_remove_and_info() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = driver()
        .connect(&cfg(dir.path(), false), None)
        .await
        .unwrap();
    run(
        &mut s,
        "create docs\n{\"factory\": \"IDMap2,Flat\", \"d\": 3, \"metric\": \"l2\"}",
    )
    .await;
    assert!(dir.path().join("docs.faiss").exists());
    run(
        &mut s,
        "add docs {\"ids\": [1, 2, 3], \"vectors\": [[0,0,0], [1,0,0], [0,2,0]], \"fields\": [{\"title\": \"cero\"}, {\"title\": \"uno\", \"n\": 5}, {\"title\": \"dos\"}]}",
    )
    .await;
    // The fields go to the sidecar next to the index.
    assert!(dir.path().join("docs.jsonl").exists());
    let out = run(&mut s, "search docs {\"vector\": [0.9, 0, 0], \"k\": 2}").await;
    assert_eq!(names(&out), vec!["id", "distance", "vector", "title", "n"]);
    assert_eq!(col(&out, "id"), vec![Value::from(2), Value::from(1)]);
    assert_eq!(
        col(&out, "title"),
        vec![Value::from("uno"), Value::from("cero")]
    );
    let d = col(&out, "distance");
    assert!((d[0].as_f64().unwrap() - 0.01).abs() < 1e-6, "{d:?}");
    // Two queries: a query column first.
    let out = run(
        &mut s,
        "search docs {\"vectors\": [[0,0,0], [0,2,0]], \"k\": 1}",
    )
    .await;
    assert_eq!(names(&out)[0], "query");
    assert_eq!(col(&out, "id"), vec![Value::from(1), Value::from(3)]);
    // Search by a stored vector.
    let out = run(&mut s, "search docs {\"id\": 3, \"k\": 1}").await;
    assert_eq!(col(&out, "id"), vec![Value::from(3)]);
    let out = run(
        &mut s,
        "range_search docs {\"vector\": [0,0,0], \"radius\": 1.5}",
    )
    .await;
    assert_eq!(col(&out, "id"), vec![Value::from(1), Value::from(2)]);
    let out = run(&mut s, "reconstruct docs {\"ids\": [2, 99]}").await;
    assert_eq!(col(&out, "id"), vec![Value::from(2)]);
    assert_eq!(col(&out, "vector"), vec![Value::from("[1,0,0]")]);
    run(
        &mut s,
        "update docs {\"ids\": [2], \"vectors\": [[5,5,5]], \"fields\": [{\"title\": \"cinco\"}]}",
    )
    .await;
    let out = run(&mut s, "reconstruct docs {\"ids\": [2]}").await;
    assert_eq!(col(&out, "vector"), vec![Value::from("[5,5,5]")]);
    assert_eq!(col(&out, "title"), vec![Value::from("cinco")]);
    let out = run(&mut s, "remove_ids docs {\"ids\": [1]}").await;
    assert_eq!(out.results.last().and_then(|r| r.rows_affected), Some(1));
    let out = run(&mut s, "info docs").await;
    let text = serde_json::to_string(&out.results[0].rows).unwrap();
    assert!(
        text.contains("IDMap2,Flat") && text.contains("IndexIDMap2"),
        "{text}"
    );
    // Faiss's own rule: a flat index without an IDMap takes no ids.
    run(&mut s, "create plain {\"factory\": \"Flat\", \"d\": 2}").await;
    let err = fails(&mut s, "add plain {\"ids\": [7], \"vectors\": [[1, 2]]}").await;
    assert!(err.contains("IDMap"), "{err}");
    let err = fails(&mut s, "add plain {\"vectors\": [[1, 2, 3]]}").await;
    assert!(err.contains("3 dimensiones"), "{err}");
    // A script of several commands, and an unknown one placed.
    let out = run(
        &mut s,
        "add plain {\"vectors\": [[1, 2]]}\n\nsearch plain {\"vector\": [1, 2], \"k\": 1}",
    )
    .await;
    assert_eq!(out.results.len(), 2);
    let err = fails(&mut s, "buscar plain {}").await;
    assert!(err.contains("buscar"), "{err}");
    run(&mut s, "drop plain").await;
    assert!(!dir.path().join("plain.faiss").exists());
}

#[tokio::test]
async fn a_read_only_connection_only_reads() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(fixtures().join("flat_l2.faiss"), dir.path().join("v.faiss")).unwrap();
    let before = std::fs::read(dir.path().join("v.faiss")).unwrap();
    let mut s = driver()
        .connect(&cfg(dir.path(), true), None)
        .await
        .unwrap();
    run(&mut s, "search v {\"vector\": [0,0,0,0,0,0,0,0], \"k\": 3}").await;
    for w in [
        "add v {\"vectors\": [[0,0,0,0,0,0,0,0]]}",
        "remove_ids v {\"ids\": [1]}",
        "drop v",
        "create w {\"factory\": \"Flat\", \"d\": 2}",
        "train v {\"vectors\": [[0,0,0,0,0,0,0,0]]}",
    ] {
        let err = fails(&mut s, w).await;
        assert!(err.contains("solo lectura"), "{w}: {err}");
    }
    assert_eq!(std::fs::read(dir.path().join("v.faiss")).unwrap(), before);
}

#[tokio::test]
async fn a_single_index_file_is_a_connection_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("solo.index");
    std::fs::copy(fixtures().join("ivf_flat.faiss"), &f).unwrap();
    std::fs::copy(
        fixtures().join("flat_l2.faiss"),
        dir.path().join("otro.faiss"),
    )
    .unwrap();
    let mut s = driver().connect(&cfg(&f, false), None).await.unwrap();
    let objs: Vec<String> = s
        .list_objects()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.name)
        .collect();
    assert_eq!(objs, vec!["solo"]);
    let out = run(
        &mut s,
        "search solo {\"vector\": [0.5,0.5,0.5,0.5,0.5,0.5,0.5,0.5], \"k\": 3, \"nprobe\": 4}",
    )
    .await;
    assert_eq!(out.results[0].rows.len(), 3);
    let err = driver()
        .connect(&cfg(&dir.path().join("no-existe"), false), None)
        .await
        .err()
        .expect("a missing path is refused")
        .to_string();
    assert!(err.contains("no-existe"), "{err}");
}
