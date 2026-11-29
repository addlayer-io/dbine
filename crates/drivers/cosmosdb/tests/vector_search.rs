//! The vector search's queries (`Driver::vector_search`) against the
//! emulator (vnext-preview, diskANN), ignored by default and skipped
//! without its URL:
//!
//! ```sh
//! docker start dbine-test-cosmosdb
//! DBINE_TEST_COSMOSDB_URL=https://localhost:25213 \
//!   cargo test -p dbine-driver-cosmosdb --test vector_search -- --ignored --nocapture
//! ```
//!
//! Three items (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) in a container with a
//! cosine diskANN index; the search near `[1,0,0]` is checked for its order,
//! its score, a filter and the other distances. The database
//! `dbine_e2e_vsearch` is dropped first and at the end, also when a check
//! fails.

use dbine_driver::{
    ColumnDef, ColumnFilter, ConnectionConfig, DdlParts, Driver, FilterOp, IndexDef, ObjectRef,
    QueryOutcome, Session, TableSchema, VectorIndex, VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;

const EMULATOR_KEY: &str =
    "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==";
const DB: &str = "dbine_e2e_vsearch";

fn target() -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: "items".into(),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    if let Some(e) = out.error.take() {
        panic!("{text}: {e}");
    }
    out
}

/// The ids and scores of a search's result, in order (closest first); each
/// row's item is the whole document.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(String, f64)> {
    let script = d.vector_search(&target(), req).unwrap();
    eprintln!("{}", script.text);
    let out = run(s, &script.text).await;
    let r = &out.results[0];
    let at = |name: &str| {
        r.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or_else(|| panic!("no column {name}: {:?}", r.columns))
    };
    let (item, score) = (at("item"), at(&script.score_column));
    let got: Vec<(String, f64)> = r
        .rows
        .iter()
        .map(|row| {
            let doc: Value = serde_json::from_str(row[item].as_str().unwrap()).unwrap();
            assert!(doc["cat"].is_string() && doc["emb"].is_array(), "{doc}");
            (
                doc["id"].as_str().unwrap().to_string(),
                row[score].as_f64().unwrap(),
            )
        })
        .collect();
    for w in got.windows(2) {
        if script.higher_is_closer {
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    got
}

fn ids(got: &[(String, f64)]) -> Vec<&str> {
    got.iter().map(|r| r.0.as_str()).collect()
}

fn near(k: u32) -> VectorSearch {
    VectorSearch {
        column: "emb".into(),
        query: VectorQuery::Dense {
            values: vec![1.0, 0.0, 0.0],
        },
        k,
        metric: None,
        threshold: None,
        filters: vec![],
        keywords: None,
        fusion: None,
        alpha: None,
        column_type: None,
        index: None,
        columns: vec![],
        column_types: vec![],
        keywords_column: None,
        server_version: None,
    }
}

fn col(name: &str, t: &str) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: t.into(),
        nullable: true,
        ..Default::default()
    }
}

#[tokio::test]
#[ignore]
async fn cosmosdb_search() {
    let Ok(url) = std::env::var("DBINE_TEST_COSMOSDB_URL") else {
        eprintln!("DBINE_TEST_COSMOSDB_URL not set; skipping");
        return;
    };
    let key = std::env::var("DBINE_TEST_COSMOSDB_KEY").unwrap_or_else(|_| EMULATOR_KEY.into());
    let d: Arc<dyn Driver> = dbine_driver_cosmosdb::drivers().remove(0);
    let mut c = ConnectionConfig {
        driver: "cosmosdb".into(),
        host: url,
        trust_server_certificate: true,
        ..Default::default()
    };
    c.options.insert("account_key".into(), key);
    let mut admin = d.connect(&c, None).await.expect("connect");
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.unwrap();
    let body = async move {
        let mut s = d.connect(&c, Some(DB)).await.unwrap();
        let mut t = TableSchema {
            kind: "collection".into(),
            name: "items".into(),
            columns: vec![
                col("id", "string"),
                col("cat", "string"),
                col("emb", "vector(3)"),
            ],
            indexes: vec![IndexDef {
                name: "emb_vix".into(),
                columns: vec!["emb".into()],
                vector: Some(VectorIndex {
                    algorithm: Some("diskANN".into()),
                    metric: Some("cosine".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        t.options.insert("partition_key".into(), "/cat".into());
        let ddl = d
            .table_ddl(
                &t,
                DdlParts {
                    drop: false,
                    if_exists: true,
                    create: true,
                    indexes: true,
                    foreign_keys: false,
                },
            )
            .unwrap();
        run(&mut s, &ddl).await;
        run(
            &mut s,
            "INSERT INTO items {\"id\": \"1\", \"cat\": \"a\", \"emb\": [1, 0, 0]};\nINSERT INTO items {\"id\": \"2\", \"cat\": \"b\", \"emb\": [0, 1, 0]};\nINSERT INTO items {\"id\": \"3\", \"cat\": \"a\", \"emb\": [0.9, 0.1, 0]}",
        )
        .await;
        let got = found(&mut s, &*d, &near(2)).await;
        assert_eq!(ids(&got), ["1", "3"]);
        assert!((got[0].1 - 1.0).abs() < 1e-6, "{got:?}");
        let mut r = near(3);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, &r).await), ["2"]);
        for (m, best) in [("l2", 0.0), ("ip", 1.0)] {
            let mut r = near(3);
            r.metric = Some(m.into());
            let got = found(&mut s, &*d, &r).await;
            assert_eq!(ids(&got), ["1", "3", "2"], "{m}");
            assert!((got[0].1 - best).abs() < 1e-6, "{m}: {got:?}");
        }
    };
    // In its own task, so the database is dropped also when a check fails.
    let res = tokio::spawn(body).await;
    let _ = admin.drop_database(DB).await;
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}
