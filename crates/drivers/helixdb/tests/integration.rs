//! Against a real HelixDB. Reads `DBINE_TEST_HELIXDB_URL`.
//!
//! ```sh
//! docker run -d --name dbine-test-helixdb -p 127.0.0.1:25096:8080 ghcr.io/helixdb/helixdb:v0.0.19
//! DBINE_TEST_HELIXDB_URL=http://127.0.0.1:25096 \
//!   cargo test -p dbine-driver-helixdb --test integration -- --ignored
//! ```

mod common;

use common::*;
use dbine_driver::{ColumnFilter, Error, FilterOp, SortKey, VectorElement, VectorMeta};
use futures::FutureExt;
use serde_json::json;
use std::panic::AssertUnwindSafe;

const DOC: &str = "dbine_it_core_doc";
const CITES: &str = "dbine_it_core_cites";

fn specs() -> Vec<String> {
    vec![
        format!(
            r#"{{"node_vector":{{"label":"{DOC}","property":"embedding","dimension":3,"metric":"cosine"}}}}"#
        ),
        format!(r#"{{"node_equality":{{"label":"{DOC}","property":"title","unique":true}}}}"#),
        format!(r#"{{"node_text":{{"label":"{DOC}","property":"title"}}}}"#),
    ]
}

fn node(name: &str, title: &str, n: i64, v: [f32; 3]) -> String {
    format!(
        r#"{{"query":{{"name":"{name}","root":{{"add_n":{{"label":"{DOC}","properties":[["title",{{"value":{{"string":"{title}"}}}}],["n",{{"value":{{"i64":{n}}}}}],["embedding",{{"value":{{"f32_array":[{},{},{}]}}}}]]}}}}}}}}"#,
        v[0], v[1], v[2]
    )
}

async fn seed(s: &mut Box<dyn dbine_driver::Session>) {
    let entries = [
        node("a", "one", 1, [0.1, 0.2, 0.3]),
        node("b", "two", 2, [0.3, 0.2, 0.1]),
        node("c", "three", 3, [0.9, 0.1, 0.1]),
        format!(
            r#"{{"query":{{"name":"e","root":{{"add_e":{{"input":{{"nodes":{{"reference":{{"var":"a"}}}}}},"label":"{CITES}","to":{{"var":"b"}},"properties":[["w",{{"value":{{"f64":0.5}}}}]]}}}}}}}}"#
        ),
    ];
    run(
        s,
        &format!(
            r#"POST /v2/query
{{"request_type":"write","query":{{"write":{{"entries":[{}],"returns":["a","b","c","e"]}}}}}}"#,
            entries.join(",")
        ),
    )
    .await
    .expect("seed");
    for spec in specs() {
        run(s, &create_index(&spec)).await.expect("index");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_tree_the_columns_the_console_and_read_only() {
    let Some(url) = url() else { return };
    let spec_list = specs();
    let specs_ref: Vec<&str> = spec_list.iter().map(String::as_str).collect();
    clean(&url, &[DOC], &[CITES], &specs_ref).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false)).await.expect("connect");
        let version = s.server_version().await.unwrap();
        assert!(version.starts_with("HelixDB (API v2"), "{version}");
        assert_eq!(s.list_databases().await.unwrap(), ["default"]);
        seed(&mut s).await;

        // The tree: the node label and the edge label.
        let objects = s.list_objects().await.unwrap();
        assert!(objects.iter().any(|o| o.name == DOC && o.kind == "label"), "{objects:?}");
        assert!(objects.iter().any(|o| o.name == CITES && o.kind == "edge"), "{objects:?}");

        // Columns: ids, properties, the vector last (once its index is up).
        let doc = object("label", DOC);
        eventually("the vector index", || async {
            let mut s = connect(&cfg(&url, false)).await.unwrap();
            s.columns(&doc)
                .await
                .unwrap()
                .iter()
                .any(|c| c.name == "embedding" && c.data_type == "vector(3)")
        })
        .await;
        let cols = s.columns(&doc).await.unwrap();
        let got: Vec<(&str, &str)> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            got,
            [("$id", "id"), ("n", "integer"), ("title", "string"), ("embedding", "vector(3)")]
        );
        let edge_cols = s.columns(&object("edge", CITES)).await.unwrap();
        let got: Vec<&str> = edge_cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(got, ["$id", "$from", "$to", "w"]);

        // The definition: counts, properties, and the indexes it found. The
        // text index builds on its own, like the vector one: wait for it, on
        // a new session (a session keeps the indexes it already probed).
        eventually("the text index", || async {
            let mut s = connect(&cfg(&url, false)).await.unwrap();
            s.definition(&doc)
                .await
                .unwrap()
                .is_some_and(|d| d.contains(r#""node_text""#))
        })
        .await;
        let mut fresh = connect(&cfg(&url, false)).await.unwrap();
        let def = fresh.definition(&doc).await.unwrap().unwrap();
        assert!(def.contains("Nodos con esta etiqueta: 3."), "{def}");
        assert!(def.contains(r#""node_vector""#) && def.contains(r#""metric":"cosine""#), "{def}");
        assert!(def.contains(r#""node_equality""#) && def.contains(r#""unique":true"#), "{def}");
        assert!(def.contains(r#""node_text""#), "{def}");

        // The browse: a row per node, the vector marked.
        let browse = s.browse_query(&doc, 100);
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(names(&out, 0), ["$id", "n", "title", "embedding"]);
        let v = &out.results[0].columns[3];
        assert_eq!(v.vector, Some(VectorMeta::dense(Some(3), VectorElement::F32)));
        let one = out.results[0]
            .rows
            .iter()
            .find(|r| r[2] == json!("one"))
            .expect("node one");
        assert_eq!(one[3], json!("[0.1,0.2,0.3]"));
        let edge_browse = s.browse_query(&object("edge", CITES), 10);
        let edges = run(&mut s, &edge_browse).await.unwrap();
        assert_eq!(names(&edges, 0), ["$id", "$from", "$to", "w"]);
        assert_eq!(edges.results[0].rows.len(), 1);

        // Filters and sort on the server.
        let driver = &dbine_driver_helixdb::drivers()[0];
        let filtered = driver
            .filtered_browse(
                &browse,
                &[ColumnFilter {
                    column: "title".into(),
                    op: FilterOp::Eq,
                    values: vec![json!("two")],
                    sql: None,
                }],
            )
            .unwrap();
        let out = run(&mut s, &filtered).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        let sorted = driver
            .sorted_browse(
                &filtered.replace(r#""string": "two""#, r#""string": "nope""#),
                &[SortKey {
                    column: "n".into(),
                    descending: true,
                }],
            )
            .unwrap();
        assert_eq!(run(&mut s, &sorted).await.unwrap().results[0].rows.len(), 0);
        let sorted = driver
            .sorted_browse(
                &browse,
                &[SortKey {
                    column: "n".into(),
                    descending: true,
                }],
            )
            .unwrap();
        let out = run(&mut s, &sorted).await.unwrap();
        let ns: Vec<_> = out.results[0].rows.iter().map(|r| r[1].clone()).collect();
        assert_eq!(ns, [json!(3), json!(2), json!(1)]);

        // Cypher, SQL and a vector search in one script.
        let out = run(
            &mut s,
            &format!(
                r#"MATCH (d:{DOC}) WHERE d.n >= 2 RETURN d ORDER BY d.n;
SELECT title FROM {DOC} WHERE n = 1;

POST /v2/query
{{"request_type":"read","query":{{"read":{{"entries":[{{"query":{{"name":"hits","root":{{"value_map":{{"input":{{"vector_search_nodes":{{"label":"{DOC}","property":"embedding","query_vector":{{"value":{{"f32_array":[0.1,0.2,0.3]}}}},"k":{{"literal":2}}}}}},"properties":["$id","title","$distance"]}}}}}}}}],"returns":["hits"]}}}}}}"#
            ),
        )
        .await
        .unwrap();
        assert_eq!(out.results.len(), 3);
        assert_eq!(names(&out, 0), ["$id", "$label", "n", "title", "embedding"]);
        assert_eq!(out.results[0].rows.len(), 2);
        assert_eq!(out.results[0].columns[4].vector, Some(VectorMeta::dense(Some(3), VectorElement::F32)));
        assert_eq!(out.results[1].rows, vec![vec![json!("one")]]);
        assert_eq!(names(&out, 2), ["$id", "$distance", "title"]);
        assert_eq!(out.results[2].rows[0][2], json!("one"));

        // A Cypher error points at its place in the statement.
        let e = run(&mut s, "MATCH (n) RETURN n;\nMATCH (n RETURN n").await.unwrap_err();
        let Error::Statement(se) = e else {
            panic!("a statement error: {e:?}")
        };
        assert_eq!(se.line, Some(2), "{se:?}");

        // Read-only: reads run, writes don't.
        let mut ro = connect(&cfg(&url, true)).await.expect("connect read-only");
        run(&mut ro, &browse).await.expect("native read");
        run(&mut ro, &format!("MATCH (d:{DOC}) RETURN count(d) AS n")).await.expect("cypher read");
        run(&mut ro, "GET /healthz").await.expect("health");
        let e = run(&mut ro, &format!("CREATE (:{DOC} {{title: 'x'}})")).await.unwrap_err();
        assert!(e.to_string().contains("solo lectura"), "{e}");
        let e = run(&mut ro, &format!("DELETE FROM {DOC} WHERE n = 1")).await.unwrap_err();
        assert!(e.to_string().contains("solo lectura"), "{e}");
        let e = run(
            &mut ro,
            &write("x", &format!(r#"{{"add_n":{{"label":"{DOC}","properties":[]}}}}"#)),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("solo lectura"), "{e}");
        // Nothing was written.
        let out = run(&mut s, &format!("MATCH (d:{DOC}) RETURN count(d) AS n")).await.unwrap();
        assert_eq!(out.results[0].rows, vec![vec![json!(3)]]);
    })
    .catch_unwind()
    .await;
    clean(&url, &[DOC], &[CITES], &specs_ref).await;
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_explorer_pages_a_folder_and_searches() {
    let Some(url) = url() else { return };
    let labels = ["dbine_it_page_a", "dbine_it_page_b", "dbine_it_page_c"];
    let edge = "dbine_it_page_e";
    clean(&url, &labels, &[edge], &[]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false)).await.expect("connect");
        for l in labels {
            run(
                &mut s,
                &write(
                    "n",
                    &format!(r#"{{"add_n":{{"label":"{l}","properties":[]}}}}"#),
                ),
            )
            .await
            .expect("seed");
        }
        run(
            &mut s,
            &format!("MATCH (a:dbine_it_page_a), (b:dbine_it_page_b) CREATE (a)-[:{edge}]->(b)"),
        )
        .await
        .expect("edge");
        // The nodes' folder, a page of one at a time.
        let mut names = Vec::new();
        let mut after = None;
        loop {
            let page = s
                .list_objects_page(&dbine_driver::ObjectQuery {
                    kind: Some("label".into()),
                    pattern: Some("dbine_it_page_".into()),
                    after: after.clone(),
                    limit: 1,
                    ..Default::default()
                })
                .await
                .unwrap();
            assert!(page.objects.len() <= 1);
            names.extend(page.objects.into_iter().map(|o| (o.kind, o.name)));
            match page.next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        assert_eq!(
            names,
            labels
                .iter()
                .map(|l| ("label".to_string(), l.to_string()))
                .collect::<Vec<_>>()
        );
        // The edges' folder reads only edge labels; a lookup by name.
        let page = s
            .list_objects_page(&dbine_driver::ObjectQuery {
                kind: Some("edge".into()),
                name: Some(edge.to_uppercase()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.objects.len(), 1);
        assert_eq!(page.objects[0].name, edge);
        // Row counts per label.
        let counts = s.row_estimates().await.unwrap();
        assert!(counts
            .iter()
            .any(|c| c.object.name == edge && c.object.kind == "edge" && c.rows == 1));
    })
    .catch_unwind()
    .await;
    clean(&url, &labels, &[edge], &[]).await;
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}
