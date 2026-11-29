//! `faiss.write_index` / `faiss.write_index_binary` for the classes of
//! `model`, byte for byte as `faiss/impl/index_write.cpp` writes them, and
//! the file written whole beside the old one, then renamed over it.

use super::io::{write_err, Writer};
use super::model::*;
use dbine_driver::{Error, Result};
use std::io::Write;
use std::path::Path;

fn header<W: Write>(w: &mut Writer<W>, h: &Header) -> Result<()> {
    w.put(h.d)?;
    w.put(h.ntotal)?;
    // Two `idx_t` that Faiss no longer reads, written as 1 << 20.
    w.put(1i64 << 20)?;
    w.put(1i64 << 20)?;
    w.bool(h.is_trained)?;
    w.put(h.metric.0)?;
    if h.metric.0 > 1 {
        w.put(h.metric_arg)?;
    }
    Ok(())
}

fn bin_header<W: Write>(w: &mut Writer<W>, h: &BinHeader) -> Result<()> {
    w.put(h.d)?;
    w.put(h.code_size)?;
    w.put(h.ntotal)?;
    w.bool(h.is_trained)?;
    w.put(h.metric.0)
}

fn hnsw<W: Write>(w: &mut Writer<W>, g: &Hnsw) -> Result<()> {
    w.vec(&g.assign_probas)?;
    w.vec(&g.cum_nneighbor_per_level)?;
    w.vec(&g.levels)?;
    w.vec(&g.offsets)?;
    w.vec(&g.neighbors)?;
    w.put(g.entry_point)?;
    w.put(g.max_level)?;
    w.put(g.ef_construction)?;
    w.put(g.ef_search)?;
    w.put(g.upper_beam)
}

fn pq<W: Write>(w: &mut Writer<W>, p: &Pq) -> Result<()> {
    w.put(p.d)?;
    w.put(p.m)?;
    w.put(p.nbits)?;
    w.vec(&p.centroids)
}

fn sq<W: Write>(w: &mut Writer<W>, s: &Sq) -> Result<()> {
    w.put(s.qtype)?;
    w.put(s.rangestat)?;
    w.put(s.rangestat_arg)?;
    w.put(s.d)?;
    w.put(s.code_size)?;
    w.vec(&s.trained)
}

fn direct_map<W: Write>(w: &mut Writer<W>, dm: &DirectMap) -> Result<()> {
    w.put(dm.kind)?;
    w.vec(&dm.array)?;
    if dm.kind == DirectMap::HASHTABLE {
        w.pairs(&dm.hashtable)?;
    }
    Ok(())
}

fn invlists<W: Write>(w: &mut Writer<W>, il: Option<&InvLists>) -> Result<()> {
    let Some(il) = il else {
        return w.fourcc(b"il00");
    };
    w.fourcc(b"ilar")?;
    w.put(il.nlist)?;
    w.put(il.code_size)?;
    let non_empty = il.lists.iter().filter(|l| !l.ids.is_empty()).count();
    // Faiss's own choice: a full table when more than half the lists have
    // vectors, else the (list, size) pairs of those that do.
    if non_empty as u64 > il.nlist / 2 {
        w.fourcc(b"full")?;
        let sizes: Vec<u64> = il.lists.iter().map(|l| l.ids.len() as u64).collect();
        w.vec(&sizes)?;
    } else {
        w.fourcc(b"sprs")?;
        let mut pairs = Vec::new();
        for (i, l) in il.lists.iter().enumerate() {
            if !l.ids.is_empty() {
                pairs.push(i as u64);
                pairs.push(l.ids.len() as u64);
            }
        }
        w.vec(&pairs)?;
    }
    for l in &il.lists {
        if !l.ids.is_empty() {
            w.raw(&l.codes)?;
            w.raw(&l.ids)?;
        }
    }
    Ok(())
}

pub fn write_index<W: Write>(w: &mut Writer<W>, idx: &Index) -> Result<()> {
    match idx {
        Index::Flat { h, codes } => {
            let code: &[u8; 4] = match h.metric {
                Metric::INNER_PRODUCT => b"IxFI",
                Metric::L2 => b"IxF2",
                _ => b"IxFl",
            };
            w.fourcc(code)?;
            header(w, h)?;
            w.put(codes.len() as u64)?;
            w.raw(codes)
        }
        Index::IdMap { h, two, inner, ids } => {
            w.fourcc(if *two { b"IxM2" } else { b"IxMp" })?;
            header(w, h)?;
            write_index(w, inner)?;
            w.vec(ids)
        }
        Index::Hnsw {
            h,
            kind,
            graph,
            storage,
        } => {
            w.fourcc(kind.fourcc())?;
            header(w, h)?;
            hnsw(w, graph)?;
            match storage {
                Some(s) => write_index(w, s),
                None => w.fourcc(b"null"),
            }
        }
        Index::Ivf {
            h,
            nlist,
            nprobe,
            quantizer,
            direct_map: dm,
            codec,
            invlists: il,
        } => {
            w.fourcc(match codec {
                IvfCodec::Flat => b"IwFl",
                IvfCodec::Pq { .. } => b"IwPQ",
                IvfCodec::Sq { .. } => b"IwSq",
            })?;
            header(w, h)?;
            w.put(*nlist)?;
            w.put(*nprobe)?;
            write_index(w, quantizer)?;
            direct_map(w, dm)?;
            match codec {
                IvfCodec::Flat => {}
                IvfCodec::Pq {
                    by_residual,
                    code_size,
                    pq: p,
                } => {
                    w.bool(*by_residual)?;
                    w.put(*code_size)?;
                    pq(w, p)?;
                }
                IvfCodec::Sq {
                    sq: s,
                    code_size,
                    by_residual,
                } => {
                    sq(w, s)?;
                    w.put(*code_size)?;
                    w.bool(*by_residual)?;
                }
            }
            invlists(w, il.as_ref())
        }
        Index::Pq {
            h,
            pq: p,
            codes,
            search_type,
            encode_signs,
            polysemous_ht,
        } => {
            w.fourcc(b"IxPq")?;
            header(w, h)?;
            pq(w, p)?;
            w.vec(codes)?;
            w.put(*search_type)?;
            w.bool(*encode_signs)?;
            w.put(*polysemous_ht)
        }
        Index::Sq { h, sq: s, codes } => {
            w.fourcc(b"IxSQ")?;
            header(w, h)?;
            sq(w, s)?;
            w.vec(codes)
        }
        Index::BinFlat { h, xb } => {
            w.fourcc(b"IBxF")?;
            bin_header(w, h)?;
            w.vec(xb)
        }
        Index::BinIdMap { h, two, inner, ids } => {
            w.fourcc(if *two { b"IBM2" } else { b"IBMp" })?;
            bin_header(w, h)?;
            write_index(w, inner)?;
            w.vec(ids)
        }
        Index::BinHnsw { h, graph, storage } => {
            w.fourcc(b"IBHf")?;
            bin_header(w, h)?;
            hnsw(w, graph)?;
            write_index(w, storage)
        }
        Index::BinIvf {
            h,
            nlist,
            nprobe,
            quantizer,
            direct_map: dm,
            invlists: il,
        } => {
            w.fourcc(b"IBwF")?;
            bin_header(w, h)?;
            w.put(*nlist)?;
            w.put(*nprobe)?;
            write_index(w, quantizer)?;
            direct_map(w, dm)?;
            invlists(w, il.as_ref())
        }
    }
}

/// The bytes of `idx` as Faiss writes them.
pub fn to_bytes(idx: &Index) -> Result<Vec<u8>> {
    let mut w = Writer::new(Vec::new());
    write_index(&mut w, idx)?;
    w.finish()
}

/// Write `idx` to `path`: to a temporary file in the same folder, then
/// renamed over `path`, so a reader never sees half an index.
pub fn write_file(path: &Path, idx: &Index) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.dbine-{}.tmp", std::process::id()));
    let result = (|| {
        let f = std::fs::File::create(&tmp).map_err(write_err)?;
        let mut w = Writer::new(std::io::BufWriter::new(f));
        write_index(&mut w, idx)?;
        let f = w.finish()?;
        f.into_inner()
            .map_err(|e| write_err(e.into_error()))?
            .sync_all()
            .map_err(write_err)?;
        std::fs::rename(&tmp, path).map_err(write_err)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| match e {
        Error::Query(m) => Error::Query(m),
        other => other,
    })
}
