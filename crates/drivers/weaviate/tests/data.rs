//! Editing, the designer, schema sync, transfers, write modes and sync by
//! rows against a real Weaviate. Reads `DBINE_TEST_WEAVIATE_URL` (see
//! `integration.rs`); each test makes its own collections (`DbineIt*`) and
//! drops them at the end, even when a check fails.

use dbine_driver::{
    Cell, ColumnDef, ConnectionConfig, DdlParts, Driver, Error, IndexDef, ObjectRef, QueryOutcome,
    RowChange, Session, TableChange, TableSchema, VectorIndex,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

fn url() -> Option<String> {
    std::env::var("DBINE_TEST_WEAVIATE_URL").ok()
}

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "weaviate".into(),
        host: url.into(),
        ..Default::default()
    };
    if let Some(p) = grpc_port(url) {
        c.options.insert("grpc_port".into(), p);
    }
    c
}

/// The gRPC port of the server at `url`, when the environment names it
/// (`DBINE_TEST_WEAVIATE_GRPC_PORT`, `DBINE_TEST_WEAVIATE_KEY_GRPC_PORT`):
/// without it the driver tries 50051 and then gRPC-Web on the REST port.
fn grpc_port(url: &str) -> Option<String> {
    let of = |u: &str, p: &str| {
        (std::env::var(u).ok().as_deref() == Some(url))
            .then(|| std::env::var(p).ok())
            .flatten()
    };
    of("DBINE_TEST_WEAVIATE_URL", "DBINE_TEST_WEAVIATE_GRPC_PORT").or_else(|| {
        of(
            "DBINE_TEST_WEAVIATE_KEY_URL",
            "DBINE_TEST_WEAVIATE_KEY_GRPC_PORT",
        )
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_weaviate::drivers().remove(0)
}

async fn connect(url: &str) -> Box<dyn Session> {
    driver().connect(&cfg(url), None).await.expect("connect")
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

fn tenant(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "tenant".into(),
        schema: None,
        name: name.into(),
    }
}

async fn drop_all(url: &str, names: &[&str]) {
    if let Ok(mut s) = driver().connect(&cfg(url), None).await {
        for n in names {
            let _ = run(&mut s, &format!("DELETE /v1/schema/{n}")).await;
        }
    }
}

/// Runs `body` with `names` dropped before and after, even when it fails.
async fn with_collections<F: Future<Output = ()>>(url: &str, names: &[&str], body: F) {
    drop_all(url, names).await;
    let result = AssertUnwindSafe(body).catch_unwind().await;
    drop_all(url, names).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// Every object of a collection (or tenant) as REST gives it, by id.
async fn objects(s: &mut Box<dyn Session>, class: &str, tenant: Option<&str>) -> Vec<Value> {
    let t = tenant.map(|t| format!("&tenant={t}")).unwrap_or_default();
    let out = run(
        s,
        &format!("GET /v1/objects?class={class}&limit=1000&include=vector{t}"),
    )
    .await
    .unwrap();
    let Some(r) = out.results.first() else {
        return Vec::new();
    };
    let mut rows: Vec<Value> = r
        .rows
        .iter()
        .map(|row| {
            let o: serde_json::Map<String, Value> = r
                .columns
                .iter()
                .zip(row)
                .filter(|(c, v)| !c.name.starts_with("_additional.") && !v.is_null())
                .map(|(c, v)| (c.name.clone(), v.clone()))
                .collect();
            Value::Object(o)
        })
        .collect();
    rows.sort_by_key(|o| o["id"].to_string());
    rows
}

fn by_id<'a>(os: &'a [Value], id: &str) -> Option<&'a Value> {
    os.iter().find(|o| o["id"] == json!(id))
}

const U1: &str = "00000000-0000-0000-0000-000000000001";
const U2: &str = "00000000-0000-0000-0000-000000000002";
const U3: &str = "00000000-0000-0000-0000-000000000003";

/// A collection with typed properties, a reference, two named vectors and
/// three objects.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /v1/schema
{{"class":"{name}Author","properties":[{{"name":"name","dataType":["text"]}}],"vectorizer":"none"}}

POST /v1/schema
{{"class":"{name}","properties":[
  {{"name":"title","dataType":["text"]}},
  {{"name":"n","dataType":["int"]}},
  {{"name":"price","dataType":["number"]}},
  {{"name":"ok","dataType":["boolean"]}},
  {{"name":"when","dataType":["date"]}},
  {{"name":"tags","dataType":["text[]"]}},
  {{"name":"geo","dataType":["geoCoordinates"]}},
  {{"name":"meta","dataType":["object"],"nestedProperties":[{{"name":"a","dataType":["text"]}}]}},
  {{"name":"by","dataType":["{name}Author"]}}],
 "vectorConfig":{{
  "text":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw","vectorIndexConfig":{{"distance":"cosine"}}}},
  "image":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"flat","vectorIndexConfig":{{"distance":"dot"}}}}}}}}

POST /v1/objects
{{"class":"{name}Author","id":"00000000-0000-0000-0000-0000000000a1","properties":{{"name":"Ana"}}}}

POST /v1/batch/objects
{{"objects":[
 {{"class":"{name}","id":"{U1}","properties":{{"title":"uno","n":1,"price":3.5,"ok":true,"when":"2024-01-31T10:00:00Z","tags":["x","y"],"geo":{{"latitude":52.5,"longitude":4.25}},"meta":{{"a":"hola"}},
   "by":[{{"beacon":"weaviate://localhost/{name}Author/00000000-0000-0000-0000-0000000000a1"}}]}},"vectors":{{"text":[0.1,0.2,0.3,0.4],"image":[1,0,0]}}}},
 {{"class":"{name}","id":"{U2}","properties":{{"title":"dos","n":2,"price":7}},"vectors":{{"text":[0.4,0.3,0.2,0.1],"image":[0,1,0]}}}},
 {{"class":"{name}","id":"{U3}","properties":{{"title":"tres","n":3}},"vectors":{{"text":[0.2,0.2,0.2,0.2]}}}}]}}"#
        ),
    )
    .await
    .expect("seed");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_edits_insert_update_and_delete_objects() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let (a, mt) = ("DbineItEdit", "DbineItEditMt");
    let author = format!("{a}Author");
    with_collections(&url, &[a, &author, mt], async {
        let d = driver();
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        // The browse's result gives the types the scripts write by.
        let browse = s.browse_query(&coll(a), 100);
        let out = run(&mut s, &browse).await.unwrap();
        let types = out.results[0].columns.clone();
        let names: Vec<String> = types.iter().map(|c| c.name.clone()).collect();
        let at = |n: &str| names.iter().position(|x| x == n).unwrap();
        // Insert: a copy of the first row with a new id and some changes.
        let row = out.results[0]
            .rows
            .iter()
            .find(|r| r[0] == json!(U1))
            .unwrap()
            .clone();
        let mut new = row.clone();
        new[at("id")] = json!("00000000-0000-0000-0000-000000000004");
        new[at("n")] = json!("40");
        new[at("text")] = json!([1, 0, 0, 0]);
        let script = d.insert_script_typed(&coll(a), &types, &[new]).unwrap();
        run(&mut s, &script).await.expect("the insert runs");
        let os = objects(&mut s, a, None).await;
        let o4 = by_id(&os, "00000000-0000-0000-0000-000000000004").unwrap();
        let o1 = by_id(&os, U1).unwrap();
        assert_eq!(o4["n"], json!(40));
        assert_eq!(o4["text"], json!("[1,0,0,0]"));
        for k in ["title", "price", "ok", "when", "tags", "geo", "meta", "by", "image"] {
            assert_eq!(o4[k], o1[k], "{k}");
        }
        // Update: a property, a property removed, a vector.
        let ch = RowChange {
            key: vec![("id".into(), json!(U2))],
            set: vec![
                ("title".into(), json!("DOS")),
                ("price".into(), json!(null)),
                ("image".into(), json!("[0,0,1]")),
            ],
            ..Default::default()
        };
        let script = d.update_script_typed(&coll(a), &[ch], &types).unwrap();
        run(&mut s, &script).await.expect("the update runs");
        let os = objects(&mut s, a, None).await;
        let o2 = by_id(&os, U2).unwrap();
        assert_eq!(o2["title"], json!("DOS"));
        assert!(o2.get("price").is_none(), "{o2}");
        assert_eq!(o2["image"], json!("[0,0,1]"));
        assert_eq!(o2["text"], json!("[0.4,0.3,0.2,0.1]"));
        // A vector can't be removed: refused before anything runs.
        let gone = RowChange {
            key: vec![("id".into(), json!(U2))],
            set: vec![("image".into(), json!(null))],
            ..Default::default()
        };
        assert!(matches!(
            d.update_script_typed(&coll(a), &[gone], &types),
            Err(Error::Unsupported(_))
        ));
        // Delete.
        let script = d
            .delete_script(
                &coll(a),
                &[
                    vec![("id".into(), json!(U3))],
                    vec![("id".into(), json!("00000000-0000-0000-0000-000000000004"))],
                ],
            )
            .unwrap();
        let out = run(&mut s, &script).await.expect("the delete runs");
        assert_eq!(out.results.last().and_then(|r| r.rows_affected), Some(2));
        assert_eq!(objects(&mut s, a, None).await.len(), 2);

        // A tenant's objects.
        run(
            &mut s,
            &format!(
                "POST /v1/schema\n{{\"class\":\"{mt}\",\"multiTenancyConfig\":{{\"enabled\":true}},\"properties\":[{{\"name\":\"title\",\"dataType\":[\"text\"]}}],\"vectorizer\":\"none\"}}\n\nPOST /v1/schema/{mt}/tenants\n[{{\"name\":\"t1\"}}]"
            ),
        )
        .await
        .unwrap();
        let t1 = tenant(&format!("{mt}/t1"));
        let script = d
            .insert_script(
                &t1,
                &["id".into(), "title".into(), "vector".into()],
                &[vec![json!(U1), json!("hola"), json!("[1,2]")]],
            )
            .unwrap();
        run(&mut s, &script).await.expect("into the tenant");
        let ch = RowChange {
            key: vec![("id".into(), json!(U1))],
            set: vec![("title".into(), json!("chau"))],
            ..Default::default()
        };
        run(&mut s, &d.update_script(&t1, &[ch]).unwrap())
            .await
            .expect("the tenant's update");
        let os = objects(&mut s, mt, Some("t1")).await;
        assert_eq!(os[0]["title"], json!("chau"));
        assert_eq!(os[0]["vector"], json!("[1,2]"));
        run(
            &mut s,
            &d.delete_script(&t1, &[vec![("id".into(), json!(U1))]]).unwrap(),
        )
        .await
        .expect("the tenant's delete");
        assert!(objects(&mut s, mt, Some("t1")).await.is_empty());
    })
    .await;
}

fn column(name: &str, ty: &str, opts: &[(&str, &str)]) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        nullable: true,
        options: opts
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Default::default()
    }
}

fn vector_index(col: &str, algorithm: &str, metric: &str, params: &[(&str, &str)]) -> IndexDef {
    IndexDef {
        name: col.into(),
        columns: vec![col.into()],
        vector: Some(VectorIndex {
            algorithm: Some(algorithm.into()),
            metric: Some(metric.into()),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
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
async fn the_designer_s_collection_reads_back_the_same() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let (a, copy) = ("DbineItDesign", "DbineItDesignCopy");
    with_collections(&url, &[a, copy], async {
        let d = driver();
        let mut s = connect(&url).await;
        let mut title = column("title", "text", &[("tokenization", "field")]);
        title.comment = Some("El título".into());
        let t = TableSchema {
            kind: "collection".into(),
            name: a.into(),
            comment: Some("Diseñada".into()),
            columns: vec![
                column("id", "uuid", &[]),
                title,
                column("n", "int", &[("index_range_filters", "true")]),
                column("tags", "text[]", &[]),
                column("text", "vector(4)", &[]),
                column("image", "vector", &[]),
            ],
            indexes: vec![
                vector_index("text", "hnsw", "l2", &[("m", "16"), ("ef_construction", "64"), ("quantization", "bq")]),
                vector_index("image", "flat", "ip", &[]),
            ],
            options: [("inverted_index_config", r#"{"indexNullState":true}"#)]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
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
        run(&mut s, &ddl).await.expect("the designer's collection");
        let back = schema_of(&mut s, a).await;
        let cols: Vec<(&str, &str)> = back
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "uuid"),
                ("title", "text"),
                ("n", "int"),
                ("tags", "text[]"),
                // The server lists named vectors by name.
                ("image", "vector"),
                ("text", "vector"),
            ]
        );
        assert_eq!(back.comment.as_deref(), Some("Diseñada"));
        assert_eq!(back.columns[1].comment.as_deref(), Some("El título"));
        assert_eq!(
            back.columns[1].options.get("tokenization").map(String::as_str),
            Some("field")
        );
        assert_eq!(
            back.columns[2].options.get("index_range_filters").map(String::as_str),
            Some("true")
        );
        let text = back.indexes.iter().find(|i| i.name == "text").unwrap();
        let v = text.vector.as_ref().unwrap();
        assert_eq!(v.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(v.metric.as_deref(), Some("l2"));
        assert_eq!(v.params.get("m").map(String::as_str), Some("16"));
        assert_eq!(v.params.get("ef_construction").map(String::as_str), Some("64"));
        assert_eq!(v.params.get("quantization").map(String::as_str), Some("bq"));
        let image = back.indexes.iter().find(|i| i.name == "image").unwrap();
        assert_eq!(image.vector.as_ref().unwrap().algorithm.as_deref(), Some("flat"));
        assert_eq!(image.vector.as_ref().unwrap().metric.as_deref(), Some("ip"));
        assert!(back.options["inverted_index_config"].contains("\"indexNullState\":true"));
        // Its own DDL makes the same collection under another name.
        let mut again = back.clone();
        again.name = copy.into();
        let ddl = d
            .table_ddl(
                &again,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        run(&mut s, &ddl).await.expect("the copy");
        let mut copied = schema_of(&mut s, copy).await;
        copied.name = a.into();
        assert_eq!(copied.columns, back.columns);
        assert_eq!(copied.indexes, back.indexes);
        assert_eq!(copied.options, back.options);
        // The row estimates count them.
        run(
            &mut s,
            &format!("POST /v1/objects\n{{\"class\":\"{a}\",\"properties\":{{\"title\":\"x\"}},\"vectors\":{{\"text\":[1,2,3,4],\"image\":[1,0]}}}}"),
        )
        .await
        .unwrap();
        let est = s.row_estimates().await.unwrap();
        assert_eq!(
            est.iter().find(|e| e.object.name == a).map(|e| e.rows),
            Some(1)
        );
        // With an object, the vectors' sizes are known.
        let back = schema_of(&mut s, a).await;
        assert_eq!(back.columns[5].data_type, "vector(4)");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn schema_sync_changes_in_place_and_remakes_what_it_must() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let a = "DbineItSync";
    let author = format!("{a}Author");
    with_collections(&url, &[a, &author], async {
        let d = driver();
        assert!(d.supports_schema_sync());
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let old = schema_of(&mut s, a).await;
        // In place: a new property, an index turned off, a new vector, a
        // description and a quantization.
        let mut new = old.clone();
        new.comment = Some("con descripción".into());
        new.columns.insert(2, column("subtitle", "text", &[]));
        let title = new.columns.iter_mut().find(|c| c.name == "title").unwrap();
        title
            .options
            .insert("index_searchable".into(), "false".into());
        new.columns.push(column("audio", "vector", &[]));
        new.indexes
            .push(vector_index("audio", "hnsw", "cosine", &[]));
        let text = new.indexes.iter_mut().find(|i| i.name == "text").unwrap();
        text.vector
            .as_mut()
            .unwrap()
            .params
            .insert("quantization".into(), "bq".into());
        let sync = d
            .sync_script(&[TableChange::Alter {
                old: old.clone(),
                new: new.clone(),
            }])
            .unwrap();
        assert!(
            !sync.warnings.iter().any(|w| w.contains("se pierden")),
            "{:?}",
            sync.warnings
        );
        for st in &sync.statements {
            run(&mut s, st)
                .await
                .unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let back = schema_of(&mut s, a).await;
        assert_eq!(back.comment.as_deref(), Some("con descripción"));
        assert!(back.columns.iter().any(|c| c.name == "subtitle"));
        assert!(back.columns.iter().any(|c| c.name == "audio"));
        let title = back.columns.iter().find(|c| c.name == "title").unwrap();
        assert_eq!(
            title.options.get("index_searchable").map(String::as_str),
            Some("false")
        );
        let text = back.indexes.iter().find(|i| i.name == "text").unwrap();
        assert_eq!(
            text.vector
                .as_ref()
                .unwrap()
                .params
                .get("quantization")
                .map(String::as_str),
            Some("bq")
        );
        // The objects are still there.
        assert_eq!(objects(&mut s, a, None).await.len(), 3);
        // Synced again: nothing left to do.
        let again = d
            .sync_script(&[TableChange::Alter {
                old: back.clone(),
                new: back.clone(),
            }])
            .unwrap();
        assert!(again.statements.is_empty(), "{:?}", again.statements);
        // A change Weaviate can't make in place: made again, with the warning.
        let mut remade = back.clone();
        let text = remade
            .indexes
            .iter_mut()
            .find(|i| i.name == "text")
            .unwrap();
        text.vector.as_mut().unwrap().metric = Some("l2".into());
        let sync = d
            .sync_script(&[TableChange::Alter {
                old: back.clone(),
                new: remade,
            }])
            .unwrap();
        assert!(
            sync.warnings
                .iter()
                .any(|w| w.contains("se pierden sus objetos")),
            "{:?}",
            sync.warnings
        );
        for st in &sync.statements {
            run(&mut s, st)
                .await
                .unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let back = schema_of(&mut s, a).await;
        let text = back.indexes.iter().find(|i| i.name == "text").unwrap();
        assert_eq!(text.vector.as_ref().unwrap().metric.as_deref(), Some("l2"));
        assert!(objects(&mut s, a, None).await.is_empty());
    })
    .await;
}

/// Collects a read's batches.
#[derive(Default)]
struct Collect {
    columns: Vec<dbine_driver::TransferColumn>,
    rows: Vec<Vec<Cell>>,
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

async fn read_all(
    s: &mut Box<dyn Session>,
    table: ObjectRef,
    columns: Option<Vec<String>>,
    filter: Option<String>,
) -> Collect {
    let sink = Arc::new(std::sync::Mutex::new(Collect::default()));
    let spec = dbine_driver::ReadSpec {
        table,
        columns,
        filter,
    };
    let n = s.read_batches(&spec, sink.clone()).await.expect("read");
    let c = std::mem::take(&mut *sink.lock().unwrap());
    assert_eq!(n as usize, c.rows.len());
    c
}

fn load_spec(table: ObjectRef, columns: &[dbine_driver::TransferColumn]) -> dbine_driver::LoadSpec {
    dbine_driver::LoadSpec {
        table,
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

/// The objects without what a copy can't keep the same (their times).
async fn contents(s: &mut Box<dyn Session>, class: &str, tenant: Option<&str>) -> Vec<Value> {
    objects(s, class, tenant).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn transfers_read_typed_batches_and_load_them_back() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let (a, b) = ("DbineItXfer", "DbineItXferCopy");
    let author = format!("{a}Author");
    with_collections(&url, &[a, b, &author], async {
        let d = driver();
        assert!(d.supports_bulk_load());
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let all = read_all(&mut s, coll(a), None, None).await;
        let names: Vec<&str> = all.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "id", "title", "n", "price", "ok", "when", "tags", "geo", "meta", "by", "image",
                "text"
            ]
        );
        let types: Vec<&str> = all.columns.iter().map(|c| c.type_name.as_str()).collect();
        assert_eq!(types[2], "int");
        assert_eq!(types[10], "vector(3)");
        assert_eq!(types[11], "vector(4)");
        assert_eq!(all.rows.len(), 3);
        let r1 = all
            .rows
            .iter()
            .find(|r| r[0] == Cell::Uuid(U1.into()))
            .unwrap();
        assert_eq!(r1[2], Cell::Int(1));
        assert_eq!(r1[3], Cell::Float(3.5));
        assert_eq!(r1[4], Cell::Bool(true));
        assert_eq!(r1[5], Cell::DateTimeTz("2024-01-31 10:00:00+00:00".into()));
        assert_eq!(r1[11], Cell::Text("[0.1,0.2,0.3,0.4]".into()));
        // Some columns only, in their order.
        let some = read_all(
            &mut s,
            coll(a),
            Some(vec!["text".into(), "id".into()]),
            None,
        )
        .await;
        assert_eq!(some.rows[0].len(), 2);
        // Loaded into an empty copy: the same objects.
        empty_copy(&mut s, a, b).await;
        let n = s
            .bulk_load(
                &load_spec(coll(b), &all.columns),
                &all.columns,
                &mut Rows(all.rows.clone()),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!(n, 3);
        assert_eq!(
            contents(&mut s, b, None).await,
            contents(&mut s, a, None).await
        );
        // A where reads by keyset over GraphQL: the same cells as the
        // cursor, for the objects that pass it, in GraphQL or JSON.
        let full = read_all(&mut s, coll(a), None, None).await;
        for filter in [
            r#"{path: ["n"], operator: GreaterThanEqual, valueInt: 2}"#,
            r#"{"path":["n"],"operator":"GreaterThanEqual","valueInt":2}"#,
        ] {
            let some = read_all(&mut s, coll(a), None, Some(filter.into())).await;
            assert_eq!(some.columns, full.columns);
            let mut want: Vec<Vec<Cell>> = full
                .rows
                .iter()
                .filter(|r| matches!(r[2], Cell::Int(n) if n >= 2))
                .cloned()
                .collect();
            want.sort_by_key(|r| format!("{:?}", r[0]));
            assert_eq!(some.rows, want, "{filter}");
        }
        let sink = Arc::new(std::sync::Mutex::new(Collect::default()));
        let e = s
            .read_batches(
                &dbine_driver::ReadSpec {
                    table: coll(a),
                    columns: None,
                    filter: Some("n >= 2".into()),
                },
                sink,
            )
            .await
            .unwrap_err();
        assert!(matches!(e, Error::Query(_)), "{e:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_filtered_read_pages_by_keyset_past_one_page() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let c = "DbineItKeyset";
    with_collections(&url, &[c], async {
        let mut s = connect(&url).await;
        run(
            &mut s,
            &format!(r#"POST /v1/schema
{{"class":"{c}","multiTenancyConfig":{{"enabled":true}},"properties":[{{"name":"n","dataType":["int"]}}]}}

POST /v1/schema/{c}/tenants
[{{"name":"acme"}}]"#),
        )
        .await
        .expect("schema");
        // Ids out of order against n, so the keyset can't follow n.
        for chunk in (0..1_300u32).collect::<Vec<_>>().chunks(500) {
            let objects: Vec<String> = chunk
                .iter()
                .map(|i| {
                    let id = uuid::Uuid::from_u128(u128::from(i.wrapping_mul(2_654_435_761)));
                    format!(r#"{{"class":"{c}","tenant":"acme","id":"{id}","properties":{{"n":{i}}}}}"#)
                })
                .collect();
            run(
                &mut s,
                &format!(
                    "POST /v1/batch/objects\n{{\"objects\":[{}]}}",
                    objects.join(",")
                ),
            )
            .await
            .expect("objects");
        }
        let got = read_all(
            &mut s,
            tenant(&format!("{c}/acme")),
            Some(vec!["id".into(), "n".into()]),
            Some(r#"{path: ["n"], operator: GreaterThanEqual, valueInt: 100}"#.into()),
        )
        .await;
        assert_eq!(got.rows.len(), 1_200);
        let mut ns: Vec<i64> = got
            .rows
            .iter()
            .map(|r| match r[1] {
                Cell::Int(n) => n,
                ref other => panic!("{other:?}"),
            })
            .collect();
        ns.sort_unstable();
        ns.dedup();
        assert_eq!(ns, (100..1_300).collect::<Vec<i64>>());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_modes_go_by_object_id() {
    use dbine_driver::{WriteMode, WriteSpec};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let a = "DbineItWrite";
    let author = format!("{a}Author");
    with_collections(&url, &[a, &author], async {
        let d = driver();
        assert_eq!(d.write_modes().len(), 4);
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let cols = vec!["id".to_string(), "title".to_string(), "text".to_string()];
        let tcols: Vec<dbine_driver::TransferColumn> = cols
            .iter()
            .map(|c| dbine_driver::TransferColumn {
                name: c.clone(),
                type_name: String::new(),
                nullable: true,
            })
            .collect();
        let spec = |mode| WriteSpec {
            table: coll(a),
            columns: cols.clone(),
            key: vec!["id".into()],
            mode,
        };
        let row = |id: &str, title: &str, v: Option<&str>| {
            vec![
                Cell::Uuid(id.into()),
                Cell::Text(title.into()),
                v.map_or(Cell::Null, |v| Cell::Text(v.into())),
            ]
        };
        // Insert refuses an id that exists, and adds the new ones.
        let e = s
            .write_rows(
                &spec(WriteMode::Insert),
                &tcols,
                &mut Rows(vec![row(U1, "x", None)]),
                &|_| {},
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("ya existe"), "{e}");
        let u5 = "00000000-0000-0000-0000-000000000005";
        let r = s
            .write_rows(
                &spec(WriteMode::Insert),
                &tcols,
                &mut Rows(vec![row(u5, "cinco", Some("[5,5,5,5]"))]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!(r.inserted, 1);
        // Update patches what exists; a null vector stays, said.
        let r = s
            .write_rows(
                &spec(WriteMode::Update),
                &tcols,
                &mut Rows(vec![
                    row(U1, "UNO", None),
                    row("00000000-0000-0000-0000-000000000009", "no", None),
                ]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (0, 1));
        assert!(
            r.notes.iter().any(|n| n.contains("vector")),
            "{:?}",
            r.notes
        );
        let os = objects(&mut s, a, None).await;
        assert_eq!(by_id(&os, U1).unwrap()["title"], json!("UNO"));
        assert_eq!(by_id(&os, U1).unwrap()["n"], json!(1));
        assert_eq!(by_id(&os, U1).unwrap()["text"], json!("[0.1,0.2,0.3,0.4]"));
        // Upsert: both.
        let u6 = "00000000-0000-0000-0000-000000000006";
        let r = s
            .write_rows(
                &spec(WriteMode::Upsert),
                &tcols,
                &mut Rows(vec![
                    row(U2, "DOS", Some("[2,2,2,2]")),
                    row(u6, "seis", Some("[6,6,6,6]")),
                ]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (1, 1));
        let os = objects(&mut s, a, None).await;
        assert_eq!(os.len(), 5);
        assert_eq!(by_id(&os, U2).unwrap()["text"], json!("[2,2,2,2]"));
        assert_eq!(by_id(&os, U2).unwrap()["n"], json!(2));
        // Replace: only these.
        let r = s
            .write_rows(
                &spec(WriteMode::Replace),
                &tcols,
                &mut Rows(vec![row(U3, "solo", None)]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.deleted, r.inserted), (5, 1));
        let os = objects(&mut s, a, None).await;
        assert_eq!(os.len(), 1);
        assert_eq!(os[0]["title"], json!("solo"));
        // The key is the id.
        let mut other = spec(WriteMode::Update);
        other.key = vec!["title".into()];
        assert!(matches!(
            s.write_rows(&other, &tcols, &mut Rows(vec![]), &|_| {})
                .await,
            Err(Error::Unsupported(_))
        ));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sync_by_rows_applies_only_what_changed() {
    use dbine_driver::{Buckets, DeltaDepth, DeltaSpec};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let (a, b) = ("DbineItDelta", "DbineItDeltaCopy");
    let author = format!("{a}Author");
    with_collections(&url, &[a, b, &author], async {
        let d = driver();
        assert!(d.supports_delta());
        let mut src = connect(&url).await;
        let mut tgt = connect(&url).await;
        seed(&mut src, a).await;
        // More objects, so the buckets spread.
        let more: Vec<String> = (100..140)
            .map(|i| {
                format!(
                    r#"{{"class":"{a}","id":"00000000-0000-0000-0000-000000000{i}","properties":{{"title":"p{i}","n":{i}}},"vectors":{{"text":[0.1,0.1,0.1,{i}]}}}}"#
                )
            })
            .collect();
        run(&mut src, &format!("POST /v1/batch/objects\n{{\"objects\":[{}]}}", more.join(",")))
            .await
            .unwrap();
        empty_copy(&mut tgt, a, b).await;
        let all = read_all(&mut src, coll(a), None, None).await;
        tgt.bulk_load(&load_spec(coll(b), &all.columns), &all.columns, &mut Rows(all.rows.clone()), &|_| {})
            .await
            .unwrap();
        run(
            &mut tgt,
            &format!(
                r#"PATCH /v1/objects/{b}/00000000-0000-0000-0000-000000000105
{{"class":"{b}","properties":{{"title":"cambiado"}}}}

DELETE /v1/objects/{b}/00000000-0000-0000-0000-000000000110

DELETE /v1/objects/{b}/{U3}

POST /v1/objects
{{"class":"{b}","id":"00000000-0000-0000-0000-000000000999","properties":{{"title":"sobra"}}}}"#
            ),
        )
        .await
        .unwrap();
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
        let filter = d.delta_filter(&sa, &changed).unwrap();
        let part = read_all(&mut src, coll(a), Some(columns.clone()), Some(filter)).await;
        assert!(part.rows.len() < all.rows.len());
        let r = tgt
            .delta_apply(&sb, &changed, &part.columns, &mut Rows(part.rows), &|_| {})
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.deleted), (2, 1, 1), "{r:?}");
        assert!(!r.notes.is_empty());
        assert_eq!(
            src.delta_summary(&sa).await.unwrap(),
            tgt.delta_summary(&sb).await.unwrap()
        );
        assert_eq!(contents(&mut tgt, b, None).await, contents(&mut src, a, None).await);
        // Every bucket (an empty list): nothing more to do.
        let whole = read_all(&mut src, coll(a), Some(columns.clone()), None).await;
        let r = tgt
            .delta_apply(&sb, &[], &whole.columns, &mut Rows(whole.rows), &|_| {})
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.deleted), (0, 0, 0));
    })
    .await;
}

/// A result's rows by their column names, each cell as JSON (a JSON
/// text parsed, a reference's beacons without REST's `href`), the
/// `_additional.*` columns left out.
fn by_column(out: &QueryOutcome) -> Vec<std::collections::BTreeMap<String, Value>> {
    fn plain(v: &Value) -> Value {
        match v {
            Value::String(s) if s.starts_with(['[', '{']) => {
                serde_json::from_str::<Value>(s).map_or_else(|_| v.clone(), |x| plain(&x))
            }
            Value::Array(a) => Value::Array(a.iter().map(plain).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .filter(|(k, _)| *k != "href")
                    .map(|(k, x)| (k.clone(), plain(x)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    let r = &out.results[0];
    r.rows
        .iter()
        .map(|row| {
            r.columns
                .iter()
                .zip(row)
                .filter(|(c, _)| !c.name.starts_with("_additional."))
                .map(|(c, v)| (c.name.clone(), plain(v)))
                .collect()
        })
        .collect()
}

/// Every kind of value Weaviate keeps, read over gRPC (the browse, a
/// transfer's read), is what REST gives: lists of numbers from their
/// bytes, geo coordinates and phone numbers, blobs, nested objects, dates,
/// a reference to one collection and one to two (which gRPC answers per
/// collection), named and multi-vectors.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grpc_reads_give_what_rest_gives() {
    let Some(url) = url() else { return };
    let (c, au, ed) = ("DbineItKinds", "DbineItKindsAuthor", "DbineItKindsEditor");
    with_collections(&url, &[c, au, ed], async {
        let mut s = connect(&url).await;
        const A: &str = "00000000-0000-0000-0000-0000000000a1";
        const E: &str = "00000000-0000-0000-0000-0000000000e1";
        run(
            &mut s,
            &format!(
                r#"POST /v1/schema
{{"class":"{au}","properties":[{{"name":"name","dataType":["text"]}}],"vectorizer":"none"}}

POST /v1/schema
{{"class":"{ed}","properties":[{{"name":"name","dataType":["text"]}}],"vectorizer":"none"}}

POST /v1/schema
{{"class":"{c}","properties":[
  {{"name":"title","dataType":["text"]}},{{"name":"tags","dataType":["text[]"]}},
  {{"name":"n","dataType":["int"]}},{{"name":"ns","dataType":["int[]"]}},
  {{"name":"price","dataType":["number"]}},{{"name":"ps","dataType":["number[]"]}},
  {{"name":"ok","dataType":["boolean"]}},{{"name":"oks","dataType":["boolean[]"]}},
  {{"name":"when","dataType":["date"]}},{{"name":"whens","dataType":["date[]"]}},
  {{"name":"u","dataType":["uuid"]}},{{"name":"us","dataType":["uuid[]"]}},
  {{"name":"geo","dataType":["geoCoordinates"]}},{{"name":"phone","dataType":["phoneNumber"]}},
  {{"name":"img","dataType":["blob"]}},
  {{"name":"meta","dataType":["object"],"nestedProperties":[{{"name":"a","dataType":["text"]}},{{"name":"b","dataType":["object"],"nestedProperties":[{{"name":"c","dataType":["int"]}}]}}]}},
  {{"name":"items","dataType":["object[]"],"nestedProperties":[{{"name":"k","dataType":["text"]}}]}},
  {{"name":"one","dataType":["{au}"]}},{{"name":"by","dataType":["{au}","{ed}"]}}],
 "vectorConfig":{{
  "text":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw"}},
  "colbert":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw","vectorIndexConfig":{{"multivector":{{"enabled":true}}}}}}}}}}

POST /v1/batch/objects
{{"objects":[
 {{"class":"{au}","id":"{A}","properties":{{"name":"ana"}}}},
 {{"class":"{ed}","id":"{E}","properties":{{"name":"eva"}}}}]}}

POST /v1/batch/objects
{{"objects":[
 {{"class":"{c}","id":"00000000-0000-0000-0000-000000000001","properties":{{
   "title":"uno dos","tags":["x","y"],"n":3,"ns":[1,-2],"price":7,"ps":[1.5,2],"ok":true,"oks":[true,false],
   "when":"2024-01-31T10:00:00Z","whens":["2024-01-31T10:00:00Z","2025-06-01T00:00:00.5Z"],
   "u":"00000000-0000-0000-0000-0000000000ff","us":["00000000-0000-0000-0000-0000000000fe"],
   "geo":{{"latitude":52.3,"longitude":4.9}},"phone":{{"input":"+31 20 1234567"}},"img":"aGVsbG8=",
   "meta":{{"a":"x","b":{{"c":5}}}},"items":[{{"k":"p"}},{{"k":"q"}}],
   "one":[{{"beacon":"weaviate://localhost/{au}/{A}"}}],
   "by":[{{"beacon":"weaviate://localhost/{au}/{A}"}},{{"beacon":"weaviate://localhost/{ed}/{E}"}}]}},
  "vectors":{{"text":[0.1,0.2,0.3],"colbert":[[1,0],[0,1],[0.5,0.25]]}}}},
 {{"class":"{c}","id":"00000000-0000-0000-0000-000000000002","properties":{{"title":"tres","price":0.1}},
  "vectors":{{"text":[0.3,0.2,0.1]}}}}]}}"#
            ),
        )
        .await
        .expect("the collections");
        let browse = s.browse_query(&coll(c), 100);
        let grpc = run(&mut s, &browse).await.unwrap();
        let rest = run(
            &mut s,
            &format!("GET /v1/objects?class={c}&limit=100&include=vector"),
        )
        .await
        .unwrap();
        let (g, r) = (by_column(&grpc), by_column(&rest));
        assert_eq!(g.len(), 2);
        for (go, ro) in g.iter().zip(&r) {
            for (k, rv) in ro {
                assert_eq!(go.get(k), Some(rv), "{k}");
            }
        }
        // Both targets of `by`, in the order gRPC asks for them.
        assert_eq!(
            g[0]["by"],
            json!([
                {"beacon": format!("weaviate://localhost/{au}/{A}")},
                {"beacon": format!("weaviate://localhost/{ed}/{E}")}
            ])
        );
        // A transfer's read: the same values, typed.
        let sink = Arc::new(std::sync::Mutex::new(Named::default()));
        let n = s
            .read_batches(
                &dbine_driver::ReadSpec {
                    table: coll(c),
                    columns: None,
                    filter: None,
                },
                sink.clone(),
            )
            .await
            .unwrap();
        assert_eq!(n, 2);
        let rows = sink.lock().unwrap();
        let col = |name: &str| rows.columns.iter().position(|c| c == name).unwrap();
        let first = &rows.rows[0];
        assert_eq!(first[col("ns")], Cell::Json("[1,-2]".into()));
        assert_eq!(first[col("ps")], Cell::Json("[1.5,2]".into()));
        assert_eq!(first[col("price")], Cell::Float(7.0));
        assert_eq!(first[col("img")], Cell::Bytes(b"hello".to_vec()));
        assert_eq!(
            first[col("when")],
            Cell::DateTimeTz("2024-01-31 10:00:00+00:00".into())
        );
        assert_eq!(first[col("geo")], Cell::Json(r#"{"latitude":52.3,"longitude":4.9}"#.into()));
        assert_eq!(first[col("text")], Cell::Text("[0.1,0.2,0.3]".into()));
        assert_eq!(first[col("colbert")], Cell::Json("[[1,0],[0,1],[0.5,0.25]]".into()));
        assert_eq!(rows.rows[1][col("price")], Cell::Float(0.1));
    })
    .await;
}

/// A transfer's rows, kept.
#[derive(Default)]
struct Named {
    columns: Vec<String>,
    rows: Vec<Vec<Cell>>,
}

impl dbine_driver::transfer::BatchSink for Named {
    fn begin(&mut self, columns: &[dbine_driver::TransferColumn]) -> std::io::Result<()> {
        self.columns = columns.iter().map(|c| c.name.clone()).collect();
        Ok(())
    }

    fn batch(&mut self, batch: dbine_driver::transfer::RowBatch) -> std::io::Result<()> {
        self.rows.extend(batch.rows);
        Ok(())
    }
}
