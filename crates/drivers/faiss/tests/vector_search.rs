//! The vector search's queries (`Driver::vector_search`) against index
//! files in a temporary folder (removed at the end): the Python Faiss
//! fixtures, whose results `tests/fixtures/expected.json` holds as faiss-cpu
//! gave them, and an index made with the console. No server: they run in the
//! normal test job.
//!
//! Each request is the app's: the metric of the describe's index
//! (`database_schema`), the vector column's type from a result, and the
//! script runs as a read on a read-only connection.

use dbine_driver::{
    ConnectionConfig, Driver, ObjectRef, QueryOutcome, SearchIndex, Session, VectorMeta,
    VectorQuery, VectorSearch, VectorSearchScript,
};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_faiss::drivers().remove(0)
}

fn cfg(path: &Path, read_only: bool) -> ConnectionConfig {
    ConnectionConfig {
        driver: "faiss".into(),
        host: path.to_string_lossy().into_owned(),
        read_only,
        ..Default::default()
    }
}

fn obj(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn expected() -> Value {
    serde_json::from_slice(&std::fs::read(fixtures().join("expected.json")).unwrap()).unwrap()
}

fn floats(v: &Value) -> Vec<f64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect()
}

fn ints(v: &Value) -> Vec<i64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect()
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// What the app knows of `name`'s vector column: its index from the
/// describe, and its type as a result marks it.
async fn hints(s: &mut Box<dyn Session>, name: &str) -> (Option<SearchIndex>, Option<VectorMeta>) {
    let table = s
        .database_schema()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no table {name}"));
    let index = table
        .indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.iter().any(|c| c == "vector"))
        .map(|i| SearchIndex {
            name: Some(i.name.clone()),
            metric: i.vector.as_ref().and_then(|v| v.metric.clone()),
            algorithm: i.vector.as_ref().and_then(|v| v.algorithm.clone()),
        });
    let browse = s.browse_query(&obj(name), 1);
    let out = run(s, &browse).await;
    let meta = out.results[0]
        .columns
        .iter()
        .find(|c| c.name == "vector")
        .and_then(|c| c.vector.clone());
    (index, meta)
}

fn request(values: Vec<f64>, k: u32, threshold: Option<f64>) -> VectorSearch {
    VectorSearch {
        column: "vector".into(),
        query: VectorQuery::Dense { values },
        k,
        metric: None,
        threshold,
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

/// The script of `req` over `name`, with the app's hints, run as a read:
/// the ids and scores in order, checked against the direction.
async fn search(
    s: &mut Box<dyn Session>,
    name: &str,
    mut req: VectorSearch,
) -> (VectorSearchScript, Vec<i64>, Vec<f64>, QueryOutcome) {
    let (index, meta) = hints(s, name).await;
    req.index = index;
    req.column_type = meta;
    let script = driver().vector_search(&obj(name), &req).unwrap();
    let mut out = QueryOutcome::default();
    s.run_read_only(&script.text, 10_000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", script.text));
    let r = &out.results[0];
    let at = |n: &str| {
        r.columns
            .iter()
            .position(|c| c.name == n)
            .unwrap_or_else(|| panic!("{}: no column {n} in {:?}", script.text, r.columns))
    };
    let (id, score) = (at("id"), at(&script.score_column));
    let ids: Vec<i64> = r.rows.iter().map(|row| row[id].as_i64().unwrap()).collect();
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
    (script, ids, scores, out)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-4 * (1.0 + a.abs().max(b.abs()))
}

#[tokio::test]
async fn the_search_finds_what_faiss_finds() {
    let exp = expected();
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("flat_l2", "distance", false),
        ("flat_ip", "score", true),
        ("hnsw_flat_ip", "score", true),
        ("ivf_flat_ip", "score", true),
        ("hnsw_flat", "distance", false),
        ("bin_flat", "distance", false),
    ];
    for (name, ..) in cases {
        let f = format!("{name}.faiss");
        std::fs::copy(fixtures().join(&f), dir.path().join(&f)).unwrap();
    }
    let mut s = driver()
        .connect(&cfg(dir.path(), true), None)
        .await
        .unwrap();
    for (name, column, higher) in cases {
        let e = &exp["indexes"][name];
        let binary = e["binary"].as_bool().unwrap_or(false);
        let query = if binary {
            let bytes: Vec<u8> = ints(&exp["binary_queries"][0])
                .into_iter()
                .map(|b| b as u8)
                .collect();
            dbine_driver::vector::from_bits(&bytes, None)
                .into_iter()
                .map(f64::from)
                .collect()
        } else {
            floats(&exp["queries"][0])
        };
        let (script, ids, scores, _) = search(&mut s, name, request(query, 5, None)).await;
        assert!(
            script.text.starts_with(&format!("search {name} ")),
            "{}",
            script.text
        );
        assert_eq!(
            (script.score_column.as_str(), script.higher_is_closer),
            (column, higher),
            "{name}"
        );
        assert_eq!(ids, ints(&e["labels"][0]), "{name}");
        for (got, want) in scores.iter().zip(floats(&e["distances"][0])) {
            assert!(close(*got, want), "{name}: {got} vs {want}");
        }
    }
}

#[tokio::test]
async fn the_threshold_keeps_what_is_within_it() {
    let exp = expected();
    let dir = tempfile::tempdir().unwrap();
    for name in ["flat_l2", "flat_ip", "bin_flat"] {
        let f = format!("{name}.faiss");
        std::fs::copy(fixtures().join(&f), dir.path().join(&f)).unwrap();
    }
    let mut s = driver()
        .connect(&cfg(dir.path(), true), None)
        .await
        .unwrap();
    let q = floats(&exp["queries"][0]);

    // L2 (squared, as Faiss): 0.163, 0.259, 0.304, 0.305, 0.321…
    let (script, ids, ..) = search(&mut s, "flat_l2", request(q.clone(), 10, Some(0.3))).await;
    assert!(
        script.text.starts_with("range_search flat_l2 "),
        "{}",
        script.text
    );
    assert_eq!(ids, vec![40, 125]);
    // `k` keeps the closest of those within it.
    let (_, ids, ..) = search(&mut s, "flat_l2", request(q.clone(), 3, Some(0.31))).await;
    assert_eq!(ids, vec![40, 125, 74]);

    // Inner product, a score at least it: 2.296, 2.142, 2.125…
    let (script, ids, ..) = search(&mut s, "flat_ip", request(q.clone(), 10, Some(2.13))).await;
    assert!(script.higher_is_closer);
    assert_eq!(ids, vec![102, 163]);

    // Hamming, whole distances 17, 22, 24, 24, 24: at most 22 keeps 22.
    let bytes: Vec<u8> = ints(&exp["binary_queries"][0])
        .into_iter()
        .map(|b| b as u8)
        .collect();
    let bq: Vec<f64> = dbine_driver::vector::from_bits(&bytes, None)
        .into_iter()
        .map(f64::from)
        .collect();
    let (script, ids, scores, _) =
        search(&mut s, "bin_flat", request(bq.clone(), 10, Some(22.0))).await;
    assert!(script.text.contains("\"radius\": 23,"), "{}", script.text);
    assert_eq!(ids, vec![22, 33]);
    assert_eq!(scores, vec![17.0, 22.0]);
    let (_, ids, ..) = search(&mut s, "bin_flat", request(bq.clone(), 10, Some(21.5))).await;
    assert_eq!(ids, vec![22]);
    // Nothing that close: no rows, still the result's columns.
    let (script, ids, _, out) = search(&mut s, "bin_flat", request(bq, 10, Some(16.0))).await;
    assert!(ids.is_empty());
    assert!(out.results[0]
        .columns
        .iter()
        .any(|c| c.name == script.score_column));
}

#[tokio::test]
async fn an_index_made_in_the_console_with_its_fields() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = driver()
        .connect(&cfg(dir.path(), false), None)
        .await
        .unwrap();
    run(
        &mut s,
        "create \"mis docs\" {\"factory\": \"IDMap2,HNSW32,Flat\", \"d\": 3, \"metric\": \"ip\"}\n\n\
         add \"mis docs\" {\"ids\": [7, 8, 9], \"vectors\": [[1,0,0], [0,1,0], [0.9,0.1,0]], \"fields\": [{\"title\": \"uno\"}, {\"title\": \"dos\"}, {\"title\": \"casi uno\"}]}",
    )
    .await;
    // "Buscar similares" on row 7: itself first, then the closest.
    let (script, ids, scores, out) =
        search(&mut s, "mis docs", request(vec![1.0, 0.0, 0.0], 2, None)).await;
    assert_eq!(
        script.text,
        "search \"mis docs\" {\"vector\": [1,0,0], \"k\": 2}"
    );
    assert_eq!(
        (script.score_column.as_str(), script.higher_is_closer),
        ("score", true)
    );
    assert_eq!(ids, vec![7, 9]);
    assert!(close(scores[0], 1.0) && close(scores[1], 0.9), "{scores:?}");
    let names: Vec<&str> = out.results[0]
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, vec!["id", "score", "vector", "title"]);
    assert_eq!(out.results[0].rows[1][3], Value::from("casi uno"));
    // A score at least 0.5.
    let (script, ids, ..) = search(
        &mut s,
        "mis docs",
        request(vec![1.0, 0.0, 0.0], 10, Some(0.5)),
    )
    .await;
    assert_eq!(
        script.text,
        "range_search \"mis docs\" {\"vector\": [1,0,0], \"radius\": 0.5, \"k\": 10}"
    );
    assert_eq!(ids, vec![7, 9]);
    // Only the index's vector is searched.
    let mut req = request(vec![1.0, 0.0, 0.0], 2, None);
    req.column = "title".into();
    let err = driver()
        .vector_search(&obj("mis docs"), &req)
        .unwrap_err()
        .to_string();
    assert!(err.contains("«vector»"), "{err}");
}
