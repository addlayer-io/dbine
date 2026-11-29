//! Against a real Milvus. Reads `DBINE_TEST_MILVUS_URL`, and for the
//! credentials checks `DBINE_TEST_MILVUS_KEY_URL` (a server started with
//! `COMMON_SECURITY_AUTHORIZATIONENABLED=true`: user `root`, password
//! `Milvus`). Each test makes its own collections (`dbine_it_*`) and
//! databases and drops them at the end, even when a check fails.
//!
//! The servers are the latest stable 2.6 (`latest` is a 3.0 nightly). The
//! same tests pass against a stable 3.0 (`milvusdb/milvus:v3.0.6`, as
//! `dbine-test-milvus-next` on 25086 and 25087, started only when a 3.0-only
//! feature needs it and stopped after): what only 3.0 has is refused on 2.x
//! with the version.
//!
//! ```sh
//! docker run -d --name dbine-test-milvus --security-opt seccomp:unconfined \
//!   -e ETCD_USE_EMBED=true -e ETCD_DATA_DIR=/var/lib/milvus/etcd \
//!   -e COMMON_STORAGETYPE=local -e DEPLOY_MODE=STANDALONE \
//!   -p 127.0.0.1:25065:19530 -p 127.0.0.1:25066:9091 \
//!   milvusdb/milvus:v2.6.27 milvus run standalone
//! docker run -d --name dbine-test-milvus-key … -e COMMON_SECURITY_AUTHORIZATIONENABLED=true \
//!   -p 127.0.0.1:25070:19530 milvusdb/milvus:v2.6.27 milvus run standalone
//! DBINE_TEST_MILVUS_URL=http://127.0.0.1:25065 DBINE_TEST_MILVUS_KEY_URL=http://127.0.0.1:25070 \
//!   cargo test -p dbine-driver-milvus --test integration -- --ignored
//! ```

mod support;

use dbine_driver::{Error, VectorElement, VectorMeta};
use serde_json::json;
use support::*;

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_tree_the_columns_the_definition_and_the_console() {
    let Some(url) = url() else { return };
    let (a, copy, alias, db) = (
        "dbine_it_core",
        "dbine_it_core_copy",
        "dbine_it_live",
        "dbine_it_db",
    );
    drop_all(&url, Some(db), &[a, copy], &[alias, "dbine_it_live_copy"]).await;
    let cleanup = async {
        drop_all(&url, Some(db), &[a, copy], &[alias, "dbine_it_live_copy"]).await;
        if let Ok(mut s) = connect(&cfg(&url, false), None).await {
            let _ = run(
                &mut s,
                &format!("POST /v2/vectordb/databases/drop\n{{\"dbName\":\"{db}\"}}"),
            )
            .await;
        }
    };
    let test = async {
        let mut root = connect(&cfg(&url, false), None).await.expect("connect");
        let version = root.server_version().await.unwrap();
        assert!(version.starts_with("Milvus "), "{version}");
        let _ = run(
            &mut root,
            &format!("POST /v2/vectordb/databases/create\n{{\"dbName\":\"{db}\"}}"),
        )
        .await;
        let dbs = root.list_databases().await.unwrap();
        assert!(
            dbs.contains(&"default".to_string()) && dbs.contains(&db.to_string()),
            "{dbs:?}"
        );

        // Everything else in its own database.
        let mut s = connect(&cfg(&url, false), Some(db))
            .await
            .expect("connect db");
        seed(&mut s, a).await;
        run(
            &mut s,
            &format!(
                r#"POST /v2/vectordb/aliases/create
{{"aliasName":"{alias}","collectionName":"{a}"}}

POST /v2/vectordb/collections/create
{{"collectionName":"{copy}","schema":{{"fields":[{{"fieldName":"pk","dataType":"VarChar","isPrimary":true,"elementTypeParams":{{"max_length":36}}}},{{"fieldName":"v","dataType":"FloatVector","elementTypeParams":{{"dim":2}}}}]}}}}

POST /v2/vectordb/partitions/create
{{"collectionName":"{copy}","partitionName":"recent"}}"#
            ),
        )
        .await
        .expect("alias and partition");

        // The tree: the database's collections, the alias, the partition.
        let objects = s.list_objects().await.unwrap();
        let has = |kind: &str, name: &str| objects.iter().any(|o| o.kind == kind && o.name == name);
        assert!(has("collection", a) && has("alias", alias), "{objects:?}");
        let part = objects
            .iter()
            .find(|o| o.kind == "partition")
            .expect("the partition");
        assert_eq!(
            (part.name.as_str(), part.parent.as_deref()),
            ("recent", Some(copy))
        );
        assert!(!objects.iter().any(|o| o.name.starts_with("_default")));
        // Not in the default database.
        let other = root.list_objects().await.unwrap();
        assert!(!other.iter().any(|o| o.name == a), "{other:?}");
        let page = s
            .list_objects_page(&dbine_driver::ObjectQuery {
                kind: Some("partition".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.objects.len(), 1);

        // Columns: the fields with their types, the dynamic keys before the
        // vectors, as the browse shows them.
        let cols = s.columns(&object("collection", a)).await.unwrap();
        let got: Vec<(&str, &str)> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "Int64"),
                ("title", "VarChar(200)"),
                ("price", "Float"),
                ("n", "Int32"),
                ("ok", "Bool"),
                ("meta", "JSON"),
                ("tags", "Array(VarChar(32), 8)"),
                ("extra", "VarChar"),
                ("emb", "FloatVector(4)"),
                ("half", "Float16Vector(3)"),
                ("bin", "BinaryVector(16)"),
                ("sp", "SparseFloatVector"),
                ("i8", "Int8Vector(4)"),
            ]
        );
        assert!(cols[0].primary_key && !cols[0].auto_increment);
        assert!(cols[2].nullable && !cols[1].nullable);
        assert_eq!(cols[3].default_value.as_deref(), Some("7"));
        // An alias answers for its collection.
        assert_eq!(s.columns(&object("alias", alias)).await.unwrap().len(), 13);

        // The browse: every field, vectors marked and whole.
        let browse = s.browse_query(&object("collection", a), 100);
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(
            names(&out, 0),
            [
                "id", "title", "price", "n", "ok", "meta", "tags", "extra", "emb", "half", "bin",
                "sp", "i8"
            ]
        );
        // The explorer's columns and the browse agree.
        assert_eq!(
            names(&out, 0),
            got.iter().map(|(n, _)| *n).collect::<Vec<_>>()
        );
        let col = |n: &str| {
            out.results[0]
                .columns
                .iter()
                .find(|c| c.name == n)
                .unwrap()
                .clone()
        };
        assert_eq!(
            col("emb").vector,
            Some(VectorMeta::dense(Some(4), VectorElement::F32))
        );
        assert_eq!(
            col("half").vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F16))
        );
        assert_eq!(
            col("bin").vector,
            Some(VectorMeta::dense(Some(16), VectorElement::Bit))
        );
        assert_eq!(
            col("i8").vector,
            Some(VectorMeta::dense(Some(4), VectorElement::I8))
        );
        assert!(col("sp").vector.unwrap().sparse);
        assert_eq!(out.results[0].rows.len(), 3);
        let row = |id: serde_json::Value| {
            (0..3)
                .find(|r| cell(&out, 0, *r, "id") == id)
                .expect("row by id")
        };
        let r1 = row(json!(1));
        assert_eq!(cell(&out, 0, r1, "emb"), json!("[0.1,0.2,0.3,0.4]"));
        assert_eq!(cell(&out, 0, r1, "half"), json!("[0.5,0.25,1]"));
        assert_eq!(
            cell(&out, 0, r1, "bin"),
            json!("[1,1,1,1,1,1,1,1,0,0,0,0,0,0,0,0]")
        );
        assert_eq!(cell(&out, 0, r1, "i8"), json!("[1,-2,3,127]"));
        assert_eq!(cell(&out, 0, r1, "sp"), json!(r#"{"1":0.5,"7":0.25}"#));
        assert_eq!(cell(&out, 0, r1, "meta"), json!(r#"{"k":1}"#));
        assert_eq!(cell(&out, 0, r1, "tags"), json!(r#"["x","y"]"#));
        assert_eq!(cell(&out, 0, r1, "n"), json!(7));
        assert_eq!(cell(&out, 0, r1, "extra"), json!("dyn"));
        // A big id stays exact (as text past 2^53).
        let big = row(json!("9007199254740993"));
        assert_eq!(cell(&out, 0, big, "extra"), json!("más"));
        assert_eq!(
            cell(&out, 0, row(json!(2)), "price"),
            serde_json::Value::Null
        );

        // A search with two query vectors: one ranked result each.
        let out = run(
            &mut s,
            &format!(
                r#"POST /v2/vectordb/entities/search
{{"collectionName":"{a}","data":[[0.1,0.2,0.3,0.4],[0.4,0.3,0.2,0.1]],"annsField":"emb","limit":2,"outputFields":["title"],"consistencyLevel":"Strong"}}"#
            ),
        )
        .await
        .unwrap();
        assert_eq!(out.results.len(), 2);
        assert_eq!(names(&out, 0), ["id", "distance", "title"]);
        assert_eq!(cell(&out, 0, 0, "id"), json!(1));
        assert_eq!(cell(&out, 1, 0, "id"), json!(2));

        // The definition makes the collection again: under another name it
        // has the same fields, indexes and properties.
        let def = s
            .definition(&object("collection", a))
            .await
            .unwrap()
            .unwrap();
        let again = def
            .replace(&format!("\"{a}\""), "\"dbine_it_core_copy2\"")
            .replace(&format!("\"{alias}\""), "\"dbine_it_live_copy\"");
        run(&mut s, &again).await.expect("the definition runs");
        let d1 = s
            .definition(&object("collection", a))
            .await
            .unwrap()
            .unwrap();
        let d2 = s
            .definition(&object("collection", "dbine_it_core_copy2"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            d1.replace(a, "X").replace(alias, "Y"),
            d2.replace("dbine_it_core_copy2", "X")
                .replace("dbine_it_live_copy", "Y")
        );
        drop_all(
            &url,
            Some(db),
            &["dbine_it_core_copy2"],
            &["dbine_it_live_copy"],
        )
        .await;
        let def = s
            .definition(&object("alias", alias))
            .await
            .unwrap()
            .unwrap();
        assert!(
            def.starts_with("POST /v2/vectordb/aliases/create") && def.contains(a),
            "{def}"
        );

        // The console: lists, describes, writes, and what isn't Milvus's.
        let out = run(&mut s, "POST /v2/vectordb/collections/list")
            .await
            .unwrap();
        assert_eq!(names(&out, 0), ["collection"]);
        let out = run(
            &mut s,
            &format!("POST /collections/get_stats\n{{\"collectionName\":\"{a}\"}}"),
        )
        .await
        .unwrap();
        assert_eq!(names(&out, 0), ["rowCount"]);
        let e = run(&mut s, "GET /v2/vectordb/collections/list")
            .await
            .unwrap_err();
        assert!(e.to_string().contains("POST"), "{e}");
        let e = run(&mut s, "SELECT * FROM x").await.unwrap_err();
        assert!(e.to_string().contains("no tiene SQL"), "{e}");
        let e = run(
            &mut s,
            "POST /v2/vectordb/collections/describe\n{\"collectionName\":\"dbine_it_nope\"}",
        )
        .await
        .unwrap_err();
        assert!(e.to_string().ends_with("[100]"), "{e}");
    };
    guarded(test, cleanup).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn read_only_and_collections_that_arent_loaded() {
    let Some(url) = url() else { return };
    let a = "dbine_it_ro";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed(&mut s, a).await;
        let mut ro = connect(&cfg(&url, true), None).await.unwrap();
        let browse = ro.browse_query(&object("collection", a), 10);
        assert_eq!(
            run(&mut ro, &browse).await.unwrap().results[0].rows.len(),
            3
        );
        for write in [
            format!("POST /v2/vectordb/entities/insert\n{{\"collectionName\":\"{a}\",\"data\":[]}}"),
            format!("POST /v2/vectordb/entities/delete\n{{\"collectionName\":\"{a}\",\"filter\":\"id > 0\"}}"),
            format!("POST /v2/vectordb/collections/drop\n{{\"collectionName\":\"{a}\"}}"),
            format!("POST /v2/vectordb/collections/release\n{{\"collectionName\":\"{a}\"}}"),
        ] {
            let e = run(&mut ro, &write).await.unwrap_err();
            assert!(e.to_string().contains("solo lectura"), "{e}");
        }
        assert!(matches!(
            ro.run_read_only("x", 1, &mut Default::default()).await,
            Err(Error::Unsupported(_))
        ));

        // Released: reading it says so, and how to load it; nothing loads it.
        run(
            &mut s,
            &format!("POST /v2/vectordb/collections/release\n{{\"collectionName\":\"{a}\"}}"),
        )
        .await
        .unwrap();
        let e = run(&mut ro, &browse).await.unwrap_err().to_string();
        assert!(
            e.contains("no está cargada") && e.contains("solo lectura"),
            "{e}"
        );
        let e = run(&mut s, &browse).await.unwrap_err().to_string();
        assert!(e.contains("collections/load"), "{e}");
        // Its columns and definition still read (from its schema).
        assert_eq!(s.columns(&object("collection", a)).await.unwrap().len(), 12);
        let def = s
            .definition(&object("collection", a))
            .await
            .unwrap()
            .unwrap();
        assert!(!def.contains("collections/load"), "{def}");
        let out = run(
            &mut s,
            &format!(
                "POST /v2/vectordb/collections/get_load_state\n{{\"collectionName\":\"{a}\"}}"
            ),
        )
        .await
        .unwrap();
        assert_eq!(cell(&out, 0, 0, "loadState"), json!("LoadStateNotLoad"));
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn credentials() {
    let Ok(url) = std::env::var("DBINE_TEST_MILVUS_KEY_URL") else {
        eprintln!("DBINE_TEST_MILVUS_KEY_URL not set; skipping");
        return;
    };
    let e = connect(&cfg(&url, false), None)
        .await
        .err()
        .expect("refused");
    assert!(matches!(e, Error::AuthFailed(_)), "{e:?}");
    let mut c = cfg(&url, false);
    c.username = Some("root".into());
    c.password = Some("wrong".into());
    assert!(matches!(connect(&c, None).await, Err(Error::AuthFailed(_))));
    c.password = Some("Milvus".into());
    let mut s = connect(&c, None).await.expect("user and password");
    let v = s.server_version().await.unwrap();
    assert!(v.len() > "Milvus ".len(), "the version over gRPC: {v}");
    assert!(s
        .list_databases()
        .await
        .unwrap()
        .contains(&"default".to_string()));
    // The token alone, as Zilliz Cloud's API key goes.
    let mut k = cfg(&url, false);
    k.options.insert("api_key".into(), "root:Milvus".into());
    let mut s = connect(&k, None).await.expect("token");
    run(&mut s, "POST /v2/vectordb/collections/list")
        .await
        .unwrap();

    // A user without roles lists no database: the tree still has the
    // connection's.
    let user = "dbine_it_user";
    let drop_user = format!("POST /v2/vectordb/users/drop\n{{\"userName\":\"{user}\"}}");
    let _ = run(&mut s, &drop_user).await;
    run(
        &mut s,
        &format!(
            "POST /v2/vectordb/users/create\n{{\"userName\":\"{user}\",\"password\":\"Dbine_it_pw1\"}}"
        ),
    )
    .await
    .unwrap();
    let test = async {
        let mut u = cfg(&url, false);
        u.username = Some(user.into());
        u.password = Some("Dbine_it_pw1".into());
        let mut us = connect(&u, None).await.expect("a user without roles");
        assert_eq!(us.list_databases().await.unwrap(), ["default"]);
    };
    let cleanup = async {
        let _ = run(&mut s, &drop_user).await;
    };
    guarded(test, cleanup).await;
}
