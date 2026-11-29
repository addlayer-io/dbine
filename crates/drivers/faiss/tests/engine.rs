//! Faiss's operations on indexes DBine creates: add, add_with_ids,
//! remove_ids, train, search and reconstruct, each with Faiss's rules.
//! With `DBINE_FAISS_OUT=<dir>` the indexes are also written there, with
//! `dbine.json` (what DBine answered), for `tests/fixtures/check_dbine.py`
//! to open them in Python Faiss.

use dbine_driver_faiss::algo::hnsw::Rng;
use dbine_driver_faiss::engine::{self, Data, Params, Query};
use dbine_driver_faiss::factory;
use dbine_driver_faiss::format::model::{Index, Metric};
use dbine_driver_faiss::format::{read, write};
use std::collections::HashSet;

const D: usize = 8;

fn data(n: usize, seed: u64) -> Vec<f32> {
    let mut r = Rng::new(seed);
    (0..n * D).map(|_| r.float() as f32).collect()
}

fn bits(n: usize, seed: u64) -> Vec<u8> {
    let mut r = Rng::new(seed);
    (0..n * 8).map(|_| r.below(256) as u8).collect()
}

fn exact(xs: &[f32], q: &[f32], k: usize) -> Vec<i64> {
    let mut d: Vec<(f32, i64)> = xs
        .as_chunks::<D>()
        .0
        .iter()
        .enumerate()
        .map(|(i, x)| {
            (
                x.iter().zip(q).map(|(a, b)| (a - b) * (a - b)).sum::<f32>(),
                i as i64,
            )
        })
        .collect();
    d.sort_by(|a, b| a.0.total_cmp(&b.0));
    d.into_iter().take(k).map(|p| p.1).collect()
}

fn ids_of(idx: &Index, q: &[f32], k: usize, p: &Params) -> Vec<i64> {
    engine::search(idx, &Query::F32(q), k, p)
        .unwrap()
        .into_iter()
        .map(|h| h.id)
        .collect()
}

fn roundtrip(idx: &Index) -> Index {
    let bytes = write::to_bytes(idx).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("x.faiss");
    std::fs::write(&p, &bytes).unwrap();
    let back = read::read_file(&p, false).unwrap();
    assert_eq!(&back, idx, "written and read back");
    back
}

#[test]
fn flat_adds_searches_and_renumbers_after_a_remove() {
    let mut idx = factory::create("Flat", D as i32, Metric::L2).unwrap();
    let xs = data(50, 1);
    let mut rng = Rng::new(1);
    let ids = engine::add(&mut idx, &Data::F32(xs.clone()), None, &mut rng).unwrap();
    assert_eq!(ids, (0..50).collect::<Vec<i64>>());
    let q = &xs[7 * D..8 * D];
    assert_eq!(ids_of(&idx, q, 5, &Params::default()), exact(&xs, q, 5));
    // Ids are positions: ids that aren't the next ones need an IDMap.
    let err = engine::add(
        &mut idx,
        &Data::F32(xs[..D].to_vec()),
        Some(&[999]),
        &mut rng,
    )
    .unwrap_err();
    assert!(err.to_string().contains("IDMap"), "{err}");
    let removed = engine::remove(&mut idx, &HashSet::from([3])).unwrap();
    assert_eq!(removed, 1);
    assert_eq!(idx.ntotal(), 49);
    // The old vector 4 is position 3 now, as in Faiss.
    let rec = engine::reconstruct(&idx, &[3]).unwrap().remove(0).unwrap();
    assert_eq!(rec, Data::F32(xs[4 * D..5 * D].to_vec()));
    roundtrip(&idx);
}

#[test]
fn idmap_keeps_ids_and_refuses_vectors_without_them() {
    let mut idx = factory::create("IDMap,Flat", D as i32, Metric::L2).unwrap();
    let xs = data(20, 2);
    let mut rng = Rng::new(2);
    let ids: Vec<i64> = (0..20).map(|i| 1000 + i * 7).collect();
    engine::add(&mut idx, &Data::F32(xs.clone()), Some(&ids), &mut rng).unwrap();
    let q = &xs[5 * D..6 * D];
    assert_eq!(ids_of(&idx, q, 1, &Params::default()), vec![1035]);
    assert!(engine::add(&mut idx, &Data::F32(xs[..D].to_vec()), None, &mut rng).is_err());
    assert_eq!(
        engine::remove(&mut idx, &HashSet::from([1035, 5])).unwrap(),
        1
    );
    assert_eq!(idx.ntotal(), 19);
    assert!(engine::reconstruct(&idx, &[1035]).unwrap()[0].is_none());
    assert_eq!(
        engine::reconstruct(&idx, &[1042]).unwrap()[0],
        Some(Data::F32(xs[6 * D..7 * D].to_vec()))
    );
    roundtrip(&idx);
}

#[test]
fn hnsw_built_by_dbine_finds_the_true_neighbors() {
    for (metric, name) in [(Metric::L2, "l2"), (Metric::INNER_PRODUCT, "ip")] {
        let mut idx = factory::create("HNSW8", D as i32, metric).unwrap();
        let xs = data(300, 3);
        let mut rng = Rng::new(3);
        engine::add(&mut idx, &Data::F32(xs.clone()), None, &mut rng).unwrap();
        let mut found = 0;
        let mut total = 0;
        for qi in 0..30 {
            let q = &xs[qi * 9 * D..(qi * 9 + 1) * D];
            let p = Params {
                ef_search: Some(64),
                ..Params::default()
            };
            let got = ids_of(&idx, q, 10, &p);
            let want = ids_of(
                &idx,
                q,
                10,
                &Params {
                    exact: true,
                    ..Params::default()
                },
            );
            total += want.len();
            found += got.iter().filter(|i| want.contains(i)).count();
        }
        let recall = found as f64 / total as f64;
        // Python Faiss 1.16 gets 0.93 to 0.98 on such data for inner
        // product (not a metric: HNSW finds fewer of the true neighbors).
        let floor = if metric == Metric::L2 { 0.99 } else { 0.85 };
        assert!(recall >= floor, "{name}: recall {recall}");
        assert!(engine::remove(&mut idx, &HashSet::from([1])).is_err());
        roundtrip(&idx);
    }
}

#[test]
fn ivf_needs_training_then_assigns_lists() {
    for f in [
        "IVF4,Flat",
        "IVF4,PQ4x4",
        "IVF4,SQ8",
        "IDMap2,IVF4,Flat",
        "IVF4_HNSW8,Flat",
    ] {
        let mut idx = factory::create(f, D as i32, Metric::L2).unwrap();
        assert!(!idx.is_trained(), "{f}");
        let xs = data(200, 4);
        let mut rng = Rng::new(4);
        let ids: Vec<i64> = (0..200).map(|i| i * 2).collect();
        let err = engine::add(&mut idx, &Data::F32(xs.clone()), Some(&ids), &mut rng).unwrap_err();
        assert!(err.to_string().contains("entrenado"), "{f}: {err}");
        engine::train(&mut idx, &Data::F32(xs.clone()), 1234).unwrap();
        assert!(idx.is_trained(), "{f}");
        engine::add(&mut idx, &Data::F32(xs.clone()), Some(&ids), &mut rng).unwrap();
        assert_eq!(idx.ntotal(), 200);
        let q = &xs[11 * D..12 * D];
        let all = Params {
            nprobe: Some(4),
            ..Params::default()
        };
        let got = ids_of(&idx, q, 1, &all);
        if f.contains("Flat") {
            assert_eq!(got, vec![22], "{f}");
        } else {
            assert_eq!(got.len(), 1, "{f}");
        }
        if !f.starts_with("IDMap2") {
            assert_eq!(
                engine::remove(&mut idx, &HashSet::from([22, 24])).unwrap(),
                2,
                "{f}"
            );
            assert_eq!(idx.ntotal(), 198, "{f}");
        }
        roundtrip(&idx);
    }
}

#[test]
fn pq_and_sq_train_add_and_reconstruct_close_to_the_input() {
    for (f, tol) in [
        ("PQ4x4", 0.5),
        ("SQ8", 0.01),
        ("SQ4", 0.05),
        ("SQ6", 0.02),
        ("SQfp16", 0.001),
        ("SQbf16", 0.01),
        ("HNSW8,SQ8", 0.01),
        ("HNSW8,PQ4x4", 0.5),
    ] {
        let mut idx = factory::create(f, D as i32, Metric::L2).unwrap();
        let xs = data(300, 5);
        engine::train(&mut idx, &Data::F32(xs.clone()), 7).unwrap();
        let mut rng = Rng::new(5);
        engine::add(&mut idx, &Data::F32(xs.clone()), None, &mut rng).unwrap();
        let Some(Data::F32(v)) = engine::reconstruct(&idx, &[10]).unwrap().remove(0) else {
            panic!("{f}: no vector 10");
        };
        let err = v
            .iter()
            .zip(&xs[10 * D..11 * D])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err <= tol, "{f}: error {err}");
        roundtrip(&idx);
    }
}

#[test]
fn binary_indexes_search_by_hamming() {
    for f in ["BFlat", "BHNSW8", "BIVF4", "IDMap,BFlat"] {
        let mut idx = factory::create(f, 64, Metric::L2).unwrap();
        let xs = bits(200, 6);
        let mut rng = Rng::new(6);
        if !idx.is_trained() {
            engine::train(&mut idx, &Data::Bits(xs.clone()), 3).unwrap();
        }
        let ids: Vec<i64> = (0..200).map(|i| 500 + i).collect();
        let want_ids = f.starts_with("IDMap") || f.contains("IVF");
        engine::add(
            &mut idx,
            &Data::Bits(xs.clone()),
            want_ids.then_some(ids.as_slice()),
            &mut rng,
        )
        .unwrap();
        let q = &xs[40 * 8..41 * 8];
        let p = Params {
            nprobe: Some(4),
            ef_search: Some(64),
            ..Params::default()
        };
        let hits = engine::search(&idx, &Query::Bits(q), 1, &p).unwrap();
        assert_eq!(hits[0].score, 0.0, "{f}");
        assert_eq!(hits[0].id, if want_ids { 540 } else { 40 }, "{f}");
        roundtrip(&idx);
    }
}

#[test]
fn factory_refuses_what_it_does_not_build_with_the_reason() {
    for f in ["OPQ16,PQ16", "LSH", "IVF4,PQ5", "HNSW", "BFlat"] {
        let d = if f == "BFlat" { 7 } else { 12 };
        match factory::create(f, d, Metric::L2) {
            Ok(i) if f == "HNSW" => assert_eq!(factory::describe(&i), "HNSW32,Flat"),
            Ok(_) => panic!("{f} should be refused"),
            Err(e) => assert!(!e.to_string().is_empty()),
        }
    }
}

/// Indexes for Python Faiss to open (see the module doc).
#[test]
fn write_indexes_for_python_faiss() {
    let Some(out) = std::env::var_os("DBINE_FAISS_OUT") else {
        return;
    };
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    let xs = data(300, 9);
    let queries: Vec<Vec<f32>> = (0..3)
        .map(|i| xs[i * 31 * D..(i * 31 + 1) * D].to_vec())
        .collect();
    let mut answers = serde_json::Map::new();
    for f in [
        "Flat",
        "IDMap,Flat",
        "IDMap2,Flat",
        "HNSW8",
        "IDMap,HNSW8,Flat",
        "IVF4,Flat",
        "IVF4,PQ4x4",
        "IVF4,SQ8",
        "PQ4x4",
        "SQ8",
        "SQfp16",
        "HNSW8,SQ8",
    ] {
        for metric in [Metric::L2, Metric::INNER_PRODUCT] {
            let mut idx = factory::create(f, D as i32, metric).unwrap();
            let mut rng = Rng::new(9);
            if !idx.is_trained() {
                engine::train(&mut idx, &Data::F32(xs.clone()), 1).unwrap();
            }
            let ids: Vec<i64> = (0..300).map(|i| 10_000 + i * 3).collect();
            let with_ids = f.starts_with("IDMap") || f.starts_with("IVF");
            engine::add(
                &mut idx,
                &Data::F32(xs.clone()),
                with_ids.then_some(ids.as_slice()),
                &mut rng,
            )
            .unwrap();
            let name = format!("{}_{}", f.replace(',', "_"), metric.short());
            write::write_file(&out.join(format!("{name}.faiss")), &idx).unwrap();
            let p = Params::default();
            let hits: Vec<Vec<serde_json::Value>> = queries
                .iter()
                .map(|q| {
                    engine::search(&idx, &Query::F32(q), 5, &p)
                        .unwrap()
                        .into_iter()
                        .map(|h| serde_json::json!([h.id, h.score]))
                        .collect()
                })
                .collect();
            answers.insert(name, serde_json::json!({"factory": factory::describe(&idx), "hits": hits, "ntotal": idx.ntotal()}));
        }
    }
    // Indexes Python Faiss made, changed by DBine: vectors added to its
    // HNSW graph and to its IVF lists, some removed from the IVF.
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for (file, remove) in [
        ("hnsw_flat", false),
        ("ivf_flat", true),
        ("idmap2_flat", true),
    ] {
        let mut idx = read::read_file(&fixtures.join(format!("{file}.faiss")), false).unwrap();
        let mut rng = Rng::new(11);
        let extra = data(40, 12);
        let ids: Vec<i64> = (0..40).map(|i| 50_000 + i).collect();
        let with_ids = file != "hnsw_flat";
        engine::add(
            &mut idx,
            &Data::F32(extra),
            with_ids.then_some(ids.as_slice()),
            &mut rng,
        )
        .unwrap();
        if remove {
            let gone: HashSet<i64> = [3, 1003, 50_001].into_iter().collect();
            engine::remove(&mut idx, &gone).unwrap();
        }
        let name = format!("changed_{file}");
        write::write_file(&out.join(format!("{name}.faiss")), &idx).unwrap();
        let hits: Vec<Vec<serde_json::Value>> = queries
            .iter()
            .map(|q| {
                engine::search(&idx, &Query::F32(q), 5, &Params::default())
                    .unwrap()
                    .into_iter()
                    .map(|h| serde_json::json!([h.id, h.score]))
                    .collect()
            })
            .collect();
        answers.insert(name, serde_json::json!({"factory": factory::describe(&idx), "hits": hits, "ntotal": idx.ntotal()}));
    }
    let bx = bits(300, 9);
    let bqueries: Vec<Vec<u8>> = (0..3)
        .map(|i| bx[i * 31 * 8..(i * 31 + 1) * 8].to_vec())
        .collect();
    for f in ["BFlat", "IDMap,BFlat", "BHNSW8", "BIVF4"] {
        let mut idx = factory::create(f, 64, Metric::L2).unwrap();
        let mut rng = Rng::new(9);
        if !idx.is_trained() {
            engine::train(&mut idx, &Data::Bits(bx.clone()), 1).unwrap();
        }
        let ids: Vec<i64> = (0..300).map(|i| 10_000 + i * 3).collect();
        let with_ids = f.starts_with("IDMap") || f.contains("IVF");
        engine::add(
            &mut idx,
            &Data::Bits(bx.clone()),
            with_ids.then_some(ids.as_slice()),
            &mut rng,
        )
        .unwrap();
        let name = format!("bin_{}", f.replace(',', "_"));
        write::write_file(&out.join(format!("{name}.faiss")), &idx).unwrap();
        let hits: Vec<Vec<serde_json::Value>> = bqueries
            .iter()
            .map(|q| {
                engine::search(&idx, &Query::Bits(q), 5, &Params::default())
                    .unwrap()
                    .into_iter()
                    .map(|h| serde_json::json!([h.id, h.score]))
                    .collect()
            })
            .collect();
        answers.insert(name, serde_json::json!({"factory": factory::describe(&idx), "hits": hits, "ntotal": idx.ntotal(), "binary": true}));
    }
    let doc =
        serde_json::json!({"queries": queries, "binary_queries": bqueries, "indexes": answers});
    std::fs::write(
        out.join("dbine.json"),
        serde_json::to_string_pretty(&doc).unwrap(),
    )
    .unwrap();
}
