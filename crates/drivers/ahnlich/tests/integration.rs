//! Against a real `ahnlich-db`. Reads `DBINE_TEST_AHNLICH_URL` (host:port of
//! a server without authentication). Each test makes its own stores
//! (`dbine_it_*`, some in the schema `dbine_it`) and drops them at the end,
//! even when a check fails.
//!
//! ```sh
//! docker run -d --name dbine-test-ahnlich --platform linux/amd64 \
//!   -p 127.0.0.1:25080:1369 ghcr.io/deven96/ahnlich-db:latest \
//!   "ahnlich-db run --host 0.0.0.0 --port 1369"
//! DBINE_TEST_AHNLICH_URL=127.0.0.1:25080 \
//!   cargo test -p dbine-driver-ahnlich --test integration -- --ignored
//! ```

use dbine_driver::{
    kinds, ConnectionConfig, Error, ObjectQuery, ObjectRef, QueryOutcome, Session, VectorElement,
    VectorMeta,
};
use futures::FutureExt;
use serde_json::Value;
use std::panic::AssertUnwindSafe;

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    // The test server has no TLS (it has no authentication).
    c.options.insert("tls".into(), "false".into());
    c.options.insert("schemas".into(), "dbine_it".into());
    c
}

async fn connect(c: &ConnectionConfig) -> Result<Box<dyn Session>, Error> {
    dbine_driver_ahnlich::drivers()[0].connect(c, None).await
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

fn store(schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: Some(schema.into()),
        name: name.into(),
    }
}

async fn drop_all(url: &str, stores: &[&str]) {
    if let Ok(mut s) = connect(&cfg(url, false)).await {
        for n in stores {
            let _ = run(&mut s, &format!("DROPSTORE {n} IF EXISTS")).await;
        }
        let _ = run(&mut s, "DROPSCHEMA dbine_it").await;
    }
}

const SEED: &str = "CREATESTORE dbine_it_core DIMENSION 3 PREDICATES (lang) NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine, maximum_connections: 24})
SET (
  ([0.1, 0.2, 0.3], {title: uno, lang: es, \"key\": k1}),
  ([1, -2.5, 3e-2], {title: \"dos, con coma\", lang: en}),
  ([0.5, 0.5, 0.5], {title: tres, img: /x00ff})
) IN dbine_it_core
CREATESTORE dbine_it_other DIMENSION 2 SCHEMA dbine_it
SET (([1, 2], {a: b})) IN dbine_it_other SCHEMA dbine_it";

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_tree_the_columns_the_console_and_read_only() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_URL not set; skipping");
        return;
    };
    let (a, other) = ("dbine_it_core", "dbine_it_other");
    drop_all(&url, &[a]).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false)).await.expect("connect");
        let version = s.server_version().await.unwrap();
        assert!(version.starts_with("Ahnlich DB "), "{version}");
        // The AI engine on the DB says it's the DB.
        let mut ai = cfg(&url, false);
        ai.driver = "ahnlich-ai".into();
        let e = dbine_driver_ahnlich::drivers()[1].connect(&ai, None).await;
        assert!(matches!(e, Err(Error::Connect(m)) if m.contains("base de Ahnlich")));
        assert_eq!(s.list_databases().await.unwrap(), ["default"]);
        let schemas: Vec<String> = s
            .list_schemas()
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect();
        assert_eq!(schemas, ["public", "dbine_it"]);
        let seeded = run(&mut s, SEED).await.expect("seed");
        // Each SET counts what it wrote.
        let written: Vec<Option<u64>> = seeded.results.iter().map(|r| r.rows_affected).collect();
        assert_eq!(written, [Some(3), Some(1)]);

        // The tree: each schema's stores.
        let objects = s.list_objects().await.unwrap();
        assert!(objects
            .iter()
            .any(|o| o.name == a && o.schema.as_deref() == Some("public") && o.kind == "collection"));
        assert!(objects
            .iter()
            .any(|o| o.name == other && o.schema.as_deref() == Some("dbine_it")));
        let page = s
            .list_objects_page(&ObjectQuery {
                schema: Some("dbine_it".into()),
                kind: Some("collection".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let names_in: Vec<&str> = page.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names_in, [other]);
        let found = s
            .list_objects_page(&ObjectQuery {
                pattern: Some("IT_CO".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(found.objects.iter().any(|o| o.name == a));

        // Columns: the key, the predicate, the sampled values.
        let cols = s.columns(&store("public", a)).await.unwrap();
        let got: Vec<(&str, &str, bool)> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str(), c.primary_key))
            .collect();
        assert_eq!(got[0], ("key", "vector(3)", true));
        assert_eq!(got[1], ("lang", "string", false));
        for c in ["metadata.key", "title", "img"] {
            assert!(got.iter().any(|(n, _, _)| *n == c), "{c}: {got:?}");
        }
        assert_eq!(cols.iter().find(|c| c.name == "img").unwrap().data_type, "image");

        // The definition makes it again, the same.
        let def = s.definition(&store("public", a)).await.unwrap().unwrap();
        // Indexes in one order (the server lists them in any).
        assert_eq!(
            def,
            "CREATESTORE dbine_it_core DIMENSION 3 PREDICATES (lang) NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine, maximum_connections: 24})"
        );
        let def_other = s.definition(&store("dbine_it", other)).await.unwrap().unwrap();
        assert_eq!(def_other, "CREATESTORE dbine_it_other DIMENSION 2 SCHEMA dbine_it");

        // Browsing: the entries as rows, the key marked as a vector.
        let browse = s.browse_query(&store("public", a), 100);
        let out = run(&mut s, &browse).await.unwrap();
        let r = &out.results[0];
        assert_eq!(r.rows.len(), 3);
        assert_eq!(r.columns[0].name, "key");
        assert_eq!(
            r.columns[0].vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        let names_now = names(&out, 0);
        for c in ["img", "lang", "metadata.key", "title"] {
            assert!(names_now.iter().any(|n| n == c), "{c}: {names_now:?}");
        }
        let key_at = |row: &[Value]| row[0].as_str().unwrap().to_string();
        let keys: Vec<String> = r.rows.iter().map(|row| key_at(row)).collect();
        for k in ["[0.1,0.2,0.3]", "[1,-2.5,0.03]", "[0.5,0.5,0.5]"] {
            assert!(keys.iter().any(|x| x == k), "{k}: {keys:?}");
        }
        let title = names_now.iter().position(|n| n == "title").unwrap();
        let img = names_now.iter().position(|n| n == "img").unwrap();
        let row_of = |k: &str| r.rows.iter().find(|row| key_at(row) == k).unwrap();
        assert_eq!(row_of("[1,-2.5,0.03]")[title], Value::from("dos, con coma"));
        assert_eq!(row_of("[0.5,0.5,0.5]")[img], Value::from("0x00FF"));
        // In another schema.
        let q = s.browse_query(&store("dbine_it", other), 10);
        let out = run(&mut s, &q).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1);

        // A ranked search: the similarity, then the values.
        let out = run(
            &mut s,
            &format!("GETSIMN 2 WITH [0.1, 0.2, 0.3] USING cosinesimilarity IN {a} WHERE (lang IN (es, en))"),
        )
        .await
        .unwrap();
        assert_eq!(names(&out, 0)[..2], ["key".to_string(), "similarity".to_string()]);
        assert_eq!(out.results[0].rows.len(), 2);
        assert_eq!(out.results[0].rows[0][0], Value::from("[0.1,0.2,0.3]"));
        assert!(out.results[0].rows[0][1].as_f64().unwrap() > 0.99);
        // With its HNSW index (DBine's `USING hnsw`).
        let out = run(
            &mut s,
            &format!("GETSIMN 1 WITH [0.5, 0.5, 0.5] USING hnsw IN {a}"),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows[0][0], Value::from("[0.5,0.5,0.5]"));
        // A key and a predicate.
        let out = run(&mut s, &format!("GETKEY ([1, -2.5, 0.03]) IN {a}"))
            .await
            .unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        let out = run(&mut s, &format!("GETPRED (lang = es) IN {a}"))
            .await
            .unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        // Stores and the server.
        let out = run(&mut s, "LISTSTORES; INFOSERVER; PING").await.unwrap();
        assert_eq!(out.results.len(), 2);
        assert!(out.results[0]
            .rows
            .iter()
            .any(|row| row[0] == a));
        assert_eq!(out.results[1].rows[0][2], Value::from("Database"));
        let out = run(&mut s, &format!("GETSTORE {a}")).await.unwrap();
        assert_eq!(out.results[0].rows[0][1], Value::from(3));
        assert_eq!(out.results[0].rows[0][3], Value::from(3));
        // Paging with the cursor.
        let out = run(&mut s, &format!("LISTSTOREENTRIES {a} LIMIT 2"))
            .await
            .unwrap();
        assert_eq!(out.results[0].rows.len(), 2);
        let cursor = out
            .log
            .iter()
            .find_map(|l| l.text.split("CURSOR ").nth(1))
            .map(|c| c.trim_end_matches('.').to_string())
            .expect("a next page");
        let out = run(&mut s, &format!("LISTSTOREENTRIES {a} LIMIT 2 CURSOR {cursor}"))
            .await
            .unwrap();
        assert_eq!(out.results[0].rows.len(), 1);

        // Errors: the server's, and the language's, placed.
        let e = run(&mut s, "GETSTORE dbine_it_nope").await.unwrap_err();
        assert!(e.to_string().contains("dbine_it_nope"), "{e}");
        let mut out = QueryOutcome::default();
        let e = s
            .execute("PING\nGETKEY ([1, 2]) dbine_it_core", 10, &mut out)
            .await
            .unwrap_err();
        match e {
            Error::Statement(se) => {
                assert_eq!(se.line, Some(2));
                assert_eq!(se.offset, Some(5 + 16));
                assert!(se.message.contains("IN"), "{}", se.message);
            }
            other => panic!("{other}"),
        }

        // Read-only: reads run, writes are refused before they're sent.
        let mut ro = connect(&cfg(&url, true)).await.unwrap();
        assert!(run(&mut ro, &format!("GETSIMN 1 WITH [1, 2, 3] USING euclideandistance IN {a}"))
            .await
            .is_ok());
        for w in [
            format!("SET (([9, 9, 9], {{a: b}})) IN {a}"),
            format!("DELKEY ([0.1, 0.2, 0.3]) IN {a}"),
            format!("DROPSTORE {a}"),
            format!("CLEARSTORE {a}"),
            format!("CREATEPREDINDEX (title) IN {a}"),
        ] {
            let e = run(&mut ro, &w).await.unwrap_err();
            assert!(e.to_string().contains("solo lectura"), "{w}: {e}");
        }
        let out = run(&mut s, &format!("GETSTORE {a}")).await.unwrap();
        assert_eq!(out.results[0].rows[0][1], Value::from(3), "nothing changed");
    })
    .catch_unwind()
    .await;
    drop_all(&url, &[a]).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
