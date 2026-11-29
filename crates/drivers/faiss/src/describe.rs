//! What an index is, in words Faiss uses: its classes, factory string,
//! settings and the vector index it is, for `info`, the definition, the
//! columns and the schema.

use crate::factory;
use crate::format::model::*;
use crate::rows;
use crate::sidecar::Sidecar;
use dbine_driver::vector::VectorIndex;
use dbine_driver::{kinds, ColumnDef, ColumnInfo, IndexDef, KeyDef, TableSchema};
use std::collections::BTreeMap;
use std::path::Path;

/// How the vectors of an index get their ids.
pub fn ids_kind(idx: &Index) -> &'static str {
    match idx {
        Index::IdMap { two: true, .. } => "IndexIDMap2",
        Index::IdMap { .. } => "IndexIDMap",
        Index::BinIdMap { two: true, .. } => "IndexBinaryIDMap2",
        Index::BinIdMap { .. } => "IndexBinaryIDMap",
        Index::Ivf { .. } | Index::BinIvf { .. } => "IndexIVF",
        _ => "sequential",
    }
}

/// Its ids are its positions (no ID map, not an IVF): removing a vector
/// renumbers the ones after it.
pub fn positional(idx: &Index) -> bool {
    ids_kind(idx) == "sequential"
}

fn hnsw_of(idx: &Index) -> Option<&Hnsw> {
    match idx.core() {
        Index::Hnsw { graph, .. } | Index::BinHnsw { graph, .. } => Some(graph),
        _ => None,
    }
}

/// `(property, value)` pairs, as Faiss names them.
pub fn properties(idx: &Index, path: &Path, sidecar: Option<&Sidecar>) -> Vec<(String, String)> {
    let mut p: Vec<(String, String)> = vec![
        ("class".into(), factory::classes(idx)),
        ("factory".into(), factory::describe(idx)),
        ("d".into(), idx.d().to_string()),
        ("ntotal".into(), idx.ntotal().to_string()),
        ("metric_type".into(), idx.metric().faiss_name().into()),
    ];
    if idx.metric() == Metric::LP {
        p.push(("metric_arg".into(), idx.metric_arg().to_string()));
    }
    p.push(("is_trained".into(), idx.is_trained().to_string()));
    p.push(("ids".into(), ids_kind(idx).into()));
    if idx.is_binary() {
        p.push(("code_size".into(), (idx.d() / 8).to_string()));
    }
    match idx.core() {
        Index::Hnsw { graph, .. } | Index::BinHnsw { graph, .. } => {
            p.push(("hnsw.M".into(), graph.m().to_string()));
            p.push((
                "hnsw.efConstruction".into(),
                graph.ef_construction.to_string(),
            ));
            p.push(("hnsw.efSearch".into(), graph.ef_search.to_string()));
            p.push(("hnsw.max_level".into(), graph.max_level.to_string()));
            p.push(("hnsw.entry_point".into(), graph.entry_point.to_string()));
            if let Index::Hnsw { storage: None, .. } = idx.core() {
                p.push(("storage".into(), "null".into()));
            }
        }
        Index::Ivf {
            nlist,
            nprobe,
            quantizer,
            direct_map,
            codec,
            invlists,
            ..
        } => {
            p.push(("nlist".into(), nlist.to_string()));
            p.push(("nprobe".into(), nprobe.to_string()));
            p.push(("quantizer".into(), factory::classes(quantizer)));
            p.push(("direct_map".into(), direct_map_name(direct_map).into()));
            match codec {
                IvfCodec::Flat => {}
                IvfCodec::Pq {
                    by_residual, pq, ..
                } => {
                    p.push(("pq.M".into(), pq.m.to_string()));
                    p.push(("pq.nbits".into(), pq.nbits.to_string()));
                    p.push(("by_residual".into(), by_residual.to_string()));
                }
                IvfCodec::Sq {
                    sq, by_residual, ..
                } => {
                    p.push(("sq.qtype".into(), sq_name(sq)));
                    p.push(("by_residual".into(), by_residual.to_string()));
                }
            }
            push_lists(&mut p, invlists.as_ref());
        }
        Index::BinIvf {
            nlist,
            nprobe,
            direct_map,
            invlists,
            ..
        } => {
            p.push(("nlist".into(), nlist.to_string()));
            p.push(("nprobe".into(), nprobe.to_string()));
            p.push(("direct_map".into(), direct_map_name(direct_map).into()));
            push_lists(&mut p, invlists.as_ref());
        }
        Index::Pq { pq, .. } => {
            p.push(("pq.M".into(), pq.m.to_string()));
            p.push(("pq.nbits".into(), pq.nbits.to_string()));
        }
        Index::Sq { sq, .. } => p.push(("sq.qtype".into(), sq_name(sq))),
        _ => {}
    }
    if let Some(Index::Hnsw {
        storage: Some(s), ..
    }) = Some(idx.core())
    {
        match s.as_ref() {
            Index::Pq { pq, .. } => {
                p.push(("pq.M".into(), pq.m.to_string()));
                p.push(("pq.nbits".into(), pq.nbits.to_string()));
            }
            Index::Sq { sq, .. } => p.push(("sq.qtype".into(), sq_name(sq))),
            _ => {}
        }
    }
    p.push(("file".into(), path.display().to_string()));
    if let Ok(m) = std::fs::metadata(path) {
        p.push(("file_size".into(), m.len().to_string()));
    }
    p.push((
        "fields_file".into(),
        sidecar
            .map(|s| s.path.display().to_string())
            .unwrap_or_default(),
    ));
    p
}

fn push_lists(p: &mut Vec<(String, String)>, il: Option<&InvLists>) {
    let Some(il) = il else {
        p.push(("invlists".into(), "null".into()));
        return;
    };
    let empty = il.sizes.iter().filter(|&&s| s == 0).count();
    let max = il.sizes.iter().copied().max().unwrap_or(0);
    let min = il.sizes.iter().copied().min().unwrap_or(0);
    p.push(("invlists.empty".into(), empty.to_string()));
    p.push(("invlists.min".into(), min.to_string()));
    p.push(("invlists.max".into(), max.to_string()));
}

pub fn direct_map_name(dm: &DirectMap) -> &'static str {
    match dm.kind {
        DirectMap::ARRAY => "Array",
        DirectMap::HASHTABLE => "Hashtable",
        _ => "NoMap",
    }
}

fn sq_name(sq: &Sq) -> String {
    qtype::factory(sq.qtype).unwrap_or("?").to_string()
}

/// The console's `create` and, as comments, the same in Python.
pub fn definition(name: &str, idx: &Index) -> String {
    let (body, extra) = create_parts(idx);
    let f = factory::describe(idx);
    let json = serde_json::to_string_pretty(&serde_json::Value::Object(body)).unwrap_or_default();
    let mut s = format!("create {}\n{json}\n", crate::console::quote(name));
    s.push_str("\n# Python:\n# import faiss\n");
    if idx.is_binary() {
        s.push_str(&format!(
            "# index = faiss.index_binary_factory({}, \"{f}\")\n",
            idx.d()
        ));
    } else {
        s.push_str(&format!(
            "# index = faiss.index_factory({}, \"{f}\", faiss.{})\n",
            idx.d(),
            idx.metric().faiss_name()
        ));
    }
    for e in extra {
        s.push_str(&format!("# {e}\n"));
    }
    if !idx.is_trained() || needs_training(idx) {
        s.push_str("# index.train(xt)\n");
    }
    s
}

/// The console's `create` of an index like `idx` (`if_not_exists` for a
/// clone, which may run again).
pub fn create_command(name: &str, idx: &Index, if_not_exists: bool) -> String {
    let (mut body, _) = create_parts(idx);
    if if_not_exists {
        body.insert("if_not_exists".into(), true.into());
    }
    let json = serde_json::to_string_pretty(&serde_json::Value::Object(body)).unwrap_or_default();
    format!("create {}\n{json}", crate::console::quote(name))
}

/// `create`'s body for an index like `idx`, and the Python lines that set
/// the same search settings.
fn create_parts(idx: &Index) -> (serde_json::Map<String, serde_json::Value>, Vec<String>) {
    let f = factory::describe(idx);
    let mut body = serde_json::Map::new();
    body.insert("factory".into(), f.clone().into());
    body.insert("d".into(), (idx.d() as u64).into());
    if !idx.is_binary() {
        body.insert("metric".into(), idx.metric().short().into());
        if idx.metric() == Metric::LP {
            body.insert("metric_arg".into(), serde_json::json!(idx.metric_arg()));
        }
    }
    let mut extra = Vec::new();
    // The index inside an ID map, as Python reaches it.
    let inner = match idx {
        Index::IdMap { .. } => "faiss.downcast_index(index.index)",
        Index::BinIdMap { .. } => "faiss.downcast_IndexBinary(index.index)",
        _ => "index",
    };
    if let Some(g) = hnsw_of(idx) {
        body.insert("efConstruction".into(), g.ef_construction.into());
        body.insert("efSearch".into(), g.ef_search.into());
        extra.push(format!(
            "{inner}.hnsw.efConstruction = {}",
            g.ef_construction
        ));
        extra.push(format!("{inner}.hnsw.efSearch = {}", g.ef_search));
    }
    let (nprobe, codec) = match idx.core() {
        Index::Ivf { nprobe, codec, .. } => (Some(*nprobe), Some(codec)),
        Index::BinIvf { nprobe, .. } => (Some(*nprobe), None),
        _ => (None, None),
    };
    if let Some(nprobe) = nprobe {
        body.insert("nprobe".into(), nprobe.into());
        extra.push(format!("{inner}.nprobe = {nprobe}"));
    }
    if matches!(
        codec,
        Some(IvfCodec::Pq {
            by_residual: false,
            ..
        }) | Some(IvfCodec::Sq {
            by_residual: false,
            ..
        })
    ) {
        body.insert("by_residual".into(), false.into());
        extra.push(format!("{inner}.by_residual = False"));
    }
    (body, extra)
}

/// The index type trains before it takes vectors (IVF, PQ, most SQ).
pub fn needs_training(idx: &Index) -> bool {
    match idx.core() {
        Index::Ivf { .. } | Index::BinIvf { .. } | Index::Pq { .. } => true,
        Index::Sq { sq, .. } => crate::algo::quant::sq_needs_training(sq.qtype),
        Index::Hnsw {
            storage: Some(s), ..
        } => needs_training(s),
        _ => false,
    }
}

pub fn columns(idx: &Index, sidecar: Option<&Sidecar>) -> Vec<ColumnInfo> {
    let mut c = vec![
        ColumnInfo {
            name: "id".into(),
            data_type: "bigint".into(),
            nullable: false,
            primary_key: true,
            auto_increment: positional(idx),
            default_value: None,
        },
        ColumnInfo {
            name: "vector".into(),
            data_type: rows::vector_type(idx),
            nullable: false,
            primary_key: false,
            auto_increment: false,
            default_value: None,
        },
    ];
    if let Some(sc) = sidecar {
        for k in &sc.keys {
            let mut vals = sc.rows.values().take(1000).filter_map(|m| m.get(k));
            let all = sc.rows.len().min(1000);
            let present = sc
                .rows
                .values()
                .take(1000)
                .filter(|m| m.contains_key(k))
                .count();
            c.push(ColumnInfo {
                name: rows::field_column(k),
                data_type: rows::field_type(&mut vals).into(),
                nullable: present < all || all == 0,
                primary_key: false,
                auto_increment: false,
                default_value: None,
            });
        }
    }
    c
}

/// The vector index it is, with the standard names where they fit.
pub fn vector_index(idx: &Index) -> VectorIndex {
    let mut params = BTreeMap::new();
    let metric = if idx.is_binary() {
        Some(dbine_driver::vector::metric::HAMMING.to_string())
    } else {
        Some(match idx.metric() {
            Metric::L2 => "l2".to_string(),
            Metric::INNER_PRODUCT => "ip".to_string(),
            Metric::L1 => "l1".to_string(),
            Metric::JACCARD => "jaccard".to_string(),
            m => m.short().to_string(),
        })
    };
    let quantization = |s: &Index| match s {
        Index::Pq { pq, .. } => Some(if pq.nbits == 8 {
            format!("pq{}", pq.m)
        } else {
            format!("pq{}x{}", pq.m, pq.nbits)
        }),
        Index::Sq { sq, .. } => Some(sq_quantization(sq)),
        _ => None,
    };
    let algorithm = match idx.core() {
        Index::Flat { .. } | Index::BinFlat { .. } => "flat",
        Index::Pq { .. } | Index::Sq { .. } => {
            if let Some(q) = quantization(idx.core()) {
                params.insert("quantization".into(), q);
            }
            "flat"
        }
        Index::Hnsw { graph, storage, .. } => {
            params.insert("m".into(), graph.m().to_string());
            params.insert("ef_construction".into(), graph.ef_construction.to_string());
            params.insert("ef_search".into(), graph.ef_search.to_string());
            if let Some(q) = storage.as_deref().and_then(quantization) {
                params.insert("quantization".into(), q);
            }
            "hnsw"
        }
        Index::BinHnsw { graph, .. } => {
            params.insert("m".into(), graph.m().to_string());
            params.insert("ef_construction".into(), graph.ef_construction.to_string());
            params.insert("ef_search".into(), graph.ef_search.to_string());
            "hnsw"
        }
        Index::Ivf {
            nlist,
            nprobe,
            codec,
            quantizer,
            ..
        } => {
            params.insert("lists".into(), nlist.to_string());
            params.insert("nprobe".into(), nprobe.to_string());
            if let Index::Hnsw { graph, .. } = quantizer.as_ref() {
                params.insert("quantizer_m".into(), graph.m().to_string());
            }
            match codec {
                IvfCodec::Flat => {}
                IvfCodec::Pq { pq, .. } => {
                    params.insert(
                        "quantization".into(),
                        if pq.nbits == 8 {
                            format!("pq{}", pq.m)
                        } else {
                            format!("pq{}x{}", pq.m, pq.nbits)
                        },
                    );
                }
                IvfCodec::Sq { sq, .. } => {
                    params.insert("quantization".into(), sq_quantization(sq));
                }
            }
            "ivf"
        }
        Index::BinIvf { nlist, nprobe, .. } => {
            params.insert("lists".into(), nlist.to_string());
            params.insert("nprobe".into(), nprobe.to_string());
            "ivf"
        }
        Index::IdMap { .. } | Index::BinIdMap { .. } => "flat",
    };
    VectorIndex {
        algorithm: Some(algorithm.into()),
        metric,
        params,
    }
}

/// `SQ8` → `sq8`, `SQfp16` → `fp16`, `SQbf16` → `bf16`.
pub fn sq_quantization(sq: &Sq) -> String {
    match qtype::factory(sq.qtype).unwrap_or("SQ8") {
        "SQfp16" => "fp16".into(),
        "SQbf16" => "bf16".into(),
        other => other.to_ascii_lowercase(),
    }
}

/// The index as a table: `id` (the key), `vector`, the fields, and its
/// vector index; the factory string in the options.
pub fn schema(name: &str, idx: &Index, sidecar: Option<&Sidecar>) -> TableSchema {
    let columns = columns(idx, sidecar)
        .into_iter()
        .map(|c| ColumnDef {
            name: c.name,
            data_type: c.data_type,
            nullable: c.nullable,
            ..Default::default()
        })
        .collect();
    let mut options = BTreeMap::new();
    options.insert("factory".into(), factory::describe(idx));
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.to_string(),
        columns,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![IndexDef {
            name: format!("{name}_faiss"),
            columns: vec!["vector".into()],
            kind: Some("faiss".into()),
            vector: Some(vector_index(idx)),
            ..Default::default()
        }],
        options,
        ..Default::default()
    }
}
