//! Against a real Qdrant. Reads `DBINE_TEST_QDRANT_URL`, and for the API
//! key checks `DBINE_TEST_QDRANT_KEY_URL` (a server started with
//! `QDRANT__SERVICE__API_KEY=test-key-123` and
//! `QDRANT__SERVICE__READ_ONLY_API_KEY=read-key-456`). Each test makes its
//! own collections and drops them at the end, even when a check fails.
//!
//! ```sh
//! docker run -d --name dbine-test-qdrant -p 127.0.0.1:25061:6333 qdrant/qdrant:latest
//! DBINE_TEST_QDRANT_URL=http://127.0.0.1:25061 \
//!   cargo test -p dbine-driver-qdrant --test integration -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, Error, ObjectRef, QueryOutcome, Session, VectorElement, VectorMeta,
};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

fn cfg(url: &str, key: Option<&str>, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "qdrant".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    if let Some(k) = key {
        c.options.insert("api_key".into(), k.into());
    }
    c
}

async fn connect(c: &ConnectionConfig) -> Result<Box<dyn Session>, Error> {
    dbine_driver_qdrant::drivers()[0].connect(c, None).await
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn names(out: &QueryOutcome, i: usize) -> Vec<String> {
    out.results[i]
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

fn object(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

const SEED: &str = r#"{"points":[
  {"id":1,"vector":{"text":[0.1,0.2,0.3,0.4],"image":[1,0,0],"bm25":{"indices":[3,7],"values":[0.5,0.2]}},"payload":{"title":"uno","tags":["x"],"price":3.5}},
  {"id":2,"vector":{"text":[0.4,0.3,0.2,0.1],"image":[0,1,0]},"payload":{"title":"dos","price":7}},
  {"id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","vector":{"text":[0.2,0.2,0.2,0.2],"image":[0,0,1]},"payload":{"title":"tres","in_stock":true}}
]}"#;

/// Makes `name` with named dense vectors, a sparse one, a payload index
/// and three points.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"PUT /collections/{name}
{{"vectors":{{"text":{{"size":4,"distance":"Cosine"}},"image":{{"size":3,"distance":"Dot","datatype":"uint8"}}}},"sparse_vectors":{{"bm25":{{}}}}}}

PUT /collections/{name}/index?wait=true
{{"field_name":"title","field_schema":"keyword"}}

PUT /collections/{name}/points?wait=true
{SEED}"#
        ),
    )
    .await
    .expect("seed");
}

async fn drop_all(url: &str, names: &[&str]) {
    if let Ok(mut s) = connect(&cfg(url, None, false)).await {
        for n in names {
            let _ = run(&mut s, &format!("DELETE /collections/{n}")).await;
        }
        let _ = run(
            &mut s,
            r#"POST /collections/aliases
{"actions":[{"delete_alias":{"alias_name":"dbine_it_live"}}]}"#,
        )
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_tree_the_columns_the_console_and_read_only() {
    let Ok(url) = std::env::var("DBINE_TEST_QDRANT_URL") else {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    };
    let (a, copy) = ("dbine_it_core", "dbine_it_core_copy");
    drop_all(&url, &[a, copy]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, None, false)).await.expect("connect");
        assert!(s.server_version().await.unwrap().starts_with("Qdrant 1."));
        assert_eq!(s.list_databases().await.unwrap(), ["default"]);
        seed(&mut s, a).await;
        run(
            &mut s,
            &format!(
                r#"POST /collections/aliases
{{"actions":[{{"create_alias":{{"collection_name":"{a}","alias_name":"dbine_it_live"}}}}]}}"#
            ),
        )
        .await
        .unwrap();

        // The tree: the collection and its alias.
        let objects = s.list_objects().await.unwrap();
        assert!(
            objects
                .iter()
                .any(|o| o.name == a && o.kind == "collection"),
            "{objects:?}"
        );
        assert!(
            objects
                .iter()
                .any(|o| o.name == "dbine_it_live" && o.kind == "alias"),
            "{objects:?}"
        );

        // Columns: id, indexed then seen payload fields, vectors.
        let cols = s.columns(&object("collection", a)).await.unwrap();
        let got: Vec<(&str, &str)> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "uuid"),
                ("title", "keyword"),
                ("tags", "array"),
                ("price", "float"),
                ("in_stock", "boolean"),
                // The server lists named vectors by name.
                ("image", "vector(3, uint8)"),
                ("text", "vector(4)"),
                ("bm25", "sparse_vector"),
            ]
        );
        assert_eq!(
            s.columns(&object("alias", "dbine_it_live"))
                .await
                .unwrap()
                .len(),
            cols.len()
        );

        // The definition makes the same collection again.
        let def = s
            .definition(&object("collection", a))
            .await
            .unwrap()
            .unwrap();
        let again = def.replacen(
            &format!("/collections/{a}"),
            &format!("/collections/{copy}"),
            usize::MAX,
        );
        run(&mut s, &again).await.expect("the definition runs");
        let copied = s.columns(&object("collection", copy)).await.unwrap();
        assert!(
            copied
                .iter()
                .any(|c| c.name == "title" && c.data_type == "keyword"),
            "{copied:?}"
        );
        assert!(copied
            .iter()
            .any(|c| c.name == "image" && c.data_type == "vector(3, uint8)"));
        let alias_def = s
            .definition(&object("alias", "dbine_it_live"))
            .await
            .unwrap()
            .unwrap();
        assert!(
            alias_def.contains(&format!("\"collection_name\": \"{a}\"")),
            "{alias_def}"
        );

        // Browsing: one row per point, the vectors marked.
        let browse = s.browse_query(&object("collection", a), 50);
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 3);
        let cols = &out.results[0].columns;
        let text = cols.iter().find(|c| c.name == "text").unwrap();
        assert_eq!(
            text.vector,
            Some(VectorMeta::dense(Some(4), VectorElement::F32))
        );
        let image = cols.iter().find(|c| c.name == "image").unwrap();
        assert_eq!(
            image.vector,
            Some(VectorMeta::dense(Some(3), VectorElement::U8))
        );
        assert!(cols
            .iter()
            .find(|c| c.name == "bm25")
            .unwrap()
            .vector
            .as_ref()
            .is_some_and(|v| v.sparse));
        // Through the alias too.
        let through = s.browse_query(&object("alias", "dbine_it_live"), 50);
        let out = run(&mut s, &through).await.unwrap();
        assert!(out.results[0]
            .columns
            .iter()
            .any(|c| c.name == "text" && c.vector.is_some()));

        // A similarity search: ranked, with the score.
        let out = run(
            &mut s,
            &format!(
                r#"POST /collections/{a}/points/query
{{"query":[0.1,0.2,0.3,0.4],"using":"text","limit":2,"with_payload":true}}"#
            ),
        )
        .await
        .unwrap();
        assert_eq!(names(&out, 0)[..2], ["id", "score"]);
        assert_eq!(out.results[0].rows[0][0], serde_json::json!(1));

        // Two requests: two results, each in its place.
        let out = run(
            &mut s,
            &format!("POST /collections/{a}/points/count\n{{\"exact\":true}}\n\nGET /collections"),
        )
        .await
        .unwrap();
        assert_eq!(out.results.len(), 2);
        assert_eq!(out.results[0].rows[0][0], serde_json::json!(3));
        // A failing request says the server's error; SQL is refused.
        let e = run(&mut s, "GET /collections/dbine_it_missing")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("dbine_it_missing"), "{e}");
        let e = run(&mut s, "SELECT * FROM x")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("no tiene SQL"), "{e}");
        // Server metrics are text: a row per line.
        let out = run(&mut s, "GET /metrics").await.unwrap();
        assert!(out.results[0].rows.len() > 5);

        // Read-only: reads work, writes are refused before they're sent.
        let mut ro = connect(&cfg(&url, None, true)).await.unwrap();
        run(&mut ro, &browse).await.expect("reads");
        let e = run(&mut ro, &format!("DELETE /collections/{a}"))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("solo lectura"), "{e}");
        let e = run(
            &mut ro,
            &format!("POST /collections/{a}/points/scroll/../delete\n{{\"points\":[1]}}"),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("solo lectura"), "{e}");
        let count = run(
            &mut s,
            &format!("POST /collections/{a}/points/count\n{{\"exact\":true}}"),
        )
        .await
        .unwrap();
        assert_eq!(count.results[0].rows[0][0], serde_json::json!(3));
    })
    .catch_unwind()
    .await;
    drop_all(&url, &[a, copy]).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_api_key() {
    let Ok(url) = std::env::var("DBINE_TEST_QDRANT_KEY_URL") else {
        eprintln!("DBINE_TEST_QDRANT_KEY_URL not set; skipping");
        return;
    };
    let e = connect(&cfg(&url, None, false))
        .await
        .err()
        .expect("refused without a key");
    assert!(matches!(e, Error::AuthFailed(_)), "{e:?}");
    let e = connect(&cfg(&url, Some("wrong"), false))
        .await
        .err()
        .expect("refused with a wrong key");
    assert!(matches!(e, Error::AuthFailed(_)), "{e:?}");
    let mut s = connect(&cfg(&url, Some("test-key-123"), false))
        .await
        .expect("the key");
    s.list_objects().await.unwrap();
    // The server's read-only key reads and can't write, whatever DBine allows.
    let mut ro = connect(&cfg(&url, Some("read-key-456"), false))
        .await
        .expect("the read-only key");
    ro.list_objects().await.unwrap();
    let e = run(
        &mut ro,
        "PUT /collections/dbine_it_key\n{\"vectors\":{\"size\":2,\"distance\":\"Dot\"}}",
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(e.contains("403") || e.contains("401"), "{e}");
}
