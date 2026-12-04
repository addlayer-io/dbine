//! Editing, filters and sort, the designer and schema sync, transfers and
//! sync by rows, against real LanceDB databases in temp directories.

use dbine_driver::transfer::{
    BatchSink, BatchSource, Buckets, Cell, DeltaDepth, DeltaSpec, LoadSpec, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{
    ColumnDef, ColumnFilter, ConnectionConfig, DdlParts, Driver, FilterOp, IndexDef, KeyDef,
    ObjectRef, QueryOutcome, ResultColumn, RowChange, Session, SortKey, TableChange, TableSchema,
    VectorIndex, WriteMode, WriteSpec,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn driver() -> Arc<dyn Driver> {
    dbine_driver_lancedb::drivers().remove(0)
}

async fn connect(dir: &std::path::Path) -> Box<dyn Session> {
    let cfg = ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    driver().connect(&cfg, None).await.unwrap()
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: name.into(),
    }
}

/// The rows of a query, sorted by their text.
async fn rows(s: &mut Box<dyn Session>, sql: &str) -> Vec<Vec<Value>> {
    let mut r = run(s, sql).await.results.remove(0).rows;
    r.sort_by_key(|row| {
        row.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("|")
    });
    r
}

async fn docs(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!("CREATE TABLE {name} (id BIGINT NOT NULL, title VARCHAR, n DOUBLE, vec FLOAT[3], PRIMARY KEY (id))"),
    )
    .await;
    run(
        s,
        &format!("INSERT INTO {name} VALUES (1, 'uno', 1.5, [1.0, 0.0, 0.0]), (2, 'dos', 2.5, [0.0, 1.0, 0.0]), (3, 'tres', NULL, NULL)"),
    )
    .await;
}

#[tokio::test]
async fn grid_edits_write_vectors() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s, "docs").await;
    let d = driver();
    let types = vec![
        ResultColumn::new("id", "BIGINT"),
        ResultColumn::new("title", "VARCHAR"),
        ResultColumn::new("n", "DOUBLE"),
        ResultColumn::new("vec", "FLOAT[3]"),
    ];
    let ins = d
        .insert_script_typed(
            &table("docs"),
            &types,
            &[vec![
                json!(4),
                json!("it's"),
                json!(4),
                json!([0.5, 0.25, 1]),
            ]],
        )
        .unwrap();
    run(&mut s, &ins).await;
    let upd = d
        .update_script_typed(
            &table("docs"),
            &[RowChange {
                key: vec![("id".into(), json!(2))],
                set: vec![
                    ("vec".into(), json!([0.1, 0.2, 0.3])),
                    ("title".into(), json!("DOS")),
                ],
                row: vec![],
                ..Default::default()
            }],
            &types,
        )
        .unwrap();
    run(&mut s, &upd).await;
    let del = d
        .delete_script_typed(&table("docs"), &[vec![("id".into(), json!(3))]], &types)
        .unwrap();
    run(&mut s, &del).await;
    assert_eq!(
        rows(&mut s, "SELECT id, title, n, vec FROM docs").await,
        [
            vec![json!(1), json!("uno"), json!(1.5), json!("[1,0,0]")],
            vec![json!(2), json!("DOS"), json!(2.5), json!("[0.1,0.2,0.3]")],
            vec![json!(4), json!("it's"), json!(4.0), json!("[0.5,0.25,1]")],
        ]
    );
}

#[tokio::test]
async fn filters_and_sort_run_in_lancedb() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s, "docs").await;
    let d = driver();
    let browse = s.browse_query(&table("docs"), 100);
    let filtered = d
        .filtered_browse(
            &browse,
            &[
                ColumnFilter {
                    column: "title".into(),
                    op: FilterOp::Contains,
                    values: vec![json!("o")],
                    sql: None,
                },
                ColumnFilter {
                    column: "vec".into(),
                    op: FilterOp::NotNull,
                    values: vec![],
                    sql: None,
                },
            ],
        )
        .unwrap();
    let sorted = d
        .sorted_browse(
            &filtered,
            &[SortKey {
                column: "n".into(),
                descending: true,
            }],
        )
        .unwrap();
    let out = run(&mut s, &sorted).await;
    let ids: Vec<&Value> = out.results[0].rows.iter().map(|r| &r[0]).collect();
    assert_eq!(ids, [&json!(2), &json!(1)], "{sorted}");
}

fn designed() -> TableSchema {
    let col = |n: &str, t: &str, null: bool| ColumnDef {
        name: n.into(),
        data_type: t.into(),
        nullable: null,
        ..Default::default()
    };
    TableSchema {
        kind: "table".into(),
        name: "made".into(),
        columns: vec![
            col("id", "BIGINT", false),
            col("body", "VARCHAR", true),
            col("emb", "FLOAT[4]", true),
            col("tags", "VARCHAR[]", true),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![
            IndexDef {
                name: "body_fts".into(),
                columns: vec!["body".into()],
                kind: Some("fts".into()),
                ..Default::default()
            },
            IndexDef {
                name: "tags_idx".into(),
                columns: vec!["tags".into()],
                kind: Some("label_list".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

#[tokio::test]
async fn designer_ddl_runs_and_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    let d = driver();
    assert!(d.designer().unwrap().vector_indexes.is_some());
    let ddl = d
        .table_ddl(
            &designed(),
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
    run(&mut s, &ddl).await;
    let schema = s.database_schema().await.unwrap();
    assert_eq!(schema.len(), 1);
    let t = &schema[0];
    let cols: Vec<(&str, &str, bool)> = t
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable))
        .collect();
    assert_eq!(
        cols,
        [
            ("id", "BIGINT", false),
            ("body", "VARCHAR", true),
            ("emb", "FLOAT[4]", true),
            ("tags", "VARCHAR[]", true)
        ]
    );
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    let kinds: Vec<(&str, Option<&str>)> = t
        .indexes
        .iter()
        .map(|i| (i.name.as_str(), i.kind.as_deref()))
        .collect();
    assert_eq!(
        kinds,
        [("body_fts", Some("fts")), ("tags_idx", Some("label_list"))]
    );
    let est = s.row_estimates().await.unwrap();
    assert_eq!((est[0].object.name.as_str(), est[0].rows), ("made", 0));
}

#[tokio::test]
async fn schema_sync_changes_the_table_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    let d = driver();
    let old = designed();
    run(
        &mut s,
        &d.table_ddl(
            &old,
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .await;
    run(
        &mut s,
        "INSERT INTO made VALUES (1, 'a b', [1, 2, 3, 4], ['x'])",
    )
    .await;
    // 300 rows, so a vector index can train.
    run(
        &mut s,
        "INSERT INTO made SELECT value + 10, 'w', [random(), random(), random(), random()], NULL FROM generate_series(1, 300)",
    )
    .await;
    let mut new = old.clone();
    new.columns.retain(|c| c.name != "tags");
    new.indexes.retain(|i| i.name != "tags_idx");
    new.columns.push(ColumnDef {
        name: "score".into(),
        data_type: "DOUBLE".into(),
        nullable: true,
        ..Default::default()
    });
    new.indexes.push(IndexDef {
        name: "emb_idx".into(),
        columns: vec!["emb".into()],
        vector: Some(VectorIndex {
            algorithm: Some("ivf_flat".into()),
            metric: Some("cosine".into()),
            params: [("lists".to_string(), "2".to_string())]
                .into_iter()
                .collect(),
        }),
        ..Default::default()
    });
    let script = d
        .sync_script(&[TableChange::Alter {
            old: old.clone(),
            new: new.clone(),
        }])
        .unwrap();
    for st in &script.statements {
        run(&mut s, st).await;
    }
    let read = s.database_schema().await.unwrap().remove(0);
    let names: Vec<&str> = read.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "body", "emb", "score"]);
    let v = read
        .indexes
        .iter()
        .find(|i| i.name == "emb_idx")
        .and_then(|i| i.vector.clone())
        .expect("the vector index");
    assert_eq!(v.algorithm.as_deref(), Some("ivf_flat"));
    assert_eq!(v.metric.as_deref(), Some("cosine"));
    // Nothing left to do: the same schema syncs to nothing.
    let again = d
        .sync_script(&[TableChange::Alter {
            old: read.clone(),
            new: read,
        }])
        .unwrap();
    assert!(again.statements.is_empty(), "{:?}", again.statements);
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
    columns: Option<Vec<String>>,
    filter: Option<String>,
) -> (Vec<TransferColumn>, Vec<RowBatch>) {
    let sink = Arc::new(Mutex::new(Collect::default()));
    s.read_batches(
        &ReadSpec {
            table: table(name),
            columns,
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
async fn transfers_move_rows_whole() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s, "src").await;
    run(
        &mut s,
        "INSERT INTO src SELECT value + 10, 'many', value * 0.5, [1.0, 2.0, 3.0] FROM generate_series(1, 2500)",
    )
    .await;
    let (cols, batches) = read_all(&mut s, "src", None, None).await;
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "title", "n", "vec"]);
    assert_eq!(cols[3].type_name, "FLOAT[3]");
    assert_eq!(batches.iter().map(|b| b.len()).sum::<usize>(), 2503);
    let first = batches
        .iter()
        .flat_map(|b| b.rows.iter())
        .find(|r| r[0] == Cell::Int(1))
        .unwrap();
    assert_eq!(first[3], Cell::Json("[1,0,0]".into()));
    // A filter in LanceDB SQL.
    let (_, some) = read_all(
        &mut s,
        "src",
        Some(vec!["id".into()]),
        Some("id < 3".into()),
    )
    .await;
    assert_eq!(some.iter().map(|b| b.len()).sum::<usize>(), 2);
    // Bulk load into a table of the same shape, committing every 1000 rows.
    run(
        &mut s,
        "CREATE TABLE dst (id BIGINT NOT NULL, title VARCHAR, n DOUBLE, vec FLOAT[3])",
    )
    .await;
    let progress = |_: u64| {};
    let loaded = s
        .bulk_load(
            &LoadSpec {
                table: table("dst"),
                columns: names.iter().map(|n| n.to_string()).collect(),
                table_lock: false,
                keep_identity: false,
                commit_rows: 1000,
                commit_bytes: LoadSpec::DEFAULT_COMMIT_BYTES,
            },
            &cols,
            &mut Feed(batches),
            &progress,
        )
        .await
        .unwrap();
    assert_eq!(loaded, 2503);
    assert_eq!(
        rows(&mut s, "SELECT * FROM dst WHERE id < 4").await,
        rows(&mut s, "SELECT * FROM src WHERE id < 4").await
    );
}

#[tokio::test]
async fn write_rows_in_every_mode() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s, "docs").await;
    let cols = |names: &[&str]| -> Vec<TransferColumn> {
        names
            .iter()
            .map(|n| TransferColumn {
                name: n.to_string(),
                type_name: String::new(),
                nullable: true,
            })
            .collect()
    };
    let batch = |rows: Vec<Vec<Cell>>| RowBatch { rows, bytes: 0 };
    let progress = |_: u64| {};
    let spec = |mode, columns: &[&str], key: &[&str]| WriteSpec {
        table: table("docs"),
        columns: columns.iter().map(|c| c.to_string()).collect(),
        key: key.iter().map(|c| c.to_string()).collect(),
        mode,
    };
    // Update: only the given columns change.
    let r = s
        .write_rows(
            &spec(WriteMode::Update, &["id", "title"], &["id"]),
            &cols(&["id", "title"]),
            &mut Feed(vec![batch(vec![
                vec![Cell::Int(1), Cell::Text("UNO".into())],
                vec![Cell::Int(9), Cell::Text("nadie".into())],
            ])]),
            &progress,
        )
        .await
        .unwrap();
    assert_eq!((r.inserted, r.updated, r.atomic), (0, 1, true));
    assert_eq!(
        rows(&mut s, "SELECT title, vec FROM docs WHERE id = 1").await,
        [vec![json!("UNO"), json!("[1,0,0]")]]
    );
    // Upsert: matched ones updated, the rest inserted.
    let r = s
        .write_rows(
            &spec(WriteMode::Upsert, &["id", "title", "vec"], &["id"]),
            &cols(&["id", "title", "vec"]),
            &mut Feed(vec![batch(vec![
                vec![
                    Cell::Int(2),
                    Cell::Text("DOS".into()),
                    Cell::Json("[0,0,1]".into()),
                ],
                vec![
                    Cell::Int(5),
                    Cell::Text("cinco".into()),
                    Cell::Text("[5,5,5]".into()),
                ],
            ])]),
            &progress,
        )
        .await
        .unwrap();
    assert_eq!((r.inserted, r.updated), (1, 1));
    assert_eq!(
        rows(&mut s, "SELECT id, title, vec FROM docs WHERE id IN (2, 5)").await,
        [
            vec![json!(2), json!("DOS"), json!("[0,0,1]")],
            vec![json!(5), json!("cinco"), json!("[5,5,5]")]
        ]
    );
    // Insert, then Replace.
    s.write_rows(
        &spec(WriteMode::Insert, &["id"], &[]),
        &cols(&["id"]),
        &mut Feed(vec![batch(vec![vec![Cell::Int(7)]])]),
        &progress,
    )
    .await
    .unwrap();
    assert_eq!(
        rows(&mut s, "SELECT count(*) FROM docs").await,
        [vec![json!(5)]]
    );
    let r = s
        .write_rows(
            &spec(WriteMode::Replace, &["id", "title"], &[]),
            &cols(&["id", "title"]),
            &mut Feed(vec![batch(vec![vec![
                Cell::Int(8),
                Cell::Text("solo".into()),
            ]])]),
            &progress,
        )
        .await
        .unwrap();
    assert_eq!((r.inserted, r.deleted, r.atomic), (1, 5, false));
    assert_eq!(
        rows(&mut s, "SELECT id, title FROM docs").await,
        [vec![json!(8), json!("solo")]]
    );
}

#[tokio::test]
async fn sync_by_rows_leaves_the_target_like_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s, "a").await;
    docs(&mut s, "b").await;
    run(&mut s, "UPDATE b SET vec = [9.0, 9.0, 9.0] WHERE id = 1").await;
    run(&mut s, "DELETE FROM b WHERE id = 2").await;
    run(&mut s, "INSERT INTO b VALUES (77, 'extra', 0.0, NULL)").await;
    run(
        &mut s,
        "INSERT INTO a VALUES (4, 'cuatro', 4.0, [4.0, 4.0, 4.0])",
    )
    .await;
    let d = driver();
    assert!(d.supports_delta());
    let spec = |name: &str| DeltaSpec {
        table: table(name),
        key: vec!["id".into()],
        columns: vec!["id".into(), "title".into(), "n".into(), "vec".into()],
        buckets: Buckets::Hash { n: 7 },
        depth: DeltaDepth::Full,
        max_cores: 0,
    };
    let sa = s.delta_summary(&spec("a")).await.unwrap();
    let sb = s.delta_summary(&spec("b")).await.unwrap();
    let changed = dbine_driver::transfer::changed_buckets(&sa, &sb);
    assert!(!changed.is_empty());
    let filter = d.delta_filter(&spec("a"), &changed).unwrap();
    let (cols, batches) = read_all(&mut s, "a", Some(spec("a").columns), Some(filter)).await;
    let progress = |_: u64| {};
    let r = s
        .delta_apply(&spec("b"), &changed, &cols, &mut Feed(batches), &progress)
        .await
        .unwrap();
    assert_eq!((r.inserted, r.updated, r.deleted), (2, 1, 1));
    assert_eq!(
        rows(&mut s, "SELECT * FROM b").await,
        rows(&mut s, "SELECT * FROM a").await
    );
    // Both sides now sum the same.
    assert_eq!(
        s.delta_summary(&spec("a")).await.unwrap(),
        s.delta_summary(&spec("b")).await.unwrap()
    );
}

#[tokio::test]
async fn charts_aggregate_in_lancedb() {
    use dbine_driver::{AggFn, AggregateSpec, Measure};
    let dir = tempfile::tempdir().unwrap();
    let mut s = connect(dir.path()).await;
    docs(&mut s, "docs").await;
    let sql = driver()
        .aggregate_query(
            "SELECT * FROM docs",
            &AggregateSpec {
                x: Some("title".into()),
                split: None,
                measures: vec![Measure {
                    column: Some("n".into()),
                    func: AggFn::Sum,
                }],
                max_groups: 100,
                more: Vec::new(),
            },
        )
        .unwrap();
    let out = run(&mut s, &sql).await;
    assert_eq!(out.results[0].rows.len(), 3, "{sql}");
}
