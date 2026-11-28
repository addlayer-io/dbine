//! Against a real Qdrant: editing points, filtering and sorting the
//! browse, the designer's scripts, schema sync, transfers and the tree's
//! data. Reads `DBINE_TEST_QDRANT_URL`. Every collection is named
//! `dbine_p2_*` and each test drops what it made, even when a check fails.
//!
//! ```sh
//! DBINE_TEST_QDRANT_URL=http://127.0.0.1:25061 \
//!   cargo test -p dbine-driver-qdrant --test data -- --ignored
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
    std::env::var("DBINE_TEST_QDRANT_URL").ok()
}

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "qdrant".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    }
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_qdrant::drivers().remove(0)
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

/// The points of `name` as JSON (`id`, `payload`, `vector`), by id.
async fn points(s: &mut Box<dyn Session>, name: &str) -> Vec<Value> {
    let out = run(
        s,
        &format!(
            "POST /collections/{name}/points/scroll\n{{\"limit\":1000,\"with_payload\":true,\"with_vector\":true}}"
        ),
    )
    .await
    .unwrap();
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

fn by_id(ps: &[Value], id: Value) -> Option<&Value> {
    ps.iter().find(|p| p["id"] == id)
}

/// A collection with named dense vectors (one of bytes), a sparse one and
/// a keyword index, and three points.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"PUT /collections/{name}
{{"vectors":{{"text":{{"size":4,"distance":"Cosine"}},"image":{{"size":3,"distance":"Dot","datatype":"uint8"}}}},"sparse_vectors":{{"bm25":{{}}}}}}

PUT /collections/{name}/index?wait=true
{{"field_name":"title","field_schema":"keyword"}}

PUT /collections/{name}/index?wait=true
{{"field_name":"price","field_schema":"float"}}

PUT /collections/{name}/points?wait=true
{{"points":[
  {{"id":1,"vector":{{"text":[0.1,0.2,0.3,0.4],"image":[1,0,0],"bm25":{{"indices":[3,7],"values":[0.5,0.2]}}}},"payload":{{"title":"uno","tags":["x"],"price":3.5}}}},
  {{"id":2,"vector":{{"text":[0.4,0.3,0.2,0.1],"image":[0,1,0]}},"payload":{{"title":"dos","price":7}}}},
  {{"id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","vector":{{"text":[0.2,0.2,0.2,0.2],"image":[0,0,1]}},"payload":{{"title":"tres","in_stock":true}}}}
]}}"#
        ),
    )
    .await
    .expect("seed");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_edits_insert_update_and_delete_points() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let (a, u, n) = ("dbine_p2_edit", "dbine_p2_edit_u", "dbine_p2_edit_n");
    with_collections(&url, &[a, u, n], async {
        let d = driver();
        let mut s = connect(&url).await;
        seed(&mut s, a).await;

        // The browse's columns are the script's types, as the grid sends them.
        let browse = s.browse_query(&coll(a), 100);
        let out = run(&mut s, &browse).await.unwrap();
        let types: Vec<ResultColumn> = out.results[0].columns.clone();

        // Insert: two points, one with every kind of vector.
        let cols = ["id", "title", "price", "text", "image", "bm25"];
        let pick: Vec<ResultColumn> = cols
            .iter()
            .map(|c| types.iter().find(|t| t.name == *c).unwrap().clone())
            .collect();
        let rows = vec![
            vec![
                json!(10),
                json!("diez"),
                json!(1.5),
                json!([1.0, 0.0, 0.0, 0.0]),
                json!([5, 5, 5]),
                json!("{\"indices\":[1],\"values\":[0.9]}"),
            ],
            vec![
                json!("18446744073709551615"),
                json!("grande"),
                json!(null),
                json!("[0,1,0,0]"),
                json!(null),
                json!(null),
            ],
        ];
        let script = d.insert_script_typed(&coll(a), &pick, &rows).unwrap();
        run(&mut s, &script).await.expect("insert runs");
        let ps = points(&mut s, a).await;
        assert_eq!(ps.len(), 5);
        let ten = by_id(&ps, json!(10)).unwrap();
        assert_eq!(ten["title"], json!("diez"));
        assert_eq!(ten["image"], json!("[5,5,5]"));
        assert_eq!(ten["bm25"], json!("{\"indices\":[1],\"values\":[0.9]}"));
        let big = by_id(&ps, json!("18446744073709551615")).unwrap();
        assert_eq!(big["title"], json!("grande"));
        assert_eq!(big["image"], Value::Null);

        // Update: a payload key, a vector set, a vector dropped.
        let change = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![
                ("title".into(), json!("UNO")),
                ("tags".into(), json!("[\"x\",\"y\"]")),
                ("image".into(), json!([9, 9, 9])),
                ("bm25".into(), json!(null)),
            ],
            ..Default::default()
        };
        let script = d.update_script_typed(&coll(a), &[change], &types).unwrap();
        run(&mut s, &script).await.expect("update runs");
        let ps = points(&mut s, a).await;
        let one = by_id(&ps, json!(1)).unwrap();
        assert_eq!(one["title"], json!("UNO"));
        assert_eq!(one["tags"], json!("[\"x\",\"y\"]"));
        assert_eq!(one["image"], json!("[9,9,9]"));
        assert_eq!(one["bm25"], Value::Null);
        // The other payload keys stay.
        assert_eq!(one["price"], json!(3.5));

        // Delete by id, a UUID among them.
        let keys = vec![
            vec![("id".to_string(), json!(2))],
            vec![(
                "id".to_string(),
                json!("5c56c793-69f3-4fbf-87e6-c4bf54c28c26"),
            )],
        ];
        run(&mut s, &d.delete_script(&coll(a), &keys).unwrap())
            .await
            .expect("delete runs");
        let ps = points(&mut s, a).await;
        assert_eq!(ps.len(), 3);
        assert!(by_id(&ps, json!(2)).is_none());

        // The default vector, untyped: the `vector` column.
        run(
            &mut s,
            &format!("PUT /collections/{u}\n{{\"vectors\":{{\"size\":2,\"distance\":\"Euclid\"}}}}"),
        )
        .await
        .unwrap();
        let script = d
            .insert_script(
                &coll(u),
                &["id".into(), "vector".into(), "k".into()],
                &[vec![json!(1), json!("[1,2]"), json!("a")]],
            )
            .unwrap();
        run(&mut s, &script).await.expect("untyped insert runs");
        let change = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![("vector".into(), json!("[3,4]"))],
            ..Default::default()
        };
        run(&mut s, &d.update_script(&coll(u), &[change]).unwrap())
            .await
            .expect("untyped update runs");
        let ps = points(&mut s, u).await;
        assert_eq!(ps[0]["vector"], json!("[3,4]"));
        assert_eq!(ps[0]["k"], json!("a"));

        // A named vector called `vector`, the collection's only one: the
        // same column, renamed when the script runs.
        run(
            &mut s,
            &format!(
                "PUT /collections/{n}\n{{\"vectors\":{{\"vector\":{{\"size\":2,\"distance\":\"Dot\"}}}}}}"
            ),
        )
        .await
        .unwrap();
        let script = d
            .insert_script(
                &coll(n),
                &["id".into(), "vector".into()],
                &[vec![json!(5), json!("[1,1]")]],
            )
            .unwrap();
        run(&mut s, &script).await.expect("named `vector` insert runs");
        let ps = points(&mut s, n).await;
        assert_eq!(ps[0]["vector"], json!("[1,1]"));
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
async fn grid_filters_and_sort_run_on_the_server() {
    use dbine_driver::{FilterOp, SortKey};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let a = "dbine_p2_filter";
    with_collections(&url, &[a], async {
        let d = driver();
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let browse = s.browse_query(&coll(a), 100);
        let uuid = json!("5c56c793-69f3-4fbf-87e6-c4bf54c28c26");
        let cases: Vec<(Vec<dbine_driver::ColumnFilter>, Vec<Value>)> = vec![
            (
                vec![filter("title", FilterOp::Eq, vec![json!("dos")])],
                vec![json!(2)],
            ),
            (
                vec![filter("price", FilterOp::Eq, vec![json!(3.5)])],
                vec![json!(1)],
            ),
            (
                vec![filter("price", FilterOp::Gt, vec![json!(4)])],
                vec![json!(2)],
            ),
            (
                vec![filter(
                    "title",
                    FilterOp::In,
                    vec![json!("uno"), json!("tres")],
                )],
                vec![json!(1), uuid.clone()],
            ),
            (
                vec![filter("title", FilterOp::NotIn, vec![json!("uno")])],
                vec![json!(2), uuid.clone()],
            ),
            (
                vec![filter("price", FilterOp::IsNull, vec![])],
                vec![uuid.clone()],
            ),
            (
                vec![filter("price", FilterOp::NotNull, vec![])],
                vec![json!(1), json!(2)],
            ),
            (
                vec![filter("in_stock", FilterOp::IsTrue, vec![])],
                vec![uuid.clone()],
            ),
            (
                vec![filter("in_stock", FilterOp::FalseOrNull, vec![])],
                vec![json!(1), json!(2)],
            ),
            (
                vec![filter("id", FilterOp::Eq, vec![json!(2)])],
                vec![json!(2)],
            ),
            (
                vec![filter(
                    "id",
                    FilterOp::NotIn,
                    vec![json!("1"), uuid.clone()],
                )],
                vec![json!(2)],
            ),
            // Two filters together.
            (
                vec![
                    filter("price", FilterOp::Ge, vec![json!(3)]),
                    filter("title", FilterOp::Ne, vec![json!("dos")]),
                ],
                vec![json!(1)],
            ),
        ];
        for (filters, want) in cases {
            let q = d.filtered_browse(&browse, &filters).unwrap();
            assert_eq!(ids_of(&mut s, &q).await, want, "{filters:?}\n{q}");
        }
        // What Qdrant can't filter: refused, so the grid filters what it loaded.
        assert!(matches!(
            d.filtered_browse(
                &browse,
                &[filter("title", FilterOp::Contains, vec![json!("n")])]
            ),
            Err(Error::Unsupported(_))
        ));

        // Sort on a key with a range index, both ways.
        let by = |c: &str, descending: bool| {
            vec![SortKey {
                column: c.into(),
                descending,
            }]
        };
        let q = d.sorted_browse(&browse, &by("price", true)).unwrap();
        assert_eq!(ids_of(&mut s, &q).await, vec![json!(2), json!(1)]);
        let q = d.sorted_browse(&browse, &by("price", false)).unwrap();
        assert_eq!(ids_of(&mut s, &q).await, vec![json!(1), json!(2)]);
        // Filtered and sorted.
        let filtered = d
            .filtered_browse(&browse, &[filter("price", FilterOp::Lt, vec![json!(100)])])
            .unwrap();
        let q = d.sorted_browse(&filtered, &by("price", true)).unwrap();
        assert_eq!(ids_of(&mut s, &q).await, vec![json!(2), json!(1)]);
        // By id: the scroll's own order.
        let q = d.sorted_browse(&browse, &by("id", false)).unwrap();
        assert_eq!(
            ids_of(&mut s, &q).await,
            vec![json!(1), json!(2), uuid.clone()]
        );
        // A keyword index can't order: the server's refusal, in Spanish.
        let q = d.sorted_browse(&browse, &by("title", false)).unwrap();
        let e = run(&mut s, &q).await.unwrap_err().to_string();
        assert!(
            e.contains("índice de rango") && e.contains("«title»"),
            "{e}"
        );
        let q = d.sorted_browse(&browse, &by("tags", false)).unwrap();
        let e = run(&mut s, &q).await.unwrap_err().to_string();
        assert!(e.contains("«tags»"), "{e}");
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

fn vector_index(
    col: &str,
    algorithm: &str,
    metric: &str,
    params: &[(&str, &str)],
) -> dbine_driver::IndexDef {
    dbine_driver::IndexDef {
        name: col.into(),
        columns: vec![col.into()],
        vector: Some(dbine_driver::VectorIndex {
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

fn payload_index(col: &str, kind: &str, opts: &[(&str, &str)]) -> dbine_driver::IndexDef {
    dbine_driver::IndexDef {
        name: format!("idx_{col}"),
        columns: vec![col.into()],
        kind: (!kind.is_empty()).then(|| kind.into()),
        options: opts
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Default::default()
    }
}

/// What a collection is, as the server says (no counts).
async fn config_of(s: &mut Box<dyn Session>, name: &str) -> Value {
    let out = run(s, &format!("GET /collections/{name}")).await.unwrap();
    let r = &out.results[0];
    let cell = |c: &str| {
        let i = r.columns.iter().position(|x| x.name == c).unwrap();
        serde_json::from_str::<Value>(r.rows[0][i].as_str().unwrap()).unwrap()
    };
    let mut schema = cell("payload_schema");
    for (_, v) in schema.as_object_mut().unwrap().iter_mut() {
        v.as_object_mut().unwrap().remove("points");
    }
    json!({ "config": cell("config"), "payload_schema": schema })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_designer_s_collection_reads_back_and_copies_the_same() {
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let (a, copy, tpl) = ("dbine_p2_ddl", "dbine_p2_ddl_copy", "dbine_p2_tpl");
    with_collections(&url, &[a, copy, tpl], async {
        let d = driver();
        let mut s = connect(&url).await;
        // What the designer builds.
        let mut t = dbine_driver::TableSchema {
            kind: "collection".into(),
            name: a.into(),
            columns: vec![
                column("title", "keyword", &[]),
                column("body", "text", &[]),
                column("price", "float", &[]),
                column("text", "vector(4)", &[("on_disk", "true")]),
                column("image", "vector(3, uint8)", &[]),
                column("colbert", "multivector(2)", &[]),
                column("bm25", "sparse_vector", &[("modifier", "idf")]),
            ],
            indexes: vec![
                vector_index(
                    "text",
                    "hnsw",
                    "cosine",
                    &[("m", "32"), ("ef_construction", "200")],
                ),
                vector_index("image", "hnsw", "ip", &[("quantization", "binary")]),
                vector_index("colbert", "flat", "l2", &[]),
                payload_index("title", "", &[]),
                payload_index(
                    "body",
                    "text",
                    &[("tokenizer", "word"), ("lowercase", "true")],
                ),
                payload_index("price", "float", &[]),
            ],
            ..Default::default()
        };
        t.options.insert("on_disk_payload".into(), "false".into());
        t.options.insert(
            "optimizers_config".into(),
            r#"{"indexing_threshold": 20000}"#.into(),
        );
        let all = dbine_driver::DdlParts {
            create: true,
            indexes: true,
            ..Default::default()
        };
        let script = d.table_ddl(&t, all).unwrap();
        run(&mut s, &script)
            .await
            .expect("the designer's script runs");

        // Read back: the same vectors, indexes and settings.
        let schema = s.database_schema().await.unwrap();
        let back = schema.iter().find(|x| x.name == a).expect("in the schema");
        let col = |n: &str| back.columns.iter().find(|c| c.name == n).unwrap();
        assert_eq!(col("text").data_type, "vector(4)");
        assert_eq!(
            col("text").options.get("on_disk").map(String::as_str),
            Some("true")
        );
        assert_eq!(col("image").data_type, "vector(3, uint8)");
        assert_eq!(col("colbert").data_type, "multivector(2)");
        assert_eq!(
            col("bm25").options.get("modifier").map(String::as_str),
            Some("idf")
        );
        let ix = |n: &str| back.indexes.iter().find(|i| i.name == n).unwrap();
        let text = ix("text").vector.clone().unwrap();
        assert_eq!(
            (text.algorithm.as_deref(), text.metric.as_deref()),
            (Some("hnsw"), Some("cosine"))
        );
        assert_eq!(text.params.get("m").map(String::as_str), Some("32"));
        assert_eq!(
            text.params.get("ef_construction").map(String::as_str),
            Some("200")
        );
        assert_eq!(
            ix("image")
                .vector
                .as_ref()
                .unwrap()
                .params
                .get("quantization")
                .map(String::as_str),
            Some("binary")
        );
        assert_eq!(
            ix("colbert").vector.as_ref().unwrap().algorithm.as_deref(),
            Some("flat")
        );
        assert_eq!(ix("title").kind.as_deref(), Some("keyword"));
        assert_eq!(
            ix("body").options.get("tokenizer").map(String::as_str),
            Some("word")
        );
        assert_eq!(ix("price").kind.as_deref(), Some("float"));
        assert_eq!(
            back.options.get("on_disk_payload").map(String::as_str),
            Some("false")
        );
        assert!(back
            .options
            .get("optimizers_config")
            .unwrap()
            .contains("20000"));

        // What's read makes the same collection again.
        let mut again = back.clone();
        again.name = copy.into();
        run(&mut s, &d.table_ddl(&again, all).unwrap())
            .await
            .expect("the read schema's script runs");
        assert_eq!(config_of(&mut s, a).await, config_of(&mut s, copy).await);

        // Row estimates: the collections' points.
        seed_points(&mut s, a).await;
        // A multivector of whole numbers from the grid (Qdrant would read
        // `[[1,0],[0,1]]` as a sparse vector if it went as it is).
        let browse = s.browse_query(&coll(a), 10);
        let types = run(&mut s, &browse).await.unwrap().results[0]
            .columns
            .clone();
        let pick: Vec<ResultColumn> = ["id", "colbert"]
            .iter()
            .map(|n| types.iter().find(|t| t.name == *n).unwrap().clone())
            .collect();
        let script = d
            .insert_script_typed(
                &coll(copy),
                &pick,
                &[vec![json!(3), json!("[[1,0],[0,1]]")]],
            )
            .unwrap();
        run(&mut s, &script)
            .await
            .expect("a multivector insert runs");
        let ps = points(&mut s, copy).await;
        assert_eq!(ps.len(), 1);
        run(
            &mut s,
            &format!("POST /collections/{copy}/points/delete?wait=true\n{{\"points\":[3]}}"),
        )
        .await
        .unwrap();
        let est = s.row_estimates().await.unwrap();
        let rows = |n: &str| est.iter().find(|e| e.object.name == n).map(|e| e.rows);
        assert_eq!(rows(a), Some(2));
        assert_eq!(rows(copy), Some(0));

        // The create templates run as they are.
        for t in d.create_templates() {
            if t.template.contains("mi_coleccion") {
                continue;
            }
            run(&mut s, &t.template.replace("{name}", tpl))
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", t.label));
        }
        assert!(config_of(&mut s, tpl).await["payload_schema"]["category"].is_object());
    })
    .await;
}

async fn seed_points(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"PUT /collections/{name}/points?wait=true
{{"points":[
  {{"id":1,"vector":{{"text":[0.1,0.2,0.3,0.4],"image":[1,2,3],"colbert":[[1.0,0.0],[0.0,1.0]],"bm25":{{"indices":[1],"values":[0.5]}}}},"payload":{{"title":"a","price":1.5}}}},
  {{"id":2,"vector":{{"text":[0.4,0.3,0.2,0.1]}},"payload":{{"title":"b","body":"hola mundo"}}}}
]}}"#
        ),
    )
    .await
    .expect("points");
}

/// The collection `name` as `database_schema` reads it.
async fn schema_of(s: &mut Box<dyn Session>, name: &str) -> dbine_driver::TableSchema {
    s.database_schema()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == name)
        .expect("in the schema")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn schema_sync_patches_in_place_and_warns_about_the_rest() {
    use dbine_driver::TableChange;
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_p2_sync", "dbine_p2_sync_new");
    with_collections(&url, &[a, b], async {
        let d = driver();
        assert!(d.supports_schema_sync());
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let old = schema_of(&mut s, a).await;

        // The changes a compare would bring.
        let mut new = old.clone();
        let c = |t: &mut dbine_driver::TableSchema, n: &str| {
            t.columns.iter().position(|c| c.name == n).unwrap()
        };
        let i = |t: &mut dbine_driver::TableSchema, n: &str| {
            t.indexes.iter().position(|x| x.name == n).unwrap()
        };
        let text = c(&mut new, "text");
        new.columns[text]
            .options
            .insert("on_disk".into(), "true".into());
        let ti = i(&mut new, "text");
        let v = new.indexes[ti].vector.as_mut().unwrap();
        v.params.insert("m".into(), "32".into());
        v.params.insert("quantization".into(), "int8".into());
        let bm25 = c(&mut new, "bm25");
        new.columns[bm25]
            .options
            .insert("modifier".into(), "idf".into());
        new.options.insert("on_disk_payload".into(), "false".into());
        new.options.insert(
            "optimizers_config".into(),
            r#"{"indexing_threshold":30000}"#.into(),
        );
        let title = i(&mut new, "title");
        new.indexes[title].kind = Some("text".into());
        let price = i(&mut new, "price");
        new.indexes.remove(price);
        new.indexes.push(payload_index("when", "datetime", &[]));
        // And one that needs the collection made again.
        let image = c(&mut new, "image");
        new.columns[image].data_type = "vector(5, uint8)".into();

        let script = d
            .sync_script(&[TableChange::Alter {
                old: old.clone(),
                new: new.clone(),
            }])
            .unwrap();
        assert!(
            script.warnings.iter().any(|w| w.contains("«image»")),
            "{:?}",
            script.warnings
        );
        for st in &script.statements {
            run(&mut s, st)
                .await
                .unwrap_or_else(|e| panic!("{st}: {e}"));
        }

        // Applied: the next compare finds only what can't change in place.
        let mut left = Vec::new();
        for _ in 0..20 {
            let after = schema_of(&mut s, a).await;
            left = d
                .sync_script(&[TableChange::Alter {
                    old: after,
                    new: new.clone(),
                }])
                .unwrap()
                .statements;
            if left.is_empty() {
                break;
            }
            // A dropped payload index leaves the info a moment later.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert!(left.is_empty(), "{left:?}");
        let after = schema_of(&mut s, a).await;
        let ix = |n: &str| after.indexes.iter().find(|x| x.name == n).cloned();
        assert_eq!(ix("title").unwrap().kind.as_deref(), Some("text"));
        assert!(ix("price").is_none());
        assert_eq!(ix("when").unwrap().kind.as_deref(), Some("datetime"));
        let tv = ix("text").unwrap().vector.unwrap();
        assert_eq!(tv.params.get("m").map(String::as_str), Some("32"));
        assert_eq!(
            tv.params.get("quantization").map(String::as_str),
            Some("int8")
        );
        // The image vector is as it was; its points too.
        let col = after.columns.iter().find(|c| c.name == "image").unwrap();
        assert_eq!(col.data_type, "vector(3, uint8)");
        assert_eq!(points(&mut s, a).await.len(), 3);

        // Create and drop through the sync script.
        let mut other = new.clone();
        other.name = b.into();
        other.columns[image].data_type = "vector(3, uint8)".into();
        let created = d
            .sync_script(&[TableChange::Create {
                table: other.clone(),
            }])
            .unwrap();
        for st in &created.statements {
            run(&mut s, st)
                .await
                .unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        assert_eq!(schema_of(&mut s, b).await.indexes.len(), new.indexes.len());
        let dropped = d
            .sync_script(&[TableChange::Drop { table: other }])
            .unwrap();
        for st in &dropped.statements {
            run(&mut s, st).await.unwrap();
        }
        assert!(s
            .database_schema()
            .await
            .unwrap()
            .iter()
            .all(|t| t.name != b));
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
    let ddl = driver()
        .table_ddl(
            &t,
            dbine_driver::DdlParts {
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
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_p2_xfer", "dbine_p2_xfer_copy");
    with_collections(&url, &[a, b], async {
        let d = driver();
        assert!(d.supports_bulk_load());
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        run(
            &mut s,
            &format!(
                "PUT /collections/{a}/points/payload?wait=true\n{{\"payload\":{{\"title\":\"dos\",\"price\":7,\"note\":null,\"meta\":{{\"x\":[1,2]}}}},\"points\":[2]}}"
            ),
        )
        .await
        .unwrap();

        // Every field, typed.
        let all = read_all(&mut s, a, None, None).await;
        let names: Vec<&str> = all.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names[0], "id");
        for n in ["title", "price", "tags", "in_stock", "note", "meta", "text", "image", "bm25"] {
            assert!(names.contains(&n), "{n}: {names:?}");
        }
        let at = |n: &str| names.iter().position(|x| *x == n).unwrap();
        let ty = |n: &str| all.columns[at(n)].type_name.clone();
        assert_eq!(ty("title"), "keyword");
        assert_eq!(ty("text"), "vector(4)");
        assert_eq!(ty("image"), "vector(3, uint8)");
        assert_eq!(ty("bm25"), "sparse_vector");
        assert_eq!(all.rows.len(), 3);
        let two = all.rows.iter().find(|r| r[0] == Cell::UInt(2)).unwrap();
        assert_eq!(two[at("note")], Cell::Json("null".into()));
        assert_eq!(two[at("meta")], Cell::Json(r#"{"x":[1,2]}"#.into()));
        assert_eq!(two[at("in_stock")], Cell::Null);
        assert_eq!(two[at("image")], Cell::Text("[0,1,0]".into()));
        let one = all.rows.iter().find(|r| r[0] == Cell::UInt(1)).unwrap();
        assert_eq!(
            one[at("bm25")],
            Cell::Json(r#"{"indices":[3,7],"values":[0.5,0.2]}"#.into())
        );
        assert!(all
            .rows
            .iter()
            .any(|r| r[0] == Cell::Uuid("5c56c793-69f3-4fbf-87e6-c4bf54c28c26".into())));

        // A Qdrant filter, and asked-for columns in their order.
        let some = read_all(
            &mut s,
            a,
            Some(vec!["text".into(), "id".into(), "title".into()]),
            Some(r#"{"must":[{"key":"price","range":{"gte":5}}]}"#.into()),
        )
        .await;
        assert_eq!(some.rows.len(), 1);
        assert_eq!(some.rows[0][1], Cell::UInt(2));
        assert_eq!(some.rows[0][2], Cell::Text("dos".into()));
        assert!(matches!(&some.rows[0][0], Cell::Text(t) if t.starts_with('[')));
        // A filter that isn't Qdrant's.
        let sink = Arc::new(std::sync::Mutex::new(Collect::default()));
        let spec = dbine_driver::ReadSpec {
            table: coll(a),
            columns: None,
            filter: Some("price > 5".into()),
        };
        assert!(s.read_batches(&spec, sink).await.is_err());

        // Loaded into a copy of its structure: the same points.
        empty_copy(&mut s, a, b).await;
        let loaded = s
            .bulk_load(&load_spec(b, &all.columns), &all.columns, &mut Rows(all.rows.clone()), &|_| {})
            .await
            .expect("load");
        assert_eq!(loaded, 3);
        let mut want = points(&mut s, a).await;
        let mut got = points(&mut s, b).await;
        want.sort_by_key(|p| p["id"].to_string());
        got.sort_by_key(|p| p["id"].to_string());
        assert_eq!(got, want);
        // The explicit null is still one, the missing key still missing.
        let back = read_all(&mut s, b, None, None).await;
        let names: Vec<&str> = back.columns.iter().map(|c| c.name.as_str()).collect();
        let two = back.rows.iter().find(|r| r[0] == Cell::UInt(2)).unwrap();
        assert_eq!(two[names.iter().position(|x| *x == "note").unwrap()], Cell::Json("null".into()));
        assert_eq!(two[names.iter().position(|x| *x == "in_stock").unwrap()], Cell::Null);

        // Read-only: no load.
        let mut ro = driver().connect(&cfg(&url, true), None).await.unwrap();
        let e = ro
            .bulk_load(&load_spec(b, &all.columns), &all.columns, &mut Rows(all.rows.clone()), &|_| {})
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("solo lectura"), "{e}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_modes_go_by_point_id() {
    use dbine_driver::{Cell, TransferColumn, WriteMode, WriteSpec};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let a = "dbine_p2_write";
    with_collections(&url, &[a], async {
        assert_eq!(driver().write_modes(), WriteMode::ALL.to_vec());
        let mut s = connect(&url).await;
        seed(&mut s, a).await;
        let cols: Vec<TransferColumn> = ["id", "title", "image"]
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
        let row = |id: u64, title: &str, image: Option<&str>| {
            vec![
                Cell::UInt(id),
                Cell::Text(title.into()),
                image.map_or(Cell::Null, |i| Cell::Text(i.into())),
            ]
        };
        // Insert: new points; an id that exists is refused.
        let r = s
            .write_rows(
                &spec(WriteMode::Insert),
                &cols,
                &mut Rows(vec![row(10, "diez", Some("[1,1,1]"))]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.atomic), (1, 0, false));
        let e = s
            .write_rows(
                &spec(WriteMode::Insert),
                &cols,
                &mut Rows(vec![row(1, "x", None)]),
                &|_| {},
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("ya existe"), "{e}");
        // Update: the given keys and vectors of points that exist; others left out.
        let r = s
            .write_rows(
                &spec(WriteMode::Update),
                &cols,
                &mut Rows(vec![row(1, "UNO", Some("[2,2,2]")), row(99, "no", None)]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (0, 1));
        let ps = points(&mut s, a).await;
        let one = by_id(&ps, json!(1)).unwrap();
        assert_eq!(one["title"], json!("UNO"));
        assert_eq!(one["image"], json!("[2,2,2]"));
        assert_eq!(one["price"], json!(3.5));
        assert!(by_id(&ps, json!(99)).is_none());
        // Upsert: updates and inserts; a null vector is dropped.
        let r = s
            .write_rows(
                &spec(WriteMode::Upsert),
                &cols,
                &mut Rows(vec![
                    row(2, "DOS", None),
                    row(20, "veinte", Some("[3,3,3]")),
                ]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (1, 1));
        let ps = points(&mut s, a).await;
        assert_eq!(by_id(&ps, json!(2)).unwrap()["image"], Value::Null);
        assert_eq!(by_id(&ps, json!(20)).unwrap()["title"], json!("veinte"));
        // A UUID in another spelling is the same point: updated, its other
        // payload keys kept.
        let r = s
            .write_rows(
                &spec(WriteMode::Upsert),
                &cols,
                &mut Rows(vec![vec![
                    Cell::Text("5C56C79369F34FBF87E6C4BF54C28C26".into()),
                    Cell::Text("TRES".into()),
                    Cell::Null,
                ]]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (0, 1));
        let ps = points(&mut s, a).await;
        let three = by_id(&ps, json!("5c56c793-69f3-4fbf-87e6-c4bf54c28c26")).unwrap();
        assert_eq!(three["title"], json!("TRES"));
        assert_eq!(three["in_stock"], json!(true));
        // The key is the id, nothing else.
        let mut bad = spec(WriteMode::Update);
        bad.key = vec!["title".into()];
        assert!(matches!(
            s.write_rows(&bad, &cols, &mut Rows(vec![]), &|_| {}).await,
            Err(Error::Unsupported(_))
        ));
        // Replace: every point goes, these come.
        let r = s
            .write_rows(
                &spec(WriteMode::Replace),
                &cols,
                &mut Rows(vec![row(7, "siete", None)]),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.deleted, r.inserted), (5, 1));
        let ps = points(&mut s, a).await;
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0]["id"], json!(7));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sync_by_rows_applies_only_what_changed() {
    use dbine_driver::{Buckets, DeltaDepth, DeltaSpec};
    let Some(url) = url() else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_p2_delta", "dbine_p2_delta_copy");
    with_collections(&url, &[a, b], async {
        let d = driver();
        assert!(d.supports_delta());
        let mut src = connect(&url).await;
        let mut tgt = connect(&url).await;
        seed(&mut src, a).await;
        // More points, so the buckets spread.
        let more: Vec<String> = (100..140)
            .map(|i| format!(r#"{{"id":{i},"vector":{{"text":[0.1,0.1,0.1,{i}]}},"payload":{{"title":"p{i}"}}}}"#))
            .collect();
        run(
            &mut src,
            &format!("PUT /collections/{a}/points?wait=true\n{{\"points\":[{}]}}", more.join(",")),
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
                r#"POST /collections/{b}/points/payload?wait=true
{{"payload":{{"title":"cambiado"}},"points":[105]}}

POST /collections/{b}/points/delete?wait=true
{{"points":[110,"5c56c793-69f3-4fbf-87e6-c4bf54c28c26"]}}

PUT /collections/{b}/points?wait=true
{{"points":[{{"id":999,"vector":{{}},"payload":{{"title":"sobra"}}}}]}}"#
            ),
        )
        .await
        .unwrap();
        // Qdrant has no cheap id range: the sync groups by hash.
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
        // Now both sides sum the same, and hold the same points.
        assert_eq!(
            src.delta_summary(&sa).await.unwrap(),
            tgt.delta_summary(&sb).await.unwrap()
        );
        let mut want = points(&mut src, a).await;
        let mut got = points(&mut tgt, b).await;
        want.sort_by_key(|p| p["id"].to_string());
        got.sort_by_key(|p| p["id"].to_string());
        assert_eq!(got, want);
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
