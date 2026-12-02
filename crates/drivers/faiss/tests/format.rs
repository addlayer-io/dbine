//! The file format against Python Faiss: `tests/fixtures/*.faiss` were
//! written by `faiss.write_index` (faiss-cpu, see `make_fixtures.py`), and
//! `expected.json` holds what Faiss answered on them. DBine must read each
//! one, answer the same searches and reconstructs, and write it back byte
//! for byte.

use dbine_driver_faiss::engine::{self, Data, Params, Query};
use dbine_driver_faiss::format::{read, write};
use dbine_driver_faiss::{factory, format::model::Index};
use serde_json::Value;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn expected() -> Value {
    let text = std::fs::read_to_string(dir().join("expected.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn floats(v: &Value) -> Vec<f32> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap() as f32)
        .collect()
}

fn bytes(v: &Value) -> Vec<u8> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_u64().unwrap() as u8)
        .collect()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-4 * (1.0 + a.abs().max(b.abs()))
}

const UNREAD: &[&str] = &["pca_flat", "lsh"];

#[test]
fn every_fixture_reads_searches_and_writes_back_like_faiss() {
    let exp = expected();
    let queries = exp["queries"].as_array().unwrap();
    let bqueries = exp["binary_queries"].as_array().unwrap();
    let mut checked = 0;
    for (name, e) in exp["indexes"].as_object().unwrap() {
        if UNREAD.contains(&name.as_str()) {
            continue;
        }
        let path = dir().join(format!("{name}.faiss"));
        let idx = read::read_file(&path, false).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(idx.ntotal(), e["ntotal"].as_i64().unwrap(), "{name} ntotal");
        assert_eq!(idx.d() as i64, e["d"].as_i64().unwrap(), "{name} d");
        let binary = e["binary"].as_bool().unwrap_or(false);
        assert_eq!(idx.is_binary(), binary, "{name} binary");
        if !binary {
            assert_eq!(
                idx.metric().0 as i64,
                e["metric"].as_i64().unwrap(),
                "{name} metric"
            );
            assert_eq!(
                idx.is_trained(),
                e["is_trained"].as_bool().unwrap(),
                "{name} trained"
            );
        }
        // The bytes Faiss wrote, again.
        let original = std::fs::read(&path).unwrap();
        assert_eq!(
            write::to_bytes(&idx).unwrap(),
            original,
            "{name}: round trip"
        );
        // A peek describes it the same way without its data.
        let peeked = read::read_file(&path, true).unwrap();
        assert_eq!(peeked.ntotal(), idx.ntotal(), "{name} peek ntotal");
        assert_eq!(
            factory::describe(&peeked),
            factory::describe(&idx),
            "{name} peek"
        );
        if let Some(labels) = e.get("labels") {
            let qs = if binary { bqueries } else { queries };
            for (qi, q) in qs.iter().enumerate() {
                let (fv, bv) = (floats_or_empty(q, binary), bytes_or_empty(q, binary));
                let query = if binary {
                    Query::Bits(&bv)
                } else {
                    Query::F32(&fv)
                };
                let hits = engine::search(&idx, &query, 5, &Params::default())
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                let want_ids: Vec<i64> = labels[qi]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_i64().unwrap())
                    .filter(|&i| i >= 0)
                    .collect();
                let got_ids: Vec<i64> = hits.iter().map(|h| h.id).collect();
                assert_eq!(got_ids, want_ids, "{name} query {qi} labels");
                let want_d = floats(&e["distances"][qi]);
                for (h, w) in hits.iter().zip(&want_d) {
                    assert!(close(h.score, *w), "{name} query {qi}: {} vs {w}", h.score);
                }
            }
        }
        if let Some(rec) = e.get("reconstruct").and_then(Value::as_object) {
            for (id, want) in rec {
                let id: i64 = id.parse().unwrap();
                let got = engine::reconstruct(&idx, &[id]).unwrap().remove(0).unwrap();
                match got {
                    Data::F32(v) => {
                        let w = floats(want);
                        assert_eq!(v.len(), w.len());
                        for (a, b) in v.iter().zip(&w) {
                            assert!(close(*a, *b), "{name} reconstruct {id}: {a} vs {b}");
                        }
                    }
                    Data::Bits(v) => assert_eq!(v, bytes(want), "{name} reconstruct {id}"),
                }
            }
        }
        checked += 1;
    }
    assert!(checked >= 30, "only {checked} fixtures checked");
}

fn floats_or_empty(v: &Value, binary: bool) -> Vec<f32> {
    if binary {
        Vec::new()
    } else {
        floats(v)
    }
}

fn bytes_or_empty(v: &Value, binary: bool) -> Vec<u8> {
    if binary {
        bytes(v)
    } else {
        Vec::new()
    }
}

#[test]
fn classes_dbine_does_not_read_are_named_in_the_refusal() {
    for (name, class) in [("pca_flat", "IndexPreTransform"), ("lsh", "IndexLSH")] {
        let err = read::read_file(&dir().join(format!("{name}.faiss")), false).unwrap_err();
        match err {
            dbine_driver::Error::Unsupported(m) => assert!(m.contains(class), "{m}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn a_file_that_is_not_an_index_is_refused_without_panicking() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("x.faiss");
    std::fs::write(&p, b"hello world, not faiss").unwrap();
    assert!(read::read_file(&p, false).is_err());
    // Truncated: the first half of a real index.
    let real = std::fs::read(dir().join("hnsw_flat.faiss")).unwrap();
    std::fs::write(&p, &real[..real.len() / 2]).unwrap();
    assert!(read::read_file(&p, false).is_err());
    assert!(read::read_file(&p, true).is_err());
}

#[test]
fn describe_gives_the_factory_string() {
    let cases = [
        ("flat_l2", "Flat"),
        ("idmap2_flat", "IDMap2,Flat"),
        ("hnsw_flat", "HNSW8,Flat"),
        ("idmap_hnsw", "IDMap,HNSW8,Flat"),
        ("ivf_flat", "IVF4,Flat"),
        ("ivf_pq", "IVF4,PQ4x4"),
        ("ivf_sq8", "IVF4,SQ8"),
        ("pq", "PQ4x4"),
        ("sq_fp16", "SQfp16"),
        ("hnsw_sq8", "HNSW8,SQ8"),
        ("hnsw_pq", "HNSW8,PQ4x4"),
        ("bin_flat", "BFlat"),
        ("bin_idmap", "IDMap,BFlat"),
        ("bin_hnsw", "BHNSW8"),
        ("bin_ivf", "BIVF4"),
    ];
    for (name, want) in cases {
        let idx: Index = read::read_file(&dir().join(format!("{name}.faiss")), true).unwrap();
        assert_eq!(factory::describe(&idx), want, "{name}");
    }
}
