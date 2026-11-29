//! Against a real Chroma. Reads `DBINE_TEST_CHROMA_URL`, and for the token
//! checks `DBINE_TEST_CHROMA_KEY_URL`. Each test makes its own collections
//! (`dbine_it_*`) and databases and drops them at the end, even when a check
//! fails.
//!
//! ```sh
//! docker run -d --name dbine-test-chroma -p 127.0.0.1:25064:8000 chromadb/chroma:latest
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 \
//!   cargo test -p dbine-driver-chroma --test integration -- --ignored
//! ```
//!
//! Chroma's own server enforces no auth (only Chroma Cloud does), so the
//! token server is a Chroma behind nginx, which asks for
//! `Authorization: Bearer test-token-123` or `X-Chroma-Token:
//! test-token-123` as Chroma Cloud asks for its key:
//!
//! ```sh
//! cat > /tmp/chroma-key.conf <<'EOF'
//! events {}
//! http {
//!   map $http_authorization $bearer_ok { "Bearer test-token-123" 1; default 0; }
//!   map $http_x_chroma_token $xtoken_ok { "test-token-123" 1; default 0; }
//!   server {
//!     listen 8080;
//!     location / {
//!       set $ok "${bearer_ok}${xtoken_ok}";
//!       if ($ok = "00") {
//!         add_header Content-Type application/json always;
//!         return 401 '{"error":"AuthError","message":"Unauthorized"}';
//!       }
//!       proxy_pass http://127.0.0.1:8000;
//!     }
//!   }
//! }
//! EOF
//! docker run -d --name dbine-test-chroma-key -p 127.0.0.1:25069:8080 chromadb/chroma:latest
//! docker run -d --name dbine-test-chroma-key-proxy --network container:dbine-test-chroma-key \
//!   -v /tmp/chroma-key.conf:/etc/nginx/nginx.conf:ro nginx:alpine
//! DBINE_TEST_CHROMA_KEY_URL=http://127.0.0.1:25069 \
//!   cargo test -p dbine-driver-chroma --test integration the_token -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, Error, ObjectRef, QueryOutcome, Session, VectorElement, VectorMeta,
};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

fn cfg(url: &str, key: Option<&str>, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "chroma".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    if let Some(k) = key {
        c.options.insert("api_key".into(), k.into());
    }
    c
}

async fn connect(c: &ConnectionConfig, db: Option<&str>) -> Result<Box<dyn Session>, Error> {
    dbine_driver_chroma::drivers()[0].connect(c, db).await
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

fn collection(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

/// Makes `name` (cosine, with metadata) and three records.
async fn seed(s: &mut Box<dyn Session>, name: &str) {
    run(
        s,
        &format!(
            r#"POST /collections
{{"name":"{name}","metadata":{{"owner":"it"}},"configuration":{{"hnsw":{{"space":"cosine","max_neighbors":24}}}}}}

POST /collections/{name}/add
{{"ids":["a","b","c"],
  "embeddings":[[0.1,0.2,0.3],[0.3,0.2,0.1],[0.2,0.2,0.2]],
  "documents":["uno","dos",null],
  "metadatas":[{{"title":"uno","n":1,"price":3.5}},{{"title":"dos","n":2}},{{"in_stock":true}}]}}"#
        ),
    )
    .await
    .expect("seed");
}

async fn drop_all(url: &str, names: &[&str], databases: &[&str]) {
    if let Ok(mut s) = connect(&cfg(url, None, false), None).await {
        for n in names {
            let _ = run(&mut s, &format!("DELETE /collections/{n}")).await;
        }
        for d in databases {
            let _ = run(&mut s, &format!("DELETE /databases/{d}")).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_tree_the_columns_the_console_and_read_only() {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let (a, copy, tuned, tuned_copy) = (
        "dbine_it_core",
        "dbine_it_core_copy",
        "dbine_it_tuned",
        "dbine_it_tuned_copy",
    );
    let all = [a, copy, tuned, tuned_copy];
    drop_all(&url, &all, &[]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, None, false), None).await.expect("connect");
        assert!(
            s.server_version().await.unwrap().starts_with("Chroma "),
            "{:?}",
            s.server_version().await
        );
        assert!(s
            .list_databases()
            .await
            .unwrap()
            .contains(&"default_database".to_string()));
        seed(&mut s, a).await;

        // The tree: the collection.
        let objects = s.list_objects().await.unwrap();
        assert!(
            objects.iter().any(|o| o.name == a && o.kind == "collection"),
            "{objects:?}"
        );

        // Columns: id, document, metadata keys by name, the embedding.
        let cols = s.columns(&collection(a)).await.unwrap();
        let got: Vec<(&str, &str, bool)> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "string", false),
                ("document", "string", true),
                ("in_stock", "boolean", true),
                ("n", "integer", true),
                ("price", "float", true),
                ("title", "string", true),
                ("embedding", "vector(3)", false),
            ]
        );

        // The definition makes the same collection again.
        let def = s.definition(&collection(a)).await.unwrap().unwrap();
        let again = def.replacen(&format!("\"{a}\""), &format!("\"{copy}\""), 1);
        run(&mut s, &again).await.expect("the definition runs");
        let copied = run(&mut s, &format!("GET /collections/{copy}")).await.unwrap();
        let row = |out: &QueryOutcome, col: &str| {
            let i = out.results[0].columns.iter().position(|c| c.name == col).unwrap();
            out.results[0].rows[0][i].clone()
        };
        let config = row(&copied, "configuration_json").to_string();
        assert!(config.contains("cosine") && config.contains("24"), "{config}");
        assert!(row(&copied, "metadata").to_string().contains("owner"));

        // A key with its index turned off: the definition carries the schema.
        run(
            &mut s,
            &format!(
                r#"POST /collections
{{"name":"{tuned}","schema":{{"defaults":{{}},"keys":{{"body":{{"string":{{"string_inverted_index":{{"enabled":false,"config":{{}}}}}}}}}}}}}}"#
            ),
        )
        .await
        .unwrap();
        let def = s.definition(&collection(tuned)).await.unwrap().unwrap();
        assert!(def.contains("\"schema\""), "{def}");
        let again = def.replacen(&format!("\"{tuned}\""), &format!("\"{tuned_copy}\""), 1);
        run(&mut s, &again).await.expect("the schema definition runs");
        let schema = row(
            &run(&mut s, &format!("GET /collections/{tuned_copy}")).await.unwrap(),
            "schema",
        )
        .to_string();
        assert!(schema.contains("body"), "{schema}");

        // Browsing: one row per record, the embedding marked.
        let browse = s.browse_query(&collection(a), 50);
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 3);
        assert_eq!(
            names(&out, 0),
            ["id", "document", "in_stock", "n", "price", "title", "embedding"]
        );
        let emb = out.results[0].columns.last().unwrap();
        assert_eq!(
            emb.vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(out.results[0].rows[0][0], serde_json::json!("a"));

        // A similarity search: ranked, with the distance; two embeddings,
        // two results.
        let out = run(
            &mut s,
            &format!(
                r#"POST /collections/{a}/query
{{"query_embeddings":[[0.1,0.2,0.3],[0.3,0.2,0.1]],"n_results":2,"include":["documents","metadatas","distances"]}}"#
            ),
        )
        .await
        .unwrap();
        assert_eq!(out.results.len(), 2);
        assert_eq!(names(&out, 0)[..3], ["id", "distance", "document"]);
        assert_eq!(out.results[0].rows[0][0], serde_json::json!("a"));
        assert_eq!(out.results[1].rows[0][0], serde_json::json!("b"));

        // A filter, the count, Chroma's own full paths and the collection
        // by its id.
        let out = run(
            &mut s,
            &format!(
                "POST /collections/{a}/get\n{{\"where\":{{\"n\":{{\"$gte\":2}}}},\"include\":[]}}\n\nGET /collections/{a}/count"
            ),
        )
        .await
        .unwrap();
        assert_eq!(out.results.len(), 2);
        assert_eq!(out.results[0].rows.len(), 1);
        assert_eq!(names(&out, 1), ["count"]);
        assert_eq!(out.results[1].rows[0][0], serde_json::json!(3));
        let out = run(
            &mut s,
            &format!("GET /api/v2/tenants/default_tenant/databases/default_database/collections/{a}"),
        )
        .await
        .unwrap();
        let id = row(&out, "id");
        let out = run(
            &mut s,
            &format!("GET /collections/{}/count", id.as_str().unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows[0][0], serde_json::json!(3));
        let out = run(&mut s, "GET /version").await.unwrap();
        assert_eq!(names(&out, 0), ["version"]);

        // Writes say how many records they sent.
        let out = run(
            &mut s,
            &format!(
                "POST /collections/{a}/upsert\n{{\"ids\":[\"d\"],\"embeddings\":[[1,0,0]]}}\n\nPOST /collections/{a}/delete\n{{\"ids\":[\"d\"]}}"
            ),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows_affected, Some(1));
        assert_eq!(out.results[1].rows_affected, Some(1));

        // A failing request says the server's error; SQL is refused.
        let e = run(&mut s, "GET /collections/dbine_it_missing")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("dbine_it_missing"), "{e}");
        let e = run(&mut s, "POST /collections/dbine_it_missing/get\n{}")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("dbine_it_missing"), "{e}");
        let e = run(&mut s, "SELECT * FROM x")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("no tiene SQL"), "{e}");

        // Read-only: reads work, writes are refused before they're sent.
        let mut ro = connect(&cfg(&url, None, true), None).await.unwrap();
        run(&mut ro, &browse).await.expect("reads");
        run(&mut ro, &format!("GET /collections/{a}/count"))
            .await
            .expect("counts");
        for write in [
            format!("DELETE /collections/{a}"),
            format!("POST /collections/{a}/delete\n{{\"ids\":[\"a\"]}}"),
            format!("POST /collections/{a}/get/../delete\n{{\"ids\":[\"a\"]}}"),
            "POST /databases\n{\"name\":\"dbine_it_ro\"}".to_string(),
        ] {
            let e = run(&mut ro, &write).await.unwrap_err().to_string();
            assert!(e.contains("solo lectura"), "{write}: {e}");
        }
        let count = run(&mut s, &format!("GET /collections/{a}/count"))
            .await
            .unwrap();
        assert_eq!(count.results[0].rows[0][0], serde_json::json!(3));
        // No server-enforced read path: the assistant's and MCP's reads are
        // approved; no explain.
        let mut out = QueryOutcome::default();
        assert!(matches!(
            s.run_read_only(&browse, 10, &mut out).await,
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            s.explain(&browse, false, 10, &mut out).await,
            Err(Error::Unsupported(_))
        ));
    })
    .catch_unwind()
    .await;
    drop_all(&url, &all, &[]).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// The database level: Chroma's databases of the connection's tenant.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn databases_of_the_tenant() {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let db = "dbine_it_db";
    drop_all(&url, &[], &[db, "dbine_it_db_made", "dbine_it_db_ro"]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, None, false), None).await.unwrap();
        run(&mut s, &format!("POST /databases\n{{\"name\":\"{db}\"}}"))
            .await
            .unwrap();
        assert!(s.list_databases().await.unwrap().contains(&db.to_string()));
        // A session on that database: short paths go there.
        let mut there = connect(&cfg(&url, None, false), Some(db)).await.unwrap();
        run(
            &mut there,
            "POST /collections\n{\"name\":\"dbine_it_in_db\"}",
        )
        .await
        .unwrap();
        let objects = there.list_objects().await.unwrap();
        assert_eq!(objects.len(), 1, "{objects:?}");
        assert!(!s
            .list_objects()
            .await
            .unwrap()
            .iter()
            .any(|o| o.name == "dbine_it_in_db"));
        // The database in the form opens first.
        let mut c = cfg(&url, None, false);
        c.database = db.into();
        let mut by_form = connect(&c, None).await.unwrap();
        assert_eq!(by_form.list_objects().await.unwrap().len(), 1);
        // Made and dropped from the tree.
        let made = "dbine_it_db_made";
        s.create_database(made).await.unwrap();
        assert!(s
            .list_databases()
            .await
            .unwrap()
            .contains(&made.to_string()));
        let mut ro = connect(&cfg(&url, None, true), None).await.unwrap();
        let e = ro.drop_database(made).await.unwrap_err().to_string();
        assert!(e.contains("solo lectura"), "{e}");
        assert!(ro.create_database("dbine_it_db_ro").await.is_err());
        s.drop_database(made).await.unwrap();
        assert!(!s
            .list_databases()
            .await
            .unwrap()
            .contains(&made.to_string()));
        // A database that isn't there is said at connect.
        let e = connect(&cfg(&url, None, false), Some("dbine_it_nope"))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("dbine_it_nope"), "{e}");
    })
    .catch_unwind()
    .await;
    drop_all(&url, &[], &[db, "dbine_it_db_made", "dbine_it_db_ro"]).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// The explorer's pages: a folder in pages, a search, a lookup by name.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_explorer_pages_its_collections() {
    use dbine_driver::objects::ObjectQuery;
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    };
    let names = ["dbine_it_page_a", "dbine_it_page_B", "dbine_it_page_c"];
    drop_all(&url, &names, &[]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, None, false), None).await.unwrap();
        for n in names {
            run(&mut s, &format!("POST /collections\n{{\"name\":\"{n}\"}}"))
                .await
                .unwrap();
        }
        let folder = |after: Option<String>| ObjectQuery {
            kind: Some("collection".into()),
            pattern: Some("dbine_it_page".into()),
            limit: 2,
            after,
            ..Default::default()
        };
        let first = s.list_objects_page(&folder(None)).await.unwrap();
        let got: Vec<&str> = first.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(got, ["dbine_it_page_a", "dbine_it_page_B"]);
        let rest = s
            .list_objects_page(&folder(first.next.clone()))
            .await
            .unwrap();
        assert_eq!(rest.objects.len(), 1);
        assert_eq!(rest.next, None);
        // A lookup by name, exact or in another spelling.
        for name in ["dbine_it_page_B", "DBINE_IT_PAGE_B"] {
            let one = s
                .list_objects_page(&ObjectQuery {
                    name: Some(name.into()),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(one.objects.len(), 1, "{name}");
            assert_eq!(one.objects[0].name, "dbine_it_page_B");
        }
        let none = s
            .list_objects_page(&ObjectQuery {
                name: Some("dbine_it_page_zz".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(none.objects.is_empty());
        // "Otros": a database has only collections.
        let others = s
            .list_objects_page(&ObjectQuery {
                not_kinds: vec!["collection".into()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(others.objects.is_empty());
    })
    .catch_unwind()
    .await;
    drop_all(&url, &names, &[]).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_token() {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_KEY_URL") else {
        eprintln!("DBINE_TEST_CHROMA_KEY_URL not set; skipping");
        return;
    };
    let e = connect(&cfg(&url, None, false), None)
        .await
        .err()
        .expect("refused without a token");
    assert!(matches!(e, Error::AuthFailed(_)), "{e:?}");
    let e = connect(&cfg(&url, Some("wrong"), false), None)
        .await
        .err()
        .expect("refused with a wrong token");
    assert!(matches!(e, Error::AuthFailed(_)), "{e:?}");
    // X-Chroma-Token, the default, and Authorization: Bearer.
    let mut s = connect(&cfg(&url, Some("test-token-123"), false), None)
        .await
        .expect("the token in X-Chroma-Token");
    s.list_objects().await.unwrap();
    let mut c = cfg(&url, Some("test-token-123"), false);
    c.options
        .insert("auth_header".into(), "authorization".into());
    let mut s = connect(&c, None).await.expect("the token as a bearer");
    s.list_databases().await.unwrap();
}
