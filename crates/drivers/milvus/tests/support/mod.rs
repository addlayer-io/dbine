//! What the live tests share: the connection, the console and a collection
//! with every kind of field.
#![allow(dead_code)]

use dbine_driver::{ConnectionConfig, Error, ObjectRef, QueryOutcome, Session};
use futures::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;

/// The server's URL, or `None` (the test then skips).
pub fn url() -> Option<String> {
    let u = std::env::var("DBINE_TEST_MILVUS_URL").ok();
    if u.is_none() {
        eprintln!("DBINE_TEST_MILVUS_URL not set; skipping");
    }
    u
}

pub fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "milvus".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    }
}

pub async fn connect(c: &ConnectionConfig, db: Option<&str>) -> Result<Box<dyn Session>, Error> {
    dbine_driver_milvus::drivers()[0].connect(c, db).await
}

pub async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.map(|_| out)
}

pub fn names(out: &QueryOutcome, i: usize) -> Vec<String> {
    out.results[i]
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

/// A cell of result `i`, row `row`, column `col`.
pub fn cell(out: &QueryOutcome, i: usize, row: usize, col: &str) -> serde_json::Value {
    let r = &out.results[i];
    let at = r
        .columns
        .iter()
        .position(|c| c.name == col)
        .unwrap_or_else(|| panic!("no column {col}: {:?}", names(out, i)));
    r.rows[row][at].clone()
}

pub fn object(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

/// The fields of the test collections: every scalar kind, every vector kind.
pub const FIELDS: &str = r#"[
  {"fieldName":"id","dataType":"Int64","isPrimary":true},
  {"fieldName":"title","dataType":"VarChar","elementTypeParams":{"max_length":200}},
  {"fieldName":"price","dataType":"Float","nullable":true},
  {"fieldName":"n","dataType":"Int32","defaultValue":7},
  {"fieldName":"ok","dataType":"Bool"},
  {"fieldName":"meta","dataType":"JSON"},
  {"fieldName":"tags","dataType":"Array","elementDataType":"VarChar","elementTypeParams":{"max_capacity":8,"max_length":32}},
  {"fieldName":"emb","dataType":"FloatVector","elementTypeParams":{"dim":4}},
  {"fieldName":"half","dataType":"Float16Vector","elementTypeParams":{"dim":3}},
  {"fieldName":"bin","dataType":"BinaryVector","elementTypeParams":{"dim":16}},
  {"fieldName":"sp","dataType":"SparseFloatVector"},
  {"fieldName":"i8","dataType":"Int8Vector","elementTypeParams":{"dim":4}}
]"#;

pub const INDEXES: &str = r#"[
  {"fieldName":"emb","indexName":"emb_idx","metricType":"COSINE","indexType":"HNSW","params":{"M":16,"efConstruction":200}},
  {"fieldName":"half","indexName":"half","metricType":"L2","indexType":"FLAT"},
  {"fieldName":"bin","indexName":"bin","metricType":"HAMMING","indexType":"BIN_FLAT"},
  {"fieldName":"sp","indexName":"sp","metricType":"IP","indexType":"SPARSE_INVERTED_INDEX"},
  {"fieldName":"i8","indexName":"i8","metricType":"L2","indexType":"HNSW","params":{"M":8,"efConstruction":64}},
  {"fieldName":"title","indexName":"title_idx","indexType":"INVERTED"}
]"#;

pub const ROWS: &str = r#"[
  {"id":1,"title":"uno","price":3.5,"ok":true,"meta":{"k":1},"tags":["x","y"],"emb":[0.1,0.2,0.3,0.4],"half":[0.5,0.25,1],"bin":[255,0],"sp":{"1":0.5,"7":0.25},"i8":[1,-2,3,127],"extra":"dyn"},
  {"id":2,"title":"dos","price":null,"n":9,"ok":false,"meta":[1,2],"tags":[],"emb":[0.4,0.3,0.2,0.1],"half":[0,0,0],"bin":[1,2],"sp":{"3":1.5},"i8":[0,0,0,1]},
  {"id":9007199254740993,"title":"tres","price":7,"ok":true,"meta":{},"tags":["z"],"emb":[0.2,0.2,0.2,0.2],"half":[1,1,1],"bin":[0,128],"sp":{"0":1},"i8":[5,5,5,5],"extra":"más"}
]"#;

/// Makes `name` (dynamic field on) with every field, its indexes (so it's
/// loaded) and three entities.
pub async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /v2/vectordb/collections/create
{{"collectionName":"{name}","schema":{{"autoID":false,"enableDynamicField":true,"fields":{FIELDS}}},"indexParams":{INDEXES}}}

POST /v2/vectordb/entities/insert
{{"collectionName":"{name}","data":{ROWS}}}"#
        ),
    )
    .await
    .expect("seed");
}

/// Drops the collections and the alias (whatever exists of them).
pub async fn drop_all(url: &str, db: Option<&str>, collections: &[&str], aliases: &[&str]) {
    if let Ok(mut s) = connect(&cfg(url, false), db).await {
        for a in aliases {
            let _ = run(
                &mut s,
                &format!("POST /v2/vectordb/aliases/drop\n{{\"aliasName\":\"{a}\"}}"),
            )
            .await;
        }
        for c in collections {
            let _ = run(
                &mut s,
                &format!("POST /v2/vectordb/collections/drop\n{{\"collectionName\":\"{c}\"}}"),
            )
            .await;
        }
    }
}

/// Runs `test`, then `cleanup` even when a check failed, then fails as the
/// test did.
pub async fn guarded<F, C>(test: F, cleanup: C)
where
    F: Future<Output = ()>,
    C: Future<Output = ()>,
{
    let result = AssertUnwindSafe(test).catch_unwind().await;
    cleanup.await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
