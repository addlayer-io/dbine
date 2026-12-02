//! The designer's DDL and the schema sync against a real HelixDB. Reads
//! `DBINE_TEST_HELIXDB_URL` (see `integration.rs`).

mod common;

use common::*;
use dbine_driver::{DdlParts, IndexDef, TableChange, VectorIndex};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

const DOC: &str = "dbine_it_schema_doc";

fn spec(metric: &str) -> String {
    format!(
        r#"{{"node_vector":{{"label":"{DOC}","property":"emb","dimension":2,"metric":"{metric}"}}}}"#
    )
}

fn eq_spec(unique: bool) -> String {
    format!(r#"{{"node_equality":{{"label":"{DOC}","property":"code","unique":{unique}}}}}"#)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_designer_creates_indexes_and_the_sync_changes_them() {
    let Some(url) = url() else { return };
    let all = [
        spec("cosine"),
        spec("euclidean"),
        eq_spec(true),
        eq_spec(false),
    ];
    let all_ref: Vec<&str> = all.iter().map(String::as_str).collect();
    clean(&url, &[DOC], &[], &all_ref).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false)).await.expect("connect");
        let driver = &dbine_driver_helixdb::drivers()[0];
        // A node to sample, so the label's properties are seen.
        run(
            &mut s,
            &write(
                "n",
                &format!(r#"{{"add_n":{{"label":"{DOC}","properties":[["code",{{"value":{{"string":"a"}}}}],["emb",{{"value":{{"f32_array":[1,0]}}}}]]}}}}"#),
            ),
        )
        .await
        .expect("seed");

        // The designer's table: a vector with a cosine index, a unique code.
        let mut table = dbine_driver::TableSchema {
            kind: "label".into(),
            name: DOC.into(),
            columns: vec![
                dbine_driver::ColumnDef {
                    name: "code".into(),
                    data_type: "string".into(),
                    ..Default::default()
                },
                dbine_driver::ColumnDef {
                    name: "emb".into(),
                    data_type: "vector(2)".into(),
                    ..Default::default()
                },
            ],
            indexes: vec![
                IndexDef {
                    name: "emb".into(),
                    columns: vec!["emb".into()],
                    vector: Some(VectorIndex {
                        algorithm: Some("hnsw".into()),
                        metric: Some("cosine".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                IndexDef {
                    name: "code".into(),
                    columns: vec!["code".into()],
                    unique: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let ddl = driver
            .table_ddl(
                &table,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        run(&mut s, &ddl).await.expect("create indexes");
        let target = object("label", DOC);
        eventually("both indexes", || async {
            let mut s = connect(&cfg(&url, false)).await.unwrap();
            let t = s.database_schema().await.unwrap();
            t.iter().any(|t| {
                t.name == DOC
                    && t.indexes.iter().any(|i| {
                        i.vector.as_ref().and_then(|v| v.metric.as_deref()) == Some("cosine")
                    })
                    && t.indexes.iter().any(|i| i.columns == ["code"] && i.unique)
            })
        })
        .await;

        // What the server has reads back as what was designed.
        let read = s
            .database_schema()
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.name == DOC)
            .unwrap();
        let none = driver
            .sync_script(&[TableChange::Alter {
                old: read.clone(),
                new: table.clone(),
            }])
            .unwrap();
        assert!(none.statements.is_empty(), "{:?}", none.statements);

        // Sync: Euclidean instead of cosine, code no longer unique.
        table.indexes[0].vector.as_mut().unwrap().metric = Some("l2".into());
        table.indexes[1].unique = false;
        let sync = driver
            .sync_script(&[TableChange::Alter {
                old: read,
                new: table,
            }])
            .unwrap();
        assert_eq!(sync.statements.len(), 3, "{:?}", sync.statements);
        for st in &sync.statements {
            run(&mut s, st).await.expect("sync statement");
        }
        eventually("the changed indexes", || async {
            let mut s = connect(&cfg(&url, false)).await.unwrap();
            let t = s.database_schema().await.unwrap();
            t.iter().any(|t| {
                t.name == DOC
                    && t.indexes.iter().any(|i| {
                        i.vector.as_ref().and_then(|v| v.metric.as_deref()) == Some("l2")
                    })
                    && t.indexes.iter().any(|i| i.columns == ["code"] && !i.unique)
            })
        })
        .await;
        // A script of comments only runs as nothing.
        let out = run(&mut s, "// nada").await.unwrap();
        assert!(out.results.is_empty());
        let _ = target;
    })
    .catch_unwind()
    .await;
    clean(&url, &[DOC], &[], &all_ref).await;
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}
