//! "Clonar tabla" end to end against a real `ahnlich-db`, through the app's
//! own clone (`dbine_transfer::clone_table`): the generic path (the store's
//! schema, `table_ddl`, the whole read and the bulk load), with no
//! `clone_script` or `copy_native` of the driver's. Reads
//! `DBINE_TEST_AHNLICH_URL`; its stores are `dbine_it_*` and dropped at the
//! end, even when a check fails.

use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use dbine_transfer::clone_table::{
    clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
};
use futures::FutureExt;
use serde_json::Value;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich".into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_ahnlich::drivers().remove(0)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.expect(text);
    out
}

/// The store's entries (each a sorted list of column and cell) and its
/// definition without its name.
async fn state(s: &mut Box<dyn Session>, name: &str) -> (Vec<Vec<(String, Value)>>, String) {
    let out = run(s, &format!("LISTSTOREENTRIES {name} LIMIT 1000")).await;
    let r = &out.results[0];
    let mut rows: Vec<Vec<(String, Value)>> = r
        .rows
        .iter()
        .map(|row| {
            let mut cells: Vec<(String, Value)> = r
                .columns
                .iter()
                .map(|c| c.name.clone())
                .zip(row.iter().cloned())
                .filter(|(_, v)| !v.is_null())
                .collect();
            cells.sort_by(|a, b| a.0.cmp(&b.0));
            cells
        })
        .collect();
    rows.sort_by_key(|r| format!("{r:?}"));
    let out = run(s, &format!("GETSTORE {name}")).await;
    let def = format!(
        "{} {} {}",
        out.results[0].rows[0][3], out.results[0].rows[0][4], out.results[0].rows[0][5]
    );
    (rows, def)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn clone_table_copies_a_store_whole() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_URL not set; skipping");
        return;
    };
    let (a, b) = ("dbine_it_clone", "dbine_it_clone_copia");
    let drop_both = || async {
        if let Ok(mut s) = driver().connect(&cfg(&url), None).await {
            for n in [a, b] {
                let mut out = QueryOutcome::default();
                let _ = s
                    .execute(&format!("DROPSTORE {n} IF EXISTS"), 10, &mut out)
                    .await;
            }
        }
    };
    drop_both().await;
    let result = AssertUnwindSafe(async {
        let mut s = driver().connect(&cfg(&url), None).await.unwrap();
        run(
            &mut s,
            &format!(
                "CREATESTORE {a} DIMENSION 3 PREDICATES (lang, tag) NONLINEARALGORITHMINDEX (kdtree, hnsw {{distance: cosine, maximum_connections: 12}})
SET (
  ([0.1, 0.2, 0.3], {{title: uno, lang: es, \"key\": k}}),
  ([-1, 0.5, 2e-3], {{title: \"dos, con coma\", tag: x, img: /x00ff}}),
  ([3, 3, 3], {{}})
) IN {a}"
            ),
        )
        .await;
        let endpoints = Arc::new(ConfigEndpoints {
            driver: driver(),
            config: cfg(&url),
            database: None,
        });
        let req = CloneRequest {
            source: ObjectRef {
                kind: "collection".into(),
                schema: Some("public".into()),
                name: a.into(),
            },
            new_name: b.into(),
            options: CloneOptions::default(),
        };
        let report = clone_table(endpoints, req, &CloneControl::default(), |_| {})
            .await
            .expect("the clone");
        assert_eq!(report.rows, 3);
        let (ea, da) = state(&mut s, a).await;
        let (eb, db) = state(&mut s, b).await;
        assert_eq!(eb, ea, "the same entries");
        assert_eq!(db, da, "the same dimension and indexes");
    })
    .catch_unwind()
    .await;
    drop_both().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
