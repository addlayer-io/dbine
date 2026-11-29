//! "Clonar tabla" end to end against a real Weaviate, through the app's own
//! clone (`dbine_transfer::clone_table`): the generic path every search
//! engine takes (its schema, `table_ddl`, a whole-object read and the bulk
//! load), with no `clone_script` or `copy_native` of the driver's. Reads
//! `DBINE_TEST_WEAVIATE_URL`; its collections are `DbineItClone*` and dropped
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

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.expect(text);
    out
}

/// The collection's objects (sorted by id, without their times) and its
/// definition without its name.
async fn state(s: &mut Box<dyn Session>, name: &str) -> (Vec<Vec<(String, Value)>>, String) {
    let out = run(
        s,
        &format!("GET /v1/objects?class={name}&limit=1000&include=vector"),
    )
    .await;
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
                .filter(|(c, _)| !c.starts_with("_additional."))
                .collect();
            cells.sort_by(|a, b| a.0.cmp(&b.0));
            cells
        })
        .collect();
    rows.sort_by_key(|r| format!("{:?}", r));
    let def = s
        .definition(&ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: name.into(),
        })
        .await
        .unwrap()
        .unwrap()
        .replace(&format!("\"{name}\""), "\"X\"");
    (rows, def)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn clone_table_copies_a_collection_whole() {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let (a, b) = ("DbineItClone", "DbineItCloneCopia");
    let drop_both = || async {
        if let Ok(mut s) = driver().connect(&cfg(&url), None).await {
            for n in [a, b] {
                let mut out = QueryOutcome::default();
                let _ = s
                    .execute(&format!("DELETE /v1/schema/{n}"), 10, &mut out)
                    .await;
            }
        }
    };
    drop_both().await;
    let result = AssertUnwindSafe(async {
        let mut s = driver().connect(&cfg(&url), None).await.unwrap();
        run(
            &mut s,
            &format!(
                r#"POST /v1/schema
{{"class":"{a}","description":"para clonar","properties":[
  {{"name":"title","dataType":["text"],"tokenization":"field"}},
  {{"name":"n","dataType":["int"],"indexRangeFilters":true}},
  {{"name":"when","dataType":["date"]}},
  {{"name":"blob","dataType":["blob"]}},
  {{"name":"meta","dataType":["object"],"nestedProperties":[{{"name":"a","dataType":["text"]}}]}}],
 "invertedIndexConfig":{{"indexNullState":true}},
 "vectorConfig":{{
  "text":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw","vectorIndexConfig":{{"distance":"cosine","maxConnections":24}}}},
  "image":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"flat","vectorIndexConfig":{{"distance":"dot"}}}}}}}}

POST /v1/batch/objects
{{"objects":[
 {{"class":"{a}","id":"00000000-0000-0000-0000-000000000001","properties":{{"title":"uno","n":1,"when":"2024-01-31T10:00:00Z","blob":"aGVsbG8=","meta":{{"a":"x"}}}},"vectors":{{"text":[0.1,0.2,0.3,0.4],"image":[1,0,0]}}}},
 {{"class":"{a}","id":"00000000-0000-0000-0000-000000000002","properties":{{"title":"dos"}},"vectors":{{"text":[0.4,0.3,0.2,0.1]}}}},
 {{"class":"{a}","id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","properties":{{"n":3}}}}]}}"#
            ),
        )
        .await;
        let endpoints = Arc::new(ConfigEndpoints {
            driver: driver(),
            config: cfg(&url),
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
        let (oa, da) = state(&mut s, a).await;
        let (ob, db) = state(&mut s, b).await;
        assert_eq!(ob, oa, "the same objects");
        assert_eq!(db, da, "the same definition");
    })
    .catch_unwind()
    .await;
    drop_both().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
