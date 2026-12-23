//! Data paths against index files in temporary folders: the grid's
//! scripts, the designer's DDL and the schema read back, transfers (typed
//! read, bulk load that trains first, write modes), the native copy, sync
//! by rows, and "Clonar tabla" through the app's own clone.

use dbine_driver::transfer::{
    BatchSink, BatchSource, Buckets, Cell, CopySpec, DeltaDepth, DeltaSpec, LoadSpec, ReadSpec,
    RowBatch, TransferColumn,
};
use dbine_driver::{
    ConnectionConfig, DdlParts, Driver, ObjectRef, QueryOutcome, RowChange, Session, WriteMode,
    WriteSpec,
};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, Mutex};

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
    s.execute(text, 100_000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

async fn rows(s: &mut Box<dyn Session>, name: &str) -> Vec<Vec<Value>> {
    let q = format!("reconstruct_n {name} {{\"n\": 100000}}");
    let mut r = run(s, &q).await.results.remove(0).rows;
    r.sort_by_key(|row| row[0].as_i64());
    r
}

fn vec_text(i: usize) -> String {
    format!(
        "[{},{},{},{}]",
        i as f32 * 0.5,
        1.0 - i as f32 * 0.01,
        (i % 7) as f32,
        -(i as f32)
    )
}

/// A keyed index with fields: ids 100.., titles.
async fn seed(s: &mut Box<dyn Session>, name: &str, factory: &str, n: usize) {
    run(
        s,
        &format!("create {name} {{\"factory\": \"{factory}\", \"d\": 4}}"),
    )
    .await;
    let ids: Vec<String> = (0..n).map(|i| (100 + i).to_string()).collect();
    let vecs: Vec<String> = (0..n).map(vec_text).collect();
    let fields: Vec<String> = (0..n)
        .map(|i| format!("{{\"title\": \"t{i}\", \"n\": {i}}}"))
        .collect();
    if factory.contains("IVF") {
        run(
            s,
            &format!("train {name} {{\"vectors\": [{}]}}", vecs.join(",")),
        )
        .await;
    }
    run(
        s,
        &format!(
            "add {name} {{\"ids\": [{}], \"vectors\": [{}], \"fields\": [{}]}}",
            ids.join(","),
            vecs.join(","),
            fields.join(",")
        ),
    )
    .await;
}

#[derive(Default)]
struct Collect {
    columns: Vec<TransferColumn>,
    batches: Vec<RowBatch>,
}

impl BatchSink for Collect {
    fn begin(&mut self, columns: &[TransferColumn]) -> std::io::Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }
    fn batch(&mut self, batch: RowBatch) -> std::io::Result<()> {
        self.batches.push(batch);
        Ok(())
    }
}

struct Feed(Vec<RowBatch>);

#[dbine_driver::async_trait]
impl BatchSource for Feed {
    async fn next(&mut self) -> Option<RowBatch> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }
}

async fn read_all(
    s: &mut Box<dyn Session>,
    name: &str,
    filter: Option<String>,
) -> (Vec<TransferColumn>, Vec<RowBatch>) {
    let sink = Arc::new(Mutex::new(Collect::default()));
    s.read_batches(
        &ReadSpec {
            table: obj(name),
            columns: None,
            filter,
        },
        sink.clone(),
    )
    .await
    .unwrap();
    let c = std::mem::take(&mut *sink.lock().unwrap());
    (c.columns, c.batches)
}

#[tokio::test]
async fn the_grid_scripts_add_change_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    run(&mut s, "create g {\"factory\": \"IDMap2,Flat\", \"d\": 2}").await;
    let ins = d
        .insert_script(
            &obj("g"),
            &["id".into(), "vector".into(), "label".into()],
            &[
                vec![Value::from(5), Value::from("[1, 2]"), Value::from("cinco")],
                vec![Value::from(6), Value::from("[3, 4]"), Value::Null],
            ],
        )
        .unwrap();
    run(&mut s, &ins).await;
    let upd = d
        .update_script(
            &obj("g"),
            &[RowChange {
                key: vec![("id".into(), Value::from(6))],
                set: vec![
                    ("vector".into(), Value::from("[9,9]")),
                    ("label".into(), Value::from("seis")),
                ],
                row: Vec::new(),
                ..Default::default()
            }],
        )
        .unwrap();
    run(&mut s, &upd).await;
    let r = rows(&mut s, "g").await;
    assert_eq!(
        r,
        vec![
            vec![Value::from(5), Value::from("[1,2]"), Value::from("cinco")],
            vec![Value::from(6), Value::from("[9,9]"), Value::from("seis")],
        ]
    );
    let del = d
        .delete_script(&obj("g"), &[vec![("id".into(), Value::from(5))]])
        .unwrap();
    run(&mut s, &del).await;
    assert_eq!(rows(&mut s, "g").await.len(), 1);
}

#[tokio::test]
async fn the_designer_makes_the_index_and_the_schema_reads_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    seed(&mut s, "src", "IDMap2,HNSW16,Flat", 20).await;
    let schema = s.database_schema().await.unwrap();
    let t = schema.iter().find(|t| t.name == "src").unwrap();
    let vi = t.indexes[0].vector.as_ref().unwrap();
    assert_eq!(vi.algorithm.as_deref(), Some("hnsw"));
    assert_eq!(vi.params.get("m").map(String::as_str), Some("16"));
    assert_eq!(
        t.options.get("factory").map(String::as_str),
        Some("IDMap2,HNSW16,Flat")
    );
    let mut names: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names[..2], ["id", "vector"]);
    names[2..].sort_unstable();
    assert_eq!(names[2..], ["n", "title"]);
    // The same schema under another name makes the same kind of index.
    let mut copy = t.clone();
    copy.name = "dst".into();
    copy.options.clear();
    let ddl = d
        .table_ddl(
            &copy,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
    run(&mut s, &ddl).await;
    let info = run(&mut s, "info dst").await;
    let text = serde_json::to_string(&info.results[0].rows).unwrap();
    assert!(text.contains("IDMap2,HNSW16,Flat"), "{text}");
    // Nothing to sync between two equal schemas.
    let back = s.database_schema().await.unwrap();
    let dst = back.iter().find(|t| t.name == "dst").unwrap().clone();
    let sync = d
        .sync_script(&[dbine_driver::TableChange::Alter {
            old: dst.clone(),
            new: dst,
        }])
        .unwrap();
    assert!(sync.statements.is_empty(), "{:?}", sync.statements);
}

#[tokio::test]
async fn read_then_bulk_load_trains_an_ivf_and_keeps_the_fields() {
    let dir = tempfile::tempdir().unwrap();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    seed(&mut s, "a", "IDMap2,Flat", 300).await;
    let (cols, batches) = read_all(&mut s, "a", None).await;
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names[..2], ["id", "vector"]);
    assert_eq!(names.len(), 4);
    assert_eq!(batches.iter().map(|b| b.rows.len()).sum::<usize>(), 300);
    assert!(matches!(batches[0].rows[0][1], Cell::Text(_)));
    // Into an untrained IVF: the load trains it on the rows first.
    run(&mut s, "create b {\"factory\": \"IVF8,Flat\", \"d\": 4}").await;
    let progress = |_: u64| {};
    let n = s
        .bulk_load(
            &LoadSpec {
                table: obj("b"),
                columns: names.iter().map(|c| c.to_string()).collect(),
                table_lock: false,
                keep_identity: true,
                commit_rows: 1000,
                commit_bytes: 1 << 20,
            },
            &cols,
            &mut Feed(batches),
            &progress,
        )
        .await
        .unwrap();
    assert_eq!(n, 300);
    assert_eq!(rows(&mut s, "b").await, rows(&mut s, "a").await);
    // A filtered read.
    let (_, some) = read_all(&mut s, "a", Some("{\"ids\": [100, 105]}".into())).await;
    assert_eq!(some.iter().map(|b| b.rows.len()).sum::<usize>(), 2);
}

#[tokio::test]
async fn write_rows_in_every_mode() {
    let dir = tempfile::tempdir().unwrap();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    seed(&mut s, "w", "IDMap2,Flat", 3).await;
    let cols: Vec<TransferColumn> = ["id", "vector", "title"]
        .iter()
        .map(|n| TransferColumn {
            name: n.to_string(),
            type_name: String::new(),
            nullable: true,
        })
        .collect();
    let batch = |rows: Vec<(i64, &str, &str)>| {
        vec![RowBatch {
            rows: rows
                .into_iter()
                .map(|(id, v, t)| vec![Cell::Int(id), Cell::Text(v.into()), Cell::Text(t.into())])
                .collect(),
            bytes: 0,
        }]
    };
    let spec = |mode| WriteSpec {
        table: obj("w"),
        columns: vec!["id".into(), "vector".into(), "title".into()],
        key: if mode == WriteMode::Insert || mode == WriteMode::Replace {
            vec![]
        } else {
            vec!["id".into()]
        },
        mode,
    };
    let p = |_: u64| {};
    let r = s
        .write_rows(
            &spec(WriteMode::Update),
            &cols,
            &mut Feed(batch(vec![
                (100, "[0,0,0,0]", "u"),
                (999, "[1,1,1,1]", "x"),
            ])),
            &p,
        )
        .await
        .unwrap();
    assert_eq!((r.updated, r.inserted), (1, 0));
    let r = s
        .write_rows(
            &spec(WriteMode::Upsert),
            &cols,
            &mut Feed(batch(vec![
                (101, "[2,2,2,2]", "v"),
                (999, "[1,1,1,1]", "x"),
            ])),
            &p,
        )
        .await
        .unwrap();
    assert_eq!((r.updated, r.inserted), (1, 1));
    let all = rows(&mut s, "w").await;
    assert_eq!(all.len(), 4);
    assert_eq!(all[0][1], Value::from("[0,0,0,0]"));
    assert!(all[0].contains(&Value::from("u")), "{:?}", all[0]);
    // Insert new: 100 is there and stays as it was; 555 is added.
    assert!(d.write_modes().contains(&WriteMode::InsertNew));
    let r = s
        .write_rows(
            &spec(WriteMode::InsertNew),
            &cols,
            &mut Feed(batch(vec![
                (100, "[9,9,9,9]", "changed"),
                (555, "[5,5,5,5]", "n"),
            ])),
            &p,
        )
        .await
        .unwrap();
    assert_eq!((r.updated, r.inserted), (0, 1));
    let all = rows(&mut s, "w").await;
    assert_eq!(all.len(), 5);
    assert_eq!(all[0][1], Value::from("[0,0,0,0]"));
    assert!(all[0].contains(&Value::from("u")), "{:?}", all[0]);
    let r = s
        .write_rows(
            &spec(WriteMode::Replace),
            &cols,
            &mut Feed(batch(vec![(1, "[3,3,3,3]", "r")])),
            &p,
        )
        .await
        .unwrap();
    assert_eq!((r.deleted, r.inserted), (5, 1));
    assert!(r.atomic);
    assert_eq!(rows(&mut s, "w").await.len(), 1);
}

#[tokio::test]
async fn the_native_copy_is_the_same_file() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let d = driver();
    let mut s = d.connect(&cfg(a.path()), None).await.unwrap();
    let mut t = d.connect(&cfg(b.path()), None).await.unwrap();
    seed(&mut s, "h", "IDMap,HNSW8,Flat", 50).await;
    assert!(d.supports_native_copy("faiss"));
    let progress = |_: u64| {};
    let spec = CopySpec {
        source: ReadSpec {
            table: obj("h"),
            columns: None,
            filter: None,
        },
        target: LoadSpec {
            table: obj("h2"),
            columns: Vec::new(),
            table_lock: false,
            keep_identity: true,
            commit_rows: 1000,
            commit_bytes: 1 << 20,
        },
    };
    let clone = d.clone_script(&mut *s, &mut *t, &[obj("h")]).await.unwrap();
    let create = &clone.tables[0].create;
    assert!(
        create.contains("\"factory\": \"IDMap,HNSW8,Flat\""),
        "{create}"
    );
    assert!(create.contains("\"if_not_exists\": true"), "{create}");
    let n = d
        .copy_native(&mut *s, &mut *t, &spec, &progress)
        .await
        .unwrap();
    assert_eq!(n, 50);
    assert_eq!(
        std::fs::read(a.path().join("h.faiss")).unwrap(),
        std::fs::read(b.path().join("h2.faiss")).unwrap(),
        "the graph and its vectors, byte for byte"
    );
    assert_eq!(rows(&mut t, "h2").await, rows(&mut s, "h").await);
    // With a filter, only those records, in an index of the same kind.
    let mut some = spec.clone();
    some.source.filter = Some("{\"ids\": [100, 101, 102]}".into());
    some.target.table = obj("h3");
    assert_eq!(
        d.copy_native(&mut *s, &mut *t, &some, &progress)
            .await
            .unwrap(),
        3
    );
    let info = run(&mut t, "info h3").await;
    assert!(serde_json::to_string(&info.results[0].rows)
        .unwrap()
        .contains("IDMap,HNSW8,Flat"));
}

#[tokio::test]
async fn sync_by_rows_leaves_the_target_like_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    seed(&mut s, "a", "IDMap2,Flat", 40).await;
    seed(&mut s, "b", "IDMap2,Flat", 40).await;
    run(
        &mut s,
        "update b {\"ids\": [103], \"vectors\": [[9,9,9,9]]}",
    )
    .await;
    run(
        &mut s,
        "update b {\"ids\": [104], \"fields\": [{\"title\": \"otro\"}]}",
    )
    .await;
    run(&mut s, "remove_ids b {\"ids\": [105]}").await;
    run(&mut s, "add b {\"ids\": [999], \"vectors\": [[1,1,1,1]]}").await;
    let spec = |t: &str| DeltaSpec {
        table: obj(t),
        key: vec!["id".into()],
        columns: vec!["id".into(), "vector".into(), "n".into(), "title".into()],
        buckets: Buckets::Hash { n: 7 },
        depth: DeltaDepth::Full,
        max_cores: 0,
    };
    let sa = s.delta_summary(&spec("a")).await.unwrap();
    let sb = s.delta_summary(&spec("b")).await.unwrap();
    let changed = dbine_driver::transfer::changed_buckets(&sa, &sb);
    assert!(!changed.is_empty());
    let filter = d.delta_filter(&spec("a"), &changed).unwrap();
    let (cols, batches) = read_all(&mut s, "a", Some(filter)).await;
    let p = |_: u64| {};
    let r = s
        .delta_apply(&spec("b"), &changed, &cols, &mut Feed(batches), &p)
        .await
        .unwrap();
    assert_eq!((r.inserted, r.updated, r.deleted), (1, 2, 1));
    assert_eq!(
        s.delta_summary(&spec("a")).await.unwrap(),
        s.delta_summary(&spec("b")).await.unwrap()
    );
    assert_eq!(rows(&mut s, "a").await, rows(&mut s, "b").await);
    // The ids' range comes from the index.
    assert_eq!(
        s.key_range(&obj("a"), "id").await.unwrap(),
        Some((100, 139, 40))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clone_table_copies_an_index_whole() {
    use dbine_transfer::clone_table::{
        clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
    };
    let dir = tempfile::tempdir().unwrap();
    let d = driver();
    let mut s = d.connect(&cfg(dir.path()), None).await.unwrap();
    seed(&mut s, "docs", "IDMap2,HNSW8,Flat", 60).await;
    let endpoints = Arc::new(ConfigEndpoints {
        driver: driver(),
        config: cfg(dir.path()),
        database: None,
    });
    let req = CloneRequest {
        source: obj("docs"),
        new_name: "docs_copia".into(),
        options: CloneOptions::default(),
    };
    let report = clone_table(endpoints, req, &CloneControl::default(), |_| {})
        .await
        .expect("the clone");
    assert_eq!(report.rows, 60);
    assert_eq!(rows(&mut s, "docs_copia").await, rows(&mut s, "docs").await);
    let a = s.definition(&obj("docs")).await.unwrap().unwrap();
    let b = s.definition(&obj("docs_copia")).await.unwrap().unwrap();
    assert_eq!(b.replace("docs_copia", "docs"), a);
}
