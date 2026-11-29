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
    run(
        s,
        &format!(
            r#"POST /collections
{{"name":"{name}","configuration":{{"hnsw":{{"space":"cosine"}}}}}}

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
