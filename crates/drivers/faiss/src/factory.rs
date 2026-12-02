//! `faiss.index_factory(d, "…", metric)` for the indexes DBine writes, and
//! back: the factory string that makes an index like a given one.

use crate::format::model::*;
use dbine_driver::{Error, Result};

fn refuse(s: &str) -> Error {
    Error::Query(format!(
        "DBine no crea índices con la fábrica «{s}».\nCrea Flat, HNSW32 (o HNSW32,Flat, HNSW32,SQ8, HNSW32,PQ16), IVF1024,Flat, IVF1024,PQ16, IVF1024,SQ8, IVF1024_HNSW32,Flat, PQ16, SQ8, SQfp16 y los binarios BFlat, BHNSW32 y BIVF1024, cada uno con IDMap, o IDMap2, delante si se quieren ids propios."
    ))
}

fn num(s: &str) -> Option<u64> {
    let (digits, mult) = match s.strip_suffix('k') {
        Some(d) => (d, 1024),
        None => match s.strip_suffix('M') {
            Some(d) => (d, 1024 * 1024),
            None => (s, 1),
        },
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().map(|n| n * mult)
}

fn flat(d: i32, metric: Metric) -> Index {
    Index::Flat {
        h: Header::new(d, metric, true),
        codes: Vec::new(),
    }
}

/// `PQ16`, `PQ16x4`, `PQ16x8np`: (M, nbits).
fn parse_pq(s: &str) -> Option<(u64, u64)> {
    let s = s.strip_prefix("PQ")?;
    let s = s.strip_suffix("np").unwrap_or(s);
    let (m, nbits) = match s.split_once('x') {
        Some((m, b)) => (num(m)?, num(b)?),
        None => (num(s)?, 8),
    };
    (m > 0 && (1..=16).contains(&nbits)).then_some((m, nbits))
}

fn new_pq(d: i32, m: u64, nbits: u64) -> Result<Pq> {
    if !(d as u64).is_multiple_of(m) {
        return Err(Error::Query(format!(
            "Un PQ de {m} partes necesita que las dimensiones ({d}) sean múltiplo de {m}."
        )));
    }
    Ok(Pq {
        d: d as u64,
        m,
        nbits,
        centroids: vec![0.0; (d as u64 * (1 << nbits)) as usize],
    })
}

fn new_sq(d: i32, name: &str) -> Option<Sq> {
    let q = qtype::from_factory(name)?;
    Some(Sq {
        qtype: q,
        rangestat: 0,
        rangestat_arg: 0.0,
        d: d as u64,
        code_size: qtype::code_size(q, d as usize)? as u64,
        trained: Vec::new(),
    })
}

fn hnsw_index(d: i32, metric: Metric, m: i32, storage: &str) -> Result<Index> {
    let graph = Hnsw::new(m);
    let (kind, storage) = if storage.is_empty() || storage == "Flat" {
        (HnswKind::Flat, flat(d, metric))
    } else if let Some((pm, nbits)) = parse_pq(storage) {
        let pq = new_pq(d, pm, nbits)?;
        let mut h = Header::new(d, metric, false);
        h.metric_arg = 0.0;
        (
            HnswKind::Pq,
            Index::Pq {
                h,
                polysemous_ht: (pm * nbits + 1) as i32,
                pq,
                codes: Vec::new(),
                search_type: 0,
                encode_signs: false,
            },
        )
    } else if let Some(sq) = new_sq(d, storage) {
        let trained = !crate::algo::quant::sq_needs_training(sq.qtype);
        (
            HnswKind::Sq,
            Index::Sq {
                h: Header::new(d, metric, trained),
                sq,
                codes: Vec::new(),
            },
        )
    } else {
        return Err(Error::Query(String::new()));
    };
    Ok(Index::Hnsw {
        h: Header::new(d, metric, storage.is_trained()),
        kind,
        graph,
        storage: Some(Box::new(storage)),
    })
}

fn ivf_index(d: i32, metric: Metric, nlist: u64, quantizer: Index, codec: &str) -> Result<Index> {
    let (codec, code_size) = if codec == "Flat" {
        (IvfCodec::Flat, d as u64 * 4)
    } else if let Some((m, nbits)) = parse_pq(codec) {
        let pq = new_pq(d, m, nbits)?;
        let cs = pq.code_size() as u64;
        (
            IvfCodec::Pq {
                by_residual: true,
                code_size: cs,
                pq,
            },
            cs,
        )
    } else if let Some(sq) = new_sq(d, codec) {
        let cs = sq.code_size;
        (
            IvfCodec::Sq {
                sq,
                code_size: cs,
                by_residual: true,
            },
            cs,
        )
    } else {
        return Err(Error::Query(String::new()));
    };
    Ok(Index::Ivf {
        h: Header::new(d, metric, false),
        nlist,
        nprobe: 1,
        quantizer: Box::new(quantizer),
        direct_map: DirectMap::default(),
        codec,
        invlists: Some(InvLists {
            nlist,
            code_size,
            sizes: vec![0; nlist as usize],
            lists: vec![List::default(); nlist as usize],
        }),
    })
}

/// A new, empty index (`index_factory`).
pub fn create(description: &str, d: i32, metric: Metric) -> Result<Index> {
    let s = description.trim().replace(' ', "");
    let fail = || refuse(description.trim());
    if d <= 0 || d > (1 << 20) {
        return Err(Error::Query(format!(
            "Las dimensiones tienen que ser un número entre 1 y {}.",
            1 << 20
        )));
    }
    if !crate::algo::distance::computes(metric) {
        return Err(Error::Unsupported(crate::engine::GOWER.into()));
    }
    // IDMap / IDMap2, before or after (Faiss takes both).
    for (tag, two) in [("IDMap2", true), ("IDMap", false)] {
        let rest = s
            .strip_prefix(&format!("{tag},"))
            .or_else(|| s.strip_suffix(&format!(",{tag}")));
        if let Some(rest) = rest {
            let inner = create(rest, d, metric)?;
            return Ok(wrap_idmap(inner, two));
        }
    }
    if let Some(rest) = s.strip_prefix('B') {
        return binary(rest, d, metric).ok_or_else(fail);
    }
    if s == "Flat" {
        return Ok(flat(d, metric));
    }
    if let Some(rest) = s.strip_prefix("HNSW") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let m = if digits.is_empty() {
            32
        } else {
            digits.parse::<i32>().map_err(|_| fail())?
        };
        let tail = &rest[digits.len()..];
        let storage = match tail.chars().next() {
            None => "",
            Some(',') | Some('_') => &tail[1..],
            _ => return Err(fail()),
        };
        if m < 2 {
            return Err(fail());
        }
        if metric != Metric::L2
            && metric != Metric::INNER_PRODUCT
            && !storage.is_empty()
            && storage != "Flat"
        {
            return Err(fail());
        }
        return hnsw_index(d, metric, m, storage).map_err(|e| match e {
            Error::Query(m) if m.is_empty() => fail(),
            other => other,
        });
    }
    if let Some(rest) = s.strip_prefix("IVF") {
        let (coarse, codec) = rest.split_once(',').ok_or_else(fail)?;
        let (n, qhnsw) = match coarse.split_once("_HNSW") {
            Some((n, m)) => (
                n,
                Some(if m.is_empty() {
                    32
                } else {
                    m.parse::<i32>().map_err(|_| fail())?
                }),
            ),
            None => (coarse, None),
        };
        let nlist = num(n).filter(|&n| n > 0).ok_or_else(fail)?;
        if metric != Metric::L2 && metric != Metric::INNER_PRODUCT {
            return Err(fail());
        }
        let quantizer = match qhnsw {
            Some(m) => hnsw_index(d, metric, m, "")?,
            None => flat(d, metric),
        };
        return ivf_index(d, metric, nlist, quantizer, codec).map_err(|e| match e {
            Error::Query(m) if m.is_empty() => fail(),
            other => other,
        });
    }
    if metric != Metric::L2 && metric != Metric::INNER_PRODUCT {
        return Err(fail());
    }
    if let Some((m, nbits)) = parse_pq(&s) {
        let pq = new_pq(d, m, nbits)?;
        return Ok(Index::Pq {
            h: Header::new(d, metric, false),
            polysemous_ht: (m * nbits + 1) as i32,
            pq,
            codes: Vec::new(),
            search_type: 0,
            encode_signs: false,
        });
    }
    if let Some(sq) = new_sq(d, &s) {
        let trained = !crate::algo::quant::sq_needs_training(sq.qtype);
        return Ok(Index::Sq {
            h: Header::new(d, metric, trained),
            sq,
            codes: Vec::new(),
        });
    }
    Err(fail())
}

pub fn wrap_idmap(inner: Index, two: bool) -> Index {
    if inner.is_binary() {
        let (Index::BinFlat { h, .. }
        | Index::BinHnsw { h, .. }
        | Index::BinIvf { h, .. }
        | Index::BinIdMap { h, .. }) = &inner
        else {
            unreachable!("binary index")
        };
        return Index::BinIdMap {
            h: h.clone(),
            two,
            inner: Box::new(inner),
            ids: Vec::new(),
        };
    }
    let h = Header {
        d: inner.d() as i32,
        ntotal: inner.ntotal(),
        is_trained: inner.is_trained(),
        metric: inner.metric(),
        metric_arg: inner.metric_arg(),
    };
    Index::IdMap {
        h,
        two,
        inner: Box::new(inner),
        ids: Vec::new(),
    }
}

fn bin_header(d: i32, trained: bool) -> BinHeader {
    BinHeader {
        d,
        code_size: d / 8,
        ntotal: 0,
        is_trained: trained,
        metric: Metric::L2,
    }
}

/// `index_binary_factory(d, "BFlat" | "BHNSW32" | "BIVF1024")`.
fn binary(rest: &str, d: i32, _metric: Metric) -> Option<Index> {
    if d % 8 != 0 {
        return None;
    }
    let bflat = || Index::BinFlat {
        h: bin_header(d, true),
        xb: Vec::new(),
    };
    if rest == "Flat" {
        return Some(bflat());
    }
    if let Some(m) = rest.strip_prefix("HNSW") {
        let m = if m.is_empty() {
            32
        } else {
            m.parse::<i32>().ok()?
        };
        return Some(Index::BinHnsw {
            h: bin_header(d, true),
            graph: Hnsw::new(m),
            storage: Box::new(bflat()),
        });
    }
    if let Some(n) = rest.strip_prefix("IVF") {
        let nlist = num(n).filter(|&n| n > 0)?;
        return Some(Index::BinIvf {
            h: bin_header(d, false),
            nlist,
            nprobe: 1,
            quantizer: Box::new(bflat()),
            direct_map: DirectMap::default(),
            invlists: Some(InvLists {
                nlist,
                code_size: (d / 8) as u64,
                sizes: vec![0; nlist as usize],
                lists: vec![List::default(); nlist as usize],
            }),
        });
    }
    None
}

fn pq_name(pq: &Pq) -> String {
    if pq.nbits == 8 {
        format!("PQ{}", pq.m)
    } else {
        format!("PQ{}x{}", pq.m, pq.nbits)
    }
}

fn sq_name(sq: &Sq) -> String {
    qtype::factory(sq.qtype)
        .map(str::to_string)
        .unwrap_or_else(|| format!("SQ?{}", sq.qtype))
}

/// The factory string of an index like `idx` (its settings, not its data).
pub fn describe(idx: &Index) -> String {
    match idx {
        Index::Flat { .. } => "Flat".into(),
        Index::IdMap { two, inner, .. } | Index::BinIdMap { two, inner, .. } => {
            format!(
                "{},{}",
                if *two { "IDMap2" } else { "IDMap" },
                describe(inner)
            )
        }
        Index::Hnsw {
            kind,
            graph,
            storage,
            ..
        } => {
            let m = graph.m();
            match (kind, storage.as_deref()) {
                (HnswKind::Pq, Some(Index::Pq { pq, .. })) => format!("HNSW{m},{}", pq_name(pq)),
                (HnswKind::Sq, Some(Index::Sq { sq, .. })) => format!("HNSW{m},{}", sq_name(sq)),
                _ => format!("HNSW{m},Flat"),
            }
        }
        Index::Ivf {
            nlist,
            quantizer,
            codec,
            ..
        } => {
            let coarse = match quantizer.as_ref() {
                Index::Hnsw { graph, .. } => format!("IVF{nlist}_HNSW{}", graph.m()),
                _ => format!("IVF{nlist}"),
            };
            let code = match codec {
                IvfCodec::Flat => "Flat".to_string(),
                IvfCodec::Pq { pq, .. } => pq_name(pq),
                IvfCodec::Sq { sq, .. } => sq_name(sq),
            };
            format!("{coarse},{code}")
        }
        Index::Pq { pq, .. } => pq_name(pq),
        Index::Sq { sq, .. } => sq_name(sq),
        Index::BinFlat { .. } => "BFlat".into(),
        Index::BinHnsw { graph, .. } => format!("BHNSW{}", graph.m()),
        Index::BinIvf {
            nlist, quantizer, ..
        } => match quantizer.as_ref() {
            Index::BinHnsw { graph, .. } => format!("BIVF{nlist}_HNSW{}", graph.m()),
            _ => format!("BIVF{nlist}"),
        },
    }
}

/// Faiss's class names, outer to inner (`IndexIDMap2 › IndexHNSWFlat`).
pub fn classes(idx: &Index) -> String {
    let own = match idx {
        Index::Flat { h, .. } => match h.metric {
            Metric::L2 => "IndexFlatL2",
            Metric::INNER_PRODUCT => "IndexFlatIP",
            _ => "IndexFlat",
        },
        Index::IdMap { two, .. } => {
            if *two {
                "IndexIDMap2"
            } else {
                "IndexIDMap"
            }
        }
        Index::Hnsw { kind, .. } => match kind {
            HnswKind::Flat => "IndexHNSWFlat",
            HnswKind::Pq => "IndexHNSWPQ",
            HnswKind::Sq => "IndexHNSWSQ",
        },
        Index::Ivf { codec, .. } => match codec {
            IvfCodec::Flat => "IndexIVFFlat",
            IvfCodec::Pq { .. } => "IndexIVFPQ",
            IvfCodec::Sq { .. } => "IndexIVFScalarQuantizer",
        },
        Index::Pq { .. } => "IndexPQ",
        Index::Sq { .. } => "IndexScalarQuantizer",
        Index::BinFlat { .. } => "IndexBinaryFlat",
        Index::BinIdMap { two, .. } => {
            if *two {
                "IndexBinaryIDMap2"
            } else {
                "IndexBinaryIDMap"
            }
        }
        Index::BinHnsw { .. } => "IndexBinaryHNSW",
        Index::BinIvf { .. } => "IndexBinaryIVF",
    };
    match idx {
        Index::IdMap { inner, .. } | Index::BinIdMap { inner, .. } => {
            format!("{own} › {}", classes(inner))
        }
        _ => own.to_string(),
    }
}
