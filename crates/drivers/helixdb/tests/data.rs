//! Editing, transfers and compares against a real HelixDB. Reads
//! `DBINE_TEST_HELIXDB_URL` (see `integration.rs`).

mod common;

use common::*;
use dbine_driver::{ColumnInfo, ResultColumn, RowChange, Session, VectorElement, VectorMeta};
use futures::FutureExt;
use serde_json::{json, Value};
use std::panic::AssertUnwindSafe;

fn types(cols: &[ColumnInfo]) -> Vec<ResultColumn> {
    cols.iter()
        .map(|c| ResultColumn {
            name: c.name.clone(),
            type_name: c.data_type.clone(),
            vector: c
                .data_type
                .strip_prefix("vector(")
                .and_then(|d| d.strip_suffix(')'))
                .and_then(|d| d.parse().ok())
                .map(|d| VectorMeta::dense(Some(d), VectorElement::F32)),
        })
        .collect()
}

/// The rows of a label's browse, by column name.
async fn rows_of(s: &mut Box<dyn Session>, kind: &str, label: &str) -> Vec<Vec<(String, Value)>> {
    let browse = s.browse_query(&object(kind, label), 1000);
    let out = run(s, &browse).await.expect("browse");
    let cols = names(&out, 0);
    out.results[0]
        .rows
        .iter()
        .map(|r| cols.iter().cloned().zip(r.iter().cloned()).collect())
        .collect()
}

fn get<'a>(row: &'a [(String, Value)], col: &str) -> &'a Value {
    row.iter()
        .find(|(c, _)| c == col)
        .map(|(_, v)| v)
        .unwrap_or(&Value::Null)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_grid_inserts_updates_and_deletes() {
    let Some(url) = url() else { return };
    let (doc, link) = ("dbine_it_edit_doc", "dbine_it_edit_link");
    let spec = format!(
        r#"{{"node_vector":{{"label":"{doc}","property":"emb","dimension":2,"metric":"euclidean"}}}}"#
    );
    clean(&url, &[doc], &[link], &[&spec]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false)).await.expect("connect");
        run(&mut s, &create_index(&spec)).await.expect("index");
        let driver = &dbine_driver_helixdb::drivers()[0];
        let target = object("label", doc);

        // Insert two nodes through the typed script, the vector included.
        let cols = vec![
            ResultColumn::new("$id", "id"),
            ResultColumn::new("title", "string"),
            ResultColumn::new("n", "integer"),
            ResultColumn {
                name: "emb".into(),
                type_name: "vector(2)".into(),
                vector: Some(VectorMeta::dense(Some(2), VectorElement::F32)),
            },
        ];
        let script = driver
            .insert_script_typed(
                &target,
                &cols,
                &[
                    vec![json!(null), json!("[1, 2]"), json!(1), json!("[0.5,0.25]")],
                    vec![json!(null), json!("dos"), json!(2), json!([1.5, -2])],
                ],
            )
            .unwrap();
        run(&mut s, &script).await.expect("insert");
        eventually("the vector index", || async {
            let mut s = connect(&cfg(&url, false)).await.unwrap();
            s.columns(&target)
                .await
                .unwrap()
                .iter()
                .any(|c| c.name == "emb" && c.data_type == "vector(2)")
        })
        .await;
        let rows = rows_of(&mut s, "label", doc).await;
        assert_eq!(rows.len(), 2);
        let first = rows.iter().find(|r| get(r, "n") == &json!(1)).unwrap();
        // A text column keeps JSON-looking text as text.
        assert_eq!(get(first, "title"), &json!("[1, 2]"));
        assert_eq!(get(first, "emb"), &json!("[0.5,0.25]"));
        let id_a = get(first, "$id").clone();
        let id_b = get(
            rows.iter().find(|r| get(r, "n") == &json!(2)).unwrap(),
            "$id",
        )
        .clone();

        // An edge between them.
        let script = driver
            .insert_script(
                &object("edge", link),
                &["$from".into(), "$to".into(), "w".into()],
                &[vec![id_a.clone(), id_b.clone(), json!(0.75)]],
            )
            .unwrap();
        run(&mut s, &script).await.expect("insert edge");
        let edges = rows_of(&mut s, "edge", link).await;
        assert_eq!(edges.len(), 1);
        assert_eq!(get(&edges[0], "$from"), &id_a);
        assert_eq!(get(&edges[0], "$to"), &id_b);

        // Update: a property set, one removed, the vector changed.
        let cols_now = s.columns(&target).await.unwrap();
        let script = driver
            .update_script_typed(
                &target,
                &[RowChange {
                    key: vec![("$id".into(), id_a.clone())],
                    set: vec![
                        ("title".into(), json!("uno")),
                        ("n".into(), json!(null)),
                        ("emb".into(), json!("[0.1,0.2]")),
                    ],
                    row: vec![],
                    ..Default::default()
                }],
                &types(&cols_now),
            )
            .unwrap();
        run(&mut s, &script).await.expect("update");
        let rows = rows_of(&mut s, "label", doc).await;
        let a = rows.iter().find(|r| get(r, "$id") == &id_a).unwrap();
        assert_eq!(get(a, "title"), &json!("uno"));
        assert_eq!(get(a, "n"), &Value::Null);
        assert_eq!(get(a, "emb"), &json!("[0.1,0.2]"));
        let e = driver
            .update_script(
                &object("edge", link),
                &[RowChange {
                    key: vec![("$id".into(), get(&edges[0], "$id").clone())],
                    set: vec![("$to".into(), id_a.clone())],
                    row: vec![],
                    ..Default::default()
                }],
            )
            .unwrap_err();
        assert!(e.to_string().contains("arista"), "{e}");

        // Delete the edge, then a node.
        let script = driver
            .delete_script(
                &object("edge", link),
                &[vec![("$id".into(), get(&edges[0], "$id").clone())]],
            )
            .unwrap();
        run(&mut s, &script).await.expect("delete edge");
        assert!(rows_of(&mut s, "edge", link).await.is_empty());
        let script = driver
            .delete_script(&target, &[vec![("$id".into(), id_b.clone())]])
            .unwrap();
        run(&mut s, &script).await.expect("delete node");
        let rows = rows_of(&mut s, "label", doc).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(get(&rows[0], "$id"), &id_a);
    })
    .catch_unwind()
    .await;
    clean(&url, &[doc], &[link], &[&spec]).await;
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}
