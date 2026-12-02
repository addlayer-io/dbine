//! What Faiss does with an index, on the model of `format`: read the
//! stored vectors back (`reconstruct`), `search`, `range_search`, `add`,
//! `add_with_ids`, `remove_ids` and `train`, with Faiss's rules for which
//! index allows what. A refusal says Faiss's reason.

use crate::algo::distance::{self, hamming};
use crate::algo::hnsw::{self, Rng};
use crate::algo::quant;
use crate::format::model::*;
use dbine_driver::{Error, Result};
use std::collections::{HashMap, HashSet};

/// Vectors one after the other: floats, or a binary index's bytes.
#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    F32(Vec<f32>),
    Bits(Vec<u8>),
}

impl Data {
    pub fn empty_like(idx: &Index) -> Data {
        if idx.is_binary() {
            Data::Bits(Vec::new())
        } else {
            Data::F32(Vec::new())
        }
    }
}

/// Stored vectors with their ids, in the index's order.
#[derive(Debug, Clone, PartialEq)]
pub struct Rows {
    pub ids: Vec<i64>,
    /// Floats per vector, or bytes per binary vector.
    pub width: usize,
    pub data: Data,
}

impl Rows {
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn f32_at(&self, i: usize) -> Option<&[f32]> {
        match &self.data {
            Data::F32(v) => v.get(i * self.width..(i + 1) * self.width),
            Data::Bits(_) => None,
        }
    }

    pub fn bits_at(&self, i: usize) -> Option<&[u8]> {
        match &self.data {
            Data::Bits(v) => v.get(i * self.width..(i + 1) * self.width),
            Data::F32(_) => None,
        }
    }
}

/// A search's settings: Faiss's `k`, `nprobe` and `efSearch`, or a scan of
/// every stored vector (`exact`).
#[derive(Debug, Clone, Default)]
pub struct Params {
    pub nprobe: Option<usize>,
    pub ef_search: Option<usize>,
    pub exact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: i64,
    /// What Faiss reports: the squared L2 distance, the inner product…
    pub score: f32,
}

pub const NO_STORAGE: &str = "Este índice HNSW se guardó sin sus vectores (IO_FLAG_SKIP_STORAGE): no hay vectores que leer ni dónde buscar.";
pub const NO_LISTS: &str = "Este índice IVF se guardó sin sus listas invertidas: no hay vectores que leer ni dónde buscar.";
pub const UNTRAINED: &str =
    "El índice no está entrenado: primero hay que entrenarlo con vectores de ejemplo (train).";
pub const NO_REMOVE_HNSW: &str = "Faiss no borra vectores de un índice HNSW: su grafo no lo permite.\nHay que crear el índice de nuevo sin esos vectores.";
pub const NO_REMOVE_ARRAY_MAP: &str = "Faiss no borra vectores de un índice IVF con el mapa directo de tipo arreglo: hay que cambiarlo a una tabla hash (make_direct_map con Hashtable) o quitarlo.";
pub const NO_REMOVE_IDMAP_IVF: &str = "Un IDMap alrededor de un IVF no puede borrar vectores sin desordenar sus ids.\nEl IVF ya guarda los ids él mismo: conviene usarlo sin el IDMap.";
pub const IDS_NEED_IDMAP: &str = "Este índice no guarda ids: cada vector toma su posición.\nPara elegir los ids, el índice tiene que estar dentro de un IDMap (una fábrica que empiece con IDMap,).";
pub const IDMAP_NEEDS_IDS: &str =
    "Un IDMap necesita el id de cada vector: Faiss no los inventa (add_with_ids).";
pub const ARRAY_MAP_SEQUENTIAL: &str = "Este índice IVF tiene un mapa directo de tipo arreglo: Faiss solo le agrega vectores con ids seguidos desde su cantidad actual.";
pub const GOWER: &str = "DBine no calcula la distancia de Gower: necesita saber qué dimensiones son categóricas, y Faiss no lo guarda en el índice.";

fn bad_dims(want: usize, got: usize) -> Error {
    Error::Query(format!(
        "El vector tiene {got} dimensiones y el índice, {want}."
    ))
}

fn flat_f32(idx: &Index) -> Option<&[f32]> {
    match idx {
        Index::Flat { codes, .. } => Some(codes),
        _ => None,
    }
}

/// The internal ids and vectors of an index without its ID map.
fn core_entries(idx: &Index) -> Result<(Vec<i64>, Data)> {
    match idx {
        Index::Flat { h, codes } => Ok(((0..h.ntotal).collect(), Data::F32(codes.clone()))),
        Index::Pq { h, pq, codes, .. } => {
            let cs = pq.code_size();
            let mut out = Vec::with_capacity(h.ntotal as usize * h.d as usize);
            for c in codes.chunks_exact(cs.max(1)).take(h.ntotal as usize) {
                out.extend(quant::pq_decode(pq, c));
            }
            Ok(((0..h.ntotal).collect(), Data::F32(out)))
        }
        Index::Sq { h, sq, codes } => {
            let cs = sq.code_size as usize;
            let mut out = Vec::with_capacity(h.ntotal as usize * h.d as usize);
            for c in codes.chunks_exact(cs.max(1)).take(h.ntotal as usize) {
                out.extend(quant::sq_decode(sq, c));
            }
            Ok(((0..h.ntotal).collect(), Data::F32(out)))
        }
        Index::Hnsw { storage, .. } => match storage {
            Some(s) => core_entries(s),
            None => Err(Error::Unsupported(NO_STORAGE.into())),
        },
        Index::Ivf {
            h,
            quantizer,
            codec,
            invlists,
            ..
        } => {
            let il = invlists
                .as_ref()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            let (_, cents) = core_entries(quantizer)?;
            let Data::F32(cents) = cents else {
                return Err(Error::Query(NO_LISTS.into()));
            };
            let d = h.d as usize;
            let mut ids = Vec::new();
            let mut out = Vec::new();
            for (l, list) in il.lists.iter().enumerate() {
                let c = cents.get(l * d..(l + 1) * d);
                let cs = il.code_size as usize;
                for (k, &id) in list.ids.iter().enumerate() {
                    let code = &list.codes[k * cs..(k + 1) * cs];
                    ids.push(id);
                    out.extend(decode_ivf(codec, code, c, d));
                }
            }
            Ok((ids, Data::F32(out)))
        }
        Index::BinFlat { h, xb } => Ok(((0..h.ntotal).collect(), Data::Bits(xb.clone()))),
        Index::BinHnsw { storage, .. } => core_entries(storage),
        Index::BinIvf { invlists, .. } => {
            let il = invlists
                .as_ref()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            let mut ids = Vec::new();
            let mut out = Vec::new();
            for list in &il.lists {
                ids.extend_from_slice(&list.ids);
                out.extend_from_slice(&list.codes);
            }
            Ok((ids, Data::Bits(out)))
        }
        Index::IdMap { .. } | Index::BinIdMap { .. } => {
            let rows = stored(idx)?;
            Ok((rows.ids, rows.data))
        }
    }
}

fn decode_ivf(codec: &IvfCodec, code: &[u8], centroid: Option<&[f32]>, d: usize) -> Vec<f32> {
    let add_c = |mut v: Vec<f32>, by_residual: bool| {
        if by_residual {
            if let Some(c) = centroid {
                for (x, y) in v.iter_mut().zip(c) {
                    *x += y;
                }
            }
        }
        v
    };
    match codec {
        IvfCodec::Flat => code
            .as_chunks::<4>()
            .0
            .iter()
            .take(d)
            .map(|b| f32::from_le_bytes(*b))
            .collect(),
        IvfCodec::Pq {
            by_residual, pq, ..
        } => add_c(quant::pq_decode(pq, code), *by_residual),
        IvfCodec::Sq {
            sq, by_residual, ..
        } => add_c(quant::sq_decode(sq, code), *by_residual),
    }
}

/// Every stored vector with its id, in the index's order.
pub fn stored(idx: &Index) -> Result<Rows> {
    let width = width(idx);
    match idx {
        Index::IdMap { inner, ids, .. } | Index::BinIdMap { inner, ids, .. } => {
            let (internal, data) = core_entries(inner)?;
            let mapped = internal
                .iter()
                .map(|&i| ids.get(i as usize).copied().unwrap_or(i))
                .collect();
            Ok(Rows {
                ids: mapped,
                width,
                data,
            })
        }
        _ => {
            let (ids, data) = core_entries(idx)?;
            Ok(Rows { ids, width, data })
        }
    }
}

/// Floats per vector, or bytes for a binary index.
pub fn width(idx: &Index) -> usize {
    if idx.is_binary() {
        idx.d() / 8
    } else {
        idx.d()
    }
}

/// The ids of the stored vectors, in the index's order, without decoding
/// any vector.
pub fn ids(idx: &Index) -> Result<Vec<i64>> {
    match idx {
        Index::IdMap { inner, ids, .. } | Index::BinIdMap { inner, ids, .. } => {
            Ok(ids_core(inner)?
                .into_iter()
                .map(|i| ids.get(i as usize).copied().unwrap_or(i))
                .collect())
        }
        other => ids_core(other),
    }
}

fn ids_core(idx: &Index) -> Result<Vec<i64>> {
    match idx {
        Index::Ivf { invlists, .. } | Index::BinIvf { invlists, .. } => {
            let il = invlists
                .as_ref()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            Ok(il
                .lists
                .iter()
                .flat_map(|l| l.ids.iter().copied())
                .collect())
        }
        Index::Hnsw { storage: None, .. } => Err(Error::Unsupported(NO_STORAGE.into())),
        Index::IdMap { .. } | Index::BinIdMap { .. } => ids(idx),
        other => Ok((0..other.ntotal()).collect()),
    }
}

/// The vector at position `pos` of the index's order (`None` past the end).
pub fn decode_at(idx: &Index, pos: usize) -> Result<Option<Data>> {
    let d = idx.d();
    Ok(match idx {
        Index::IdMap { inner, .. } | Index::BinIdMap { inner, .. } => return decode_at(inner, pos),
        Index::Flat { codes, .. } => codes
            .get(pos * d..(pos + 1) * d)
            .map(|v| Data::F32(v.to_vec())),
        Index::Pq { h, pq, codes, .. } => {
            let cs = pq.code_size();
            ((pos as i64) < h.ntotal)
                .then(|| codes.get(pos * cs..(pos + 1) * cs))
                .flatten()
                .map(|c| Data::F32(quant::pq_decode(pq, c)))
        }
        Index::Sq { h, sq, codes } => {
            let cs = sq.code_size as usize;
            ((pos as i64) < h.ntotal)
                .then(|| codes.get(pos * cs..(pos + 1) * cs))
                .flatten()
                .map(|c| Data::F32(quant::sq_decode(sq, c)))
        }
        Index::Hnsw { storage, .. } => match storage {
            Some(s) => return decode_at(s, pos),
            None => return Err(Error::Unsupported(NO_STORAGE.into())),
        },
        Index::BinHnsw { storage, .. } => return decode_at(storage, pos),
        Index::BinFlat { h, xb } => {
            let cs = h.code_size as usize;
            xb.get(pos * cs..(pos + 1) * cs)
                .map(|v| Data::Bits(v.to_vec()))
        }
        Index::Ivf {
            quantizer,
            codec,
            invlists,
            ..
        } => {
            let il = invlists
                .as_ref()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            let Some((l, o)) = list_offset(il, pos) else {
                return Ok(None);
            };
            let cs = il.code_size as usize;
            let code = &il.lists[l].codes[o * cs..(o + 1) * cs];
            let c = decode_at(quantizer, l)?;
            let c = match &c {
                Some(Data::F32(v)) => Some(v.as_slice()),
                _ => None,
            };
            Some(Data::F32(decode_ivf(codec, code, c, d)))
        }
        Index::BinIvf { invlists, .. } => {
            let il = invlists
                .as_ref()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            let Some((l, o)) = list_offset(il, pos) else {
                return Ok(None);
            };
            let cs = il.code_size as usize;
            Some(Data::Bits(il.lists[l].codes[o * cs..(o + 1) * cs].to_vec()))
        }
    })
}

/// The list and the offset in it of position `pos` (lists one after the
/// other).
fn list_offset(il: &InvLists, mut pos: usize) -> Option<(usize, usize)> {
    for (l, list) in il.lists.iter().enumerate() {
        if pos < list.ids.len() {
            return Some((l, pos));
        }
        pos -= list.ids.len();
    }
    None
}

/// Positions `start..start + n` of the index's order, with their ids.
pub fn stored_page(idx: &Index, start: usize, n: usize) -> Result<Rows> {
    let all = ids(idx)?;
    let end = all.len().min(start.saturating_add(n));
    let start = start.min(end);
    let mut data = Data::empty_like(idx);
    for pos in start..end {
        match (decode_at(idx, pos)?, &mut data) {
            (Some(Data::F32(v)), Data::F32(out)) => out.extend(v),
            (Some(Data::Bits(v)), Data::Bits(out)) => out.extend(v),
            _ => {}
        }
    }
    Ok(Rows {
        ids: all[start..end].to_vec(),
        width: width(idx),
        data,
    })
}

/// The stored vectors of some ids (`reconstruct`), `None` for an id that
/// isn't in the index; only those vectors are decoded.
pub fn reconstruct(idx: &Index, ids_wanted: &[i64]) -> Result<Vec<Option<Data>>> {
    let all = ids(idx)?;
    let mut at: HashMap<i64, usize> = HashMap::with_capacity(all.len());
    for (i, &id) in all.iter().enumerate() {
        at.entry(id).or_insert(i);
    }
    ids_wanted
        .iter()
        .map(|id| match at.get(id) {
            Some(&pos) => decode_at(idx, pos),
            None => Ok(None),
        })
        .collect()
}

fn top_k(mut hits: Vec<(i64, f32, f32)>, k: usize) -> Vec<Hit> {
    hits.sort_by(|a, b| a.2.total_cmp(&b.2).then(a.0.cmp(&b.0)));
    hits.truncate(k);
    hits.into_iter()
        .map(|(id, score, _)| Hit { id, score })
        .collect()
}

/// The query as the index takes it: floats, or a binary index's bytes.
pub enum Query<'a> {
    F32(&'a [f32]),
    Bits(&'a [u8]),
}

fn check_query(idx: &Index, q: &Query) -> Result<()> {
    match (q, idx.is_binary()) {
        (Query::F32(v), false) if v.len() == idx.d() => Ok(()),
        (Query::F32(v), false) => Err(bad_dims(idx.d(), v.len())),
        (Query::Bits(b), true) if b.len() * 8 == idx.d() => Ok(()),
        (Query::Bits(b), true) => Err(bad_dims(idx.d(), b.len() * 8)),
        _ => Err(Error::Query(
            "El vector no es del tipo del índice: un índice binario toma bits, y uno de números, números.".into(),
        )),
    }
}

/// Scores of every stored vector against `q`, as Faiss's flat scan.
fn scan(idx: &Index, q: &Query) -> Result<Vec<(i64, f32, f32)>> {
    let rows = stored(idx)?;
    let metric = idx.metric();
    let arg = idx.metric_arg();
    if metric == Metric::GOWER {
        return Err(Error::Unsupported(GOWER.into()));
    }
    let mut out = Vec::with_capacity(rows.len());
    for (i, &id) in rows.ids.iter().enumerate() {
        let s = match q {
            Query::F32(v) => distance::faiss(metric, arg, v, rows.f32_at(i).unwrap_or(&[])),
            Query::Bits(b) => hamming(b, rows.bits_at(i).unwrap_or(&[])) as f32,
        };
        let key = if idx.is_binary() {
            s
        } else {
            distance::rank_key(metric, s)
        };
        out.push((id, s, key));
    }
    Ok(out)
}

/// `index.search(q, k)`: the `k` closest as Faiss ranks them.
pub fn search(idx: &Index, q: &Query, k: usize, p: &Params) -> Result<Vec<Hit>> {
    check_query(idx, q)?;
    if !idx.is_trained() {
        return Err(Error::Query(UNTRAINED.into()));
    }
    match idx {
        Index::IdMap { inner, ids, .. } | Index::BinIdMap { inner, ids, .. } => {
            let hits = search(inner, q, k, p)?;
            Ok(hits
                .into_iter()
                .map(|h| Hit {
                    id: ids.get(h.id as usize).copied().unwrap_or(h.id),
                    score: h.score,
                })
                .collect())
        }
        Index::Hnsw {
            h, graph, storage, ..
        } if !p.exact => {
            let s = storage
                .as_ref()
                .ok_or_else(|| Error::Unsupported(NO_STORAGE.into()))?;
            let (_, data) = core_entries(s)?;
            let (Data::F32(v), Query::F32(qv)) = (&data, q) else {
                return Ok(Vec::new());
            };
            let d = h.d as usize;
            let sim = h.metric.is_similarity();
            let qdis = |i: usize| {
                let x = &v[i * d..(i + 1) * d];
                if sim {
                    -distance::ip(qv, x)
                } else {
                    distance::faiss(h.metric, h.metric_arg, qv, x)
                }
            };
            let ef = p.ef_search.unwrap_or(graph.ef_search.max(1) as usize);
            Ok(hnsw::search(graph, k, ef, &qdis)
                .into_iter()
                .map(|(i, dd)| Hit {
                    id: i as i64,
                    score: if sim { -dd } else { dd },
                })
                .collect())
        }
        Index::BinHnsw { graph, storage, .. } if !p.exact => {
            let Index::BinFlat { h: sh, xb } = storage.as_ref() else {
                return Ok(Vec::new());
            };
            let Query::Bits(qb) = q else {
                return Ok(Vec::new());
            };
            let cs = sh.code_size as usize;
            let qdis = |i: usize| hamming(qb, &xb[i * cs..(i + 1) * cs]) as f32;
            let ef = p.ef_search.unwrap_or(graph.ef_search.max(1) as usize);
            Ok(hnsw::search(graph, k, ef, &qdis)
                .into_iter()
                .map(|(i, dd)| Hit {
                    id: i as i64,
                    score: dd,
                })
                .collect())
        }
        Index::Ivf {
            nprobe, invlists, ..
        }
        | Index::BinIvf {
            nprobe, invlists, ..
        } if !p.exact => {
            let il = invlists
                .as_ref()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            let np = p
                .nprobe
                .unwrap_or(*nprobe as usize)
                .clamp(1, il.nlist.max(1) as usize);
            let lists = probe(idx, q, np)?;
            Ok(top_k(scan_lists(idx, q, &lists)?, k))
        }
        _ => Ok(top_k(scan(idx, q)?, k)),
    }
}

/// The `nprobe` lists whose centroids are closest to `q`.
fn probe(idx: &Index, q: &Query, nprobe: usize) -> Result<Vec<usize>> {
    let quantizer = match idx {
        Index::Ivf { quantizer, .. } | Index::BinIvf { quantizer, .. } => quantizer,
        _ => return Ok(Vec::new()),
    };
    let hits = search(
        quantizer,
        q,
        nprobe,
        &Params {
            exact: true,
            ..Params::default()
        },
    )?;
    Ok(hits.into_iter().map(|h| h.id as usize).collect())
}

fn scan_lists(idx: &Index, q: &Query, lists: &[usize]) -> Result<Vec<(i64, f32, f32)>> {
    let mut out = Vec::new();
    match (idx, q) {
        (
            Index::Ivf {
                h,
                quantizer,
                codec,
                invlists: Some(il),
                ..
            },
            Query::F32(qv),
        ) => {
            let cents = flat_centroids(quantizer)?;
            let d = h.d as usize;
            let cs = il.code_size as usize;
            for &l in lists {
                let Some(list) = il.lists.get(l) else {
                    continue;
                };
                let c = cents.get(l * d..(l + 1) * d);
                for (k, &id) in list.ids.iter().enumerate() {
                    let x = decode_ivf(codec, &list.codes[k * cs..(k + 1) * cs], c, d);
                    let s = distance::faiss(h.metric, h.metric_arg, qv, &x);
                    out.push((id, s, distance::rank_key(h.metric, s)));
                }
            }
        }
        (
            Index::BinIvf {
                invlists: Some(il), ..
            },
            Query::Bits(qb),
        ) => {
            let cs = il.code_size as usize;
            for &l in lists {
                let Some(list) = il.lists.get(l) else {
                    continue;
                };
                for (k, &id) in list.ids.iter().enumerate() {
                    let s = hamming(qb, &list.codes[k * cs..(k + 1) * cs]) as f32;
                    out.push((id, s, s));
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

fn flat_centroids(quantizer: &Index) -> Result<Vec<f32>> {
    if let Some(c) = flat_f32(quantizer) {
        return Ok(c.to_vec());
    }
    match core_entries(quantizer)? {
        (_, Data::F32(v)) => Ok(v),
        _ => Ok(Vec::new()),
    }
}

/// `index.range_search(q, radius)`: every vector within `radius` (above it
/// for a similarity), closest first.
pub fn range_search(idx: &Index, q: &Query, radius: f32, p: &Params) -> Result<Vec<Hit>> {
    check_query(idx, q)?;
    if !idx.is_trained() {
        return Err(Error::Query(UNTRAINED.into()));
    }
    let sim = !idx.is_binary() && idx.metric().is_similarity();
    let all = match idx.core() {
        Index::Ivf { nprobe, .. } | Index::BinIvf { nprobe, .. } if !p.exact => {
            let np = p.nprobe.unwrap_or(*nprobe as usize).max(1);
            let core = idx.core();
            let lists = probe(core, q, np)?;
            let hits = scan_lists(core, q, &lists)?;
            match idx.id_map() {
                Some(ids) => hits
                    .into_iter()
                    .map(|(i, s, k)| (ids.get(i as usize).copied().unwrap_or(i), s, k))
                    .collect(),
                None => hits,
            }
        }
        _ => scan(idx, q)?,
    };
    let mut keep: Vec<(i64, f32, f32)> = all
        .into_iter()
        .filter(|&(_, s, _)| if sim { s > radius } else { s < radius })
        .collect();
    let n = keep.len();
    keep.sort_by(|a, b| a.2.total_cmp(&b.2));
    Ok(top_k(keep, n))
}

// ---------------------------------------------------------------- writes

/// What `add` does to the ids: Faiss gives positions unless the index
/// keeps ids (an ID map, or an IVF's lists).
fn next_ids(idx: &Index, n: usize, ids: Option<&[i64]>) -> Result<Vec<i64>> {
    let start = idx.ntotal();
    let seq: Vec<i64> = (start..start + n as i64).collect();
    match (idx, ids) {
        (Index::IdMap { .. } | Index::BinIdMap { .. }, Some(ids)) => Ok(ids.to_vec()),
        (Index::IdMap { .. } | Index::BinIdMap { .. }, None) => {
            Err(Error::Query(IDMAP_NEEDS_IDS.into()))
        }
        (Index::Ivf { direct_map, .. } | Index::BinIvf { direct_map, .. }, Some(ids)) => {
            if direct_map.kind == DirectMap::ARRAY && ids != seq.as_slice() {
                return Err(Error::Query(ARRAY_MAP_SEQUENTIAL.into()));
            }
            Ok(ids.to_vec())
        }
        (_, Some(ids)) if ids == seq.as_slice() => Ok(seq),
        (_, Some(_)) => Err(Error::Query(IDS_NEED_IDMAP.into())),
        (_, None) => Ok(seq),
    }
}

fn check_data(idx: &Index, data: &Data) -> Result<usize> {
    let w = width(idx).max(1);
    match (data, idx.is_binary()) {
        (Data::F32(v), false) if v.len() % w == 0 => Ok(v.len() / w),
        (Data::Bits(v), true) if v.len() % w == 0 => Ok(v.len() / w),
        (Data::F32(v), false) => Err(bad_dims(idx.d(), v.len() % w)),
        (Data::Bits(v), true) => Err(bad_dims(idx.d(), (v.len() % w) * 8)),
        _ => Err(Error::Query(
            "El vector no es del tipo del índice: un índice binario toma bits, y uno de números, números.".into(),
        )),
    }
}

/// `index.add(x)` or `index.add_with_ids(x, ids)`.
pub fn add(idx: &mut Index, data: &Data, ids: Option<&[i64]>, rng: &mut Rng) -> Result<Vec<i64>> {
    let n = check_data(idx, data)?;
    if let Some(ids) = ids {
        if ids.len() != n {
            return Err(Error::Query(format!(
                "Hay {n} vectores y {} ids: tiene que haber un id por vector.",
                ids.len()
            )));
        }
    }
    if !idx.is_trained() {
        return Err(Error::Query(UNTRAINED.into()));
    }
    let new_ids = next_ids(idx, n, ids)?;
    if n == 0 {
        return Ok(new_ids);
    }
    add_inner(idx, data, n, &new_ids, rng)?;
    Ok(new_ids)
}

fn add_inner(idx: &mut Index, data: &Data, n: usize, new_ids: &[i64], rng: &mut Rng) -> Result<()> {
    let d = idx.d();
    match (idx, data) {
        (Index::Flat { h, codes }, Data::F32(v)) => {
            codes.extend_from_slice(v);
            h.ntotal += n as i64;
        }
        (Index::Pq { h, pq, codes, .. }, Data::F32(v)) => {
            for x in v.chunks_exact(d) {
                codes.extend(quant::pq_encode(pq, x));
            }
            h.ntotal += n as i64;
        }
        (Index::Sq { h, sq, codes }, Data::F32(v)) => {
            for x in v.chunks_exact(d) {
                codes.extend(quant::sq_encode(sq, x));
            }
            h.ntotal += n as i64;
        }
        (Index::IdMap { h, inner, ids, .. }, _) => {
            let internal: Vec<i64> = (inner.ntotal()..inner.ntotal() + n as i64).collect();
            add_inner(inner, data, n, &internal, rng)?;
            ids.extend_from_slice(new_ids);
            h.ntotal += n as i64;
        }
        (Index::BinIdMap { h, inner, ids, .. }, _) => {
            let internal: Vec<i64> = (inner.ntotal()..inner.ntotal() + n as i64).collect();
            add_inner(inner, data, n, &internal, rng)?;
            ids.extend_from_slice(new_ids);
            h.ntotal += n as i64;
        }
        (
            Index::Hnsw {
                h, graph, storage, ..
            },
            Data::F32(_),
        ) => {
            let s = storage
                .as_mut()
                .ok_or_else(|| Error::Unsupported(NO_STORAGE.into()))?;
            let n0 = s.ntotal() as usize;
            let seq: Vec<i64> = (n0 as i64..(n0 + n) as i64).collect();
            add_inner(s, data, n, &seq, rng)?;
            let (_, all) = core_entries(s)?;
            let Data::F32(all) = all else {
                return Ok(());
            };
            let (metric, arg) = (h.metric, h.metric_arg);
            let sim = metric.is_similarity();
            let sym = |a: usize, b: usize| {
                let (x, y) = (&all[a * d..(a + 1) * d], &all[b * d..(b + 1) * d]);
                if sim {
                    -distance::ip(x, y)
                } else {
                    distance::faiss(metric, arg, x, y)
                }
            };
            hnsw::add(graph, n0, n, &sym, rng);
            h.ntotal += n as i64;
        }
        (Index::BinFlat { h, xb }, Data::Bits(v)) => {
            xb.extend_from_slice(v);
            h.ntotal += n as i64;
        }
        (Index::BinHnsw { h, graph, storage }, Data::Bits(_)) => {
            let n0 = storage.ntotal() as usize;
            let seq: Vec<i64> = (n0 as i64..(n0 + n) as i64).collect();
            add_inner(storage, data, n, &seq, rng)?;
            let Index::BinFlat { xb, h: sh } = storage.as_ref() else {
                return Ok(());
            };
            let cs = sh.code_size as usize;
            let sym = |a: usize, b: usize| {
                hamming(&xb[a * cs..(a + 1) * cs], &xb[b * cs..(b + 1) * cs]) as f32
            };
            hnsw::add(graph, n0, n, &sym, rng);
            h.ntotal += n as i64;
        }
        (
            Index::Ivf {
                h,
                quantizer,
                codec,
                invlists,
                direct_map,
                ..
            },
            Data::F32(v),
        ) => {
            let il = invlists
                .as_mut()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            let cents = flat_centroids(quantizer)?;
            for (x, &id) in v.chunks_exact(d).zip(new_ids) {
                let l = nearest_centroid(&cents, d, x, quantizer.metric());
                let c = &cents[l * d..(l + 1) * d];
                let code = encode_ivf(codec, x, c);
                let list = &mut il.lists[l];
                let offset = list.ids.len() as i64;
                list.ids.push(id);
                list.codes.extend(code);
                note_direct(direct_map, id, l as i64, offset);
            }
            il.sync_sizes();
            h.ntotal += n as i64;
        }
        (
            Index::BinIvf {
                h,
                quantizer,
                invlists,
                direct_map,
                ..
            },
            Data::Bits(v),
        ) => {
            let il = invlists
                .as_mut()
                .ok_or_else(|| Error::Unsupported(NO_LISTS.into()))?;
            let Index::BinFlat { xb: cents, h: qh } = quantizer.as_ref() else {
                return Err(Error::Unsupported(NO_LISTS.into()));
            };
            let cs = qh.code_size as usize;
            for (x, &id) in v.chunks_exact(cs).zip(new_ids) {
                let l = (0..qh.ntotal as usize)
                    .min_by_key(|&c| hamming(x, &cents[c * cs..(c + 1) * cs]))
                    .unwrap_or(0);
                let list = &mut il.lists[l];
                let offset = list.ids.len() as i64;
                list.ids.push(id);
                list.codes.extend_from_slice(x);
                note_direct(direct_map, id, l as i64, offset);
            }
            il.sync_sizes();
            h.ntotal += n as i64;
        }
        _ => {
            return Err(Error::Query(
                "El vector no es del tipo del índice: un índice binario toma bits, y uno de números, números.".into(),
            ))
        }
    }
    Ok(())
}

/// Faiss's `lo_build(list, offset)`.
fn note_direct(dm: &mut DirectMap, id: i64, list: i64, offset: i64) {
    let lo = (list << 32) | offset;
    match dm.kind {
        DirectMap::ARRAY => dm.array.push(lo),
        DirectMap::HASHTABLE => dm.hashtable.push((id, lo)),
        _ => {}
    }
}

fn nearest_centroid(cents: &[f32], d: usize, x: &[f32], metric: Metric) -> usize {
    let k = cents.len() / d.max(1);
    (0..k)
        .min_by(|&a, &b| {
            let sa = distance::rank_key(
                metric,
                distance::faiss(metric, 0.0, x, &cents[a * d..(a + 1) * d]),
            );
            let sb = distance::rank_key(
                metric,
                distance::faiss(metric, 0.0, x, &cents[b * d..(b + 1) * d]),
            );
            sa.total_cmp(&sb)
        })
        .unwrap_or(0)
}

fn encode_ivf(codec: &IvfCodec, x: &[f32], centroid: &[f32]) -> Vec<u8> {
    let residual = |by: bool| -> Vec<f32> {
        if by {
            x.iter().zip(centroid).map(|(a, b)| a - b).collect()
        } else {
            x.to_vec()
        }
    };
    match codec {
        IvfCodec::Flat => x.iter().flat_map(|v| v.to_le_bytes()).collect(),
        IvfCodec::Pq {
            by_residual, pq, ..
        } => quant::pq_encode(pq, &residual(*by_residual)),
        IvfCodec::Sq {
            sq, by_residual, ..
        } => quant::sq_encode(sq, &residual(*by_residual)),
    }
}

/// Why `remove_ids` doesn't work on this index, if it doesn't.
pub fn remove_refusal(idx: &Index) -> Option<&'static str> {
    match idx {
        Index::Hnsw { .. } | Index::BinHnsw { .. } => Some(NO_REMOVE_HNSW),
        Index::Ivf { direct_map, .. } | Index::BinIvf { direct_map, .. }
            if direct_map.kind == DirectMap::ARRAY =>
        {
            Some(NO_REMOVE_ARRAY_MAP)
        }
        Index::IdMap { inner, .. } | Index::BinIdMap { inner, .. } => match inner.as_ref() {
            Index::Ivf { .. } | Index::BinIvf { .. } => Some(NO_REMOVE_IDMAP_IVF),
            other => remove_refusal(other),
        },
        _ => None,
    }
}

/// `index.remove_ids(ids)`: how many it removed. A flat index renumbers
/// the vectors after the removed ones, as Faiss does.
pub fn remove(idx: &mut Index, ids: &HashSet<i64>) -> Result<usize> {
    if let Some(why) = remove_refusal(idx) {
        return Err(Error::Unsupported(why.into()));
    }
    Ok(remove_inner(idx, &|id| ids.contains(&id)))
}

fn compact<T: Copy>(v: &mut Vec<T>, width: usize, keep: &[bool]) {
    let mut j = 0;
    for (i, &k) in keep.iter().enumerate() {
        if k {
            if i != j {
                v.copy_within(i * width..(i + 1) * width, j * width);
            }
            j += 1;
        }
    }
    v.truncate(j * width);
}

fn remove_inner(idx: &mut Index, gone: &dyn Fn(i64) -> bool) -> usize {
    match idx {
        Index::Flat { h, codes } => {
            let keep: Vec<bool> = (0..h.ntotal).map(|i| !gone(i)).collect();
            compact(codes, h.d as usize, &keep);
            let removed = keep.iter().filter(|k| !**k).count();
            h.ntotal -= removed as i64;
            removed
        }
        Index::Pq { h, pq, codes, .. } => {
            let keep: Vec<bool> = (0..h.ntotal).map(|i| !gone(i)).collect();
            compact(codes, pq.code_size(), &keep);
            let removed = keep.iter().filter(|k| !**k).count();
            h.ntotal -= removed as i64;
            removed
        }
        Index::Sq { h, sq, codes } => {
            let keep: Vec<bool> = (0..h.ntotal).map(|i| !gone(i)).collect();
            compact(codes, sq.code_size as usize, &keep);
            let removed = keep.iter().filter(|k| !**k).count();
            h.ntotal -= removed as i64;
            removed
        }
        Index::BinFlat { h, xb } => {
            let keep: Vec<bool> = (0..h.ntotal).map(|i| !gone(i)).collect();
            compact(xb, h.code_size as usize, &keep);
            let removed = keep.iter().filter(|k| !**k).count();
            h.ntotal -= removed as i64;
            removed
        }
        Index::IdMap { inner, ids, .. } | Index::BinIdMap { inner, ids, .. } => {
            let map = ids.clone();
            let removed = remove_inner(inner, &|i| map.get(i as usize).is_some_and(|&id| gone(id)));
            ids.retain(|&id| !gone(id));
            let n = ids.len() as i64;
            idx.set_ntotal(n);
            removed
        }
        Index::Ivf {
            invlists: Some(il),
            direct_map,
            ..
        }
        | Index::BinIvf {
            invlists: Some(il),
            direct_map,
            ..
        } => {
            let cs = il.code_size as usize;
            let mut removed = 0;
            for list in &mut il.lists {
                let keep: Vec<bool> = list.ids.iter().map(|&id| !gone(id)).collect();
                removed += keep.iter().filter(|k| !**k).count();
                compact(&mut list.codes, cs, &keep);
                list.ids.retain(|&id| !gone(id));
            }
            il.sync_sizes();
            if direct_map.kind == DirectMap::HASHTABLE {
                direct_map.hashtable.clear();
                for (l, list) in il.lists.iter().enumerate() {
                    for (o, &id) in list.ids.iter().enumerate() {
                        direct_map
                            .hashtable
                            .push((id, ((l as i64) << 32) | o as i64));
                    }
                }
            }
            let n = idx.ntotal() - removed as i64;
            idx.set_ntotal(n);
            removed
        }
        _ => 0,
    }
}

/// Replace the vector of `id` in place, in the indexes that keep their
/// vectors in an array (Flat, PQ, SQ, binary Flat, through an ID map):
/// `false` when the id isn't there.
pub fn replace_at(idx: &mut Index, id: i64, v: &Data) -> Result<bool> {
    let d = idx.d();
    let pos = |n: i64| (0..n).contains(&id).then_some(id as usize);
    match (idx, v) {
        (Index::Flat { h, codes }, Data::F32(x)) => match pos(h.ntotal) {
            Some(p) => {
                codes[p * d..(p + 1) * d].copy_from_slice(x);
                Ok(true)
            }
            None => Ok(false),
        },
        (Index::Pq { h, pq, codes, .. }, Data::F32(x)) => match pos(h.ntotal) {
            Some(p) => {
                let cs = pq.code_size();
                codes[p * cs..(p + 1) * cs].copy_from_slice(&quant::pq_encode(pq, x));
                Ok(true)
            }
            None => Ok(false),
        },
        (Index::Sq { h, sq, codes }, Data::F32(x)) => match pos(h.ntotal) {
            Some(p) => {
                let cs = sq.code_size as usize;
                codes[p * cs..(p + 1) * cs].copy_from_slice(&quant::sq_encode(sq, x));
                Ok(true)
            }
            None => Ok(false),
        },
        (Index::BinFlat { h, xb }, Data::Bits(x)) => match pos(h.ntotal) {
            Some(p) => {
                let cs = h.code_size as usize;
                xb[p * cs..(p + 1) * cs].copy_from_slice(x);
                Ok(true)
            }
            None => Ok(false),
        },
        (Index::IdMap { inner, ids, .. }, _) | (Index::BinIdMap { inner, ids, .. }, _) => {
            match ids.iter().position(|&i| i == id) {
                Some(p) => replace_at(inner, p as i64, v),
                None => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

// ---------------------------------------------------------------- train

/// What training an index needs, or `None` when it needs none.
pub fn needs_training(idx: &Index) -> bool {
    !idx.is_trained()
}

/// `index.train(x)`.
pub fn train(idx: &mut Index, data: &Data, seed: u64) -> Result<()> {
    let n = check_data(idx, data)?;
    if n == 0 {
        return Err(Error::Query(
            "Para entrenar el índice hacen falta vectores de ejemplo.".into(),
        ));
    }
    match idx {
        Index::IdMap { inner, .. } | Index::BinIdMap { inner, .. } => {
            train(inner, data, seed)?;
            let t = inner.is_trained();
            idx.set_trained(t);
            Ok(())
        }
        _ if idx.is_trained() => Ok(()),
        Index::Pq { h, pq, .. } => {
            let Data::F32(v) = data else { return Ok(()) };
            quant::pq_train(pq, v, n, seed).map_err(too_few)?;
            h.is_trained = true;
            Ok(())
        }
        Index::Sq { h, sq, .. } => {
            let Data::F32(v) = data else { return Ok(()) };
            if !quant::sq_train(sq, v, n) {
                return Err(Error::Unsupported(SQ_RANGESTAT.into()));
            }
            h.is_trained = true;
            Ok(())
        }
        Index::Hnsw { h, storage, .. } => {
            let s = storage
                .as_mut()
                .ok_or_else(|| Error::Unsupported(NO_STORAGE.into()))?;
            train(s, data, seed)?;
            h.is_trained = s.is_trained();
            Ok(())
        }
        Index::Ivf {
            h,
            nlist,
            quantizer,
            codec,
            ..
        } => {
            let Data::F32(v) = data else { return Ok(()) };
            let d = h.d as usize;
            let k = *nlist as usize;
            if n < k {
                return Err(too_few(k));
            }
            if quantizer.ntotal() == 0 {
                let cents = quant::kmeans(v, n, d, k, 10, h.metric.is_similarity(), seed);
                reset(quantizer);
                let mut rng = Rng::new(seed);
                add(quantizer, &Data::F32(cents), None, &mut rng)?;
            }
            let cents = flat_centroids(quantizer)?;
            let metric = quantizer.metric();
            let residuals = |by: bool| -> Vec<f32> {
                let mut out = Vec::with_capacity(v.len());
                for x in v.chunks_exact(d) {
                    if by {
                        let l = nearest_centroid(&cents, d, x, metric);
                        out.extend(x.iter().zip(&cents[l * d..(l + 1) * d]).map(|(a, b)| a - b));
                    } else {
                        out.extend_from_slice(x);
                    }
                }
                out
            };
            match codec {
                IvfCodec::Flat => {}
                IvfCodec::Pq {
                    by_residual, pq, ..
                } => quant::pq_train(pq, &residuals(*by_residual), n, seed).map_err(too_few)?,
                IvfCodec::Sq {
                    sq, by_residual, ..
                } => {
                    if !quant::sq_train(sq, &residuals(*by_residual), n) {
                        return Err(Error::Unsupported(SQ_RANGESTAT.into()));
                    }
                }
            }
            h.is_trained = true;
            Ok(())
        }
        Index::BinIvf {
            h,
            nlist,
            quantizer,
            ..
        } => {
            let Data::Bits(v) = data else { return Ok(()) };
            let d = h.d as usize;
            let k = *nlist as usize;
            if n < k {
                return Err(too_few(k));
            }
            // Faiss's binary_to_real: each bit as -1 or +1, least
            // significant bit first; the centroids' signs give them back.
            let cs = d / 8;
            let mut real = Vec::with_capacity(n * d);
            for x in v.chunks_exact(cs) {
                for i in 0..d {
                    real.push(if (x[i >> 3] >> (i & 7)) & 1 == 1 {
                        1.0
                    } else {
                        -1.0
                    });
                }
            }
            let cents = quant::kmeans(&real, n, d, k, 10, false, seed);
            let mut bits = vec![0u8; k * cs];
            for c in 0..k {
                for i in 0..d {
                    if cents[c * d + i] >= 0.0 {
                        bits[c * cs + (i >> 3)] |= 1 << (i & 7);
                    }
                }
            }
            reset(quantizer);
            let mut rng = Rng::new(seed);
            add(quantizer, &Data::Bits(bits), None, &mut rng)?;
            h.is_trained = true;
            Ok(())
        }
        _ => Ok(()),
    }
}

pub const SQ_RANGESTAT: &str = "DBine entrena el cuantizador escalar con el mínimo y el máximo de cada dimensión (RS_minmax), el de Faiss por omisión.\nEste índice pide otra estadística: entrenalo con Faiss.";

fn too_few(k: usize) -> Error {
    Error::Query(format!(
        "Para entrenar este índice hacen falta al menos {k} vectores de ejemplo, uno por centroide."
    ))
}

/// An index without vectors, keeping its settings and training.
pub fn reset(idx: &mut Index) {
    match idx {
        Index::Flat { h, codes } => {
            codes.clear();
            h.ntotal = 0;
        }
        Index::Pq { h, codes, .. } | Index::Sq { h, codes, .. } => {
            codes.clear();
            h.ntotal = 0;
        }
        Index::BinFlat { h, xb } => {
            xb.clear();
            h.ntotal = 0;
        }
        Index::IdMap { h, inner, ids, .. } => {
            reset(inner);
            ids.clear();
            h.ntotal = 0;
        }
        Index::BinIdMap { h, inner, ids, .. } => {
            reset(inner);
            ids.clear();
            h.ntotal = 0;
        }
        Index::Hnsw {
            h, graph, storage, ..
        } => {
            if let Some(s) = storage {
                reset(s);
            }
            reset_graph(graph);
            h.ntotal = 0;
        }
        Index::BinHnsw { h, graph, storage } => {
            reset(storage);
            reset_graph(graph);
            h.ntotal = 0;
        }
        Index::Ivf {
            h,
            invlists,
            direct_map,
            ..
        } => {
            clear_lists(invlists);
            direct_map.array.clear();
            direct_map.hashtable.clear();
            h.ntotal = 0;
        }
        Index::BinIvf {
            h,
            invlists,
            direct_map,
            ..
        } => {
            clear_lists(invlists);
            direct_map.array.clear();
            direct_map.hashtable.clear();
            h.ntotal = 0;
        }
    }
}

fn clear_lists(il: &mut Option<InvLists>) {
    if let Some(il) = il {
        for l in &mut il.lists {
            l.ids.clear();
            l.codes.clear();
        }
        il.sync_sizes();
    }
}

fn reset_graph(g: &mut Hnsw) {
    g.levels.clear();
    g.offsets = vec![0];
    g.neighbors.clear();
    g.entry_point = -1;
    g.max_level = -1;
}
