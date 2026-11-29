//! "Clonar tabla" end to end against a real Chroma, through the app's own
//! clone (`dbine_transfer::clone_table`): the generic path every search
//! engine takes (its schema, `table_ddl`, a whole-collection read and the
//! bulk load), with no `clone_script` or `copy_native` of the driver's.
//! Reads `DBINE_TEST_CHROMA_URL`; its collections are `dbine_it_*` and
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
        driver: "chroma".into(),
        host: url.into(),
        ..Default::default()
    }
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_chroma::drivers().remove(0)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.expect(text);
    out
}

/// A cell holding JSON text, parsed, with object keys sorted (Chroma keeps
/// no order for them).
fn json_cell(v: &Value) -> Value {
    let parsed = serde_json::from_str::<Value>(v.as_str().unwrap_or("null")).unwrap();
    serde_json::from_str(&serde_json::to_string(&parsed).unwrap()).unwrap()
}

/// The collection's records (sorted by id, each by column name), its
/// configuration, metadata and the schema's key `key`.
async fn state(
    s: &mut Box<dyn Session>,
    name: &str,
    key: &str,
) -> (Vec<Vec<(String, Value)>>, Value, Value, Value) {
    let out = run(
        s,
        &format!("POST /collections/{name}/get\n{{\"include\":[\"documents\",\"metadatas\",\"embeddings\",\"uris\"]}}"),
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
                .collect();
            cells.sort_by(|a, b| a.0.cmp(&b.0));
            cells
        })
        .collect();
    rows.sort_by_key(|r| {
        r.iter()
            .find(|(c, _)| c == "id")
            .map(|(_, v)| v.to_string())
    });
    let info = run(s, &format!("GET /collections/{name}")).await;
    let i = &info.results[0];
    let cell = |c: &str| {
        let k = i.columns.iter().position(|x| x.name == c).unwrap();
        json_cell(&i.rows[0][k])
    };
    (
        rows,
        cell("configuration_json"),
        cell("metadata"),
        cell("schema")["keys"][key].clone(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn clone_table_copies_a_collection_whole() {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_it_clone", "dbine_it_clone_copia");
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
        // Inner product (no normalizing, so the embeddings come back exact),
        // its own HNSW, metadata, and a key without its index.
        run(
            &mut s,
            &format!(
                r##"POST /collections
{{"name":"{a}","metadata":{{"owner":"it","n":3}},
  "schema":{{"defaults":{{}},"keys":{{
    "body":{{"string":{{"string_inverted_index":{{"enabled":false,"config":{{}}}}}}}},
    "#embedding":{{"float_list":{{"vector_index":{{"enabled":true,"config":{{"space":"ip","hnsw":{{"max_neighbors":24,"ef_construction":150}}}}}}}}}}}}}}}}

POST /collections/{a}/add
{{"ids":["a","b","c"],
  "embeddings":[[0.1,0.2,0.3,0.4],[0.4,0.3,0.2,0.1],[1,0,0,0]],
  "documents":["uno","dos",null],
  "uris":["s3://a",null,null],
  "metadatas":[{{"title":"uno","price":3.5,"ok":true,"body":"texto largo"}},{{"title":"dos","n":2}},null]}}"##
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
        let (ra, ca, ma, ka) = state(&mut s, a, "body").await;
        let (rb, cb, mb, kb) = state(&mut s, b, "body").await;
        assert_eq!(rb, ra, "the same records");
        assert_eq!(cb, ca, "the same configuration");
        assert_eq!(mb, ma, "the same metadata");
        assert_eq!(kb, ka, "the same key index");
        assert_eq!(
            kb["string"]["string_inverted_index"]["enabled"],
            Value::Bool(false)
        );
    })
    .catch_unwind()
    .await;
    drop_both().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
