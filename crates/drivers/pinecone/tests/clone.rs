//! "Clonar tabla" end to end against Pinecone Local, through the app's own
//! clone (`dbine_transfer::clone_table`): the generic path of the search
//! engines (its schema, `table_ddl`, a whole-record read and the bulk
//! load), with no `clone_script` or `copy_native` of the driver's. Reads
//! `DBINE_TEST_PINECONE_URL`; its indexes are `dbine-it-clone*` and deleted
//! at the end, even when a check fails.

use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use dbine_transfer::clone_table::{
    clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
};
use futures::FutureExt;
use serde_json::Value;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "pinecone".into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("api_key".into(), "test-key".into());
    c
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_pinecone::drivers().remove(0)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.expect(text);
    out
}

fn index(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

/// The index's records (each row's cells by column name, sorted) and its
/// description without its name and host.
async fn state(s: &mut Box<dyn Session>, name: &str) -> (Vec<Vec<(String, Value)>>, Value) {
    let browse = s.browse_query(&index(name), 1000);
    let out = run(s, &browse).await;
    let r = &out.results[0];
    let mut rows: Vec<Vec<(String, Value)>> = r
        .rows
        .iter()
        .map(|row| {
            let mut cells: Vec<(String, Value)> = r
                .columns
                .iter()
                .map(|c| c.name.clone())
                .zip(row.iter().cloned())
                .collect();
            cells.sort_by(|a, b| a.0.cmp(&b.0));
            cells
        })
        .collect();
    rows.sort_by_key(|r| format!("{r:?}"));
    let out = run(s, &format!("GET /indexes/{name}")).await;
    let i = &out.results[0];
    let mut desc = serde_json::Map::new();
    for (c, v) in i.columns.iter().zip(&i.rows[0]) {
        if c.name != "name" && c.name != "host" {
            desc.insert(c.name.clone(), v.clone());
        }
    }
    (rows, Value::Object(desc))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn clone_table_copies_an_index_whole() {
    let Ok(url) = std::env::var("DBINE_TEST_PINECONE_URL") else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine-it-clone", "dbine-it-clone-copia");
    let drop_both = || async {
        if let Ok(mut s) = driver().connect(&cfg(&url), None).await {
            for n in [a, b] {
                let mut out = QueryOutcome::default();
                let _ = s
                    .execute(&format!("DELETE /indexes/{n}"), 10, &mut out)
                    .await;
            }
        }
    };
    drop_both().await;
    let result = AssertUnwindSafe(async {
        let mut s = driver().connect(&cfg(&url), Some("en")).await.unwrap();
        run(
            &mut s,
            &format!(
                r#"POST /indexes
{{"name":"{a}","dimension":4,"metric":"euclidean","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}},"deletion_protection":"disabled"}}

POST /indexes/{a}/vectors/upsert
{{"vectors":[
  {{"id":"uno","values":[0.1,0.2,0.3,0.4],"metadata":{{"title":"uno","tags":["x"],"price":3.5}}}},
  {{"id":"dos","values":[0.4,0.3,0.2,0.1],"metadata":{{"title":"dos","ok":true}}}},
  {{"id":"tres","values":[1,1,1,1]}}
]}}"#
            ),
        )
        .await;
        // The clone runs in the tab's namespace.
        let endpoints = Arc::new(ConfigEndpoints {
            driver: driver(),
            config: cfg(&url),
            database: Some("en".into()),
        });
        let req = CloneRequest {
            source: index(a),
            new_name: b.into(),
            options: CloneOptions::default(),
        };
        let report = clone_table(endpoints, req, &CloneControl::default(), |_| {})
            .await
            .expect("the clone");
        assert_eq!(report.rows, 3);
        let (ra, da) = state(&mut s, a).await;
        let (rb, db) = state(&mut s, b).await;
        assert_eq!(rb, ra, "the same records");
        assert_eq!(db, da, "the same settings");
    })
    .catch_unwind()
    .await;
    drop_both().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
