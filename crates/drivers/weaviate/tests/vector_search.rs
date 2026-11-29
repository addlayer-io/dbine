//! The vector search's `SEARCH`es (`Driver::vector_search`) against a real
//! Weaviate, ignored by default and skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_WEAVIATE_URL=http://127.0.0.1:25067 DBINE_TEST_WEAVIATE_GRPC_PORT=25068 \
//!   cargo test -p dbine-driver-weaviate --test vector_search -- --ignored --nocapture
//! ```
//!
//! It makes `Dbine_e2e_vsearch` (named vectors, cosine and l2-squared) and
//! `Dbine_e2e_vsearch_default` (the default vector) with three objects near
//! `[1,0,0]`, `[0,1,0]` and `[0.9,0.1,0]` and a text each, searches near
//! `[1,0,0]` and checks the order, the distance and score columns, the
//! threshold, the grid's filters (typed by the columns, also on a hybrid
//! search), a hybrid search with each fusion, without a weight and on one
//! property, and that `nearText` asks for the collection's vectorizer. They're dropped first and at the end,
//! also when a check fails.

use dbine_driver::{
    ColumnFilter, ConnectionConfig, Driver, FilterOp, Fusion, ObjectRef, QueryOutcome, Session,
    VectorQuery, VectorSearch,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::sync::Arc;

const NAMED: &str = "Dbine_e2e_vsearch";
const DEFAULT: &str = "Dbine_e2e_vsearch_default";

fn driver() -> Arc<dyn Driver> {
    dbine_driver_weaviate::drivers().remove(0)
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

fn target(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

fn near(column: &str, k: u32) -> VectorSearch {
    VectorSearch {
        column: column.into(),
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

/// The objects' numbers (`n`) and scores of a search's result, in order,
/// checked against the script's direction.
async fn found(
    s: &mut Box<dyn Session>,
    d: &dyn Driver,
    name: &str,
    req: &VectorSearch,
) -> Vec<(i64, f64)> {
    let script = d.vector_search(&target(name), req).unwrap();
    eprintln!("{}", script.text);
    let out = run(s, &script.text).await;
    let r = out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())
        .expect("a result");
    let at = |c: &str| {
        r.columns
            .iter()
            .position(|x| x.name == c)
            .unwrap_or_else(|| panic!("no column {c}: {:?}", r.columns))
    };
    let (n, score) = (at("n"), at(&script.score_column));
    let num = |v: &Value| match v {
        Value::Number(x) => x.as_f64().unwrap(),
        Value::String(t) => t.parse().unwrap(),
        o => panic!("{o}"),
    };
    let got: Vec<(i64, f64)> = r
        .rows
        .iter()
        .map(|row| (num(&row[n]) as i64, num(&row[score])))
        .collect();
    for w in got.windows(2) {
        if script.higher_is_closer {
            assert!(w[0].1 >= w[1].1, "{got:?}");
        } else {
            assert!(w[0].1 <= w[1].1, "{got:?}");
        }
    }
    got
}

/// The columns of the named collection as its describe shows them.
fn typed(mut r: VectorSearch, version: &str) -> VectorSearch {
    for (c, t) in [
        ("id", "uuid"),
        ("n", "int"),
        ("cat", "text"),
        ("body", "text"),
        ("text", "vector(3)"),
        ("l2", "vector(3)"),
    ] {
        r.columns.push(c.into());
        r.column_types.push(t.into());
    }
    r.server_version = Some(version.into());
    r
}

fn eq(column: &str, op: FilterOp, v: Value) -> ColumnFilter {
    ColumnFilter {
        column: column.into(),
        op,
        values: vec![v],
        sql: None,
    }
}

fn ns(got: &[(i64, f64)]) -> Vec<i64> {
    got.iter().map(|r| r.0).collect()
}

async fn drop_all(s: &mut Box<dyn Session>) {
    for c in [NAMED, DEFAULT] {
        let mut out = QueryOutcome::default();
        let _ = s
            .execute(&format!("DELETE /v1/schema/{c}"), 0, &mut out)
            .await;
    }
}

const POINTS: [(i64, &str, &str, &str); 3] = [
    (1, "a", "red shoes", "[1,0,0]"),
    (2, "b", "blue hat", "[0,1,0]"),
    (3, "a", "red hat", "[0.9,0.1,0]"),
];

fn objects(class: &str, vector: impl Fn(&str) -> String) -> String {
    let items: Vec<String> = POINTS
        .iter()
        .map(|(n, cat, body, v)| {
            format!(
                r#"{{"class":"{class}","id":"00000000-0000-0000-0000-00000000000{n}","properties":{{"n":{n},"cat":"{cat}","body":"{body}"}},{}}}"#,
                vector(v)
            )
        })
        .collect();
    format!(
        "POST /v1/batch/objects\n{{\"objects\":[{}]}}",
        items.join(",")
    )
}

const PROPERTIES: &str = r#"[{"name":"n","dataType":["int"]},{"name":"cat","dataType":["text"]},{"name":"body","dataType":["text"]}]"#;

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn weaviate_search() {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let mut cfg = ConnectionConfig {
        driver: "weaviate".into(),
        host: url,
        ..Default::default()
    };
    if let Ok(p) = std::env::var("DBINE_TEST_WEAVIATE_GRPC_PORT") {
        cfg.options.insert("grpc_port".into(), p);
    }
    let d = driver();
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let version = s.server_version().await.unwrap();
    eprintln!("{version}");
    drop_all(&mut s).await;
    let body = async {
        run(
            &mut s,
            &format!(
                r#"POST /v1/schema
{{"class":"{NAMED}","properties":{PROPERTIES},"vectorConfig":{{
  "text":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"hnsw","vectorIndexConfig":{{"distance":"cosine"}}}},
  "l2":{{"vectorizer":{{"none":{{}}}},"vectorIndexType":"flat","vectorIndexConfig":{{"distance":"l2-squared"}}}}}}}}

{}"#,
                objects(NAMED, |v| format!(r#""vectors":{{"text":{v},"l2":{v}}}"#))
            ),
        )
        .await;
        let got = found(&mut s, &*d, NAMED, &near("text", 2)).await;
        assert_eq!(ns(&got), [1, 3]);
        assert!(got[0].1.abs() < 1e-5, "{got:?}");
        // The largest distance.
        let mut r = near("text", 3);
        r.threshold = Some(0.001);
        assert_eq!(ns(&found(&mut s, &*d, NAMED, &r).await), [1]);
        // l2-squared: still a distance, lower is closer.
        let got = found(&mut s, &*d, NAMED, &near("l2", 3)).await;
        assert_eq!(ns(&got), [1, 3, 2]);
        assert!((got[2].1 - 2.0).abs() < 1e-5, "{got:?}");
        // Hybrid: "hat" by BM25 with the vector; keywords alone (alpha 0)
        // rank the two hats first, the vector alone (alpha 1) as above.
        for fusion in [Fusion::Rrf, Fusion::Weighted] {
            let mut r = near("text", 3);
            r.keywords = Some("hat".into());
            r.fusion = Some(fusion);
            r.alpha = Some(0.0);
            let got = ns(&found(&mut s, &*d, NAMED, &r).await);
            assert_eq!(got.len(), 2, "{fusion:?} {got:?}");
            assert!(got.contains(&2) && got.contains(&3), "{fusion:?} {got:?}");
            r.alpha = Some(1.0);
            assert_eq!(
                ns(&found(&mut s, &*d, NAMED, &r).await)[..2],
                [1, 3],
                "{fusion:?}"
            );
        }
        // The grid's filters, typed by the columns.
        let mut r = typed(near("text", 3), &version);
        r.filters = vec![eq("cat", FilterOp::Eq, json!("b"))];
        assert_eq!(ns(&found(&mut s, &*d, NAMED, &r).await), [2]);
        let mut r = typed(near("text", 3), &version);
        r.filters = vec![eq("n", FilterOp::Ge, json!("2"))];
        assert_eq!(ns(&found(&mut s, &*d, NAMED, &r).await), [3, 2]);
        let mut r = typed(near("text", 3), &version);
        r.filters = vec![eq(
            "id",
            FilterOp::Eq,
            json!("00000000-0000-0000-0000-000000000003"),
        )];
        assert_eq!(ns(&found(&mut s, &*d, NAMED, &r).await), [3]);
        // A Like on a text: refused (its tokenization isn't in the request).
        let mut r = typed(near("text", 3), &version);
        r.filters = vec![eq("body", FilterOp::Contains, json!("hat"))];
        assert!(d.vector_search(&target(NAMED), &r).is_err());
        // Hybrid without a weight: both sides count, so the vector's first
        // (no hat) comes after the two hats, not dropped.
        let mut r = typed(near("text", 3), &version);
        r.keywords = Some("hat".into());
        r.fusion = Some(Fusion::Rrf);
        let got = ns(&found(&mut s, &*d, NAMED, &r).await);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[2], 1, "{got:?}");
        // With a filter ("a" is a stopword to Weaviate's word tokenization,
        // which it refuses as a whole search term).
        r.filters = vec![eq("cat", FilterOp::Ne, json!("b"))];
        let mut got = ns(&found(&mut s, &*d, NAMED, &r).await);
        got.sort();
        assert_eq!(got, [1, 3]);
        // Keywords alone, in one property: "hat" is in `body`, not `cat`.
        let mut r = typed(near("text", 3), &version);
        r.keywords = Some("hat".into());
        r.fusion = Some(Fusion::Rrf);
        r.alpha = Some(0.0);
        r.keywords_column = Some("body".into());
        assert_eq!(ns(&found(&mut s, &*d, NAMED, &r).await).len(), 2);
        r.keywords_column = Some("cat".into());
        let script = d.vector_search(&target(NAMED), &r).unwrap();
        let out = run(&mut s, &script.text).await;
        assert!(out.results.iter().all(|x| x.rows.is_empty()), "{script:?}");

        // Text: the collection has no vectorizer, so the server refuses it.
        let mut r = near("text", 1);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        let script = d.vector_search(&target(NAMED), &r).unwrap();
        let mut out = QueryOutcome::default();
        let e = match s.execute(&script.text, 10, &mut out).await {
            Err(e) => e.to_string(),
            Ok(()) => out.error.clone().unwrap_or_default(),
        };
        eprintln!("nearText: {e}");
        assert!(!e.is_empty(), "nearText without a vectorizer ran");

        // The default vector, as the `vector` column.
        run(
            &mut s,
            &format!(
                r#"POST /v1/schema
{{"class":"{DEFAULT}","properties":{PROPERTIES},"vectorizer":"none","vectorIndexConfig":{{"distance":"dot"}}}}

{}"#,
                objects(DEFAULT, |v| format!(r#""vector":{v}"#))
            ),
        )
        .await;
        let got = found(&mut s, &*d, DEFAULT, &near("vector", 3)).await;
        assert_eq!(ns(&got)[0], 1);
        // Dot: the negative dot product.
        assert!((got[0].1 + 1.0).abs() < 1e-5, "{got:?}");
    };
    let res = std::panic::AssertUnwindSafe(body).catch_unwind().await;
    drop_all(&mut s).await;
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}
