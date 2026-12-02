//! Document indexes end to end against the stateful stand-in
//! (`mock_docs`): transfers in every mode, the sync by rows and "Clonar
//! tabla" through the app's own clone. Pinecone Local has no document
//! indexes; the requests' shapes are checked against the 2026-07 spec in
//! tests/spec.rs.

use crate::mock_docs::{self, docs_of};
use dbine_driver::transfer::{BatchSink, BatchSource, Cell, RowBatch, TransferColumn};
use dbine_driver::{
    Buckets, DeltaDepth, DeltaSpec, LoadSpec, ObjectRef, ReadSpec, Session, WriteMode, WriteSpec,
};
use dbine_driver_elasticsearch::json::J;
use std::sync::{Arc, Mutex};

const SCHEMA: &str = r#"{"fields":{"embedding":{"type":"dense_vector","dimension":3,"metric":"cosine"},"keywords":{"type":"sparse_vector"},"body":{"type":"string","full_text_search":{"language":"en"}}}}"#;

#[derive(Default)]
struct Collect {
    columns: Vec<TransferColumn>,
    rows: Vec<Vec<Cell>>,
}

impl BatchSink for Collect {
    fn begin(&mut self, columns: &[TransferColumn]) -> std::io::Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }
    fn batch(&mut self, batch: RowBatch) -> std::io::Result<()> {
        self.rows.extend(batch.rows);
        Ok(())
    }
}

struct Rows(Vec<Vec<Cell>>);

#[dbine_driver::async_trait]
impl BatchSource for Rows {
    async fn next(&mut self) -> Option<RowBatch> {
        if self.0.is_empty() {
            return None;
        }
        let n = self.0.len().min(2);
        Some(RowBatch {
            rows: self.0.drain(..n).collect(),
            bytes: 0,
        })
    }
}

fn index(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

fn cols(names: &[&str]) -> Vec<TransferColumn> {
    names
        .iter()
        .map(|n| TransferColumn {
            name: n.to_string(),
            type_name: match *n {
                "embedding" => "vector(3)".into(),
                "keywords" => "sparse_vector".into(),
                _ => "string".into(),
            },
            nullable: *n != "_id",
        })
        .collect()
}

async fn read(s: &mut Box<dyn Session>, name: &str, filter: Option<&str>) -> Collect {
    let sink = Arc::new(Mutex::new(Collect::default()));
    let spec = ReadSpec {
        table: index(name),
        columns: None,
        filter: filter.map(str::to_string),
    };
    s.read_batches(&spec, sink.clone()).await.expect("read");
    let c = std::mem::take(&mut *sink.lock().unwrap());
    c
}

fn doc(s: &str) -> J {
    J::parse(s).unwrap()
}

#[tokio::test]
async fn a_document_index_is_loaded_and_read_back() {
    let (m, store) = mock_docs::serve(&[("articles", SCHEMA)]).await;
    let mut s: Box<dyn Session> = Box::new(m.session(false, Some("en")).await);
    let rows = vec![
        vec![
            text("a"),
            text("[1, 0, 0]"),
            Cell::Json(r#"{"indices":[2],"values":[0.5]}"#.into()),
            text("hello"),
            Cell::Int(2020),
        ],
        vec![
            text("b"),
            text("[0,1,0]"),
            Cell::Null,
            text("bye"),
            Cell::Null,
        ],
        vec![
            Cell::Null,
            text("[0,0,1]"),
            Cell::Null,
            Cell::Null,
            Cell::Int(7),
        ],
    ];
    let spec = LoadSpec {
        table: index("articles"),
        columns: Vec::new(),
        table_lock: false,
        keep_identity: false,
        commit_rows: 0,
        commit_bytes: 0,
    };
    let n = s
        .bulk_load(
            &spec,
            &cols(&["_id", "embedding", "keywords", "body", "year"]),
            &mut Rows(rows),
            &|_| {},
        )
        .await
        .unwrap();
    assert_eq!(n, 3);
    let docs = docs_of(&store, "articles", "en");
    assert_eq!(docs.len(), 3);
    assert_eq!(
        docs["a"].compact(),
        r#"{"_id":"a","embedding":[1,0,0],"keywords":{"indices":[2],"values":[0.5]},"body":"hello","year":2020}"#
    );
    // Upserted with API 2026-07, in the tab's namespace.
    assert!(m
        .sent("POST", "/namespaces/en/documents/upsert")
        .iter()
        .all(|r| r.version == "2026-07"));

    let c = read(&mut s, "articles", None).await;
    let names: Vec<&str> = c.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["_id", "embedding", "keywords", "body", "year"]);
    assert_eq!(c.columns[1].type_name, "vector(3)");
    assert_eq!(c.columns[2].type_name, "sparse_vector");
    assert_eq!(c.rows.len(), 3);
    let a = c.rows.iter().find(|r| r[0] == text("a")).unwrap();
    assert_eq!(a[1], text("[1,0,0]"));
    assert_eq!(a[2], Cell::Json(r#"{"indices":[2],"values":[0.5]}"#.into()));
    assert_eq!(a[4], Cell::Int(2020));
    // A Pinecone filter reads the documents that pass it.
    let c = read(&mut s, "articles", Some(r#"{"body":{"$eq":"bye"}}"#)).await;
    assert_eq!(c.rows.len(), 1);
    assert_eq!(c.rows[0][0], text("b"));
}

#[tokio::test]
async fn every_write_mode_goes_by_the_documents_id() {
    let (m, store) = mock_docs::serve(&[("articles", SCHEMA)]).await;
    {
        let mut st = store.lock().unwrap();
        let ns = st
            .indexes
            .get_mut("articles")
            .unwrap()
            .1
            .entry("__default__".into())
            .or_default();
        ns.insert(
            "a".into(),
            doc(r#"{"_id":"a","embedding":[1,0,0],"body":"old","year":1}"#),
        );
        ns.insert(
            "b".into(),
            doc(r#"{"_id":"b","embedding":[0,1,0],"body":"keep"}"#),
        );
    }
    let mut s: Box<dyn Session> = Box::new(m.session(false, None).await);
    let write = |mode: WriteMode, key: &[&str]| WriteSpec {
        table: index("articles"),
        columns: vec!["_id".into(), "body".into(), "year".into()],
        key: key.iter().map(|k| k.to_string()).collect(),
        mode,
    };
    let c = cols(&["_id", "body", "year"]);
    // Insert refuses an id that exists.
    let e = s
        .write_rows(
            &write(WriteMode::Insert, &[]),
            &c,
            &mut Rows(vec![vec![text("a"), text("x"), Cell::Null]]),
            &|_| {},
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("ya existe"), "{e}");
    // Update changes what's given (a null removes the field), keeps the rest.
    let r = s
        .write_rows(
            &write(WriteMode::Update, &["_id"]),
            &c,
            &mut Rows(vec![
                vec![text("a"), text("new"), Cell::Null],
                vec![text("zz"), text("nobody"), Cell::Null],
            ]),
            &|_| {},
        )
        .await
        .unwrap();
    assert_eq!((r.updated, r.inserted), (1, 0));
    let docs = docs_of(&store, "articles", "__default__");
    assert_eq!(
        docs["a"].compact(),
        r#"{"_id":"a","embedding":[1,0,0],"body":"new"}"#
    );
    assert!(!docs.contains_key("zz"));
    // Upsert updates one and inserts the other.
    let r = s
        .write_rows(
            &write(WriteMode::Upsert, &["_id"]),
            &c,
            &mut Rows(vec![
                vec![text("b"), text("changed"), Cell::Int(3)],
                vec![text("c"), text("brand new"), Cell::Null],
            ]),
            &|_| {},
        )
        .await
        .unwrap();
    assert_eq!((r.updated, r.inserted), (1, 1));
    let docs = docs_of(&store, "articles", "__default__");
    assert_eq!(
        docs["b"].get("embedding").map(J::compact).as_deref(),
        Some("[0,1,0]")
    );
    assert_eq!(docs["b"].get("year").map(J::compact).as_deref(), Some("3"));
    assert_eq!(docs.len(), 3);
    // Replace empties the namespace and loads.
    let r = s
        .write_rows(
            &write(WriteMode::Replace, &[]),
            &c,
            &mut Rows(vec![vec![text("only"), text("one"), Cell::Null]]),
            &|_| {},
        )
        .await
        .unwrap();
    assert_eq!((r.deleted, r.inserted), (3, 1));
    let docs = docs_of(&store, "articles", "__default__");
    assert_eq!(docs.keys().collect::<Vec<_>>(), ["only"]);
    assert!(m
        .sent("POST", "/namespaces/__default__/documents/delete")
        .iter()
        .any(|r| r.body.contains("delete_all")));
    // The key is the _id.
    let e = s
        .write_rows(
            &write(WriteMode::Update, &["body"]),
            &c,
            &mut Rows(Vec::new()),
            &|_| {},
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("_id"), "{e}");
}

#[tokio::test]
async fn the_sync_by_rows_applies_only_what_changed() {
    let (m, store) = mock_docs::serve(&[("articles", SCHEMA)]).await;
    {
        let mut st = store.lock().unwrap();
        let ns = st
            .indexes
            .get_mut("articles")
            .unwrap()
            .1
            .entry("__default__".into())
            .or_default();
        for (id, body) in [("a", "same"), ("b", "old"), ("gone", "x")] {
            ns.insert(
                id.into(),
                doc(&format!(
                    r#"{{"_id":"{id}","embedding":[1,0,0],"body":"{body}"}}"#
                )),
            );
        }
    }
    let mut s: Box<dyn Session> = Box::new(m.session(false, None).await);
    let spec = DeltaSpec {
        table: index("articles"),
        key: vec!["_id".into()],
        columns: vec!["embedding".into(), "body".into()],
        buckets: Buckets::Hash { n: 4 },
        depth: DeltaDepth::Full,
        max_cores: 1,
    };
    let sums = s.delta_summary(&spec).await.unwrap();
    assert_eq!(sums.iter().map(|b| b.rows).sum::<u64>(), 3);
    let c = cols(&["_id", "embedding", "body"]);
    let r = s
        .delta_apply(
            &spec,
            &[],
            &c,
            &mut Rows(vec![
                vec![text("a"), text("[1,0,0]"), text("same")],
                vec![text("b"), text("[1,0,0]"), text("new")],
                vec![text("c"), text("[0,1,0]"), text("added")],
            ]),
            &|_| {},
        )
        .await
        .unwrap();
    assert_eq!((r.inserted, r.updated, r.deleted), (1, 1, 1));
    let docs = docs_of(&store, "articles", "__default__");
    assert_eq!(docs.keys().collect::<Vec<_>>(), ["a", "b", "c"]);
    assert_eq!(docs["b"].get("body").map(J::text).as_deref(), Some("new"));
}

#[tokio::test]
async fn clone_table_copies_a_document_index_whole() {
    use dbine_transfer::clone_table::{
        clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
    };
    let (m, store) = mock_docs::serve(&[("articles", SCHEMA)]).await;
    {
        let mut st = store.lock().unwrap();
        let ns = st
            .indexes
            .get_mut("articles")
            .unwrap()
            .1
            .entry("__default__".into())
            .or_default();
        for i in 0..5 {
            ns.insert(
                format!("d{i}"),
                doc(&format!(
                    r#"{{"_id":"d{i}","embedding":[{i},1,0],"body":"t{i}","year":{i}}}"#
                )),
            );
        }
    }
    let mut cfg = dbine_driver::ConnectionConfig {
        driver: "pinecone".into(),
        host: m.url.clone(),
        ..Default::default()
    };
    cfg.options.insert("api_key".into(), "test-key".into());
    let endpoints = Arc::new(ConfigEndpoints {
        driver: crate::drivers().remove(0),
        config: cfg,
        database: None,
    });
    let req = CloneRequest {
        source: index("articles"),
        new_name: "articles-copy".into(),
        options: CloneOptions::default(),
    };
    let report = clone_table(endpoints, req, &CloneControl::default(), |_| {})
        .await
        .expect("clone");
    assert_eq!(report.rows, 5);
    let copy = docs_of(&store, "articles-copy", "__default__");
    assert_eq!(copy.len(), 5);
    assert_eq!(
        copy["d3"].compact(),
        docs_of(&store, "articles", "__default__")["d3"].compact()
    );
    let st = store.lock().unwrap();
    let (d, _) = &st.indexes["articles-copy"];
    assert_eq!(
        d.at(&["schema", "fields", "embedding", "dimension"])
            .map(J::text)
            .as_deref(),
        Some("3")
    );
}
