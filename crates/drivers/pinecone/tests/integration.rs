//! Against Pinecone Local, Pinecone's emulator (the real service needs an
//! account). Reads `DBINE_TEST_PINECONE_URL`, the emulator's control
//! plane. The emulator gives each index the next port after its own and
//! holds no more indexes than the ports published, so its port range is
//! published as is, and these tests run one at a time (a lock) and keep at
//! most two indexes. Each test makes its own `dbine-it-*` indexes and
//! deletes them at the end, even when a check fails.
//!
//! ```sh
//! docker run -d --name dbine-test-pinecone --platform linux/amd64 \
//!   -e PORT=25076 -e PINECONE_HOST=127.0.0.1 \
//!   -p 127.0.0.1:25076-25079:25076-25079 ghcr.io/pinecone-io/pinecone-local:latest
//! DBINE_TEST_PINECONE_URL=http://127.0.0.1:25076 \
//!   cargo test -p dbine-driver-pinecone --test integration -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, Error, ObjectRef, QueryOutcome, Session, VectorElement, VectorMeta,
};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

/// One test at a time: the emulator holds three indexes.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "pinecone".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    c.options.insert("api_key".into(), "test-key".into());
    c
}

async fn connect(c: &ConnectionConfig, ns: Option<&str>) -> Result<Box<dyn Session>, Error> {
    dbine_driver_pinecone::drivers()[0].connect(c, ns).await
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

fn index(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

/// A cell of row `row` by column name.
fn cell(out: &QueryOutcome, row: usize, col: &str) -> serde_json::Value {
    let r = &out.results[0];
    let i = r
        .columns
        .iter()
        .position(|c| c.name == col)
        .unwrap_or_else(|| panic!("{col}"));
    r.rows[row][i].clone()
}

async fn drop_all(url: &str, names: &[&str]) {
    if let Ok(mut s) = connect(&cfg(url, false), None).await {
        for n in names {
            let _ = run(&mut s, &format!("DELETE /indexes/{n}")).await;
        }
    }
}

/// A dense index by dot product (records may carry sparse values), with
/// records in the default namespace and in `en`.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /indexes
{{"name":"{name}","dimension":3,"metric":"dotproduct","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}}}}

POST /indexes/{name}/vectors/upsert
{{"vectors":[
  {{"id":"a","values":[1,0,0],"metadata":{{"genre":"drama","year":2020,"tags":["x","y"]}}}},
  {{"id":"b","values":[0,1,0],"metadata":{{"genre":"comedy","year":2021}}}},
  {{"id":"c","values":[0,0,1]}}
]}}

POST /indexes/{name}/vectors/upsert
{{"namespace":"en","vectors":[
  {{"id":"e1","values":[0.5,0.5,0],"metadata":{{"lang":"en"}}}},
  {{"id":"e2","values":[0,0.5,0.5],"metadata":{{"lang":"en","seen":true}}}}
]}}"#
        ),
    )
    .await
    .expect("seed");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_tree_the_columns_the_console_and_read_only() {
    let Ok(url) = std::env::var("DBINE_TEST_PINECONE_URL") else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    let _one = LOCK.lock().await;
    let (a, copy) = ("dbine-it-core", "dbine-it-core-copy");
    drop_all(&url, &[a, copy]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false), None).await.expect("connect");
        // Just the API version: the server's, or (the emulator says none)
        // the one asked for.
        let version = s.server_version().await.unwrap();
        let api = version
            .strip_prefix("Pinecone (API ")
            .and_then(|v| v.strip_suffix(')'));
        assert!(
            api.is_some_and(|v| !v.is_empty() && !v.contains(' ')),
            "{version}"
        );
        seed(&mut s, a).await;

        // The namespaces are the databases, the default one first.
        let dbs = s.list_databases().await.unwrap();
        assert_eq!(dbs[0], "__default__");
        assert!(dbs.contains(&"en".to_string()), "{dbs:?}");

        // The tree: the index, in every namespace.
        let objects = s.list_objects().await.unwrap();
        assert!(objects.iter().any(|o| o.name == a && o.kind == "collection"), "{objects:?}");
        let mut en = connect(&cfg(&url, false), Some("en")).await.unwrap();
        assert!(en.list_objects().await.unwrap().iter().any(|o| o.name == a));
        let page = s
            .list_objects_page(&dbine_driver::ObjectQuery {
                kind: Some("collection".into()),
                pattern: Some("it-core".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(page.objects.iter().any(|o| o.name == a), "{:?}", page.objects);

        // Columns: the id, the metadata seen in the tab's namespace (in the
        // order the server gives its keys: sorted), the vectors.
        let cols = s.columns(&index(a)).await.unwrap();
        let got: Vec<(&str, &str)> = cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())).collect();
        assert_eq!(
            got,
            [
                ("id", "string"),
                ("genre", "string"),
                ("tags", "list"),
                ("year", "number"),
                ("values", "vector(3)"),
                ("sparse_values", "sparse_vector"),
            ]
        );
        let en_cols = en.columns(&index(a)).await.unwrap();
        assert!(en_cols.iter().any(|c| c.name == "lang"), "{en_cols:?}");
        assert!(!en_cols.iter().any(|c| c.name == "genre"), "{en_cols:?}");

        // The definition makes the same index again.
        let def = s.definition(&index(a)).await.unwrap().unwrap();
        assert!(def.starts_with("POST /indexes\n"), "{def}");
        let again = def.replace(&format!("\"{a}\""), &format!("\"{copy}\""));
        run(&mut s, &again).await.expect("the definition runs");
        let out = run(&mut s, &format!("GET /indexes/{copy}")).await.unwrap();
        assert_eq!(cell(&out, 0, "dimension"), serde_json::json!(3));
        assert_eq!(cell(&out, 0, "metric"), serde_json::json!("dotproduct"));
        run(&mut s, &format!("DELETE /indexes/{copy}")).await.unwrap();

        // Browsing: the tab's namespace, by id, the vectors marked.
        let browse = s.browse_query(&index(a), 50);
        assert_eq!(browse, format!("GET /indexes/{a}/vectors/list?limit=50&fetch=true"));
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 3);
        assert_eq!(cell(&out, 0, "id"), serde_json::json!("a"));
        assert_eq!(cell(&out, 0, "values"), serde_json::json!("[1,0,0]"));
        let values = out.results[0].columns.iter().find(|c| c.name == "values").unwrap();
        assert_eq!(values.vector, Some(VectorMeta::dense(Some(3), VectorElement::F32)));
        // A page at a time: the token goes on.
        let out = run(&mut s, &format!("GET /indexes/{a}/vectors/list?limit=2&fetch=true")).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 2);
        assert!(out.log.iter().any(|m| m.text.contains("paginationToken=")), "{:?}", out.log);
        let en_browse = en.browse_query(&index(a), 50);
        assert!(en_browse.contains("namespace=en"), "{en_browse}");
        let out = run(&mut en, &en_browse).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 2);

        // A search in the tab's namespace: ranked, with the score.
        let out = run(
            &mut en,
            &format!("POST /indexes/{a}/query\n{{\"vector\":[1,0,0],\"topK\":2,\"includeMetadata\":true}}"),
        )
        .await
        .unwrap();
        assert_eq!(names(&out, 0)[..2], ["id", "score"]);
        assert_eq!(cell(&out, 0, "id"), serde_json::json!("e1"));
        // Its namespace named in the request wins over the tab's.
        let out = run(
            &mut en,
            &format!("POST /indexes/{a}/query\n{{\"vector\":[1,0,0],\"topK\":1,\"namespace\":\"\"}}"),
        )
        .await
        .unwrap();
        assert_eq!(cell(&out, 0, "id"), serde_json::json!("a"));

        // Two requests: two results, each in its place.
        let out = run(&mut s, &format!("POST /indexes/{a}/describe_index_stats\n{{}}\n\nGET /indexes")).await.unwrap();
        assert_eq!(out.results.len(), 2);
        assert_eq!(names(&out, 0), ["namespace", "vectorCount"]);
        // A failing request says the server's error; SQL and a request
        // without its index are refused with the way to write them.
        let e = run(&mut s, "GET /indexes/dbine-it-missing").await.unwrap_err().to_string();
        assert!(e.contains("404"), "{e}");
        let e = run(&mut s, "SELECT * FROM x").await.unwrap_err().to_string();
        assert!(e.contains("no tiene SQL"), "{e}");
        let e = run(&mut s, "POST /query\n{}").await.unwrap_err().to_string();
        assert!(e.contains("/indexes/<índice>/query"), "{e}");

        // Read-only: reads work, writes are refused before they're sent.
        let mut ro = connect(&cfg(&url, true), None).await.unwrap();
        run(&mut ro, &browse).await.expect("reads");
        run(&mut ro, &format!("POST /indexes/{a}/query\n{{\"id\":\"a\",\"topK\":1}}")).await.expect("searches");
        for w in [
            format!("DELETE /indexes/{a}"),
            format!("POST /indexes/{a}/vectors/delete\n{{\"ids\":[\"a\"]}}"),
            format!("POST /indexes/{a}/query/../vectors/delete\n{{\"ids\":[\"a\"]}}"),
        ] {
            let e = run(&mut ro, &w).await.unwrap_err().to_string();
            assert!(e.contains("solo lectura"), "{w}: {e}");
        }
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 3);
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
async fn the_key_and_the_host() {
    let Ok(url) = std::env::var("DBINE_TEST_PINECONE_URL") else {
        eprintln!("DBINE_TEST_PINECONE_URL not set; skipping");
        return;
    };
    // Without a key DBine doesn't try.
    let mut c = cfg(&url, false);
    c.options.remove("api_key");
    assert!(matches!(
        connect(&c, None).await.err(),
        Some(Error::AuthFailed(_))
    ));
    // A server that isn't Pinecone's control plane.
    let mut c = cfg("http://127.0.0.1:9", false);
    c.options.insert("api_key".into(), "k".into());
    assert!(connect(&c, None).await.is_err());
}
