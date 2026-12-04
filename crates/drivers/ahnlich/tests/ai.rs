//! Against a real AI proxy, `ahnlich-ai`, with its own `ahnlich-db` behind
//! it and only the model these tests use (all-minilm-l6-v2, about 90 MB,
//! downloaded the first time). Reads `DBINE_TEST_AHNLICH_AI_URL`. Each test
//! makes its own stores (`dbine_ai_*`) and drops them at the end, even when
//! a check fails.
//!
//! ```sh
//! docker network create dbine-test-ahnlich-net
//! docker run -d --name dbine-test-ahnlich-ai-db --platform linux/amd64 \
//!   --network dbine-test-ahnlich-net ghcr.io/deven96/ahnlich-db:latest \
//!   "ahnlich-db run --host 0.0.0.0 --port 1369"
//! docker run -d --name dbine-test-ahnlich-ai --platform linux/amd64 \
//!   --network dbine-test-ahnlich-net -p 127.0.0.1:25081:1370 \
//!   ghcr.io/deven96/ahnlich-ai:latest \
//!   "ahnlich-ai run --host 0.0.0.0 --port 1370 --db-host dbine-test-ahnlich-ai-db --supported-models all-minilm-l6-v2"
//! DBINE_TEST_AHNLICH_AI_URL=127.0.0.1:25081 \
//!   cargo test -p dbine-driver-ahnlich --test ai -- --ignored
//! ```

use dbine_driver::health::Severity;
use dbine_driver::{kinds, ConnectionConfig, Driver, Error, ObjectRef, QueryOutcome, Session};
use futures::FutureExt;
use serde_json::{json, Value};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

fn cfg(url: &str, read_only: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich-ai".into(),
        host: url.into(),
        read_only,
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_ahnlich::drivers()
        .into_iter()
        .find(|d| d.info().id == "ahnlich-ai")
        .expect("the AI engine")
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn store(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: Some("public".into()),
        name: name.into(),
    }
}

fn col(out: &QueryOutcome, name: &str) -> usize {
    out.results[0]
        .columns
        .iter()
        .position(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn texts_embedded_searched_edited_and_read_only() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_AI_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_AI_URL not set; skipping");
        return;
    };
    let name = "dbine_ai_docs";
    let drop = || async {
        if let Ok(mut s) = driver().connect(&cfg(&url, false), None).await {
            let _ = run(&mut s, &format!("DROPSTORE {name} IF EXISTS")).await;
        }
    };
    drop().await;
    let result = AssertUnwindSafe(async {
        let mut s = driver().connect(&cfg(&url, false), None).await.expect("connect");
        assert!(s.server_version().await.unwrap().starts_with("Ahnlich AI "));
        // The DB driver refuses the proxy, and this one the DB (said in each).
        let db = dbine_driver_ahnlich::drivers()[0].connect(&{
            let mut c = cfg(&url, false);
            c.driver = "ahnlich".into();
            c
        }, None).await;
        assert!(matches!(db, Err(Error::Connect(m)) if m.contains("proxy de IA")));

        run(
            &mut s,
            &format!(
                "CREATESTORE {name} QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang) STOREORIGINAL\n\
                 SET (([the dog barks at the mailman], {{lang: en}}), ([el gato duerme en el sofá], {{lang: es}}), ([stock prices fell sharply today], {{lang: en, topic: finance}})) IN {name}"
            ),
        )
        .await
        .expect("seed");

        // The tree, the columns, the definition.
        let objects = s.list_objects().await.unwrap();
        assert!(objects.iter().any(|o| o.name == name));
        let cols = s.columns(&store(name)).await.unwrap();
        assert_eq!(
            (cols[0].name.as_str(), cols[0].data_type.as_str(), cols[0].primary_key),
            ("key", "string", true)
        );
        assert!(cols.iter().any(|c| c.name == "topic"));
        let def = s.definition(&store(name)).await.unwrap().unwrap();
        assert_eq!(
            def,
            format!("CREATESTORE {name} QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang) STOREORIGINAL")
        );

        // A search by meaning: the dog first for an animal question.
        let out = run(
            &mut s,
            &format!("GETSIMN 2 WITH [which animal is making noise] USING cosinesimilarity IN {name} WHERE (lang = en)"),
        )
        .await
        .unwrap();
        let (k, sim) = (col(&out, "key"), col(&out, "similarity"));
        assert_eq!(out.results[0].rows[0][k], json!("the dog barks at the mailman"));
        assert!(out.results[0].rows[0][sim].as_f64().unwrap() > out.results[0].rows[1][sim].as_f64().unwrap());
        // By key, by predicate, browsing.
        let out = run(&mut s, &format!("GETKEY ([el gato duerme en el sofá]) IN {name}")).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        let out = run(&mut s, &format!("GETPRED (lang = en) IN {name}")).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 2);
        let browse = s.browse_query(&store(name), 50);
        let out = run(&mut s, &browse).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 3);
        let out = run(&mut s, &format!("GETSTORE {name}; LISTSTORES")).await.unwrap();
        assert_eq!(out.results[0].rows[0][1], json!("all-minilm-l6-v2"));

        // The grid's edits, as the driver writes them, run.
        let d = driver();
        let types = out_types();
        let target = store(name);
        let ins = d
            .insert_script_typed(&target, &types, &[vec![json!("a red apple"), json!("en")]])
            .unwrap();
        run(&mut s, &ins).await.expect("insert");
        let change = dbine_driver::RowChange {
            key: vec![("key".into(), json!("a red apple"))],
            set: vec![("key".into(), json!("a green apple"))],
            row: vec![("key".into(), json!("a red apple")), ("lang".into(), json!("en"))], ..Default::default()
        };
        let upd = d.update_script_typed(&target, &[change], &types).unwrap();
        run(&mut s, &upd).await.expect("update");
        let out = run(&mut s, &format!("GETKEY ([a green apple]) IN {name}")).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        let del = d
            .delete_script_typed(&target, &[vec![("key".into(), json!("a green apple"))]], &types)
            .unwrap();
        let out = run(&mut s, &del).await.expect("delete");
        assert_eq!(out.results[0].rows_affected, Some(1));
        let out = run(&mut s, &format!("GETPRED (lang = en) IN {name}")).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 2, "the apple is gone");

        // The proxy's UPSERT: the entry a condition matches, its input changed.
        let out = run(
            &mut s,
            &format!("UPSERT ([the cat sleeps on the sofa], NONE) WHERE (lang = es) IN {name}"),
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows_affected, Some(1));
        let out = run(&mut s, &format!("GETPRED (lang = es) IN {name}")).await.unwrap();
        assert_eq!(out.results[0].rows[0][0], json!("the cat sleeps on the sofa"));

        // Operations.
        let m = s.monitor().await.unwrap();
        assert!(m.metrics.iter().any(|x| x.key == "entries" && x.value >= Some(3.0)));
        let checks = s.health_checks("default").await.unwrap();
        assert!(checks.iter().any(|c| c.id == "ping" && c.severity == Severity::Ok));
        let r = s.index_usage(&store(name)).await.unwrap().unwrap();
        assert!(r.indexes[0].kind.contains("all-minilm-l6-v2"), "{:?}", r.indexes[0]);
        assert!(r.indexes.iter().any(|i| i.name == "lang"));
        let p = s.database_properties("default").await.unwrap();
        assert!(p.info.iter().any(|i| i.label == "Almacenes"));
        assert!(!s.processes().await.unwrap().is_empty());
        assert!(s.function_catalog().await.unwrap().iter().any(|f| f.name == "QUERYMODEL"));

        // Read-only: searches run, writes don't.
        let mut ro = driver().connect(&cfg(&url, true), None).await.unwrap();
        assert!(run(&mut ro, &format!("GETSIMN 1 WITH [money] USING cosinesimilarity IN {name}")).await.is_ok());
        for w in [
            format!("SET (([x], {{lang: en}})) IN {name}"),
            format!("DELKEY ([el gato duerme en el sofá]) IN {name}"),
            format!("DROPSTORE {name}"),
            "PURGESTORES".to_string(),
            format!("UPSERT (NONE, {{lang: x}}) WHERE (lang = es) IN {name}"),
        ] {
            let e = run(&mut ro, &w).await.unwrap_err();
            assert!(e.to_string().contains("solo lectura"), "{w}: {e}");
        }
        let _: Value = json!(null);
    })
    .catch_unwind()
    .await;
    drop().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn out_types() -> Vec<dbine_driver::ResultColumn> {
    vec![
        dbine_driver::ResultColumn::new("key", "string"),
        dbine_driver::ResultColumn::new("lang", "string"),
    ]
}

/// Schema compare's sync on the proxy: predicate and algorithm indexes
/// change in place; another model is a warning and nothing runs for it.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn schema_sync_changes_indexes_in_place() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_AI_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_AI_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_ai_sync_a", "dbine_ai_sync_b");
    let drop = || async {
        if let Ok(mut s) = driver().connect(&cfg(&url, false), None).await {
            for n in [a, b] {
                let _ = run(&mut s, &format!("DROPSTORE {n} IF EXISTS")).await;
            }
        }
    };
    drop().await;
    let result = AssertUnwindSafe(async {
        let mut s = driver().connect(&cfg(&url, false), None).await.unwrap();
        run(
            &mut s,
            &format!(
                "CREATESTORE {a} QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang, autor) NONLINEARALGORITHMINDEX (kdtree) STOREORIGINAL\n\
                 SET (([the dog barks], {{lang: en, autor: ana}})) IN {a}\n\
                 CREATESTORE {b} QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang, tema) NONLINEARALGORITHMINDEX (hnsw {{distance: cosine}}) STOREORIGINAL"
            ),
        )
        .await
        .unwrap();
        let tables = s.database_schema().await.unwrap();
        let of = |n: &str| tables.iter().find(|t| t.name == n).cloned().unwrap();
        let old = of(a);
        let mut new = of(b);
        new.name = a.into();
        let d = driver();
        assert!(d.supports_schema_sync());
        let sync = d
            .sync_script(&[dbine_driver::TableChange::Alter { old: old.clone(), new: new.clone() }])
            .unwrap();
        assert!(sync.warnings.is_empty(), "{:?}", sync.warnings);
        for st in &sync.statements {
            run(&mut s, st).await.unwrap_or_else(|e| panic!("{st}: {e}"));
        }
        let back = s.database_schema().await.unwrap();
        let now = back.iter().find(|t| t.name == a).unwrap();
        let preds = |t: &dbine_driver::TableSchema| {
            let mut p: Vec<String> = t.indexes.iter().map(|i| i.columns.join(",")).collect();
            p.sort();
            p
        };
        assert_eq!(preds(now), ["lang", "tema"]);
        assert_eq!(now.options.get("algorithm_indexes"), new.options.get("algorithm_indexes"));
        // The entries stayed.
        let out = run(&mut s, &format!("GETKEY ([the dog barks]) IN {a}")).await.unwrap();
        assert_eq!(out.results[0].rows.len(), 1);
        // Another model: said, nothing to run.
        let mut other = now.clone();
        other.options.insert("index_model".into(), "bge-base-en-v1.5".into());
        let sync = d
            .sync_script(&[dbine_driver::TableChange::Alter { old: now.clone(), new: other }])
            .unwrap();
        assert!(sync.statements.is_empty());
        assert!(sync.warnings[0].contains("bge-base-en-v1.5"), "{:?}", sync.warnings);
    })
    .catch_unwind()
    .await;
    drop().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
