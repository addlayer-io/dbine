//! Editing, filters and sort, the designer and schema sync, transfers,
//! write modes and the sync by rows, against Pinecone Local (see
//! `integration.rs` for the container). Reads `DBINE_TEST_PINECONE_URL`;
//! each test makes its own `dbine-it-*` indexes (two at most: the emulator
//! holds three) and deletes them at the end, even when a check fails.

use dbine_driver::{
    ColumnDef, ColumnFilter, ConnectionConfig, DdlParts, Driver, Error, FilterOp, IndexDef,
    ObjectRef, QueryOutcome, ResultColumn, RowChange, Session, SortKey, TableChange, TableSchema,
    VectorElement, VectorIndex, VectorMeta,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

/// One test at a time: the emulator holds three indexes.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn url() -> Option<String> {
    std::env::var("DBINE_TEST_PINECONE_URL").ok()
}

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "pinecone".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    c.options.insert("api_key".into(), "test-key".into());
    c
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_pinecone::drivers().remove(0)
}

async fn connect(url: &str, ns: Option<&str>) -> Box<dyn Session> {
    driver()
        .connect(&cfg(url, false), ns)
        .await
        .expect("connect")
}

/// Pinecone Local makes sparse indexes only with API 2025-01.
async fn connect_2025_01(url: &str) -> Box<dyn Session> {
    let mut c = cfg(url, false);
    c.options.insert("api_version".into(), "2025-01".into());
    driver().connect(&c, None).await.expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.map(|_| out)
}

fn index(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

async fn with_indexes<F: Future<Output = ()>>(url: &str, names: &[&str], body: F) {
    let _one = LOCK.lock().await;
    drop_all(url, names).await;
    let result = AssertUnwindSafe(body).catch_unwind().await;
    drop_all(url, names).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

async fn drop_all(url: &str, names: &[&str]) {
    if let Ok(mut s) = driver().connect(&cfg(url, false), None).await {
        for n in names {
            let _ = run(
                &mut s,
                &format!("PATCH /indexes/{n}\n{{\"deletion_protection\":\"disabled\"}}"),
            )
            .await;
            let _ = run(&mut s, &format!("DELETE /indexes/{n}")).await;
        }
    }
}

/// The records of the session's namespace, each as `{column: cell}`,
/// sorted by id.
async fn records(s: &mut Box<dyn Session>, name: &str) -> Vec<Value> {
    let browse = s.browse_query(&index(name), 1000);
    let out = run(s, &browse).await.expect("browse");
    let Some(r) = out.results.first() else {
        return Vec::new();
    };
    let mut v: Vec<Value> = r
        .rows
        .iter()
        .map(|row| {
            let mut o = serde_json::Map::new();
            for (c, x) in r.columns.iter().zip(row) {
                if !x.is_null() {
                    o.insert(c.name.clone(), x.clone());
                }
            }
            Value::Object(o)
        })
        .collect();
    v.sort_by_key(|r| r["id"].to_string());
    v
}

fn by_id<'a>(rs: &'a [Value], id: &str) -> Option<&'a Value> {
    rs.iter().find(|r| r["id"] == json!(id))
}

/// A dense index by dot product, records in the session's namespace.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /indexes
{{"name":"{name}","dimension":3,"metric":"dotproduct","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}}}}

POST /indexes/{name}/vectors/upsert
{{"vectors":[
  {{"id":"a","values":[1,0,0],"metadata":{{"genre":"drama","year":2020,"tags":["x","y"]}}}},
  {{"id":"b","values":[0,1,0],"metadata":{{"genre":"comedy","year":2021}}}},
  {{"id":"c","values":[0,0,1],"metadata":{{"genre":"drama","year":1999,"seen":true}}}}
]}}"#
        ),
    )
    .await
    .expect("seed");
}

fn typed(name: &str, ty: &str, vector: Option<VectorMeta>) -> ResultColumn {
    ResultColumn {
        name: name.into(),
        type_name: ty.into(),
        vector,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_edits_insert_update_and_delete_records() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let a = "dbine-it-edit";
    with_indexes(&url, &[a], async {
        let d = driver();
        let mut s = connect(&url, Some("en")).await;
        seed(&mut s, a).await;
        let types = vec![
            typed("id", "string", None),
            typed("genre", "string", None),
            typed("tags", "list", None),
            typed(
                "values",
                "vector(3)",
                Some(VectorMeta::dense(Some(3), VectorElement::F32)),
            ),
        ];
        let cols: Vec<String> = types.iter().map(|t| t.name.clone()).collect();
        // Insert: one with its id, one without (it gets a new one); a list
        // typed as the grid shows it.
        let script = d
            .insert_script_typed(
                &index(a),
                &types,
                &[
                    vec![
                        json!("n1"),
                        json!("nuevo"),
                        json!("[\"p\",\"q\"]"),
                        json!([0.5, 0.5, 0]),
                    ],
                    vec![
                        Value::Null,
                        json!("sin id"),
                        Value::Null,
                        json!([0, 0.5, 0.5]),
                    ],
                ],
            )
            .unwrap();
        assert!(
            script.contains(&format!("POST /indexes/{a}/vectors/upsert")),
            "{script}"
        );
        run(&mut s, &script).await.expect("insert");
        let rs = records(&mut s, a).await;
        assert_eq!(rs.len(), 5);
        let n1 = by_id(&rs, "n1").unwrap();
        assert_eq!(n1["genre"], json!("nuevo"));
        assert_eq!(n1["tags"], json!("[\"p\",\"q\"]"));
        assert_eq!(n1["values"], json!("[0.5,0.5,0]"));
        assert!(rs.iter().any(|r| r["genre"] == json!("sin id")));
        // The edits went to the tab's namespace only.
        let mut dflt = connect(&url, None).await;
        assert!(records(&mut dflt, a).await.is_empty());

        // Update: metadata keys and the vector, by id.
        let row = |r: &Value| -> Vec<(String, Value)> {
            r.as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        let script = d
            .update_script_typed(
                &index(a),
                &[RowChange {
                    key: vec![("id".into(), json!("a"))],
                    set: vec![
                        ("genre".into(), json!("thriller")),
                        ("values".into(), json!([2, 0, 0])),
                    ],
                    row: row(by_id(&rs, "a").unwrap()),
                    ..Default::default()
                }],
                &types,
            )
            .unwrap();
        assert!(script.contains("/vectors/update"), "{script}");
        run(&mut s, &script).await.expect("update");
        let rs = records(&mut s, a).await;
        let one = by_id(&rs, "a").unwrap();
        assert_eq!(one["genre"], json!("thriller"));
        assert_eq!(one["values"], json!("[2,0,0]"));
        assert_eq!(one["year"], json!(2020));
        // A key set to null: the record is written whole, without it.
        let script = d
            .update_script_typed(
                &index(a),
                &[RowChange {
                    key: vec![("id".into(), json!("a"))],
                    set: vec![("year".into(), Value::Null)],
                    row: row(by_id(&rs, "a").unwrap()),
                    ..Default::default()
                }],
                &types,
            )
            .unwrap();
        assert!(script.contains("/vectors/upsert"), "{script}");
        run(&mut s, &script).await.expect("remove a key");
        let rs = records(&mut s, a).await;
        let one = by_id(&rs, "a").unwrap();
        assert!(one.get("year").is_none(), "{one}");
        assert_eq!(one["genre"], json!("thriller"));
        assert_eq!(one["values"], json!("[2,0,0]"));
        // Without the whole row it can't, and says why; an id doesn't change,
        // nor does a dense index's record go without its vector.
        let no_row = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![("genre".into(), Value::Null)],
            row: vec![],
            ..Default::default()
        };
        assert!(matches!(
            d.update_script(&index(a), &[no_row]),
            Err(Error::Unsupported(_))
        ));
        let renamed = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![("id".into(), json!("z"))],
            row: vec![],
            ..Default::default()
        };
        assert!(matches!(
            d.update_script(&index(a), &[renamed]),
            Err(Error::Unsupported(_))
        ));
        let no_vector = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![("values".into(), Value::Null)],
            row: row(by_id(&rs, "a").unwrap()),
            ..Default::default()
        };
        assert!(d
            .update_script_typed(&index(a), &[no_vector], &types)
            .is_err());

        // Delete by id.
        let script = d
            .delete_script(
                &index(a),
                &[
                    vec![("id".into(), json!("b"))],
                    vec![("id".into(), json!("n1"))],
                ],
            )
            .unwrap();
        run(&mut s, &script).await.expect("delete");
        let rs = records(&mut s, a).await;
        assert_eq!(rs.len(), 3);
        assert!(by_id(&rs, "b").is_none() && by_id(&rs, "n1").is_none());
        let _ = cols;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sparse_records_are_edited_in_pinecones_form() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let a = "dbine-it-sparse";
    with_indexes(&url, &[a], async {
        let d = driver();
        let mut s = connect_2025_01(&url).await;
        run(
            &mut s,
            &format!(r#"POST /indexes
{{"name":"{a}","metric":"dotproduct","vector_type":"sparse","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}}}}"#),
        )
        .await
        .expect("create");
        let cols = s.columns(&index(a)).await.unwrap();
        let names: Vec<(&str, &str)> = cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())).collect();
        assert_eq!(names, [("id", "string"), ("sparse_values", "sparse_vector")]);
        let types = vec![
            typed("id", "string", None),
            typed("k", "string", None),
            typed("sparse_values", "sparse_vector", Some(VectorMeta::sparse(None, VectorElement::F32))),
        ];
        // Pinecone's own form, and pgvector's text (positions from 1).
        let script = d
            .insert_script_typed(
                &index(a),
                &types,
                &[
                    vec![json!("s1"), json!("uno"), json!("{\"indices\":[1,5],\"values\":[0.5,0.25]}")],
                    vec![json!("s2"), Value::Null, json!("{3:0.75}/10")],
                ],
            )
            .unwrap();
        run(&mut s, &script).await.expect("insert");
        let rs = records(&mut s, a).await;
        assert_eq!(by_id(&rs, "s1").unwrap()["sparse_values"], json!("{\"indices\":[1,5],\"values\":[0.5,0.25]}"));
        assert_eq!(by_id(&rs, "s2").unwrap()["sparse_values"], json!("{\"indices\":[2],\"values\":[0.75]}"));
        let browse = s.browse_query(&index(a), 10);
        let out = run(&mut s, &browse).await.unwrap();
        let col = out.results[0].columns.iter().find(|c| c.name == "sparse_values").unwrap();
        assert!(col.vector.as_ref().is_some_and(|v| v.sparse));
        // Changing it: an update with Pinecone's form.
        let script = d
            .update_script_typed(
                &index(a),
                &[RowChange {
                    key: vec![("id".into(), json!("s1"))],
                    set: vec![("sparse_values".into(), json!("{\"indices\":[9],\"values\":[1]}"))],
                    row: vec![], ..Default::default()
                }],
                &types,
            )
            .unwrap();
        run(&mut s, &script).await.expect("update");
        let rs = records(&mut s, a).await;
        assert_eq!(by_id(&rs, "s1").unwrap()["sparse_values"], json!("{\"indices\":[9],\"values\":[1]}"));
    })
    .await;
}

fn filter(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
    ColumnFilter {
        column: column.into(),
        op,
        values,
        sql: None,
    }
}

async fn ids_of(s: &mut Box<dyn Session>, query: &str) -> Vec<String> {
    let out = run(s, query)
        .await
        .unwrap_or_else(|e| panic!("{query}: {e}"));
    let Some(r) = out.results.first() else {
        return Vec::new();
    };
    let i = r.columns.iter().position(|c| c.name == "id").unwrap();
    let mut ids: Vec<String> = r
        .rows
        .iter()
        .map(|row| row[i].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_filters_and_sort_run_on_the_server() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let a = "dbine-it-filter";
    with_indexes(&url, &[a], async {
        let d = driver();
        let mut s = connect(&url, None).await;
        seed(&mut s, a).await;
        let browse = s.browse_query(&index(a), 100);
        let f = |fs: &[ColumnFilter]| d.filtered_browse(&browse, fs).unwrap();
        // Metadata: Pinecone's filter.
        assert_eq!(
            ids_of(
                &mut s,
                &f(&[filter("genre", FilterOp::Eq, vec![json!("drama")])])
            )
            .await,
            ["a", "c"]
        );
        assert_eq!(
            ids_of(
                &mut s,
                &f(&[filter("genre", FilterOp::Ne, vec![json!("drama")])])
            )
            .await,
            ["b"]
        );
        assert_eq!(
            ids_of(
                &mut s,
                &f(&[filter("year", FilterOp::Ge, vec![json!(2020)])])
            )
            .await,
            ["a", "b"]
        );
        assert_eq!(
            ids_of(
                &mut s,
                &f(&[filter("year", FilterOp::In, vec![json!(1999), json!(2021)])])
            )
            .await,
            ["b", "c"]
        );
        assert_eq!(
            ids_of(&mut s, &f(&[filter("seen", FilterOp::IsTrue, vec![])])).await,
            ["c"]
        );
        assert_eq!(
            ids_of(&mut s, &f(&[filter("seen", FilterOp::IsNull, vec![])])).await,
            ["a", "b"]
        );
        assert_eq!(
            ids_of(
                &mut s,
                &f(&[
                    filter("genre", FilterOp::Eq, vec![json!("drama")]),
                    filter("year", FilterOp::Lt, vec![json!(2000)])
                ])
            )
            .await,
            ["c"]
        );
        // The id: fetched by its ids, or listed by its prefix.
        assert_eq!(
            ids_of(&mut s, &f(&[filter("id", FilterOp::Eq, vec![json!("b")])])).await,
            ["b"]
        );
        assert_eq!(
            ids_of(
                &mut s,
                &f(&[filter("id", FilterOp::In, vec![json!("a"), json!("c")])])
            )
            .await,
            ["a", "c"]
        );
        assert_eq!(
            ids_of(
                &mut s,
                &f(&[filter("id", FilterOp::StartsWith, vec![json!("b")])])
            )
            .await,
            ["b"]
        );
        // What Pinecone can't filter is refused with the reason (the grid
        // filters the rows it loaded).
        for bad in [
            filter("genre", FilterOp::Contains, vec![json!("ra")]),
            filter("genre", FilterOp::Gt, vec![json!("a")]),
            filter("values", FilterOp::IsNull, vec![]),
            filter("id", FilterOp::Gt, vec![json!("a")]),
        ] {
            assert!(
                matches!(
                    d.filtered_browse(&browse, std::slice::from_ref(&bad)),
                    Err(Error::Unsupported(_))
                ),
                "{bad:?}"
            );
        }
        // Sort: by id ascending is the list's own order; the rest can't.
        let key = |c: &str, desc: bool| SortKey {
            column: c.into(),
            descending: desc,
        };
        assert_eq!(
            d.sorted_browse(&browse, &[key("id", false)]).unwrap(),
            browse
        );
        assert!(matches!(
            d.sorted_browse(&browse, &[key("id", true)]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            d.sorted_browse(&browse, &[key("year", false)]),
            Err(Error::Unsupported(_))
        ));
    })
    .await;
}

fn column(name: &str, ty: &str) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        ..Default::default()
    }
}

fn vector_index(col: &str, metric: &str) -> IndexDef {
    IndexDef {
        name: col.into(),
        columns: vec![col.into()],
        vector: Some(VectorIndex {
            algorithm: None,
            metric: Some(metric.into()),
            params: Default::default(),
        }),
        ..Default::default()
    }
}

async fn schema_of(s: &mut Box<dyn Session>, name: &str) -> TableSchema {
    s.database_schema()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("{name} in the schema"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_designers_index_reads_back_and_syncs() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine-it-design", "dbine-it-design-b");
    with_indexes(&url, &[a, b], async {
        let d = driver();
        let spec = d.designer().expect("a designer");
        assert_eq!(spec.kind, "collection");
        assert!(spec.vector_indexes.is_some());
        let mut s = connect(&url, None).await;
        let mut opts = std::collections::BTreeMap::new();
        opts.insert("cloud".to_string(), "aws".to_string());
        opts.insert("region".to_string(), "us-east-1".to_string());
        opts.insert("deletion_protection".to_string(), "disabled".to_string());
        let t = TableSchema {
            kind: "collection".into(),
            name: a.into(),
            columns: vec![
                column("embedding", "vector(4)"),
                column("sparse_values", "sparse_vector"),
                column("genre", "string"),
            ],
            indexes: vec![vector_index("embedding", "ip")],
            options: opts,
            ..Default::default()
        };
        let ddl = d
            .table_ddl(
                &t,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(ddl.contains("POST /indexes\n"), "{ddl}");
        run(&mut s, &ddl).await.expect("the designer's DDL runs");
        // It reads back as Pinecone keeps it: the vector is `values`.
        let back = schema_of(&mut s, a).await;
        let cols: Vec<(&str, &str)> = back
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "string"),
                ("values", "vector(4)"),
                ("sparse_values", "sparse_vector")
            ]
        );
        let vi = back.indexes.iter().find(|i| i.vector.is_some()).unwrap();
        assert_eq!(vi.columns, ["values"]);
        assert_eq!(vi.vector.as_ref().unwrap().metric.as_deref(), Some("ip"));
        assert_eq!(back.primary_key.as_ref().unwrap().columns, ["id"]);
        assert!(s
            .row_estimates()
            .await
            .unwrap()
            .iter()
            .any(|r| r.object.name == a && r.rows == 0));
        // Its DDL makes the same index again under another name.
        let mut copy = back.clone();
        copy.name = b.into();
        let ddl = d
            .table_ddl(
                &copy,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        run(&mut s, &ddl).await.expect("copy");
        let mut again = schema_of(&mut s, b).await;
        again.name = a.into();
        assert_eq!(again, back);

        // Schema sync: what Pinecone changes in place goes in one PATCH; the
        // rest is left as it is, with a warning.
        let mut new = back.clone();
        new.options
            .insert("deletion_protection".into(), "enabled".into());
        new.columns
            .iter_mut()
            .find(|c| c.name == "values")
            .unwrap()
            .data_type = "vector(8)".into();
        let sync = d
            .sync_script(&[TableChange::Alter {
                old: back.clone(),
                new: new.clone(),
            }])
            .unwrap();
        assert_eq!(sync.statements.len(), 1, "{:?}", sync.statements);
        assert!(
            sync.statements[0].starts_with(&format!("PATCH /indexes/{a}\n")),
            "{:?}",
            sync.statements
        );
        assert!(
            sync.warnings.iter().any(|w| w.contains("dimensión")),
            "{:?}",
            sync.warnings
        );
        for st in &sync.statements {
            run(&mut s, st).await.expect("the sync runs");
        }
        let after = schema_of(&mut s, a).await;
        assert_eq!(
            after.options.get("deletion_protection").map(String::as_str),
            Some("enabled")
        );
        // Protected: the DDL's drop takes the protection off first.
        let drop = d
            .table_ddl(
                &after,
                DdlParts {
                    drop: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let (patch, delete) = (
            drop.find(&format!("PATCH /indexes/{a}\n")),
            drop.find(&format!("DELETE /indexes/{a}")),
        );
        assert!(patch.is_some() && patch < delete, "{drop}");
        run(&mut s, &drop).await.expect("drop");
        assert!(!s.list_objects().await.unwrap().iter().any(|o| o.name == a));
        // Create and drop as sync changes.
        let sync = d
            .sync_script(&[
                TableChange::Create {
                    table: back.clone(),
                },
                TableChange::Drop {
                    table: again.clone(),
                },
            ])
            .unwrap();
        assert!(
            sync.warnings.iter().any(|w| w.contains(a)),
            "{:?}",
            sync.warnings
        );
        assert!(
            sync.statements
                .iter()
                .any(|st| st.starts_with("POST /indexes\n")),
            "{:?}",
            sync.statements
        );
    })
    .await;
}

/// Collects a read's batches.
#[derive(Default)]
struct Collect {
    columns: Vec<dbine_driver::TransferColumn>,
    rows: Vec<Vec<dbine_driver::Cell>>,
}

impl dbine_driver::BatchSink for Collect {
    fn begin(&mut self, columns: &[dbine_driver::TransferColumn]) -> std::io::Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }
    fn batch(&mut self, batch: dbine_driver::RowBatch) -> std::io::Result<()> {
        self.rows.extend(batch.rows);
        Ok(())
    }
}

/// Hands rows to a load, a few at a time.
struct Rows(Vec<Vec<dbine_driver::Cell>>);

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

async fn read_all(
    s: &mut Box<dyn Session>,
    name: &str,
    columns: Option<Vec<String>>,
    filter: Option<String>,
) -> Collect {
    let sink = Arc::new(std::sync::Mutex::new(Collect::default()));
    let spec = dbine_driver::ReadSpec {
        table: index(name),
        columns,
        filter,
    };
    let n = s.read_batches(&spec, sink.clone()).await.expect("read");
    let c = std::mem::take(&mut *sink.lock().unwrap());
    assert_eq!(n as usize, c.rows.len());
    c
}

fn load_spec(name: &str, columns: &[dbine_driver::TransferColumn]) -> dbine_driver::LoadSpec {
    dbine_driver::LoadSpec {
        table: index(name),
        columns: columns.iter().map(|c| c.name.clone()).collect(),
        table_lock: false,
        keep_identity: true,
        commit_rows: dbine_driver::LoadSpec::DEFAULT_COMMIT_ROWS,
        commit_bytes: dbine_driver::LoadSpec::DEFAULT_COMMIT_BYTES,
    }
}

/// `a`'s structure under another name, empty.
async fn empty_copy(s: &mut Box<dyn Session>, a: &str, b: &str) {
    let mut t = schema_of(s, a).await;
    t.name = b.into();
    let ddl = driver()
        .table_ddl(
            &t,
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
    run(s, &ddl).await.expect("copy's structure");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn transfers_read_typed_batches_and_load_them_back() {
    use dbine_driver::Cell;
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine-it-xfer", "dbine-it-xfer-copy");
    with_indexes(&url, &[a, b], async {
        let d = driver();
        assert!(d.supports_bulk_load());
        let mut s = connect(&url, Some("en")).await;
        seed(&mut s, a).await;

        // Every field, typed.
        let all = read_all(&mut s, a, None, None).await;
        let names: Vec<&str> = all.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names[0], "id");
        for n in ["genre", "year", "tags", "seen", "values"] {
            assert!(names.contains(&n), "{n}: {names:?}");
        }
        let at = |n: &str| names.iter().position(|x| *x == n).unwrap();
        let ty = |n: &str| all.columns[at(n)].type_name.clone();
        assert_eq!(ty("id"), "string");
        assert_eq!(ty("genre"), "string");
        assert_eq!(ty("year"), "number");
        assert_eq!(ty("values"), "vector(3)");
        assert_eq!(all.rows.len(), 3);
        let a_row = all
            .rows
            .iter()
            .find(|r| r[0] == Cell::Text("a".into()))
            .unwrap();
        assert_eq!(a_row[at("tags")], Cell::Json("[\"x\",\"y\"]".into()));
        assert_eq!(a_row[at("year")], Cell::Int(2020));
        assert_eq!(a_row[at("seen")], Cell::Null);
        assert_eq!(a_row[at("values")], Cell::Text("[1,0,0]".into()));

        // A Pinecone filter, and asked-for columns in their order.
        let some = read_all(
            &mut s,
            a,
            Some(vec!["values".into(), "id".into(), "genre".into()]),
            Some(r#"{"year":{"$gte":2021}}"#.into()),
        )
        .await;
        assert_eq!(some.rows.len(), 1);
        assert_eq!(some.rows[0][1], Cell::Text("b".into()));
        assert_eq!(some.rows[0][2], Cell::Text("comedy".into()));
        // A filter that isn't Pinecone's.
        let sink = Arc::new(std::sync::Mutex::new(Collect::default()));
        let spec = dbine_driver::ReadSpec {
            table: index(a),
            columns: None,
            filter: Some("year > 5".into()),
        };
        assert!(s.read_batches(&spec, sink).await.is_err());

        // Loaded into a copy of its structure: the same records.
        empty_copy(&mut s, a, b).await;
        let loaded = s
            .bulk_load(
                &load_spec(b, &all.columns),
                &all.columns,
                &mut Rows(all.rows.clone()),
                &|_| {},
            )
            .await
            .expect("load");
        assert_eq!(loaded, 3);
        assert_eq!(records(&mut s, b).await, records(&mut s, a).await);
        // Another engine's vector column loads as `values`, its other columns as metadata.
        let other = vec![
            dbine_driver::TransferColumn {
                name: "pk".into(),
                type_name: "integer".into(),
                nullable: false,
            },
            dbine_driver::TransferColumn {
                name: "embedding".into(),
                type_name: "vector(3)".into(),
                nullable: true,
            },
            dbine_driver::TransferColumn {
                name: "made".into(),
                type_name: "timestamp".into(),
                nullable: true,
            },
        ];
        let mut ls = load_spec(b, &other);
        ls.columns = vec!["id".into(), "embedding".into(), "made".into()];
        s.bulk_load(
            &ls,
            &other,
            &mut Rows(vec![vec![
                Cell::Int(42),
                Cell::Text("[0.25,0.5,0.75]".into()),
                Cell::DateTime("2024-01-31 10:00:00".into()),
            ]]),
            &|_| {},
        )
        .await
        .expect("load from another engine");
        let rs = records(&mut s, b).await;
        let r42 = by_id(&rs, "42").unwrap();
        assert_eq!(r42["values"], json!("[0.25,0.5,0.75]"));
        assert_eq!(r42["made"], json!("2024-01-31 10:00:00"));

        // Read-only: no load.
        let mut ro = driver()
            .connect(&cfg(&url, true), Some("en"))
            .await
            .unwrap();
        let e = ro
            .bulk_load(
                &load_spec(b, &all.columns),
                &all.columns,
                &mut Rows(all.rows.clone()),
                &|_| {},
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("solo lectura"), "{e}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_modes_go_by_record_id() {
    use dbine_driver::{Cell, TransferColumn, WriteMode, WriteSpec};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let a = "dbine-it-write";
    with_indexes(&url, &[a], async {
        assert_eq!(driver().write_modes(), WriteMode::ALL.to_vec());
        let mut s = connect(&url, None).await;
        seed(&mut s, a).await;
        let cols: Vec<TransferColumn> = ["id", "genre", "values"]
            .iter()
            .map(|n| TransferColumn {
                name: n.to_string(),
                type_name: String::new(),
                nullable: true,
            })
            .collect();
        let spec = |mode: WriteMode| WriteSpec {
            table: index(a),
            columns: cols.iter().map(|c| c.name.clone()).collect(),
            key: if mode.needs_key() {
                vec!["id".into()]
            } else {
                vec![]
            },
            mode,
        };
        let row = |id: &str, genre: Option<&str>, values: Option<&str>| {
            vec![
                Cell::Text(id.into()),
                genre.map_or(Cell::Null, |g| Cell::Text(g.into())),
                values.map_or(Cell::Null, |v| Cell::Text(v.into())),
            ]
        };
        // Insert: new records; an id that exists is refused.
        let r = s
            .write_rows(
                &spec(WriteMode::Insert),
                &cols,
                &mut Rows(vec![row("d", Some("doc"), Some("[1,1,1]"))]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.atomic), (1, 0, false));
        let e = s
            .write_rows(
                &spec(WriteMode::Insert),
                &cols,
                &mut Rows(vec![row("a", Some("x"), Some("[1,0,0]"))]),
                &|_| {},
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("ya existe"), "{e}");
        // Update: the given keys and vector of records that exist, the rest
        // of each record kept; others left out; a null key removed.
        let r = s
            .write_rows(
                &spec(WriteMode::Update),
                &cols,
                &mut Rows(vec![
                    row("a", Some("DRAMA"), Some("[2,2,2]")),
                    row("zz", Some("no"), Some("[1,1,1]")),
                    row("b", None, Some("[0,3,0]")),
                ]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (0, 2));
        let rs = records(&mut s, a).await;
        let ra = by_id(&rs, "a").unwrap();
        assert_eq!(ra["genre"], json!("DRAMA"));
        assert_eq!(ra["values"], json!("[2,2,2]"));
        assert_eq!(ra["year"], json!(2020));
        assert!(by_id(&rs, "zz").is_none());
        let rb = by_id(&rs, "b").unwrap();
        assert!(rb.get("genre").is_none(), "{rb}");
        assert_eq!(rb["year"], json!(2021));
        // Upsert: updates and inserts.
        let r = s
            .write_rows(
                &spec(WriteMode::Upsert),
                &cols,
                &mut Rows(vec![
                    row("c", Some("CINE"), Some("[0,0,5]")),
                    row("e", Some("nuevo"), Some("[5,0,0]")),
                ]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (1, 1));
        let rs = records(&mut s, a).await;
        assert_eq!(by_id(&rs, "c").unwrap()["seen"], json!(true));
        assert_eq!(by_id(&rs, "e").unwrap()["genre"], json!("nuevo"));
        // The key is the id, nothing else.
        let mut bad = spec(WriteMode::Update);
        bad.key = vec!["genre".into()];
        assert!(matches!(
            s.write_rows(&bad, &cols, &mut Rows(vec![]), &|_| {}).await,
            Err(Error::Unsupported(_))
        ));
        // Replace: every record of the namespace goes, these come.
        let r = s
            .write_rows(
                &spec(WriteMode::Replace),
                &cols,
                &mut Rows(vec![row("z", Some("solo"), Some("[1,2,3]"))]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.deleted, r.inserted), (5, 1));
        let rs = records(&mut s, a).await;
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0]["id"], json!("z"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sync_by_rows_applies_only_what_changed() {
    use dbine_driver::{Buckets, DeltaDepth, DeltaSpec};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine-it-delta", "dbine-it-delta-copy");
    with_indexes(&url, &[a, b], async {
        let d = driver();
        assert!(d.supports_delta());
        let mut src = connect(&url, None).await;
        let mut tgt = connect(&url, None).await;
        seed(&mut src, a).await;
        // More records, so the buckets spread.
        let more: Vec<String> = (100..140)
            .map(|i| {
                format!(r#"{{"id":"r{i}","values":[0.1,0.1,{i}],"metadata":{{"title":"p{i}"}}}}"#)
            })
            .collect();
        run(
            &mut src,
            &format!(
                "POST /indexes/{a}/vectors/upsert\n{{\"vectors\":[{}]}}",
                more.join(",")
            ),
        )
        .await
        .unwrap();
        // The target: a copy, then changed.
        empty_copy(&mut tgt, a, b).await;
        let all = read_all(&mut src, a, None, None).await;
        tgt.bulk_load(
            &load_spec(b, &all.columns),
            &all.columns,
            &mut Rows(all.rows.clone()),
            &|_| {},
        )
        .await
        .unwrap();
        run(
            &mut tgt,
            &format!(
                r#"POST /indexes/{b}/vectors/update
{{"id":"r105","setMetadata":{{"title":"cambiado"}}}}

POST /indexes/{b}/vectors/delete
{{"ids":["r110","c"]}}

POST /indexes/{b}/vectors/upsert
{{"vectors":[{{"id":"sobra","values":[9,9,9],"metadata":{{"title":"sobra"}}}}]}}"#
            ),
        )
        .await
        .unwrap();
        // Pinecone's ids are text: no id range, the sync groups by hash.
        assert!(matches!(
            src.key_range(&index(a), "id").await,
            Err(Error::Unsupported(_))
        ));
        let columns: Vec<String> = all.columns.iter().map(|c| c.name.clone()).collect();
        let spec_for = |t: &str| DeltaSpec {
            table: index(t),
            key: vec!["id".into()],
            columns: columns.clone(),
            buckets: Buckets::Hash { n: 17 },
            depth: DeltaDepth::Full,
            max_cores: 0,
        };
        let (sa, sb) = (spec_for(a), spec_for(b));
        let changed = dbine_driver::transfer::changed_buckets(
            &src.delta_summary(&sa).await.unwrap(),
            &tgt.delta_summary(&sb).await.unwrap(),
        );
        assert!(!changed.is_empty() && changed.len() <= 4, "{changed:?}");
        // Only the changed buckets' source rows are read and applied.
        let filter = d.delta_filter(&sa, &changed).unwrap();
        let part = read_all(&mut src, a, Some(columns.clone()), Some(filter)).await;
        assert!(part.rows.len() < all.rows.len());
        let r = tgt
            .delta_apply(&sb, &changed, &part.columns, &mut Rows(part.rows), &|_| {})
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.deleted), (2, 1, 1), "{r:?}");
        assert!(!r.notes.is_empty());
        // Now both sides sum the same, and hold the same records.
        assert_eq!(
            src.delta_summary(&sa).await.unwrap(),
            tgt.delta_summary(&sb).await.unwrap()
        );
        assert_eq!(records(&mut tgt, b).await, records(&mut src, a).await);
        // Applying every bucket (an empty list) finds nothing more to do.
        let whole = read_all(&mut src, a, Some(columns.clone()), None).await;
        let r = tgt
            .delta_apply(&sb, &[], &whole.columns, &mut Rows(whole.rows), &|_| {})
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.deleted), (0, 0, 0));
    })
    .await;
}
