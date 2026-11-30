//! `faiss.read_index` / `faiss.read_index_binary` for the classes DBine
//! reads (see `model`), field by field as `faiss/impl/index_read.cpp`
//! reads them. Any other class is refused with its name.

use super::io::{corrupt, fourcc_text, Reader};
use super::model::*;
use dbine_driver::{Error, Result};
use std::io::{Read, Seek};
use std::path::Path;

/// Faiss's class for a code DBine doesn't read, to say which it is.
pub fn class_name(f: &[u8; 4]) -> Option<&'static str> {
    Some(match f {
        b"IxPT" => "IndexPreTransform",
        b"IxHe" | b"IxHE" => "IndexLSH",
        b"IxRF" => "IndexRefine",
        b"IxRP" => "IndexRefinePanorama",
        b"IxRq" => "IndexResidualQuantizer",
        b"IxLS" => "IndexLocalSearchQuantizer",
        b"IxPR" => "IndexProductResidualQuantizer",
        b"IxPL" => "IndexProductLocalSearchQuantizer",
        b"Ix2L" => "Index2Layer",
        b"IxLa" => "IndexLattice",
        b"IxFP" | b"IxFp" => "IndexFlatPanorama",
        b"IxEe" => "IndexEDEN",
        b"IwFd" => "IndexIVFFlatDedup",
        b"IwP2" => "IndexIVFFlatPanorama",
        b"IwLS" => "IndexIVFLocalSearchQuantizer",
        b"IwRQ" => "IndexIVFResidualQuantizer",
        b"IwPL" => "IndexIVFProductLocalSearchQuantizer",
        b"IwPR" => "IndexIVFProductResidualQuantizer",
        b"IwSh" => "IndexIVFSpectralHash",
        b"IwQR" | b"IvQR" => "IndexIVFPQR",
        b"IwIQ" => "IndexIVFIndependentQuantizer",
        b"IvFl" | b"IvFL" | b"IvPQ" | b"IvSQ" | b"IvSq" => "IndexIVF",
        b"Imiq" => "MultiIndexQuantizer",
        b"ImRQ" => "ResidualCoarseQuantizer",
        b"IHN2" => "IndexHNSW2Level",
        b"IHNc" | b"IHc2" => "IndexHNSWCagra",
        b"IHfP" => "IndexHNSWFlatPanorama",
        b"IHNr" => "IndexHNSWRaBitQ",
        b"IH00" => "IndexHNSW",
        b"INSf" | b"INSp" | b"INSs" => "IndexNSG",
        b"INNf" => "IndexNNDescentFlat",
        b"IPfs" | b"ISfs" => "IndexPQFastScan",
        b"IwPf" | b"IwSf" => "IndexIVFPQFastScan",
        b"IRMf" | b"IRMh" => "IndexRowwiseMinMax",
        b"Ixrq" | b"Ixrr" => "IndexRaBitQ",
        b"Iwrq" | b"Iwrr" => "IndexIVFRaBitQ",
        b"IwDr" => "IndexIVFRaBitQFastScan",
        b"IBFf" => "IndexBinaryFromFloat",
        b"IBHh" => "IndexBinaryHash",
        b"IBHm" => "IndexBinaryMultiHash",
        b"IBHc" => "IndexBinaryHNSWCagra",
        _ => return None,
    })
}

pub fn unsupported(f: &[u8; 4]) -> Error {
    match class_name(f) {
        Some(name) => Error::Unsupported(format!(
            "DBine no lee este tipo de índice de Faiss: {name} (código {}).\nDBine lee Flat, IDMap, IDMap2, HNSW (Flat, SQ y PQ), IVF (Flat, SQ y PQ), PQ y SQ, y los binarios Flat, IDMap, HNSW e IVF.",
            fourcc_text(f)
        )),
        None => Error::Query(format!(
            "El archivo no es un índice de Faiss: no empieza con un tipo de índice que Faiss escriba (empieza con {}).",
            fourcc_text(f)
        )),
    }
}

/// An index file, whole or (with `peek`) without its bulk data.
pub fn read_file(path: &Path, peek: bool) -> Result<Index> {
    let f = std::fs::File::open(path).map_err(|e| {
        Error::Query(format!(
            "No se pudo abrir el índice «{}»: {e}",
            path.display()
        ))
    })?;
    let len = f
        .metadata()
        .map_err(|e| Error::Query(format!("No se pudo leer el archivo del índice: {e}")))?
        .len();
    let mut r = Reader::new(std::io::BufReader::with_capacity(1 << 16, f), len, peek);
    read_any(&mut r)
}

/// A float or binary index, told apart by its code (`IB…` is binary).
pub fn read_any<R: Read + Seek>(r: &mut Reader<R>) -> Result<Index> {
    let f = r.fourcc()?;
    if f.starts_with(b"IB") {
        read_binary_body(r, f)
    } else {
        read_body(r, f)
    }
}

fn header<R: Read + Seek>(r: &mut Reader<R>) -> Result<Header> {
    let d = r.i32()?;
    let ntotal = r.i64()?;
    if !(0..=(1 << 20)).contains(&d) {
        return Err(corrupt("d", d));
    }
    if ntotal < 0 {
        return Err(corrupt("ntotal", ntotal));
    }
    let _dummy = r.i64()?;
    let _dummy = r.i64()?;
    let is_trained = r.bool("is_trained")?;
    let metric = Metric(r.i32()?);
    if !metric.valid() {
        return Err(corrupt("metric_type", metric.0));
    }
    let metric_arg = if metric.0 > 1 { r.f32()? } else { 0.0 };
    Ok(Header {
        d,
        ntotal,
        is_trained,
        metric,
        metric_arg,
    })
}

fn bin_header<R: Read + Seek>(r: &mut Reader<R>) -> Result<BinHeader> {
    let d = r.i32()?;
    let code_size = r.i32()?;
    let ntotal = r.i64()?;
    let is_trained = r.bool("is_trained")?;
    let metric = Metric(r.i32()?);
    if d <= 0 || d % 8 != 0 {
        return Err(corrupt("d", d));
    }
    if code_size != d / 8 {
        return Err(corrupt("code_size", code_size));
    }
    if ntotal < 0 {
        return Err(corrupt("ntotal", ntotal));
    }
    Ok(BinHeader {
        d,
        code_size,
        ntotal,
        is_trained,
        metric,
    })
}

fn check_len(peek: bool, got: usize, want: u64, field: &str) -> Result<()> {
    if !peek && got as u64 != want {
        return Err(corrupt(field, got));
    }
    Ok(())
}

fn hnsw<R: Read + Seek>(r: &mut Reader<R>) -> Result<Hnsw> {
    let assign_probas = r.vec_f64()?;
    let cum_nneighbor_per_level = r.vec_i32()?;
    let levels = r.bulk_i32()?;
    let offsets = r.bulk_u64()?;
    let neighbors = r.bulk_i32()?;
    let entry_point = r.i32()?;
    let max_level = r.i32()?;
    let ef_construction = r.i32()?;
    let ef_search = r.i32()?;
    let upper_beam = r.i32()?;
    if cum_nneighbor_per_level.len() < 2 {
        return Err(corrupt(
            "cum_nneighbor_per_level",
            cum_nneighbor_per_level.len(),
        ));
    }
    if !r.peek {
        if offsets.len() != levels.len() + 1 {
            return Err(corrupt("offsets", offsets.len()));
        }
        let top = cum_nneighbor_per_level.len() as i32 - 1;
        for &l in &levels {
            if l < 1 || l > top {
                return Err(corrupt("levels", l));
            }
        }
        if offsets.last().copied().unwrap_or(0) as usize != neighbors.len() {
            return Err(corrupt("neighbors", neighbors.len()));
        }
        let n = levels.len() as i32;
        if neighbors.iter().any(|&v| v < -1 || v >= n) {
            return Err(corrupt("neighbors", n));
        }
        if n > 0 && !(0..n).contains(&entry_point) {
            return Err(corrupt("entry_point", entry_point));
        }
    }
    Ok(Hnsw {
        assign_probas,
        cum_nneighbor_per_level,
        levels,
        offsets,
        neighbors,
        entry_point,
        max_level,
        ef_construction,
        ef_search,
        upper_beam,
    })
}

fn pq<R: Read + Seek>(r: &mut Reader<R>) -> Result<Pq> {
    let d = r.u64()?;
    let m = r.u64()?;
    let nbits = r.u64()?;
    if m == 0 || d % m != 0 {
        return Err(corrupt("M", m));
    }
    if !(1..=24).contains(&nbits) {
        return Err(corrupt("nbits", nbits));
    }
    let centroids = r.vec_f32()?;
    if centroids.len() as u64 != d * (1 << nbits) {
        return Err(corrupt("centroids", centroids.len()));
    }
    Ok(Pq {
        d,
        m,
        nbits,
        centroids,
    })
}

fn sq<R: Read + Seek>(r: &mut Reader<R>, d: i32) -> Result<Sq> {
    let qtype = r.i32()?;
    let rangestat = r.i32()?;
    let rangestat_arg = r.f32()?;
    let sd = r.u64()?;
    let code_size = r.u64()?;
    if sd != d as u64 {
        return Err(corrupt("d", sd));
    }
    let trained = r.vec_f32()?;
    if qtype::code_size(qtype, sd as usize).is_none() {
        return Err(Error::Unsupported(format!(
            "DBine no lee este cuantizador escalar de Faiss (qtype {qtype}).\nDBine lee SQ8, SQ4, SQ6, SQfp16, SQbf16, SQ8_uniform, SQ4_uniform, SQ8_direct y SQ8_direct_signed."
        )));
    }
    Ok(Sq {
        qtype,
        rangestat,
        rangestat_arg,
        d: sd,
        code_size,
        trained,
    })
}

fn direct_map<R: Read + Seek>(r: &mut Reader<R>) -> Result<DirectMap> {
    let kind = r.u8()?;
    if kind > DirectMap::HASHTABLE {
        return Err(corrupt("direct_map", kind));
    }
    let array = r.bulk_i64()?;
    let hashtable = if kind == DirectMap::HASHTABLE {
        r.vec_pairs()?
    } else {
        Vec::new()
    };
    Ok(DirectMap {
        kind,
        array,
        hashtable,
    })
}

fn invlists<R: Read + Seek>(r: &mut Reader<R>) -> Result<Option<InvLists>> {
    let f = r.fourcc()?;
    match &f {
        b"il00" => return Ok(None),
        b"ilar" => {}
        b"ilod" => {
            return Err(Error::Unsupported(
                "Las listas de este índice IVF están en otro archivo (OnDiskInvertedLists): DBine lee las que están dentro del índice.".into(),
            ))
        }
        _ => {
            return Err(Error::Unsupported(format!(
                "DBine no lee las listas invertidas de Faiss de tipo {}: lee las ArrayInvertedLists (ilar).",
                fourcc_text(&f)
            )))
        }
    }
    let nlist = r.u64()?;
    let code_size = r.u64()?;
    if nlist > r.remaining() {
        return Err(corrupt("nlist", nlist));
    }
    let list_type = r.fourcc()?;
    let mut sizes = vec![0u64; nlist as usize];
    match &list_type {
        b"full" => {
            let s = r.vec_u64()?;
            if s.len() as u64 != nlist {
                return Err(corrupt("sizes", s.len()));
            }
            sizes = s;
        }
        b"sprs" => {
            let s = r.vec_u64()?;
            if s.len() % 2 != 0 {
                return Err(corrupt("sizes", s.len()));
            }
            for p in s.as_chunks::<2>().0 {
                let slot = sizes
                    .get_mut(p[0] as usize)
                    .ok_or_else(|| corrupt("sizes", p[0]))?;
                *slot = p[1];
            }
        }
        _ => return Err(corrupt("list_type", fourcc_text(&list_type))),
    }
    let mut lists = Vec::with_capacity(if r.peek { 0 } else { nlist as usize });
    for &n in &sizes {
        let bytes = n
            .checked_mul(code_size)
            .ok_or_else(|| corrupt("sizes", n))?;
        let codes = r.known::<u8>(bytes)?;
        let ids = r.known::<i64>(n)?;
        if !r.peek {
            lists.push(List { ids, codes });
        }
    }
    Ok(Some(InvLists {
        nlist,
        code_size,
        sizes,
        lists,
    }))
}

fn read_body<R: Read + Seek>(r: &mut Reader<R>, f: [u8; 4]) -> Result<Index> {
    let peek = r.peek;
    match &f {
        b"IxF2" | b"IxFI" | b"IxFl" => {
            let mut h = header(r)?;
            if &f == b"IxF2" {
                h.metric = Metric::L2;
            } else if &f == b"IxFI" {
                h.metric = Metric::INNER_PRODUCT;
            }
            let raw = r.bulk_xb()?;
            check_len(peek, raw.len(), h.ntotal as u64 * h.d as u64 * 4, "codes")?;
            let codes = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            Ok(Index::Flat { h, codes })
        }
        b"IxMp" | b"IxM2" => {
            let h = header(r)?;
            let inner = read_any(r)?;
            if inner.is_binary() {
                return Err(corrupt("index", "binary"));
            }
            let ids = r.bulk_i64()?;
            check_len(peek, ids.len(), h.ntotal as u64, "id_map")?;
            if inner.ntotal() != h.ntotal {
                return Err(corrupt("ntotal", inner.ntotal()));
            }
            Ok(Index::IdMap {
                h,
                two: &f == b"IxM2",
                inner: Box::new(inner),
                ids,
            })
        }
        b"IHNf" | b"IHNp" | b"IHNs" => {
            let h = header(r)?;
            let graph = hnsw(r)?;
            check_len(peek, graph.levels.len(), h.ntotal as u64, "levels")?;
            let storage = {
                let sf = r.fourcc()?;
                if &sf == b"null" {
                    None
                } else {
                    Some(Box::new(read_body(r, sf)?))
                }
            };
            let kind = match &f {
                b"IHNf" => HnswKind::Flat,
                b"IHNp" => HnswKind::Pq,
                _ => HnswKind::Sq,
            };
            if let Some(s) = &storage {
                let fits = matches!(
                    (kind, s.as_ref()),
                    (HnswKind::Flat, Index::Flat { .. })
                        | (HnswKind::Pq, Index::Pq { .. })
                        | (HnswKind::Sq, Index::Sq { .. })
                );
                if !fits || s.ntotal() != h.ntotal || s.d() != h.d as usize {
                    return Err(corrupt("storage", fourcc_text(&f)));
                }
            }
            Ok(Index::Hnsw {
                h,
                kind,
                graph,
                storage,
            })
        }
        b"IwFl" | b"IwPQ" | b"IwSq" | b"IwSQ" => {
            let h = header(r)?;
            let nlist = r.u64()?;
            let nprobe = r.u64()?;
            let quantizer = read_any(r)?;
            if quantizer.is_binary() {
                return Err(corrupt("quantizer", "binary"));
            }
            let direct_map = direct_map(r)?;
            let codec = match &f {
                b"IwFl" => IvfCodec::Flat,
                b"IwPQ" => {
                    let by_residual = r.bool("by_residual")?;
                    let code_size = r.u64()?;
                    let pq = pq(r)?;
                    IvfCodec::Pq {
                        by_residual,
                        code_size,
                        pq,
                    }
                }
                _ => {
                    let sq = sq(r, h.d)?;
                    let code_size = r.u64()?;
                    let by_residual = if &f == b"IwSQ" {
                        true
                    } else {
                        r.bool("by_residual")?
                    };
                    IvfCodec::Sq {
                        sq,
                        code_size,
                        by_residual,
                    }
                }
            };
            let invlists = invlists(r)?;
            if let Some(il) = &invlists {
                if il.nlist != nlist {
                    return Err(corrupt("nlist", il.nlist));
                }
            }
            Ok(Index::Ivf {
                h,
                nlist,
                nprobe,
                quantizer: Box::new(quantizer),
                direct_map,
                codec,
                invlists,
            })
        }
        b"IxPq" | b"IxPQ" | b"IxPo" => {
            let h = header(r)?;
            let pq = pq(r)?;
            let codes = r.bulk_u8()?;
            check_len(
                peek,
                codes.len(),
                h.ntotal as u64 * pq.code_size() as u64,
                "codes",
            )?;
            let (search_type, encode_signs, polysemous_ht) = if &f == b"IxPQ" {
                (0, false, 0)
            } else {
                (r.i32()?, r.bool("encode_signs")?, r.i32()?)
            };
            Ok(Index::Pq {
                h,
                pq,
                codes,
                search_type,
                encode_signs,
                polysemous_ht,
            })
        }
        b"IxSQ" => {
            let h = header(r)?;
            let sq = sq(r, h.d)?;
            let codes = r.bulk_u8()?;
            check_len(peek, codes.len(), h.ntotal as u64 * sq.code_size, "codes")?;
            Ok(Index::Sq { h, sq, codes })
        }
        _ => Err(unsupported(&f)),
    }
}

fn read_binary<R: Read + Seek>(r: &mut Reader<R>) -> Result<Index> {
    let f = r.fourcc()?;
    if !f.starts_with(b"IB") {
        return Err(corrupt("index", fourcc_text(&f)));
    }
    read_binary_body(r, f)
}

fn read_binary_body<R: Read + Seek>(r: &mut Reader<R>, f: [u8; 4]) -> Result<Index> {
    let peek = r.peek;
    match &f {
        b"IBxF" => {
            let h = bin_header(r)?;
            let xb = r.bulk_u8()?;
            check_len(peek, xb.len(), h.ntotal as u64 * h.code_size as u64, "xb")?;
            Ok(Index::BinFlat { h, xb })
        }
        b"IBMp" | b"IBM2" => {
            let h = bin_header(r)?;
            let inner = read_binary(r)?;
            let ids = r.bulk_i64()?;
            check_len(peek, ids.len(), h.ntotal as u64, "id_map")?;
            if inner.ntotal() != h.ntotal {
                return Err(corrupt("ntotal", inner.ntotal()));
            }
            Ok(Index::BinIdMap {
                h,
                two: &f == b"IBM2",
                inner: Box::new(inner),
                ids,
            })
        }
        b"IBHf" => {
            let h = bin_header(r)?;
            let graph = hnsw(r)?;
            check_len(peek, graph.levels.len(), h.ntotal as u64, "levels")?;
            let storage = read_binary(r)?;
            if !matches!(storage, Index::BinFlat { .. }) || storage.ntotal() != h.ntotal {
                return Err(corrupt("storage", "IBHf"));
            }
            Ok(Index::BinHnsw {
                h,
                graph,
                storage: Box::new(storage),
            })
        }
        b"IBwF" => {
            let h = bin_header(r)?;
            let nlist = r.u64()?;
            let nprobe = r.u64()?;
            let quantizer = read_binary(r)?;
            let direct_map = direct_map(r)?;
            let invlists = invlists(r)?;
            Ok(Index::BinIvf {
                h,
                nlist,
                nprobe,
                quantizer: Box::new(quantizer),
                direct_map,
                invlists,
            })
        }
        _ => Err(unsupported(&f)),
    }
}
