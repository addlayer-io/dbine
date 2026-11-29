//! The vector search's queries (`Driver::vector_search`) against Couchbase
//! Server Enterprise 8.0, ignored by default and skipped without its URL:
//!
//! ```sh
//! docker start dbine-test-couchbase-ee   # 25991 / 25993, Administrator / secreto1
//! DBINE_TEST_COUCHBASE_EE_URL=http://localhost:25993 DBINE_TEST_COUCHBASE_EE_MGMT_PORT=25991 \
//!   cargo test -p dbine-driver-couchbase --test vector_search -- --ignored --nocapture
//! ```
//!
//! Three documents (`[1,0,0]`, `[0,1,0]`, `[0.9,0.1,0]`) and a hyperscale
//! index on them; the search near `[1,0,0]` is checked for its order, its
//! distance, a filter (inside the index scan), a threshold and the other
//! similarities. The bucket `dbine_e2e_vsearch` is dropped first and at the
//! end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BUCKET: &str = "dbine_e2e_vsearch";

fn cfg(database: &str) -> Option<ConnectionConfig> {
    let Ok(url) = std::env::var("DBINE_TEST_COUCHBASE_EE_URL") else {
        eprintln!("DBINE_TEST_COUCHBASE_EE_URL not set; skipping");
        return None;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let mut c = ConnectionConfig {
        driver: "couchbase".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("Administrator".into()),
        password: Some("secreto1".into()),
        database: database.into(),
        ..Default::default()
    };
    c.options.insert(
        "mgmt_port".into(),
        std::env::var("DBINE_TEST_COUCHBASE_EE_MGMT_PORT").unwrap_or_else(|_| "8091".into()),
    );
    Some(c)
}

fn target() -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: Some(format!("{BUCKET}._default")),
        name: "items".into(),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    if let Some(e) = out.error.take() {
        panic!("{text}: {e}");
    }
    out
}

/// Retries `text` while the new bucket and collection settle.
async fn run_settled(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let start = Instant::now();
    loop {
        let mut out = QueryOutcome::default();
        match s.execute(text, 1000, &mut out).await {
            Ok(()) if out.error.is_none() => return out,
            r if start.elapsed() < Duration::from_secs(90) => {
                eprintln!("retrying: {:?} {:?}", r.err(), out.error);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            r => panic!("{text}: {:?} {:?}", r.err(), out.error),
        }
    }
}

/// The ids and distances of a search's result, in order (closest first).
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(String, f64)> {
    let script = d.vector_search(&target(), req).unwrap();
    eprintln!("{}", script.text);
    let out = run(s, &script.text).await;
    let r = &out.results[0];
    let at = |name: &str| {
        r.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or_else(|| panic!("no column {name}: {:?}", r.columns))
    };
    let (id, dist) = (at("_id"), at(&script.score_column));
    assert!(!script.higher_is_closer);
    let got: Vec<(String, f64)> = r
        .rows
        .iter()
        .map(|row| {
            (
                row[id].as_str().unwrap().to_string(),
                row[dist]
                    .as_f64()
                    .unwrap_or_else(|| panic!("{}", row[dist])),
            )
        })
        .collect();
    for w in got.windows(2) {
        assert!(w[0].1 <= w[1].1, "{got:?}");
    }
    got
}

fn ids(got: &[(String, f64)]) -> Vec<&str> {
    got.iter().map(|r| r.0.as_str()).collect()
}

fn near(k: u32) -> VectorSearch {
    VectorSearch {
        column: "emb".into(),
        query: VectorQuery::Dense {
            values: vec![1.0, 0.0, 0.0],
        },
        k,
        metric: None,
        threshold: None,
        filters: vec![],
        keywords: None,
        fusion: None,
        alpha: None,
        column_type: None,
        index: None,
        columns: vec![],
        column_types: vec![],
        keywords_column: None,
        server_version: None,
    }
}

#[tokio::test]
#[ignore]
async fn couchbase_search() {
    let Some(c) = cfg("") else {
        return;
    };
    let d: Arc<dyn Driver> = dbine_driver_couchbase::drivers().remove(0);
    let mut admin = d.connect(&c, None).await.expect("connect");
    let _ = admin.drop_database(BUCKET).await;
    admin.create_database(BUCKET).await.expect("bucket");
    let body = async move {
        let mut s = d
            .connect(&cfg(BUCKET).unwrap(), Some(BUCKET))
            .await
            .unwrap();
        let ks = format!("`{BUCKET}`.`_default`.`items`");
        run_settled(&mut s, &format!("CREATE COLLECTION {ks}")).await;
        run_settled(
            &mut s,
            &format!("UPSERT INTO {ks} (KEY, VALUE) VALUES (\"1\", {{\"cat\": \"a\", \"emb\": [1, 0, 0]}}), VALUES (\"2\", {{\"cat\": \"b\", \"emb\": [0, 1, 0]}}), VALUES (\"3\", {{\"cat\": \"a\", \"emb\": [0.9, 0.1, 0]}})"),
        )
        .await;
        run_settled(
            &mut s,
            &format!("CREATE VECTOR INDEX `vix` ON {ks}(`emb` VECTOR) INCLUDE (`cat`) WITH {{\"dimension\": 3, \"similarity\": \"COSINE\", \"description\": \"IVF1,SQ8\"}}"),
        )
        .await;
        for _ in 0..120 {
            let out = run(
                &mut s,
                &format!("SELECT RAW i.state FROM system:indexes AS i WHERE i.bucket_id = \"{BUCKET}\" AND i.name = \"vix\""),
            )
            .await;
            if out.results[0].rows.first().map(|r| &r[0]) == Some(&json!("online")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let got = found(&mut s, &*d, &near(2)).await;
        assert_eq!(ids(&got), ["1", "3"]);
        assert!(got[0].1.abs() < 1e-3, "{got:?}");
        // The cosine index serves it.
        let script = d.vector_search(&target(), &near(2)).unwrap();
        let plan = run(&mut s, &format!("EXPLAIN {}", script.text)).await;
        let plan = format!("{:?}", plan.results);
        assert!(
            plan.contains("index_vector") && plan.contains("vix"),
            "{plan}"
        );

        // A filter on the index's INCLUDE field.
        let mut r = near(3);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, &r).await), ["2"]);
        let mut r = near(3);
        r.threshold = Some(0.01);
        assert_eq!(ids(&found(&mut s, &*d, &r).await), ["1", "3"]);
        // Other similarities: computed by the server without the index.
        for (m, best) in [("l2", 0.0), ("l2_squared", 0.0), ("ip", -1.0)] {
            let mut r = near(3);
            r.metric = Some(m.into());
            let got = found(&mut s, &*d, &r).await;
            assert_eq!(ids(&got), ["1", "3", "2"], "{m}");
            assert!((got[0].1 - best).abs() < 1e-9, "{m}: {got:?}");
        }
        // The session's version: 8.0's approximate function. As 7.6.6
        // (no GSI vector index) the exact one, which 8.0 also has: the
        // same order and distances.
        let version = s.server_version().await.unwrap();
        eprintln!("server: {version}");
        let mut r = near(3);
        r.server_version = Some(version);
        let script = d.vector_search(&target(), &r).unwrap();
        assert!(script.text.contains("APPROX_VECTOR_DISTANCE("));
        let approx = found(&mut s, &*d, &r).await;
        r.server_version = Some("Couchbase Server 7.6.6-5506-enterprise".into());
        let script = d.vector_search(&target(), &r).unwrap();
        assert!(!script.text.contains("APPROX_") && script.text.contains("VECTOR_DISTANCE("));
        let exact = found(&mut s, &*d, &r).await;
        assert_eq!(ids(&exact), ["1", "3", "2"]);
        for (a, e) in approx.iter().zip(&exact) {
            assert!((a.1 - e.1).abs() < 1e-3, "{approx:?} / {exact:?}");
        }
        r.server_version = Some("Couchbase Server 7.2.4-7070-enterprise".into());
        let e = d.vector_search(&target(), &r).unwrap_err().to_string();
        assert!(e.contains("7.6.6"), "{e}");
        // The index's similarity when none is asked for: an L2 index's.
        let mut r = near(3);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("vix".into()),
            metric: Some("l2".into()),
            algorithm: None,
        });
        let got = found(&mut s, &*d, &r).await;
        assert_eq!(ids(&got), ["1", "3", "2"]);
        assert!((got[2].1 - 2f64.sqrt()).abs() < 1e-6, "{got:?}");

        // The document's fields come with the distance.
        let out = run(&mut s, &d.vector_search(&target(), &near(1)).unwrap().text).await;
        let names: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        for n in ["_id", "cat", "emb", "_distance"] {
            assert!(names.contains(&n), "{names:?}");
        }
    };
    // In its own task, so the bucket is dropped also when a check fails.
    let res = tokio::spawn(body).await;
    admin.drop_database(BUCKET).await.expect("drop bucket");
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}
