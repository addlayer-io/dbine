//! The vector search's queries (`Driver::vector_search`) against real
//! servers, ignored by default and skipped without their URL:
//!
//! ```sh
//! docker start dbine-test-neo4j dbine-test-memgraph
//! DBINE_TEST_NEO4J_URL=neo4j:dbine-test-pass@localhost:17687 DBINE_TEST_MEMGRAPH_URL=localhost:27687 \
//!   cargo test -p dbine-driver-neo4j --test vector_search -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Three nodes of the label `DbineE2eVsearch` (`[1,0,0]`, `[0,1,0]`,
//! `[0.9,0.1,0]`) and a vector index on them; the search near `[1,0,0]` is
//! checked for its order, its score, a filter, a threshold, the exact
//! search and (Neo4j) the index's. The nodes and the index are dropped first
//! and at the end, also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const LABEL: &str = "DbineE2eVsearch";
const INDEX: &str = "dbine_e2e_vsearch";

fn cfg(driver: &str, url: &str) -> ConnectionConfig {
    let (auth, hp) = url
        .rsplit_once('@')
        .map_or((None, url), |(a, h)| (Some(a), h));
    let (host, port) = hp.rsplit_once(':').unwrap();
    let (user, pass) = auth
        .and_then(|a| a.split_once(':'))
        .map_or((None, None), |(u, p)| {
            (Some(u.to_string()), Some(p.to_string()))
        });
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: user,
        password: pass,
        ..Default::default()
    }
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_neo4j::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    if let Err(e) = s.execute(text, 1000, &mut out).await {
        panic!("{text}: {e}");
    }
    if let Some(e) = &out.error {
        panic!("{text}: {e}");
    }
    out
}

async fn quiet(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    let _ = s.execute(text, 0, &mut out).await;
}

fn target() -> ObjectRef {
    ObjectRef {
        kind: "label".into(),
        schema: None,
        name: LABEL.into(),
    }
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

/// The ids and scores of a search, in order (closest first); each row has
/// the node.
async fn found(s: &mut Box<dyn Session>, d: &dyn Driver, req: &VectorSearch) -> Vec<(i64, f64)> {
    let script = d.vector_search(&target(), req).unwrap();
    eprintln!("{}", script.text);
    let out = run(s, &script.text).await;
    let r = &out.results[0];
    let at = |name: &str| r.columns.iter().position(|c| c.name == name).unwrap();
    let (node, score) = (at("n"), at(&script.score_column));
    let got: Vec<(i64, f64)> = r
        .rows
        .iter()
        .map(|row| {
            let n: Value = match &row[node] {
                Value::String(t) => serde_json::from_str(t).unwrap(),
                v => v.clone(),
            };
            let id = n["~properties"]["id"]
                .as_i64()
                .unwrap_or_else(|| panic!("{n}"));
            (id, row[score].as_f64().unwrap())
        })
        .collect();
    assert!(script.higher_is_closer);
    for w in got.windows(2) {
        assert!(w[0].1 >= w[1].1, "{got:?}");
    }
    got
}

fn ids(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

async fn nodes(s: &mut Box<dyn Session>) {
    run(
        s,
        &format!("CREATE (:{LABEL} {{id: 1, cat: 'a', emb: [1.0, 0.0, 0.0]}}), (:{LABEL} {{id: 2, cat: 'b', emb: [0.0, 1.0, 0.0]}}), (:{LABEL} {{id: 3, cat: 'a', emb: [0.9, 0.1, 0.0]}})"),
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn neo4j_search() {
    let Ok(url) = std::env::var("DBINE_TEST_NEO4J_URL") else {
        eprintln!("DBINE_TEST_NEO4J_URL not set; skipping");
        return;
    };
    let d = driver("neo4j");
    let mut s = d.connect(&cfg("neo4j", &url), None).await.unwrap();
    let cleanup = [
        format!("DROP INDEX {INDEX} IF EXISTS"),
        format!("MATCH (n:{LABEL}) DETACH DELETE n"),
    ];
    for c in &cleanup {
        quiet(&mut s, c).await;
    }
    let d2 = d.clone();
    let body = async move {
        let d = d2;
        nodes(&mut s).await;
        // Exact, before any index: cosine and Euclidean, a filter, a threshold.
        let got = found(&mut s, &*d, &near(2)).await;
        assert_eq!(ids(&got), [1, 3]);
        assert!((got[0].1 - 1.0).abs() < 1e-6, "{got:?}");
        let mut r = near(3);
        r.metric = Some("l2".into());
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3, 2]);
        let mut r = near(3);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [2]);
        let mut r = near(3);
        r.threshold = Some(0.99);
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);

        // With the label's index, once the catalog is read: queryNodes.
        run(
            &mut s,
            &format!("CREATE VECTOR INDEX {INDEX} FOR (n:{LABEL}) ON (n.emb) OPTIONS {{indexConfig: {{`vector.dimensions`: 3, `vector.similarity_function`: 'cosine'}}}}"),
        )
        .await;
        run(&mut s, "CALL db.awaitIndexes(60)").await;
        s.list_objects().await.unwrap();
        let script = d.vector_search(&target(), &near(2)).unwrap();
        assert!(
            script.text.contains("queryNodes('dbine_e2e_vsearch'"),
            "{}",
            script.text
        );
        let mut got = Vec::new();
        for _ in 0..60 {
            got = found(&mut s, &*d, &near(2)).await;
            if got.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert_eq!(ids(&got), [1, 3]);
        assert!((got[0].1 - 1.0).abs() < 1e-6, "{got:?}");
        let mut r = near(3);
        r.threshold = Some(0.99);
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);

        // The session's version: the same queries.
        let version = s.server_version().await.unwrap();
        eprintln!("server: {version}");
        let mut r = near(2);
        r.server_version = Some(version.clone());
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("a")],
            sql: None,
        }];
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
        // As 5.13: the index without filters; a filter needs 5.18's
        // functions.
        r.server_version = Some("Neo4j 5.13.0 community".into());
        let e = d.vector_search(&target(), &r).unwrap_err().to_string();
        assert!(e.contains("5.18"), "{e}");
        r.filters.clear();
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
        // The request's index (the describe), preferred over the noted one.
        let mut r = near(2);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some(INDEX.into()),
            metric: Some("cosine".into()),
            algorithm: None,
        });
        r.server_version = Some(version);
        let script = d.vector_search(&target(), &r).unwrap();
        assert!(script.text.starts_with("CALL db.index.vector.queryNodes"));
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
    };
    let res = tokio::spawn(body).await;
    let mut s = d.connect(&cfg("neo4j", &url), None).await.unwrap();
    for c in &cleanup {
        quiet(&mut s, c).await;
    }
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test]
#[ignore]
async fn memgraph_search() {
    let Ok(url) = std::env::var("DBINE_TEST_MEMGRAPH_URL") else {
        eprintln!("DBINE_TEST_MEMGRAPH_URL not set; skipping");
        return;
    };
    let d = driver("memgraph");
    let mut s = d.connect(&cfg("memgraph", &url), None).await.unwrap();
    let cleanup = [
        format!("DROP VECTOR INDEX {INDEX}"),
        format!("MATCH (n:{LABEL}) DETACH DELETE n"),
    ];
    for c in &cleanup {
        quiet(&mut s, c).await;
    }
    let d2 = d.clone();
    let body = async move {
        let d = d2;
        // No index: no rows.
        nodes(&mut s).await;
        assert!(found(&mut s, &*d, &near(2)).await.is_empty());
        run(
            &mut s,
            &format!("CREATE VECTOR INDEX {INDEX} ON :{LABEL}(emb) WITH CONFIG {{\"dimension\": 3, \"capacity\": 100, \"metric\": \"cos\"}}"),
        )
        .await;
        // The index takes the nodes made before it.
        let got = found(&mut s, &*d, &near(2)).await;
        assert_eq!(ids(&got), [1, 3], "{got:?}");
        assert!((got[0].1 - 1.0).abs() < 1e-3, "{got:?}");
        let mut r = near(3);
        r.threshold = Some(0.9);
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
        // The request's index by its name, with the session's version; a
        // version before 3.0 is refused.
        let version = s.server_version().await.unwrap();
        eprintln!("server: {version}");
        let mut r = near(2);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some(INDEX.into()),
            metric: Some("cos".into()),
            algorithm: None,
        });
        r.server_version = Some(version);
        let script = d.vector_search(&target(), &r).unwrap();
        assert!(script
            .text
            .starts_with("CALL vector_search.search('dbine_e2e_vsearch'"));
        assert_eq!(ids(&found(&mut s, &*d, &r).await), [1, 3]);
        r.server_version = Some("Memgraph 2.22.0".into());
        let e = d.vector_search(&target(), &r).unwrap_err().to_string();
        assert!(e.contains("3.0"), "{e}");
    };
    let res = tokio::spawn(body).await;
    let mut s = d.connect(&cfg("memgraph", &url), None).await.unwrap();
    for c in &cleanup {
        quiet(&mut s, c).await;
    }
    if let Err(e) = res {
        std::panic::resume_unwind(e.into_panic());
    }
}
