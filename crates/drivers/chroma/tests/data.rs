//! Against a real Chroma: editing records, filtering and sorting the
//! browse, the designer's scripts, schema sync, transfers and data compare.
//! Reads `DBINE_TEST_CHROMA_URL`. Every collection is named `dbine_it_*`
//! and each test drops what it made, even when a check fails.
//!
//! No test writes lists into metadata: Chroma 1.4.4 keeps a dropped
//! collection's list values and shows them on records of collections made
//! later, which would break the next run's checks.
//!
//! ```sh
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 \
//!   cargo test -p dbine-driver-chroma --test data -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, Driver, Error, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

fn url() -> Option<String> {
    std::env::var("DBINE_TEST_CHROMA_URL").ok()
}

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "chroma".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    }
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_chroma::drivers().remove(0)
}

async fn connect(url: &str) -> Box<dyn Session> {
    driver()
        .connect(&cfg(url, false), None)
        .await
        .expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.map(|_| out)
}

fn coll(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

/// Runs `body`, then drops `names` whatever happened.
async fn with_collections<F: Future<Output = ()>>(url: &str, names: &[&str], body: F) {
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
            let _ = run(&mut s, &format!("DELETE /collections/{n}")).await;
        }
    }
}

/// The records of `name` as JSON objects (column → cell), as the browse
/// shows them.
async fn records(s: &mut Box<dyn Session>, name: &str) -> Vec<Value> {
    let browse = s.browse_query(&coll(name), 1000);
    let out = run(s, &browse).await.unwrap();
    let r = &out.results[0];
    r.rows
        .iter()
        .map(|row| {
            let mut o = serde_json::Map::new();
            for (c, v) in r.columns.iter().zip(row) {
                o.insert(c.name.clone(), v.clone());
            }
            Value::Object(o)
        })
        .collect()
}

fn by_id<'a>(rs: &'a [Value], id: &str) -> Option<&'a Value> {
    rs.iter().find(|r| r["id"] == json!(id))
}

/// A cosine collection with three records.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    seed_in(s, name, "cosine").await
}

/// The same in another space. A cosine collection keeps its embeddings
/// normalized and gives them back with float32 rounding (`[2,2,2]` reads as
/// `[1.9999999,…]`): checks that compare embeddings exactly use `l2`.
async fn seed_in(s: &mut Box<dyn Session>, name: &str, space: &str) {
    run(
        s,
        &format!(
            r#"POST /collections
{{"name":"{name}","configuration":{{"hnsw":{{"space":"{space}"}}}}}}

POST /collections/{name}/add
{{"ids":["a","b","c"],
  "embeddings":[[0.1,0.2,0.3],[0.3,0.2,0.1],[0.2,0.2,0.2]],
  "documents":["hola mundo","chau mundo",null],
  "metadatas":[{{"title":"uno","n":1,"price":3.5,"ok":true}},{{"title":"dos","n":2,"ok":false}},{{"n":3}}]}}"#
        ),
    )
    .await
    .expect("seed");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_edits_insert_update_and_delete_records() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let a = "dbine_it_edit";
    with_collections(&url, &[a], async {
        let d = driver();
        let mut s = connect(&url).await;
        seed(&mut s, a).await;

        // The browse's columns are the script's types, as the grid sends them.
        let browse = s.browse_query(&coll(a), 100);
        let out = run(&mut s, &browse).await.unwrap();
        let types: Vec<ResultColumn> = out.results[0].columns.clone();

        // Insert: two records, one without a document or metadata.
        let cols = ["id", "document", "title", "price", "embedding"];
        let pick: Vec<ResultColumn> = cols
            .iter()
            .map(|c| types.iter().find(|t| t.name == *c).unwrap().clone())
            .collect();
        let rows = vec![
            vec![
                json!("d"),
                json!("diez"),
                json!("diez"),
                json!(1.5),
                json!("[1,0,0]"),
            ],
            vec![
                json!("e"),
                json!(null),
                json!(null),
                json!(null),
                json!([0, 1, 0]),
            ],
        ];
        let script = d.insert_script_typed(&coll(a), &pick, &rows).unwrap();
        run(&mut s, &script).await.expect("insert runs");
        let rs = records(&mut s, a).await;
        assert_eq!(rs.len(), 5);
        let dd = by_id(&rs, "d").unwrap();
        assert_eq!(dd["title"], json!("diez"));
        assert_eq!(dd["document"], json!("diez"));
        assert_eq!(dd["embedding"], json!("[1,0,0]"));
        let e = by_id(&rs, "e").unwrap();
        assert_eq!(e["document"], Value::Null);
        assert_eq!(e["title"], Value::Null);

        // Update: a metadata key, one removed, the document and the embedding.
        let change = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![
                ("title".into(), json!("UNO")),
                ("price".into(), json!(null)),
                ("document".into(), json!("hola de nuevo")),
                ("embedding".into(), json!([9, 9, 9])),
            ],
            ..Default::default()
        };
        let script = d.update_script_typed(&coll(a), &[change], &types).unwrap();
        run(&mut s, &script).await.expect("update runs");
        let rs = records(&mut s, a).await;
        let one = by_id(&rs, "a").unwrap();
        assert_eq!(one["title"], json!("UNO"));
        assert_eq!(one["price"], Value::Null);
        assert_eq!(one["document"], json!("hola de nuevo"));
        assert_eq!(one["embedding"], json!("[9,9,9]"));
        // The other metadata keys stay.
        assert_eq!(one["n"], json!(1));
        assert_eq!(one["ok"], json!(true));

        // Untyped, as a copy from another grid sends it.
        let change = RowChange {
            key: vec![("id".into(), json!("b"))],
            set: vec![("n".into(), json!(20))],
            ..Default::default()
        };
        run(&mut s, &d.update_script(&coll(a), &[change]).unwrap())
            .await
            .expect("untyped update runs");
        assert_eq!(
            by_id(&records(&mut s, a).await, "b").unwrap()["n"],
            json!(20)
        );

        // Delete by id.
        let keys = vec![
            vec![("id".to_string(), json!("b"))],
            vec![("id".to_string(), json!("e"))],
        ];
        let out = run(&mut s, &d.delete_script(&coll(a), &keys).unwrap())
            .await
            .expect("delete runs");
        assert_eq!(out.results[0].rows_affected, Some(2));
        let rs = records(&mut s, a).await;
        assert_eq!(rs.len(), 3);
        assert!(by_id(&rs, "b").is_none());
    })
    .await;
}

fn filter(
    column: &str,
    op: dbine_driver::FilterOp,
    values: Vec<Value>,
) -> dbine_driver::ColumnFilter {
    dbine_driver::ColumnFilter {
        column: column.into(),
        op,
        values,
        sql: None,
    }
}

/// The ids a browse query returns, in order.
async fn ids_of(s: &mut Box<dyn Session>, query: &str) -> Vec<Value> {
    let out = run(s, query).await.unwrap();
    let r = &out.results[0];
    let i = r.columns.iter().position(|c| c.name == "id").unwrap();
    r.rows.iter().map(|row| row[i].clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_filters_run_on_the_server_and_sort_says_why_not() {
    use dbine_driver::FilterOp as Op;
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let a = "dbine_it_filter";
    with_collections(&url, &[a], async {
        let d = driver();
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let browse = s.browse_query(&coll(a), 100);
        for (filters, want) in [
            (vec![filter("title", Op::Eq, vec![json!("uno")])], vec!["a"]),
            (vec![filter("n", Op::Ge, vec![json!(2)])], vec!["b", "c"]),
            (vec![filter("price", Op::Lt, vec![json!("4")])], vec!["a"]),
            (
                vec![filter("n", Op::In, vec![json!(1), json!(3)])],
                vec!["a", "c"],
            ),
            (vec![filter("ok", Op::FalseOrNull, vec![])], vec!["b", "c"]),
            (vec![filter("ok", Op::IsTrue, vec![])], vec!["a"]),
            (
                vec![filter("document", Op::Contains, vec![json!("mundo")])],
                vec!["a", "b"],
            ),
            (
                vec![filter("document", Op::StartsWith, vec![json!("chau")])],
                vec!["b"],
            ),
            (
                vec![filter("document", Op::EndsWith, vec![json!("a mundo")])],
                vec!["a"],
            ),
            (
                vec![filter("document", Op::Eq, vec![json!("hola mundo")])],
                vec!["a"],
            ),
            (vec![filter("document", Op::IsNull, vec![])], vec!["c"]),
            (
                vec![filter("document", Op::NotNull, vec![])],
                vec!["a", "b"],
            ),
            (
                vec![filter("id", Op::In, vec![json!("a"), json!("c")])],
                vec!["a", "c"],
            ),
            (
                vec![
                    filter("document", Op::Contains, vec![json!("mundo")]),
                    filter("n", Op::Gt, vec![json!(1)]),
                ],
                vec!["b"],
            ),
        ] {
            let q = d.filtered_browse(&browse, &filters).unwrap();
            let got = ids_of(&mut s, &q).await;
            let want: Vec<Value> = want.iter().map(|w| json!(w)).collect();
            assert_eq!(got, want, "{filters:?}\n{q}");
        }
        // What Chroma can't filter or sort: the reason, before anything runs.
        let e = d
            .filtered_browse(&browse, &[filter("title", Op::Contains, vec![json!("n")])])
            .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        let e = d
            .sorted_browse(
                &browse,
                &[dbine_driver::SortKey {
                    column: "n".into(),
                    descending: true,
                }],
            )
            .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        // A read-only connection runs the filtered browse.
        let mut ro = driver().connect(&cfg(&url, true), None).await.unwrap();
        let q = d
            .filtered_browse(&browse, &[filter("n", Op::Le, vec![json!(1)])])
            .unwrap();
        assert_eq!(ids_of(&mut ro, &q).await, vec![json!("a")]);
    })
    .await;
}

fn column(name: &str, ty: &str, opts: &[(&str, &str)]) -> dbine_driver::ColumnDef {
    dbine_driver::ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        options: opts
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Default::default()
    }
}

fn vector_index(metric: &str, params: &[(&str, &str)]) -> dbine_driver::IndexDef {
    dbine_driver::IndexDef {
        name: "embedding".into(),
        columns: vec!["embedding".into()],
        vector: Some(dbine_driver::VectorIndex {
            algorithm: Some("hnsw".into()),
            metric: Some(metric.into()),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }),
        ..Default::default()
    }
}

const CREATE: dbine_driver::DdlParts = dbine_driver::DdlParts {
    drop: false,
    if_exists: false,
    create: true,
    indexes: true,
    foreign_keys: false,
};

async fn schema_of(s: &mut Box<dyn Session>, name: &str) -> dbine_driver::TableSchema {
    s.database_schema()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("{name} in the schema"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_designer_s_collection_reads_back_and_copies_the_same() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_it_designed", "dbine_it_designed_copy");
    with_collections(&url, &[a, b], async {
        let d = driver();
        let mut s = connect(&url).await;
        let mut t = dbine_driver::TableSchema {
            kind: "collection".into(),
            name: a.into(),
            columns: vec![
                column("id", "string", &[]),
                column("document", "string", &[]),
                column("title", "string", &[]),
                column("n", "integer", &[("inverted_index", "false")]),
                column("embedding", "vector(3)", &[]),
            ],
            indexes: vec![vector_index(
                "cosine",
                &[("m", "24"), ("ef_construction", "150"), ("ef_search", "60")],
            )],
            ..Default::default()
        };
        t.options
            .insert("metadata".into(), r#"{"owner":"it"}"#.into());
        let script = d.table_ddl(&t, CREATE).unwrap();
        run(&mut s, &script).await.expect("the designer's script runs");
        run(
            &mut s,
            &format!(
                "POST /collections/{a}/add\n{{\"ids\":[\"x\",\"y\"],\"embeddings\":[[1,0,0],[0,1,0]],\"metadatas\":[{{\"title\":\"t\",\"n\":1}},{{\"n\":2}}]}}"
            ),
        )
        .await
        .unwrap();

        // What the schema reads is what the designer wrote.
        let read = schema_of(&mut s, a).await;
        let cols: Vec<(&str, &str)> = read
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "string"),
                ("document", "string"),
                ("n", "integer"),
                ("title", "string"),
                ("embedding", "vector(3)"),
            ]
        );
        let n = read.columns.iter().find(|c| c.name == "n").unwrap();
        assert_eq!(n.options.get("inverted_index").map(String::as_str), Some("false"));
        let vi = read.indexes[0].vector.as_ref().unwrap();
        assert_eq!(vi.metric.as_deref(), Some("cosine"));
        assert_eq!(vi.params.get("m").map(String::as_str), Some("24"));
        assert_eq!(vi.params.get("ef_construction").map(String::as_str), Some("150"));
        assert_eq!(vi.params.get("ef_search").map(String::as_str), Some("60"));
        assert_eq!(
            read.options.get("metadata").map(String::as_str),
            Some(r#"{"owner":"it"}"#)
        );

        // Its DDL makes the same collection again.
        let mut copy = read.clone();
        copy.name = b.into();
        run(&mut s, &d.table_ddl(&copy, CREATE).unwrap())
            .await
            .expect("the copy's script runs");
        let again = schema_of(&mut s, b).await;
        let n = again.columns.iter().find(|c| c.name == "n").unwrap();
        assert_eq!(n.options.get("inverted_index").map(String::as_str), Some("false"));
        assert_eq!(again.indexes, read.indexes);
        assert_eq!(again.options, read.options);

        // The tree's row counts.
        let counts = s.row_estimates().await.unwrap();
        let of = |name: &str| counts.iter().find(|r| r.object.name == name).map(|r| r.rows);
        assert_eq!(of(a), Some(2));
        assert_eq!(of(b), Some(0));
        // "If not exists" runs twice.
        let twice = d
            .table_ddl(
                &copy,
                dbine_driver::DdlParts {
                    if_exists: true,
                    ..CREATE
                },
            )
            .unwrap();
        run(&mut s, &twice).await.expect("get_or_create");
    })
    .await;
}

/// A schema with what only Chroma Cloud had (a SPANN index, a BM25 sparse
/// vector), as a clone or a migration of one of its collections brings:
/// the script makes an HNSW collection with the same space and no sparse
/// key, which Chroma's own server takes.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_spann_and_sparse_schema_makes_a_collection_the_own_server_takes() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let a = "dbine_it_from_cloud";
    with_collections(&url, &[a], async {
        let d = driver();
        let mut s = connect(&url).await;
        let mut index = vector_index("ip", &[("search_nprobe", "64"), ("ef_search", "70")]);
        index.vector.as_mut().unwrap().algorithm = Some("spann".into());
        let t = dbine_driver::TableSchema {
            kind: "collection".into(),
            name: a.into(),
            columns: vec![
                column("id", "string", &[]),
                column("embedding", "vector(3)", &[]),
                column("terms", "sparse_vector", &[("bm25", "true")]),
                column("genre", "string", &[]),
            ],
            indexes: vec![index],
            ..Default::default()
        };
        let script = d.table_ddl(&t, CREATE).unwrap();
        assert!(
            !script.contains("\"spann\"") && !script.contains("sparse_vector"),
            "{script}"
        );
        run(&mut s, &script)
            .await
            .expect("the script runs on the own server");
        let read = schema_of(&mut s, a).await;
        let vi = read.indexes[0].vector.as_ref().unwrap();
        assert_eq!(vi.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(vi.metric.as_deref(), Some("ip"));
        assert_eq!(vi.params.get("ef_search").map(String::as_str), Some("70"));
        assert!(!read.columns.iter().any(|c| c.name == "terms"), "{read:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn schema_sync_changes_in_place_and_warns_about_the_rest() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let (a, created) = ("dbine_it_sync", "dbine_it_sync_new");
    with_collections(&url, &[a, created], async {
        let d = driver();
        assert!(d.supports_schema_sync());
        let mut s = connect(&url).await;
        run(
            &mut s,
            &format!(
                r#"POST /collections
{{"name":"{a}","metadata":{{"a":1}},"configuration":{{"hnsw":{{"space":"cosine","max_neighbors":16}}}}}}"#
            ),
        )
        .await
        .unwrap();
        let old = schema_of(&mut s, a).await;
        let mut new = old.clone();
        new.options
            .insert("metadata".into(), r#"{"a":2,"b":"x"}"#.into());
        let vi = new.indexes[0].vector.as_mut().unwrap();
        vi.params.insert("m".into(), "32".into());
        vi.params.insert("ef_search".into(), "77".into());
        let mut fresh = new.clone();
        fresh.name = created.into();
        let script = d
            .sync_script(&[
                dbine_driver::TableChange::Alter {
                    old: old.clone(),
                    new: new.clone(),
                },
                dbine_driver::TableChange::Create { table: fresh },
            ])
            .unwrap();
        assert!(script.warnings.is_empty(), "{:?}", script.warnings);
        for st in &script.statements {
            run(&mut s, st).await.unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let after = schema_of(&mut s, a).await;
        assert_eq!(
            after.options.get("metadata").map(String::as_str),
            Some(r#"{"a":2,"b":"x"}"#)
        );
        let vi = after.indexes[0].vector.as_ref().unwrap();
        assert_eq!(vi.params.get("m").map(String::as_str), Some("32"));
        assert_eq!(vi.params.get("ef_search").map(String::as_str), Some("77"));
        assert_eq!(schema_of(&mut s, created).await.indexes, after.indexes);

        // The space can't change in place: a warning, nothing to run.
        let mut l2 = after.clone();
        l2.indexes[0].vector.as_mut().unwrap().metric = Some("l2".into());
        let script = d
            .sync_script(&[dbine_driver::TableChange::Alter {
                old: after,
                new: l2,
            }])
            .unwrap();
        assert!(script.statements.is_empty());
        assert!(script.warnings[0].contains("cosine → l2"), "{:?}", script.warnings);
    })
    .await;
}

/// The same records, embeddings within float32 rounding (a cosine
/// collection's come back renormalized).
fn assert_same_records(got: &[Value], want: &[Value]) {
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(want) {
        let (mut g, mut w) = (g.clone(), w.clone());
        let ge = g["embedding"].take();
        let we = w["embedding"].take();
        assert_eq!(g, w);
        let nums = |v: &Value| -> Vec<f64> {
            serde_json::from_str(v.as_str().unwrap_or("[]")).unwrap_or_default()
        };
        let (gn, wn) = (nums(&ge), nums(&we));
        assert_eq!(gn.len(), wn.len(), "{ge} {we}");
        for (x, y) in gn.iter().zip(&wn) {
            assert!((x - y).abs() <= 1e-5 * y.abs().max(1.0), "{ge} vs {we}");
        }
    }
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
        table: coll(name),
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
        table: coll(name),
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
    let ddl = driver().table_ddl(&t, CREATE).unwrap();
    run(s, &ddl).await.expect("copy's structure");
}

fn sorted(mut rs: Vec<Value>) -> Vec<Value> {
    rs.sort_by_key(|r| r["id"].to_string());
    rs
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn transfers_read_typed_batches_and_load_them_back() {
    use dbine_driver::Cell;
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_it_xfer", "dbine_it_xfer_copy");
    with_collections(&url, &[a, b], async {
        let d = driver();
        assert!(d.supports_bulk_load());
        let mut s = connect(&url).await;
        seed_in(&mut s, a, "l2").await;
        run(
            &mut s,
            &format!(
                "POST /collections/{a}/upsert\n{{\"ids\":[\"u\"],\"embeddings\":[[0.5,0.5,0.5]],\"uris\":[\"s3://u\"],\"metadatas\":[{{\"id\":\"sku-1\"}}]}}"
            ),
        )
        .await
        .unwrap();

        // Every field, typed.
        let all = read_all(&mut s, a, None, None).await;
        let names: Vec<&str> = all.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            ["id", "document", "uri", "metadata.id", "n", "ok", "price", "title", "embedding"]
        );
        let at = |n: &str| names.iter().position(|x| *x == n).unwrap();
        let ty = |n: &str| all.columns[at(n)].type_name.clone();
        assert_eq!(ty("embedding"), "vector(3)");
        assert_eq!(ty("n"), "integer");
        assert_eq!(ty("price"), "float");
        assert_eq!(all.rows.len(), 4);
        let row = |id: &str| all.rows.iter().find(|r| r[0] == Cell::Text(id.into())).unwrap();
        assert_eq!(row("a")[at("price")], Cell::Float(3.5));
        assert_eq!(row("a")[at("ok")], Cell::Bool(true));
        assert_eq!(row("c")[at("document")], Cell::Null);
        assert_eq!(row("c")[at("title")], Cell::Null);
        assert_eq!(row("u")[at("uri")], Cell::Text("s3://u".into()));
        assert_eq!(row("u")[at("metadata.id")], Cell::Text("sku-1".into()));
        assert_eq!(row("u")[at("embedding")], Cell::Text("[0.5,0.5,0.5]".into()));

        // Chroma's filter, and asked-for columns in their order.
        let some = read_all(
            &mut s,
            a,
            Some(vec!["embedding".into(), "id".into(), "title".into()]),
            Some(r#"{"where":{"n":{"$gte":2}},"where_document":{"$contains":"chau"}}"#.into()),
        )
        .await;
        assert_eq!(some.rows.len(), 1);
        assert_eq!(some.rows[0][1], Cell::Text("b".into()));
        assert_eq!(some.rows[0][2], Cell::Text("dos".into()));
        assert!(matches!(&some.rows[0][0], Cell::Text(t) if t.starts_with('[')));
        let bare = read_all(&mut s, a, None, Some(r#"{"n":1}"#.into())).await;
        assert_eq!(bare.rows.len(), 1);
        // A filter that isn't Chroma's.
        let sink = Arc::new(std::sync::Mutex::new(Collect::default()));
        let spec = dbine_driver::ReadSpec {
            table: coll(a),
            columns: None,
            filter: Some("n > 5".into()),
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
        assert_eq!(loaded, 4);
        assert_eq!(sorted(records(&mut s, b).await), sorted(records(&mut s, a).await));

        // Read-only: no load.
        let mut ro = driver().connect(&cfg(&url, true), None).await.unwrap();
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
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let a = "dbine_it_write";
    with_collections(&url, &[a], async {
        assert_eq!(driver().write_modes(), WriteMode::ALL.to_vec());
        let mut s = connect(&url).await;
        seed_in(&mut s, a, "l2").await;
        let cols: Vec<TransferColumn> = ["id", "title", "document", "embedding"]
            .iter()
            .map(|n| TransferColumn {
                name: n.to_string(),
                type_name: String::new(),
                nullable: true,
            })
            .collect();
        let spec = |mode: WriteMode| WriteSpec {
            table: coll(a),
            columns: cols.iter().map(|c| c.name.clone()).collect(),
            key: if mode.needs_key() {
                vec!["id".into()]
            } else {
                vec![]
            },
            mode,
        };
        let row = |id: &str, title: Option<&str>, doc: Option<&str>, emb: Option<&str>| {
            let t = |v: Option<&str>| v.map_or(Cell::Null, |v| Cell::Text(v.into()));
            vec![Cell::Text(id.into()), t(title), t(doc), t(emb)]
        };
        // Insert: new records; an id that exists is refused.
        let r = s
            .write_rows(
                &spec(WriteMode::Insert),
                &cols,
                &mut Rows(vec![row(
                    "d",
                    Some("cuatro"),
                    Some("doc d"),
                    Some("[1,1,1]"),
                )]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.atomic), (1, 0, false));
        let e = s
            .write_rows(
                &spec(WriteMode::Insert),
                &cols,
                &mut Rows(vec![row("a", Some("x"), None, Some("[1,1,1]"))]),
                &|_| {},
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("ya existe"), "{e}");
        // Update: the given fields of records that exist; others left out; a
        // null title removes the key, a null document leaves it.
        let r = s
            .write_rows(
                &spec(WriteMode::Update),
                &cols,
                &mut Rows(vec![
                    row("a", None, None, Some("[2,2,2]")),
                    row("zz", Some("no"), None, Some("[1,1,1]")),
                ]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (0, 1));
        assert!(!r.notes.is_empty());
        let rs = records(&mut s, a).await;
        let one = by_id(&rs, "a").unwrap();
        assert_eq!(one["title"], Value::Null);
        assert_eq!(one["document"], json!("hola mundo"));
        assert_eq!(one["embedding"], json!("[2,2,2]"));
        assert_eq!(one["n"], json!(1));
        assert!(by_id(&rs, "zz").is_none());
        // Upsert: updates and inserts.
        let r = s
            .write_rows(
                &spec(WriteMode::Upsert),
                &cols,
                &mut Rows(vec![
                    row("b", Some("DOS"), Some("chau chau"), None),
                    row("e", Some("cinco"), None, Some("[3,3,3]")),
                ]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (1, 1));
        let rs = records(&mut s, a).await;
        assert_eq!(by_id(&rs, "b").unwrap()["title"], json!("DOS"));
        assert_eq!(
            by_id(&rs, "b").unwrap()["embedding"],
            json!("[0.3,0.2,0.1]")
        );
        assert_eq!(by_id(&rs, "e").unwrap()["title"], json!("cinco"));
        // An insert without its embedding is refused.
        let e = s
            .write_rows(
                &spec(WriteMode::Upsert),
                &cols,
                &mut Rows(vec![row("f", Some("seis"), None, None)]),
                &|_| {},
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("embedding"), "{e}");
        // The key is the id, nothing else.
        let mut bad = spec(WriteMode::Update);
        bad.key = vec!["title".into()];
        assert!(matches!(
            s.write_rows(&bad, &cols, &mut Rows(vec![]), &|_| {}).await,
            Err(Error::Unsupported(_))
        ));
        // Replace: every record goes, these come.
        let r = s
            .write_rows(
                &spec(WriteMode::Replace),
                &cols,
                &mut Rows(vec![row("g", Some("siete"), None, Some("[7,7,7]"))]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.deleted, r.inserted), (5, 1));
        let rs = records(&mut s, a).await;
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0]["id"], json!("g"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sync_by_rows_applies_only_what_changed() {
    use dbine_driver::{Buckets, DeltaDepth, DeltaSpec};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_it_delta", "dbine_it_delta_copy");
    with_collections(&url, &[a, b], async {
        let d = driver();
        assert!(d.supports_delta());
        let mut src = connect(&url).await;
        let mut tgt = connect(&url).await;
        seed(&mut src, a).await;
        // More records, so the buckets spread.
        let ids: Vec<String> = (100..140).map(|i| format!("\"r{i}\"")).collect();
        let embs: Vec<String> = (100..140).map(|i| format!("[0.1,0.1,{i}]")).collect();
        let metas: Vec<String> = (100..140).map(|i| format!("{{\"title\":\"p{i}\"}}")).collect();
        run(
            &mut src,
            &format!(
                "POST /collections/{a}/add\n{{\"ids\":[{}],\"embeddings\":[{}],\"metadatas\":[{}]}}",
                ids.join(","),
                embs.join(","),
                metas.join(",")
            ),
        )
        .await
        .unwrap();
        // The target: a copy, then changed.
        empty_copy(&mut tgt, a, b).await;
        let all = read_all(&mut src, a, None, None).await;
        tgt.bulk_load(&load_spec(b, &all.columns), &all.columns, &mut Rows(all.rows.clone()), &|_| {})
            .await
            .unwrap();
        run(
            &mut tgt,
            &format!(
                r#"POST /collections/{b}/update
{{"ids":["r105"],"metadatas":[{{"title":"cambiado","extra":1}}]}}

POST /collections/{b}/delete
{{"ids":["r110","c"]}}

POST /collections/{b}/add
{{"ids":["sobra"],"embeddings":[[9,9,9]],"metadatas":[{{"title":"sobra"}}]}}"#
            ),
        )
        .await
        .unwrap();
        // Chroma has no cheap id range: the sync groups by hash.
        assert!(matches!(
            src.key_range(&coll(a), "id").await,
            Err(Error::Unsupported(_))
        ));
        let columns: Vec<String> = all.columns.iter().map(|c| c.name.clone()).collect();
        let spec_for = |t: &str| DeltaSpec {
            table: coll(t),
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
        // Now both sides sum the same, and hold the same records: the
        // changed one lost the key the source doesn't have.
        assert_eq!(
            src.delta_summary(&sa).await.unwrap(),
            tgt.delta_summary(&sb).await.unwrap()
        );
        let want = sorted(records(&mut src, a).await);
        let got = sorted(records(&mut tgt, b).await);
        assert_same_records(&got, &want);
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
