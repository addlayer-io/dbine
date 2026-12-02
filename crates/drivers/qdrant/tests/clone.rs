//! "Clonar tabla" end to end against a real Qdrant, through the app's own
//! clone (`dbine_transfer::clone_table`): the generic path every search
//! engine takes (its schema, `table_ddl`, a whole-document read and the
//! bulk load), with no `clone_script` or `copy_native` of the driver's.
//! Reads `DBINE_TEST_QDRANT_URL`; its collections are `dbine_p2_*` and
//! dropped at the end, even when a check fails.

use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use dbine_transfer::clone_table::{
    clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
};
use futures::FutureExt;
use serde_json::Value;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

fn cfg(url: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: "qdrant".into(),
        host: url.into(),
        ..Default::default()
    }
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_qdrant::drivers().remove(0)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.expect(text);
    out
}

/// The collection's points (sorted by id) and its config.
async fn state(s: &mut Box<dyn Session>, name: &str) -> (Vec<Vec<Value>>, Value, Value) {
    let out = run(
        s,
        &format!("POST /collections/{name}/points/scroll\n{{\"limit\":1000,\"with_payload\":true,\"with_vector\":true}}"),
    )
    .await;
    let r = &out.results[0];
    let mut rows: Vec<Vec<Value>> = r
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
            cells.into_iter().map(|(_, v)| v).collect()
        })
        .collect();
    rows.sort_by_key(|r| r.iter().map(Value::to_string).collect::<Vec<_>>().join("|"));
    let info = run(s, &format!("GET /collections/{name}")).await;
    let i = &info.results[0];
    let cell = |c: &str| {
        let k = i.columns.iter().position(|x| x.name == c).unwrap();
        serde_json::from_str::<Value>(i.rows[0][k].as_str().unwrap()).unwrap()
    };
    let mut schema = cell("payload_schema");
    for (_, v) in schema.as_object_mut().unwrap().iter_mut() {
        v.as_object_mut().unwrap().remove("points");
    }
    (rows, cell("config"), schema)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn clone_table_copies_a_collection_whole() {
    let Ok(url) = std::env::var("DBINE_TEST_QDRANT_URL") else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_p2_clone", "dbine_p2_clone_copia");
    let drop_both = || async {
        if let Ok(mut s) = driver().connect(&cfg(&url), None).await {
            for n in [a, b] {
                let mut out = QueryOutcome::default();
                let _ = s
                    .execute(&format!("DELETE /collections/{n}"), 10, &mut out)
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
                r#"PUT /collections/{a}
{{"vectors":{{"text":{{"size":4,"distance":"Cosine","hnsw_config":{{"m":24}}}},"image":{{"size":3,"distance":"Dot","datatype":"uint8"}}}},"sparse_vectors":{{"bm25":{{"modifier":"idf"}}}},"on_disk_payload":false}}

PUT /collections/{a}/index?wait=true
{{"field_name":"title","field_schema":"keyword"}}

PUT /collections/{a}/index?wait=true
{{"field_name":"body","field_schema":{{"type":"text","tokenizer":"word","lowercase":true}}}}

PUT /collections/{a}/points?wait=true
{{"points":[
  {{"id":1,"vector":{{"text":[0.1,0.2,0.3,0.4],"image":[1,0,0],"bm25":{{"indices":[3,7],"values":[0.5,0.2]}}}},"payload":{{"title":"uno","tags":["x"],"price":3.5,"nada":null}}}},
  {{"id":2,"vector":{{"text":[0.4,0.3,0.2,0.1]}},"payload":{{"title":"dos","meta":{{"a":{{"b":1}}}}}}}},
  {{"id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","vector":{{}},"payload":{{"body":"hola mundo"}}}}
]}}"#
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
        let (pa, ca, sa) = state(&mut s, a).await;
        let (pb, cb, sb) = state(&mut s, b).await;
        assert_eq!(pb, pa, "the same points");
        assert_eq!(cb, ca, "the same config");
        assert_eq!(sb, sa, "the same payload indexes");
    })
    .catch_unwind()
    .await;
    drop_both().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
