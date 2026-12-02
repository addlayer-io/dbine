//! The vector search's requests (`Driver::vector_search`) against a real
//! HelixDB, ignored by default and skipped without its URL:
//!
//! ```sh
//! docker run -d --name dbine-test-helixdb -p 127.0.0.1:25096:8080 ghcr.io/helixdb/helixdb:v0.0.19
//! DBINE_TEST_HELIXDB_URL=http://127.0.0.1:25096 \
//!   cargo test -p dbine-driver-helixdb --test vector_search -- --ignored
//! ```
//!
//! It makes node labels `dbine_it_vs_*` with a vector index of each metric
//! (cosine, Euclidean, Manhattan) and three nodes near `[1,0,0]`, and an
//! edge label with the same three vectors on its edges; searches near
//! `[1,0,0]` as the app asks (the describe's index and columns) on a
//! read-only connection, and checks the order, the `$distance` column and
//! its direction (HelixDB's distance of each metric), `k`, the threshold
//! and the grid's filters. Their elements and indexes are dropped first
//! and at the end, also when a check fails.

mod common;

use common::*;
use dbine_driver::{
    ColumnFilter, Driver, FilterOp, ObjectRef, QueryOutcome, SearchIndex, Session, TableSchema,
    VectorElement, VectorMeta, VectorQuery, VectorSearch, VectorSearchScript,
};
use futures::FutureExt;
use serde_json::{json, Value};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

const COSINE: &str = "dbine_it_vs_cosine";
const L2: &str = "dbine_it_vs_l2";
const L1: &str = "dbine_it_vs_l1";
/// The edges' ends, and the edge label.
const END: &str = "dbine_it_vs_end";
const LINKS: &str = "dbine_it_vs_links";

/// The three vectors, in the order of their distance to `[1,0,0]`, with
/// each one's title and `n`.
const ROWS: [(&str, i64, [f32; 3]); 3] = [
    ("near", 1, [1.0, 0.0, 0.0]),
    ("mid", 2, [0.9, 0.1, 0.0]),
    ("far", 3, [0.7, 0.3, 0.0]),
];

fn driver() -> Arc<dyn Driver> {
    dbine_driver_helixdb::drivers().remove(0)
}

fn index_spec(entity: &str, label: &str, property: &str, metric: &str) -> String {
    format!(
        r#"{{"{entity}_vector":{{"label":"{label}","property":"{property}","dimension":3,"metric":"{metric}"}}}}"#
    )
}

fn specs() -> Vec<String> {
    vec![
        index_spec("node", COSINE, "emb", "cosine"),
        index_spec("node", L2, "emb", "euclidean"),
        index_spec("node", L1, "emb", "manhattan"),
        index_spec("edge", LINKS, "v", "cosine"),
    ]
}

fn f32s(v: [f32; 3]) -> String {
    format!(
        r#"{{"value":{{"f32_array":[{},{},{}]}}}}"#,
        v[0], v[1], v[2]
    )
}

async fn seed(s: &mut Box<dyn Session>) {
    for spec in specs() {
        run(s, &create_index(&spec)).await.expect("index");
    }
    let mut entries = Vec::new();
    for label in [COSINE, L2, L1] {
        for (title, n, v) in ROWS {
            entries.push(format!(
                r#"{{"query":{{"name":"{label}_{title}","root":{{"add_n":{{"label":"{label}","properties":[["title",{{"value":{{"string":"{title}"}}}}],["n",{{"value":{{"i64":{n}}}}}],["emb",{}]]}}}}}}}}"#,
                f32s(v)
            ));
        }
    }
    entries.push(format!(
        r#"{{"query":{{"name":"end","root":{{"add_n":{{"label":"{END}","properties":[]}}}}}}}}"#
    ));
    for (title, n, v) in ROWS {
        entries.push(format!(
            r#"{{"query":{{"name":"e_{title}","root":{{"add_e":{{"input":{{"nodes":{{"reference":{{"var":"end"}}}}}},"label":"{LINKS}","to":{{"var":"end"}},"properties":[["w",{{"value":{{"i64":{n}}}}}],["v",{}]]}}}}}}}}"#,
            f32s(v)
        ));
    }
    run(
        s,
        &format!(
            r#"POST /v2/query
{{"request_type":"write","query":{{"write":{{"entries":[{}],"returns":["end"]}}}}}}"#,
            entries.join(",")
        ),
    )
    .await
    .expect("seed");
}

/// The table of `label` as the app reads it (`database_schema`) once its
/// vector index answers with its metric: index builds are asynchronous.
async fn table(url: &str, kind: &str, label: &str) -> TableSchema {
    let start = Instant::now();
    loop {
        // A new session each time: a session keeps the indexes it found.
        let mut s = connect(&cfg(url, true)).await.unwrap();
        let ready = s
            .database_schema()
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.name == label && t.kind == kind)
            .filter(|t| {
                t.indexes
                    .iter()
                    .any(|i| i.vector.as_ref().is_some_and(|v| v.metric.is_some()))
            });
        if let Some(t) = ready {
            return t;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for the vector index of {label}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// A search of `column` near `[1,0,0]` with the app's hints from `table`.
fn request(table: &TableSchema, column: &str, k: u32) -> VectorSearch {
    let index = table
        .indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.iter().any(|c| c == column))
        .map(|i| SearchIndex {
            name: Some(i.name.clone()),
            metric: i.vector.as_ref().and_then(|v| v.metric.clone()),
            algorithm: i.vector.as_ref().and_then(|v| v.algorithm.clone()),
        });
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
        column_type: Some(VectorMeta::dense(Some(3), VectorElement::F32)),
        index,
        columns: table.columns.iter().map(|c| c.name.clone()).collect(),
        column_types: table.columns.iter().map(|c| c.data_type.clone()).collect(),
        keywords_column: None,
        server_version: None,
    }
}

fn filter(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
    ColumnFilter {
        column: column.into(),
        op,
        values,
        sql: None,
    }
}

/// One search's rows, by name: the script, the column names, the value of
/// `key` and the score of each row, in order.
struct Hits {
    script: VectorSearchScript,
    out: QueryOutcome,
    keys: Vec<Value>,
    scores: Vec<f64>,
}

/// The script of `req` over `target`, run as the app runs a read: on a
/// read-only connection. The scores keep the script's direction and
/// threshold.
async fn search(
    s: &mut Box<dyn Session>,
    target: &ObjectRef,
    req: &VectorSearch,
    key: &str,
) -> Hits {
    let script = driver().vector_search(target, req).unwrap();
    let out = run(s, &script.text)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", script.text));
    assert_eq!(out.results.len(), 1, "{}", script.text);
    let r = &out.results[0];
    let at = |n: &str| {
        r.columns
            .iter()
            .position(|c| c.name == n)
            .unwrap_or_else(|| panic!("{}: no column {n} in {:?}", script.text, r.columns))
    };
    let (k, score) = (at(key), at(&script.score_column));
    let keys: Vec<Value> = r.rows.iter().map(|row| row[k].clone()).collect();
    let scores: Vec<f64> = r
        .rows
        .iter()
        .map(|row| row[score].as_f64().unwrap())
        .collect();
    for w in scores.windows(2) {
        if script.higher_is_closer {
            assert!(w[0] >= w[1], "{}: {scores:?}", script.text);
        } else {
            assert!(w[0] <= w[1], "{}: {scores:?}", script.text);
        }
    }
    if let Some(t) = req.threshold {
        for v in &scores {
            if script.higher_is_closer {
                assert!(*v >= t, "{}: {v} below {t}", script.text);
            } else {
                assert!(*v <= t, "{}: {v} above {t}", script.text);
            }
        }
    }
    Hits {
        script,
        out,
        keys,
        scores,
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-5
}

fn titles(v: &[&str]) -> Vec<Value> {
    v.iter().map(|t| json!(t)).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_search_ranks_by_helixdbs_distance() {
    let Some(url) = url() else { return };
    let spec_list = specs();
    let specs_ref: Vec<&str> = spec_list.iter().map(String::as_str).collect();
    let nodes = [COSINE, L2, L1, END];
    clean(&url, &nodes, &[LINKS], &specs_ref).await;
    let result = AssertUnwindSafe(async {
        let mut w = connect(&cfg(&url, false)).await.expect("connect");
        seed(&mut w).await;
        let mut s = connect(&cfg(&url, true)).await.expect("connect read-only");
        let spec = driver().vector_search_spec().unwrap();
        assert!(spec.threshold && spec.filters && spec.metrics.is_empty());
        assert_eq!(spec.max_k, 800);

        // Each metric: the nearest first, `$distance` lower for closer, as
        // HelixDB measures it (see `distance`). Each threshold keeps the
        // first two rows.
        for (label, metric, threshold) in
            [(COSINE, "cosine", 0.01), (L2, "l2", 0.1), (L1, "l1", 0.3)]
        {
            let t = table(&url, "label", label).await;
            let target = object("label", label);
            let req = request(&t, "emb", 10);
            assert_eq!(
                req.index.as_ref().and_then(|i| i.metric.as_deref()),
                Some(metric)
            );
            let h = search(&mut s, &target, &req, "title").await;
            assert_eq!(h.script.score_column, "$distance");
            assert!(!h.script.higher_is_closer);
            assert_eq!(h.keys, titles(&["near", "mid", "far"]), "{label}");
            for ((_, _, v), got) in ROWS.iter().zip(&h.scores) {
                let want = distance(metric, *v);
                assert!(close(*got, want), "{label}: {got} vs {want}");
            }
            // The row: id and distance first, the label's properties, the
            // vector last and marked.
            assert_eq!(names(&h.out, 0), ["$id", "$distance", "n", "title", "emb"]);
            assert_eq!(
                h.out.results[0].columns[4].vector,
                Some(VectorMeta::dense(Some(3), VectorElement::F32))
            );
            assert_eq!(h.out.results[0].rows[0][4], json!("[1,0,0]"));

            // `k`.
            let h = search(&mut s, &target, &request(&t, "emb", 2), "title").await;
            assert_eq!(h.keys, titles(&["near", "mid"]), "{label}");

            // The threshold: the ones at most that far.
            let mut r = request(&t, "emb", 10);
            r.threshold = Some(threshold);
            let h = search(&mut s, &target, &r, "title").await;
            assert_eq!(h.keys, titles(&["near", "mid"]), "{label}");

            // Filters: only the rows they keep are ranked, so the nearest
            // one left out doesn't take a place of `k`.
            let mut r = request(&t, "emb", 2);
            r.filters = vec![filter("n", FilterOp::Ge, vec![json!(2)])];
            let h = search(&mut s, &target, &r, "title").await;
            assert_eq!(h.keys, titles(&["mid", "far"]), "{label}");
            r.filters
                .push(filter("title", FilterOp::Contains, vec![json!("a")]));
            let h = search(&mut s, &target, &r, "title").await;
            assert_eq!(h.keys, titles(&["far"]), "{label}");
            // With the threshold too.
            let mut r = request(&t, "emb", 10);
            r.filters = vec![filter("n", FilterOp::Ge, vec![json!(2)])];
            r.threshold = Some(threshold);
            let h = search(&mut s, &target, &r, "title").await;
            assert_eq!(h.keys, titles(&["mid"]), "{label}");
        }

        // An edge label: its edges, with their ends.
        let t = table(&url, "edge", LINKS).await;
        let target = object("edge", LINKS);
        let h = search(&mut s, &target, &request(&t, "v", 10), "w").await;
        assert_eq!(h.keys, [json!(1), json!(2), json!(3)]);
        assert_eq!(
            names(&h.out, 0),
            ["$id", "$from", "$to", "$distance", "w", "v"]
        );
        let mut r = request(&t, "v", 10);
        r.filters = vec![filter("w", FilterOp::Ge, vec![json!(2)])];
        r.threshold = Some(0.01);
        let h = search(&mut s, &target, &r, "w").await;
        assert_eq!(h.keys, [json!(2)]);

        // Without the describe's columns, the hits still have their id,
        // distance and vector; the reads MCP runs without asking take it.
        let t = table(&url, "label", COSINE).await;
        let mut r = request(&t, "emb", 10);
        r.columns.clear();
        r.column_types.clear();
        let script = driver()
            .vector_search(&object("label", COSINE), &r)
            .unwrap();
        let mut out = QueryOutcome::default();
        s.run_read_only(&script.text, 1000, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", script.text));
        assert_eq!(names(&out, 0), ["$id", "$distance", "emb"]);
        assert_eq!(out.results[0].rows.len(), 3);
    })
    .catch_unwind()
    .await;
    clean(&url, &nodes, &[LINKS], &specs_ref).await;
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}

/// HelixDB's `$distance` from `[1,0,0]` to `v` under `metric` (docs: Vector
/// indexes, "Distance values"): `(1 - cosine similarity) / 2`, the squared
/// Euclidean distance, the Manhattan distance.
fn distance(metric: &str, v: [f32; 3]) -> f64 {
    let d = match metric {
        "cosine" => (1.0 - v[0] / (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()) / 2.0,
        "l2" => (v[0] - 1.0).powi(2) + v[1].powi(2) + v[2].powi(2),
        "l1" => (v[0] - 1.0).abs() + v[1].abs() + v[2].abs(),
        other => panic!("no metric {other}"),
    };
    f64::from(d)
}
