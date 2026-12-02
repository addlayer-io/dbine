//! "Clonar tabla" end to end against a real Milvus, through the app's own
//! clone (`dbine_transfer::clone_table`): the generic path every search
//! engine takes (its schema, `table_ddl`, a whole read and the bulk load).
//! Reads `DBINE_TEST_MILVUS_URL`; its collections are `dbine_it_*` and
//! dropped at the end, even when a check fails.

mod support;

use dbine_driver::{Driver, ObjectRef, Session};
use dbine_transfer::clone_table::{
    clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
};
use serde_json::Value;
use std::sync::Arc;
use support::*;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_milvus::drivers().remove(0)
}

/// The collection's entities (sorted) and its definition with the name
/// left out.
async fn state(s: &mut Box<dyn Session>, name: &str) -> (Vec<Vec<(String, Value)>>, String) {
    let browse = s.browse_query(&object("collection", name), 1000);
    let out = run(s, &browse).await.expect("browse");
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
                .filter(|(_, v)| !v.is_null())
                .collect();
            cells.sort_by(|a, b| a.0.cmp(&b.0));
            cells
        })
        .collect();
    rows.sort_by_key(|r| format!("{r:?}"));
    let def = s
        .definition(&object("collection", name))
        .await
        .unwrap()
        .unwrap()
        .replace(&format!("\"{name}\""), "\"X\"");
    (rows, def)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn clone_table_copies_a_collection_whole() {
    let Some(url) = url() else { return };
    let (a, b) = ("dbine_it_clone", "dbine_it_clone_copia");
    drop_all(&url, None, &[a, b], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed(&mut s, a).await;
        let endpoints = Arc::new(ConfigEndpoints {
            driver: driver(),
            config: cfg(&url, false),
            database: None,
        });
        let req = CloneRequest {
            source: ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: a.into(),
            },
            new_name: b.into(),
            options: CloneOptions::default(),
        };
        let report = clone_table(endpoints, req, &CloneControl::default(), |_| {})
            .await
            .expect("the clone");
        assert_eq!(report.rows, 3);
        let (ea, da) = state(&mut s, a).await;
        let (eb, db) = state(&mut s, b).await;
        assert_eq!(eb, ea, "the same entities, vectors and dynamic keys");
        assert_eq!(db, da, "the same schema, indexes and settings");
    };
    guarded(test, drop_all(&url, None, &[a, b], &[])).await;
}

/// An autoID collection: the copy keeps the source's keys (the load allows
/// them, then leaves the copy as the source is).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn clone_table_keeps_the_keys_of_an_autoid_collection() {
    let Some(url) = url() else { return };
    let (a, b) = ("dbine_it_clone_auto", "dbine_it_clone_auto_copia");
    drop_all(&url, None, &[a, b], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        run(
            &mut s,
            &format!(
                r#"POST /v2/vectordb/collections/create
{{"collectionName":"{a}","schema":{{"autoID":true,"fields":[{{"fieldName":"id","dataType":"Int64","isPrimary":true}},{{"fieldName":"t","dataType":"VarChar","elementTypeParams":{{"max_length":10}}}},{{"fieldName":"v","dataType":"FloatVector","elementTypeParams":{{"dim":2}}}}]}},"indexParams":[{{"fieldName":"v","indexName":"v","metricType":"L2","indexType":"AUTOINDEX"}}]}}

POST /v2/vectordb/entities/insert
{{"collectionName":"{a}","data":[{{"t":"uno","v":[1,0]}},{{"t":"dos","v":[0,1]}},{{"t":"tres","v":[1,1]}}]}}"#
            ),
        )
        .await
        .expect("the source");
        let endpoints = Arc::new(ConfigEndpoints {
            driver: driver(),
            config: cfg(&url, false),
            database: None,
        });
        let req = CloneRequest {
            source: ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: a.into(),
            },
            new_name: b.into(),
            options: CloneOptions::default(),
        };
        let report = clone_table(endpoints, req, &CloneControl::default(), |_| {})
            .await
            .expect("the clone");
        assert_eq!(report.rows, 3);
        let (ea, da) = state(&mut s, a).await;
        let (eb, db) = state(&mut s, b).await;
        assert_eq!(eb, ea, "the same keys and fields");
        assert_eq!(db, da, "the same schema, autoID and settings");
    };
    guarded(test, drop_all(&url, None, &[a, b], &[])).await;
}
