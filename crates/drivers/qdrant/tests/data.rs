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
