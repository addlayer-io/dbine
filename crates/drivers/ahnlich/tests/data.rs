//! Against a real `ahnlich-db`: editing entries, filtering the browse, the
//! designer's scripts, schema sync, transfers, writes by mode and sync by
//! rows. Reads `DBINE_TEST_AHNLICH_URL` (see `integration.rs`). Every store
//! is named `dbine_it_*` and each test drops what it made, even when a
//! check fails.
//!
//! ```sh
//! DBINE_TEST_AHNLICH_URL=127.0.0.1:25080 \
//!   cargo test -p dbine-driver-ahnlich --test data -- --ignored
//! ```

use dbine_driver::{
    kinds, BatchSinkRef, Cell, ColumnFilter, ConnectionConfig, DdlParts, DeltaDepth, DeltaSpec,
    Driver, Error, FilterOp, ObjectRef, QueryOutcome, ReadSpec, ResultColumn, RowChange, Session,
    SortKey, TableChange, TransferColumn, WriteMode, WriteSpec,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

fn url() -> Option<String> {
    std::env::var("DBINE_TEST_AHNLICH_URL").ok()
}

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich".into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_ahnlich::drivers().remove(0)
}

async fn connect(url: &str) -> Box<dyn Session> {
    driver().connect(&cfg(url), None).await.expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.map(|_| out)
}

fn store(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: Some("public".into()),
        name: name.into(),
    }
}

/// Runs `body`, then drops `names` whatever happened.
async fn with_stores<F: Future<Output = ()>>(url: &str, names: &[&str], body: F) {
    drop_all(url, names).await;
    let result = AssertUnwindSafe(body).catch_unwind().await;
    drop_all(url, names).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

async fn drop_all(url: &str, names: &[&str]) {
    if let Ok(mut s) = driver().connect(&cfg(url), None).await {
        for n in names {
            let _ = run(&mut s, &format!("DROPSTORE {n} IF EXISTS")).await;
        }
    }
}

/// The entries of `name` as JSON objects (column → cell), by key.
async fn entries(s: &mut Box<dyn Session>, name: &str) -> Vec<Value> {
    let out = run(s, &format!("LISTSTOREENTRIES {name} LIMIT 1000"))
        .await
        .unwrap();
    let r = &out.results[0];
    let mut all: Vec<Value> = r
        .rows
        .iter()
        .map(|row| {
            let mut o = serde_json::Map::new();
            for (c, v) in r.columns.iter().zip(row) {
                if !v.is_null() {
                    o.insert(c.name.clone(), v.clone());
                }
            }
            Value::Object(o)
        })
        .collect();
    all.sort_by_key(|e| e["key"].to_string());
    all
}

fn by_key<'a>(es: &'a [Value], key: &str) -> Option<&'a Value> {
    es.iter().find(|e| e["key"] == key)
}

async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            "CREATESTORE {name} DIMENSION 2 PREDICATES (lang) NONLINEARALGORITHMINDEX (kdtree)
SET (([0.1, 0.2], {{title: uno, lang: es}}), ([0.3, 0.4], {{title: dos, lang: en, n: 2}}), ([0.5, 0.6], {{title: tres, lang: es}})) IN {name}"
        ),
    )
    .await
    .expect("seed");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_grid_s_scripts_insert_edit_and_delete() {
    let Some(url) = url() else { return };
    let a = "dbine_it_edit";
    with_stores(&url, &[a], async {
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let d = driver();
        // A result's columns, typed as the browse gives them.
        let out = run(&mut s, &format!("LISTSTOREENTRIES {a} LIMIT 10"))
            .await
            .unwrap();
        let types: Vec<ResultColumn> = out.results[0].columns.clone();
        // Insert: two new entries (vectors as numbers, as the grid sends them).
        let script = d
            .insert_script_typed(
                &store(a),
                &[
                    types[0].clone(),
                    ResultColumn::new("title", "string"),
                    ResultColumn::new("lang", "string"),
                ],
                &[
                    vec![json!([0.7, 0.8]), json!("cuatro, con coma"), json!("es")],
                    vec![json!([-1, 2.5]), json!("cinco"), Value::Null],
                ],
            )
            .unwrap();
        run(&mut s, &script).await.expect(&script);
        let es = entries(&mut s, a).await;
        assert_eq!(es.len(), 5);
        assert_eq!(
            by_key(&es, "[0.7,0.8]").unwrap()["title"],
            "cuatro, con coma"
        );
        assert!(by_key(&es, "[-1,2.5]").unwrap().get("lang").is_none());
        // Update a field: the entry written again whole.
        let row = |e: &Value| -> Vec<(String, Value)> {
            ["key", "lang", "n", "title"]
                .iter()
                .map(|c| (c.to_string(), e.get(*c).cloned().unwrap_or(Value::Null)))
                .collect()
        };
        let dos = by_key(&es, "[0.3,0.4]").unwrap().clone();
        let script = d
            .update_script_typed(
                &store(a),
                &[RowChange {
                    key: vec![("key".into(), json!([0.3, 0.4]))],
                    set: vec![("title".into(), json!("DOS")), ("n".into(), Value::Null)],
                    row: row(&dos),
                    ..Default::default()
                }],
                &types,
            )
            .unwrap();
        run(&mut s, &script).await.expect(&script);
        let es = entries(&mut s, a).await;
        let dos = by_key(&es, "[0.3,0.4]").unwrap();
        assert_eq!(dos["title"], "DOS");
        assert_eq!(dos["lang"], "en");
        assert!(dos.get("n").is_none(), "a null removes the field");
        // A new vector: the entry moves to its new key.
        let uno = by_key(&es, "[0.1,0.2]").unwrap().clone();
        let script = d
            .update_script_typed(
                &store(a),
                &[RowChange {
                    key: vec![("key".into(), json!([0.1, 0.2]))],
                    set: vec![("key".into(), json!([0.15, 0.25]))],
                    row: row(&uno),
                    ..Default::default()
                }],
                &types,
            )
            .unwrap();
        run(&mut s, &script).await.expect(&script);
        let es = entries(&mut s, a).await;
        assert!(by_key(&es, "[0.1,0.2]").is_none());
        assert_eq!(by_key(&es, "[0.15,0.25]").unwrap()["title"], "uno");
        // Delete by vector.
        let script = d
            .delete_script_typed(
                &store(a),
                &[
                    vec![("key".into(), json!([0.15, 0.25]))],
                    vec![("key".into(), json!("[-1,2.5]"))],
                ],
                &types,
            )
            .unwrap();
        let out = run(&mut s, &script).await.expect(&script);
        assert_eq!(out.results[0].rows_affected, Some(2));
        assert_eq!(entries(&mut s, a).await.len(), 3);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn filters_are_the_browse_s_where_and_the_order_is_ahnlich_s() {
    let Some(url) = url() else { return };
    let a = "dbine_it_filter";
    with_stores(&url, &[a], async {
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let d = driver();
        let browse = s.browse_query(&store(a), 100);
        let f = |column: &str, op: FilterOp, values: Vec<Value>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        let count = |out: &QueryOutcome| out.results[0].rows.len();
        // On an indexed field and on one that isn't; IN; != matches a missing field.
        for (filters, n) in [
            (vec![f("lang", FilterOp::Eq, vec![json!("es")])], 2),
            (vec![f("title", FilterOp::Eq, vec![json!("dos")])], 1),
            (
                vec![
                    f("lang", FilterOp::Eq, vec![json!("es")]),
                    f("title", FilterOp::Ne, vec![json!("uno")]),
                ],
                1,
            ),
            (
                vec![f("title", FilterOp::In, vec![json!("uno"), json!("tres")])],
                2,
            ),
            (vec![f("n", FilterOp::Ne, vec![json!(2)])], 2),
            (vec![f("n", FilterOp::Eq, vec![json!(2)])], 1),
            (vec![f("key", FilterOp::NotNull, vec![])], 3),
        ] {
            let q = d.filtered_browse(&browse, &filters).unwrap();
            let out = run(&mut s, &q).await.expect(&q);
            assert_eq!(count(&out), n, "{q}");
        }
        // What Ahnlich can't: refused, the grid filters.
        assert!(matches!(
            d.filtered_browse(&browse, &[f("n", FilterOp::Gt, vec![json!(1)])]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            d.sorted_browse(
                &browse,
                &[SortKey {
                    column: "title".into(),
                    descending: false
                }]
            ),
            Err(Error::Unsupported(_))
        ));
        // A search takes the filter too.
        let q = d
            .filtered_browse(
                &format!("GETSIMN 3 WITH [0.1, 0.2] USING cosinesimilarity IN {a}"),
                &[f("lang", FilterOp::Eq, vec![json!("en")])],
            )
            .unwrap();
        let out = run(&mut s, &q).await.unwrap();
        assert_eq!(count(&out), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_designer_s_scripts_the_schema_and_sync() {
    let Some(url) = url() else { return };
    let (a, b) = ("dbine_it_ddl", "dbine_it_ddl_b");
    with_stores(&url, &[a, b], async {
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        run(&mut s, &format!("CREATENONLINEARALGORITHMINDEX (hnsw {{distance: cosine, ef_construction: 64}}) IN {a}"))
            .await
            .unwrap();
        let d = driver();
        // The store as a TableSchema, and its row count.
        let tables = s.database_schema().await.unwrap();
        let t = tables.iter().find(|t| t.name == a).expect("the store").clone();
        let cols: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cols[..2], ["key", "lang"]);
        assert_eq!(t.columns[0].data_type, "vector(2)");
        let counts = s.row_estimates().await.unwrap();
        assert_eq!(counts.iter().find(|c| c.object.name == a).unwrap().rows, 3);
        // Written back under another name: the same definition.
        let mut copy = t.clone();
        copy.name = b.into();
        let script = d
            .table_ddl(&copy, DdlParts { create: true, indexes: true, ..Default::default() })
            .unwrap();
        run(&mut s, &script).await.expect(&script);
        let def_a = s.definition(&store(a)).await.unwrap().unwrap();
        let def_b = s.definition(&store(b)).await.unwrap().unwrap();
        assert_eq!(def_b, def_a.replace(a, b));
        assert_eq!(
            def_a,
            format!("CREATESTORE {a} DIMENSION 2 PREDICATES (lang) NONLINEARALGORITHMINDEX (kdtree, hnsw {{distance: cosine, ef_construction: 64}})")
        );
        // Sync: a predicate more, the KD-tree gone, the HNSW changed.
        let old = s.database_schema().await.unwrap().into_iter().find(|t| t.name == b).unwrap();
        let mut new = old.clone();
        new.indexes.retain(|i| i.name != "kdtree");
        new.indexes.push(dbine_driver::IndexDef {
            name: "title".into(),
            columns: vec!["title".into()],
            ..Default::default()
        });
        for i in &mut new.indexes {
            if let Some(v) = i.vector.as_mut() {
                v.params.insert("ef_construction".into(), "128".into());
            }
        }
        let sync = d.sync_script(&[TableChange::Alter { old, new: new.clone() }]).unwrap();
        for st in &sync.statements {
            run(&mut s, st).await.expect(st);
        }
        let after = s.database_schema().await.unwrap().into_iter().find(|t| t.name == b).unwrap();
        let again = d.sync_script(&[TableChange::Alter { old: after, new }]).unwrap();
        assert!(again.statements.is_empty(), "{:?}", again.statements);
        assert_eq!(
            s.definition(&store(b)).await.unwrap().unwrap(),
            format!("CREATESTORE {b} DIMENSION 2 PREDICATES (lang, title) NONLINEARALGORITHMINDEX (hnsw {{distance: cosine, ef_construction: 128}})")
        );
        // A dimension change is a warning, never a drop.
        let mut wider = s.database_schema().await.unwrap().into_iter().find(|t| t.name == b).unwrap();
        let narrow = wider.clone();
        wider.columns[0].data_type = "vector(3)".into();
        let sync = d.sync_script(&[TableChange::Alter { old: narrow, new: wider }]).unwrap();
        assert!(sync.statements.is_empty());
        assert!(sync.warnings[0].contains("dimensión"));
    })
    .await;
}

/// Collects a read's batches.
#[derive(Default)]
struct Collect {
    columns: Vec<TransferColumn>,
    rows: Vec<Vec<Cell>>,
}

impl dbine_driver::BatchSink for Collect {
    fn begin(&mut self, columns: &[TransferColumn]) -> std::io::Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }
    fn batch(&mut self, batch: dbine_driver::RowBatch) -> std::io::Result<()> {
        self.rows.extend(batch.rows);
        Ok(())
    }
}

/// Hands rows to a load, a few at a time.
struct Rows(Vec<Vec<Cell>>);

#[dbine_driver::async_trait]
impl dbine_driver::BatchSource for Rows {
    async fn next(&mut self) -> Option<dbine_driver::RowBatch> {
        if self.0.is_empty() {
            return None;
        }
        let n = self.0.len().min(2);
        Some(dbine_driver::RowBatch {
            rows: self.0.drain(..n).collect(),
            bytes: 0,
        })
    }
}

async fn read_all(s: &mut Box<dyn Session>, name: &str, filter: Option<String>) -> Collect {
    let sink = Arc::new(Mutex::new(Collect::default()));
    let dyn_sink: BatchSinkRef = sink.clone();
    s.read_batches(
        &ReadSpec {
            table: store(name),
            columns: None,
            filter,
        },
        dyn_sink,
    )
    .await
    .unwrap();
    let mut c = sink.lock().unwrap();
    std::mem::take(&mut *c)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn transfers_writes_by_mode_and_sync_by_rows() {
    let Some(url) = url() else { return };
    let (a, b) = ("dbine_it_xfer", "dbine_it_xfer_b");
    with_stores(&url, &[a, b], async {
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        run(
            &mut s,
            &format!("SET (([0.9, 0.9], {{title: bin, img: /x0102ff}})) IN {a}"),
        )
        .await
        .unwrap();
        // Read: every field, the indexed first; the key as its text.
        let all = read_all(&mut s, a, None).await;
        let names: Vec<&str> = all.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names[..2], ["key", "lang"]);
        for c in ["title", "n", "img"] {
            assert!(names.contains(&c), "{c}: {names:?}");
        }
        assert_eq!(all.columns[0].type_name, "vector(2)");
        assert_eq!(all.rows.len(), 4);
        let img = names.iter().position(|n| *n == "img").unwrap();
        assert!(all
            .rows
            .iter()
            .any(|r| r[img] == Cell::Bytes(vec![1, 2, 255])));
        // A filtered read.
        let es = read_all(&mut s, a, Some("(lang = es)".into())).await;
        assert_eq!(es.rows.len(), 2);
        // Load into another store: the same entries.
        run(&mut s, &format!("CREATESTORE {b} DIMENSION 2"))
            .await
            .unwrap();
        let cols: Vec<String> = all.columns.iter().map(|c| c.name.clone()).collect();
        let n = s
            .bulk_load(
                &dbine_driver::LoadSpec {
                    table: store(b),
                    columns: cols.clone(),
                    table_lock: false,
                    keep_identity: false,
                    commit_rows: 100,
                    commit_bytes: 1 << 20,
                },
                &all.columns,
                &mut Rows(all.rows.clone()),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!(n, 4);
        assert_eq!(entries(&mut s, b).await, entries(&mut s, a).await);
        // A vector of another size is refused with its row.
        let e = s
            .bulk_load(
                &dbine_driver::LoadSpec {
                    table: store(b),
                    columns: vec!["key".into()],
                    table_lock: false,
                    keep_identity: false,
                    commit_rows: 100,
                    commit_bytes: 1 << 20,
                },
                &[TransferColumn {
                    name: "key".into(),
                    type_name: "vector(3)".into(),
                    nullable: false,
                }],
                &mut Rows(vec![vec![Cell::Text("[1,2,3]".into())]]),
                &|_| {},
            )
            .await
            .unwrap_err();
        assert!(e.to_string().contains("Fila 1"), "{e}");

        // Writes by mode, by vector.
        let wcols = vec!["key".to_string(), "title".to_string()];
        let tcols = vec![
            TransferColumn {
                name: "key".into(),
                type_name: "vector(2)".into(),
                nullable: false,
            },
            TransferColumn {
                name: "title".into(),
                type_name: "string".into(),
                nullable: true,
            },
        ];
        let spec = |mode: WriteMode| WriteSpec {
            table: store(b),
            columns: wcols.clone(),
            key: vec!["key".into()],
            mode,
        };
        let rows = |pairs: &[(&str, &str)]| -> Vec<Vec<Cell>> {
            pairs
                .iter()
                .map(|(k, t)| vec![Cell::Text(k.to_string()), Cell::Text(t.to_string())])
                .collect()
        };
        let e = s
            .write_rows(
                &spec(WriteMode::Insert),
                &tcols,
                &mut Rows(rows(&[("[0.1,0.2]", "x")])),
                &|_| {},
            )
            .await
            .unwrap_err();
        assert!(e.to_string().contains("ya existe"), "{e}");
        let r = s
            .write_rows(
                &spec(WriteMode::Update),
                &tcols,
                &mut Rows(rows(&[("[0.1,0.2]", "UNO"), ("[7,7]", "no")])),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (0, 1));
        let es = entries(&mut s, b).await;
        assert_eq!(by_key(&es, "[0.1,0.2]").unwrap()["title"], "UNO");
        assert_eq!(
            by_key(&es, "[0.1,0.2]").unwrap()["lang"],
            "es",
            "the other fields stay"
        );
        assert!(by_key(&es, "[7,7]").is_none());
        let r = s
            .write_rows(
                &spec(WriteMode::Upsert),
                &tcols,
                &mut Rows(rows(&[("[0.3,0.4]", "DOS"), ("[7,7]", "siete")])),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (1, 1));
        assert_eq!(entries(&mut s, b).await.len(), 5);
        let r = s
            .write_rows(
                &spec(WriteMode::Replace),
                &tcols,
                &mut Rows(rows(&[("[1,1]", "solo")])),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.deleted, r.inserted), (5, 1));
        assert_eq!(entries(&mut s, b).await.len(), 1);
        let bad = WriteSpec {
            key: vec!["title".into()],
            ..spec(WriteMode::Update)
        };
        assert!(matches!(
            s.write_rows(&bad, &tcols, &mut Rows(Vec::new()), &|_| {})
                .await,
            Err(Error::Unsupported(_))
        ));

        // Sync by rows: b becomes a again.
        let d = driver();
        run(&mut s, &format!("CLEARSTORE {b}")).await.unwrap();
        run(
            &mut s,
            &format!("SET (([0.1, 0.2], {{title: otro}}), ([5, 5], {{title: sobra}})) IN {b}"),
        )
        .await
        .unwrap();
        let spec_of = |name: &str| DeltaSpec {
            table: store(name),
            key: vec!["key".into()],
            columns: cols.clone(),
            buckets: dbine_driver::Buckets::Hash { n: 13 },
            depth: DeltaDepth::Full,
            max_cores: 0,
        };
        let mut t = connect(&url).await;
        let (sa, sb) = (spec_of(a), spec_of(b));
        let changed = dbine_driver::transfer::changed_buckets(
            &s.delta_summary(&sa).await.unwrap(),
            &t.delta_summary(&sb).await.unwrap(),
        );
        assert!(!changed.is_empty());
        let filter = d.delta_filter(&sa, &changed).unwrap();
        let part = read_all(&mut s, a, Some(filter)).await;
        let r = t
            .delta_apply(&sb, &changed, &part.columns, &mut Rows(part.rows), &|_| {})
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.deleted), (3, 1, 1));
        assert_eq!(
            s.delta_summary(&sa).await.unwrap(),
            t.delta_summary(&sb).await.unwrap()
        );
        assert_eq!(entries(&mut t, b).await, entries(&mut s, a).await);
        // Range buckets and another key: refused.
        assert!(matches!(
            s.key_range(&store(a), "key").await,
            Err(Error::Unsupported(_))
        ));
    })
    .await;
}
