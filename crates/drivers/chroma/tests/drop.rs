//! DBine's own drops against a real Chroma, for a bug of Chroma's own
//! server (1.4.4): dropping a collection leaves its records' list-valued
//! metadata in the server's SQLite (`embedding_metadata_array`), and the
//! next records of any collection take those internal ids and show the
//! lists as theirs. Each test writes lists into a collection, drops it as
//! DBine does (the tree's drop, schema sync's, a database's drop), and
//! checks that new records of another collection carry only their own keys.
//!
//! Reads `DBINE_TEST_CHROMA_URL`. Collections are `dbine_drop_*`, the
//! database `dbine_drop_db`; each test removes them at the end, even when a
//! check fails, records before collections (a plain `DELETE` would leave
//! the lists behind). The tests run one at a time: another test's records
//! would take the ids the check looks at.
//!
//! ```sh
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 \
//!   cargo test -p dbine-driver-chroma --test drop -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, DdlParts, Driver, Error, QueryOutcome, Session, TableChange, TableSchema,
};
use futures::FutureExt;
use serde_json::Value;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

const DB: &str = "dbine_drop_db";

/// One test at a time (see the module's docs).
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn url() -> Option<String> {
    let url = std::env::var("DBINE_TEST_CHROMA_URL").ok();
    if url.is_none() {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
    }
    url
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_chroma::drivers().remove(0)
}

async fn connect(url: &str, database: Option<&str>) -> Result<Box<dyn Session>, Error> {
    let cfg = ConnectionConfig {
        driver: "chroma".into(),
        host: url.into(),
        ..Default::default()
    };
    driver().connect(&cfg, database).await
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.map(|_| out)
}

fn collection(name: &str) -> TableSchema {
    TableSchema {
        kind: "collection".into(),
        name: name.into(),
        ..Default::default()
    }
}

/// Makes `name` with records whose metadata holds lists of every type, and
/// one without a list.
async fn with_lists(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /collections
{{"name":"{name}"}}

POST /collections/{name}/add
{{"ids":["l1","l2","l3","l4"],
  "embeddings":[[0.1,0.2],[0.2,0.1],[0.3,0.3],[0.4,0.1]],
  "metadatas":[{{"tags":["a","b"],"n":1}},{{"flags":[true,false]}},{{"nums":[1,2],"fl":[1.5,2.5]}},{{"plain":"x"}}]}}"#
        ),
    )
    .await
    .expect("the collection with lists");
}

/// Makes `name` with four records that only have `n`, and checks that's
/// all they show: no key of a collection dropped before.
async fn only_their_own_keys(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /collections
{{"name":"{name}"}}

POST /collections/{name}/add
{{"ids":["o1","o2","o3","o4"],
  "embeddings":[[0.1,0.2],[0.2,0.1],[0.3,0.3],[0.4,0.1]],
  "metadatas":[{{"n":1}},{{"n":2}},{{"n":3}},{{"n":4}}]}}"#
        ),
    )
    .await
    .expect("the next collection");
    let out = run(
        s,
        &format!("POST /collections/{name}/get\n{{\"include\":[\"metadatas\"]}}"),
    )
    .await
    .unwrap();
    let r = &out.results[0];
    let columns: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        columns,
        ["id", "n"],
        "records of «{name}» show keys of a dropped collection: {:?}",
        r.rows
    );
    assert_eq!(r.rows.len(), 4);
}

fn rows(out: &QueryOutcome) -> Vec<serde_json::Map<String, Value>> {
    let Some(r) = out.results.first() else {
        return Vec::new();
    };
    r.rows
        .iter()
        .map(|row| {
            r.columns
                .iter()
                .map(|c| c.name.clone())
                .zip(row.iter().cloned())
                .collect()
        })
        .collect()
}

/// Drops the session's test collections, each one's records first.
async fn clean_collections(s: &mut Box<dyn Session>) -> Result<(), Error> {
    let names: Vec<String> = rows(&run(s, "GET /collections").await?)
        .iter()
        .filter_map(|r| r.get("name").and_then(Value::as_str).map(str::to_string))
        .filter(|n| n.starts_with("dbine_drop_"))
        .collect();
    for c in names {
        let ids: Vec<Value> = rows(
            &run(
                s,
                &format!("POST /collections/{c}/get\n{{\"limit\": 10000, \"include\": []}}"),
            )
            .await?,
        )
        .iter()
        .filter_map(|r| r.get("id").cloned())
        .collect();
        if !ids.is_empty() {
            run(
                s,
                &format!(
                    "POST /collections/{c}/delete\n{}",
                    serde_json::json!({ "ids": ids })
                ),
            )
            .await?;
        }
        run(s, &format!("DELETE /collections/{c}")).await?;
    }
    Ok(())
}

/// Removes what the tests make: the collections of the default database
/// and of [`DB`], then [`DB`].
async fn clean(url: &str) {
    let mut s = connect(url, None).await.expect("connect");
    clean_collections(&mut s).await.expect("clean up");
    if s.list_databases().await.unwrap().iter().any(|d| d == DB) {
        let mut in_db = connect(url, Some(DB))
            .await
            .expect("connect to the test database");
        clean_collections(&mut in_db)
            .await
            .expect("clean up the test database");
        run(&mut s, &format!("DELETE /databases/{DB}"))
            .await
            .expect("drop the test database");
    }
}

/// Runs `body` alone, cleaning up before and after it, whether it passed
/// or not.
async fn alone<F: Future<Output = ()>>(url: &str, body: F) {
    let _one = ONE_AT_A_TIME.lock().await;
    clean(url).await;
    let result = AssertUnwindSafe(body).catch_unwind().await;
    clean(url).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

async fn names(s: &mut Box<dyn Session>) -> Vec<String> {
    s.list_objects()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.name)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_trees_drop_leaves_no_lists_behind() {
    let Some(url) = url() else { return };
    let (gone, next) = ("dbine_drop_tree", "dbine_drop_tree_next");
    alone(&url, async {
        let mut s = connect(&url, None).await.expect("connect");
        with_lists(&mut s, gone).await;
        // The statement the tree's drop runs (the app's `drop_statement`).
        let drop = driver()
            .table_ddl(
                &collection(gone),
                DdlParts {
                    drop: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let out = run(&mut s, &drop).await.expect("the drop");
        assert!(!names(&mut s).await.contains(&gone.to_string()));
        only_their_own_keys(&mut s, next).await;
        // The three records with a list went first, and the run says so.
        assert!(
            out.messages.iter().any(|m| m.contains("3 registros")),
            "{:?}",
            out.messages
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn schema_syncs_drop_leaves_no_lists_behind() {
    let Some(url) = url() else { return };
    let (gone, next) = ("dbine_drop_sync", "dbine_drop_sync_next");
    alone(&url, async {
        let mut s = connect(&url, None).await.expect("connect");
        with_lists(&mut s, gone).await;
        let sync = driver()
            .sync_script(&[TableChange::Drop {
                table: collection(gone),
            }])
            .unwrap();
        for stmt in &sync.statements {
            run(&mut s, stmt).await.expect("the sync's drop");
        }
        assert!(!names(&mut s).await.contains(&gone.to_string()));
        only_their_own_keys(&mut s, next).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_dropped_database_leaves_no_lists_behind() {
    let Some(url) = url() else { return };
    let next = "dbine_drop_db_next";
    alone(&url, async {
        let mut s = connect(&url, None).await.expect("connect");
        s.create_database(DB).await.expect("the test database");
        {
            let mut in_db = connect(&url, Some(DB)).await.expect("connect to it");
            with_lists(&mut in_db, "dbine_drop_in_db").await;
            with_lists(&mut in_db, "dbine_drop_in_db_2").await;
        }
        s.drop_database(DB).await.expect("the database's drop");
        assert!(!s.list_databases().await.unwrap().contains(&DB.to_string()));
        only_their_own_keys(&mut s, next).await;
    })
    .await;
}
