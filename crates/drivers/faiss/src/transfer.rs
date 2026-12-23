//! Moving records in and out of an index (see `dbine_driver::transfer`):
//!
//! - **Read.** The stored vectors with their ids and fields, in the index's
//!   order. A read's filter is a list of ids (`{"ids": […]}`) or a sync's
//!   buckets ([`delta_filter`]).
//! - **Load and write.** The rows are taken whole, the index trained on them
//!   first when its type needs it (IVF, PQ, SQ8: Faiss trains before it
//!   adds), then added; the file is written once at the end, so a failure
//!   leaves it as it was. The fields go to the sidecar.
//! - **Native copy** (Faiss to Faiss): the file and its sidecar byte for
//!   byte, graph, lists and training included; with a filter, the index's
//!   copy emptied (training kept) and the chosen vectors added again.
//! - **Sync by rows.** Buckets of the id (a range, or FNV-1a of its decimal
//!   text), each record hashed by its cells as the read hands them over.

use crate::describe;
use crate::engine::{self, Data};
use crate::format::model::Index;
use crate::rows;
use crate::sidecar::Sidecar;
use crate::store::Entry;
use crate::FaissSession;
use dbine_driver::transfer::{
    BatchBuilder, BatchSource, BucketSum, Buckets, Cell, CopySpec, DeltaDepth, DeltaResult,
    DeltaSpec, LoadSpec, Progress, ReadSpec, TransferColumn,
};
use dbine_driver::{BatchSinkRef, Error, Result, WriteMode, WriteResult, WriteSpec};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

const MARKER: &str = "dbine_delta";

/// Each record's bucket and hash, by id.
type Hashed = HashMap<i64, (i64, u128)>;

/// Every batch of a source, as rows.
pub async fn collect(source: &mut dyn BatchSource) -> Vec<Vec<Cell>> {
    let mut rows = Vec::new();
    while let Some(b) = source.next().await {
        rows.extend(b.rows);
    }
    rows
}

pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn bucket_of(id: i64, b: &Buckets) -> i64 {
    match b {
        Buckets::Hash { n } => (fnv(id.to_string().as_bytes()) % (*n).max(1)) as i64,
        Buckets::Range {
            lo, hi, width, n, ..
        } => {
            if id < *lo {
                -1
            } else if id > *hi {
                *n as i64
            } else {
                ((id - lo) / (*width).max(1)).min(*n as i64 - 1)
            }
        }
    }
}

/// The filter that selects the records of `buckets` (empty: every one).
pub fn delta_filter(spec: &DeltaSpec, buckets: &[i64]) -> Result<String> {
    let mut m = Map::new();
    m.insert(
        "buckets".into(),
        serde_json::to_value(&spec.buckets).map_err(|e| Error::Query(e.to_string()))?,
    );
    m.insert("in".into(), Value::from(buckets.to_vec()));
    let mut outer = Map::new();
    outer.insert(MARKER.into(), Value::Object(m));
    Ok(Value::Object(outer).to_string())
}

/// Which ids a read's filter keeps.
enum Keep {
    All,
    Ids(HashSet<i64>),
    Buckets(Buckets, HashSet<i64>),
}

impl Keep {
    fn parse(filter: Option<&str>) -> Result<Keep> {
        let Some(f) = filter.map(str::trim).filter(|f| !f.is_empty()) else {
            return Ok(Keep::All);
        };
        let bad = || {
            Error::Query(
                "Faiss no filtra por valores: el filtro de una lectura es una lista de ids, {\"ids\": [1, 2, 3]}.".into(),
            )
        };
        let v: Value = serde_json::from_str(f).map_err(|_| bad())?;
        if let Some(d) = v.get(MARKER) {
            let b: Buckets =
                serde_json::from_value(d.get("buckets").cloned().unwrap_or(Value::Null))
                    .map_err(|_| bad())?;
            let list: HashSet<i64> = d
                .get("in")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            return Ok(Keep::Buckets(b, list));
        }
        let ids = v.get("ids").and_then(Value::as_array).ok_or_else(bad)?;
        Ok(Keep::Ids(ids.iter().filter_map(Value::as_i64).collect()))
    }

    fn keeps(&self, id: i64) -> bool {
        match self {
            Keep::All => true,
            Keep::Ids(s) => s.contains(&id),
            // An empty list is every bucket.
            Keep::Buckets(b, s) => s.is_empty() || s.contains(&bucket_of(id, b)),
        }
    }
}

/// The columns of a read: `id`, `vector` and the fields.
pub fn transfer_columns(idx: &Index, sc: Option<&Sidecar>) -> Vec<TransferColumn> {
    describe::columns(idx, sc)
        .into_iter()
        .map(|c| TransferColumn {
            name: c.name,
            type_name: c.data_type,
            nullable: c.nullable,
        })
        .collect()
}

fn field_cell(v: Option<&Value>) -> Cell {
    match v {
        None | Some(Value::Null) => Cell::Null,
        Some(Value::Bool(b)) => Cell::Bool(*b),
        Some(Value::Number(n)) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => Cell::Int(i),
            (None, Some(u)) => Cell::UInt(u),
            _ => Cell::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Some(Value::String(s)) => Cell::Text(s.clone()),
        Some(other) => Cell::Json(other.to_string()),
    }
}

fn vector_text(idx: &Index, rows: &engine::Rows, i: usize) -> String {
    let v = match &rows.data {
        Data::F32(_) => rows::float_cell(rows.f32_at(i).unwrap_or(&[])),
        Data::Bits(_) => rows::bits_cell(rows.bits_at(i).unwrap_or(&[]), idx.d()),
    };
    v.as_str().unwrap_or_default().to_string()
}

/// One record as the read hands it over, every column.
fn record_cells(
    idx: &Index,
    stored: &engine::Rows,
    i: usize,
    sc: Option<&Sidecar>,
    columns: &[TransferColumn],
) -> Vec<Cell> {
    let id = stored.ids[i];
    let fields = sc.and_then(|s| s.rows.get(&id));
    columns
        .iter()
        .map(|c| match c.name.as_str() {
            "id" => Cell::Int(id),
            "vector" => Cell::Text(vector_text(idx, stored, i)),
            other => field_cell(fields.and_then(|m| m.get(rows::field_key(other)))),
        })
        .collect()
}

/// The positions of `wanted` among `all`, by name ignoring case.
fn pick(all: &[TransferColumn], wanted: Option<&Vec<String>>) -> Result<Vec<usize>> {
    match wanted {
        None => Ok((0..all.len()).collect()),
        Some(w) => w
            .iter()
            .map(|n| {
                all.iter()
                    .position(|c| c.name.eq_ignore_ascii_case(n))
                    .ok_or_else(|| Error::Query(format!("El índice no tiene la columna «{n}».")))
            })
            .collect(),
    }
}

/// A row of a load: its id, vector and fields, by the target's columns.
struct Incoming {
    id: Option<i64>,
    vector: Option<Value>,
    fields: Map<String, Value>,
    /// Which fields the row sets (an update leaves the others).
    set: Vec<String>,
}

fn cell_value(c: &Cell) -> Value {
    match c {
        Cell::Json(s) => serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone())),
        // A field keeps JSON numbers: a decimal becomes one (the migration
        // plan says it may round).
        Cell::Decimal(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(dbine_driver::json_f64)
            .unwrap_or_else(|| Value::String(s.clone())),
        other => other.to_json(),
    }
}

fn cell_id(c: &Cell) -> Result<Option<i64>> {
    let bad = || Error::Query("Un id de Faiss es un número entero de 64 bits.".into());
    Ok(match c {
        Cell::Null => None,
        Cell::Int(i) => Some(*i),
        Cell::UInt(u) => Some(i64::try_from(*u).map_err(|_| bad())?),
        Cell::Decimal(s) | Cell::Text(s) => Some(s.trim().parse().map_err(|_| bad())?),
        Cell::Float(f) if f.fract() == 0.0 => Some(*f as i64),
        _ => return Err(bad()),
    })
}

/// A vector cell of another engine as the console's: an array of numbers,
/// or for a binary index its bits (a `1011…` string too).
fn cell_vector(c: &Cell, binary: bool) -> Result<Option<Value>> {
    let v = match c {
        Cell::Null => return Ok(None),
        Cell::Text(s) | Cell::Json(s) => {
            if binary && !s.is_empty() && s.chars().all(|ch| ch == '0' || ch == '1') {
                return Ok(Some(Value::Array(
                    s.chars()
                        .map(|ch| Value::from(if ch == '1' { 1 } else { 0 }))
                        .collect(),
                )));
            }
            Value::String(s.clone())
        }
        Cell::Bytes(b) if binary => {
            return Ok(Some(Value::Array(
                dbine_driver::vector::from_bits(b, None)
                    .into_iter()
                    .map(Value::from)
                    .collect(),
            )))
        }
        other => other.to_json(),
    };
    let nums = dbine_driver::vector::parse_value(&v).ok_or_else(|| {
        Error::Query(
            "Un vector de Faiss es una lista de números, por ejemplo [0.1, 0.2, 0.3].".into(),
        )
    })?;
    Ok(Some(Value::Array(
        nums.into_iter().map(dbine_driver::json_f64).collect(),
    )))
}

fn incoming(names: &[String], rows: &[Vec<Cell>], binary: bool) -> Result<Vec<Incoming>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut r = Incoming {
            id: None,
            vector: None,
            fields: Map::new(),
            set: Vec::new(),
        };
        for (n, c) in names.iter().zip(row) {
            if n.eq_ignore_ascii_case("id") {
                r.id = cell_id(c)?;
            } else if n.eq_ignore_ascii_case("vector") {
                r.vector = cell_vector(c, binary)?;
            } else {
                let key = rows::field_key(n).to_string();
                r.set.push(key.clone());
                if !matches!(c, Cell::Null) {
                    r.fields.insert(key, cell_value(c));
                }
            }
        }
        out.push(r);
    }
    Ok(out)
}

fn vectors_data(idx: &Index, rows: &[&Incoming]) -> Result<Data> {
    let vals: Vec<Value> = rows
        .iter()
        .map(|r| {
            r.vector.clone().ok_or_else(|| {
                Error::Query("Faiss guarda vectores: cada fila necesita su «vector».".into())
            })
        })
        .collect::<Result<_>>()?;
    crate::exec::data_of(idx, &vals)
}

impl FaissSession {
    pub(crate) fn transfer_read(&mut self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let e = self.entry(&spec.table.name)?;
        let idx = self.loaded(&e)?;
        let sc = self.store.sidecar(&e.path)?;
        let all = transfer_columns(&idx, sc.as_deref());
        let pos = pick(&all, spec.columns.as_ref())?;
        let keep = Keep::parse(spec.filter.as_deref())?;
        let stored = engine::stored(&idx)?;
        let mut sink = sink
            .lock()
            .map_err(|_| Error::State("destino de lotes".into()))?;
        let cols: Vec<TransferColumn> = pos.iter().map(|&i| all[i].clone()).collect();
        sink.begin(&cols)?;
        let mut b = BatchBuilder::new();
        for i in 0..stored.len() {
            if !keep.keeps(stored.ids[i]) {
                continue;
            }
            let cells = record_cells(&idx, &stored, i, sc.as_deref(), &all);
            b.push(pos.iter().map(|&p| cells[p].clone()).collect(), &mut *sink)?;
        }
        b.flush(&mut *sink)?;
        Ok(b.rows)
    }

    /// The index to load into, trained on `data` first when it needs it.
    fn train_for_load(&self, idx: &mut Index, data: &Data) -> Result<()> {
        if !idx.is_trained() {
            engine::train(idx, data, 1234)?;
        }
        Ok(())
    }

    fn add_incoming(
        &mut self,
        e: &Entry,
        idx: &mut Index,
        rows: &[&Incoming],
        sc: &mut Option<Sidecar>,
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let data = vectors_data(idx, rows)?;
        self.train_for_load(idx, &data)?;
        let with_ids = rows.iter().filter(|r| r.id.is_some()).count();
        let ids: Option<Vec<i64>> = if with_ids == rows.len() && !describe::positional(idx) {
            Some(rows.iter().map(|r| r.id.unwrap_or_default()).collect())
        } else if with_ids == rows.len() {
            // A flat index numbers them itself: the ids must be the next
            // positions, or they are refused.
            let start = idx.ntotal();
            let seq: Vec<i64> = (start..start + rows.len() as i64).collect();
            let given: Vec<i64> = rows.iter().map(|r| r.id.unwrap_or_default()).collect();
            if given != seq {
                return Err(Error::Query(engine::IDS_NEED_IDMAP.into()));
            }
            None
        } else if with_ids == 0 {
            None
        } else {
            return Err(Error::Query(
                "O todas las filas traen su id, o ninguna (el índice les da los suyos).".into(),
            ));
        };
        let fields: Vec<Map<String, Value>> = rows.iter().map(|r| r.fields.clone()).collect();
        self.add_rows(e, idx, &data, ids.as_deref(), Some(&fields), sc)?;
        Ok(())
    }

    pub(crate) fn transfer_load(
        &mut self,
        spec: &LoadSpec,
        _columns: &[dbine_driver::TransferColumn],
        rows: Vec<Vec<Cell>>,
        progress: Progress<'_>,
    ) -> Result<u64> {
        let e = self.entry(&spec.table.name)?;
        let mut idx = (*self.loaded(&e)?).clone();
        let inc = incoming(&spec.columns, &rows, idx.is_binary())?;
        let refs: Vec<&Incoming> = inc.iter().collect();
        let mut sc = None;
        self.add_incoming(&e, &mut idx, &refs, &mut sc)?;
        self.store.save(&e.path, idx)?;
        if let Some(s) = sc {
            self.store.save_sidecar(&e.path, s)?;
        }
        progress(inc.len() as u64);
        Ok(inc.len() as u64)
    }

    pub(crate) fn transfer_write(
        &mut self,
        spec: &WriteSpec,
        _columns: &[dbine_driver::TransferColumn],
        rows: Vec<Vec<Cell>>,
        progress: Progress<'_>,
    ) -> Result<WriteResult> {
        spec.check()?;
        if spec.mode.needs_key() && !(spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id"))
        {
            return Err(Error::Query(
                "La clave de un índice de Faiss es su «id».".into(),
            ));
        }
        let e = self.entry(&spec.table.name)?;
        let mut idx = (*self.loaded(&e)?).clone();
        let inc = incoming(&spec.columns, &rows, idx.is_binary())?;
        let mut sc: Option<Sidecar> = self.store.sidecar(&e.path)?.map(|s| (*s).clone());
        let mut res = WriteResult {
            atomic: true,
            ..Default::default()
        };
        if spec.mode == WriteMode::Replace {
            res.deleted = idx.ntotal().max(0) as u64;
            engine::reset(&mut idx);
            if let Some(s) = &mut sc {
                s.rows.clear();
            }
        }
        let present: HashSet<i64> = engine::ids(&idx)?.into_iter().collect();
        let (mut updates, mut inserts) = (Vec::new(), Vec::new());
        for r in &inc {
            match (spec.mode, r.id) {
                (WriteMode::Update | WriteMode::Upsert, Some(id)) if present.contains(&id) => {
                    updates.push(r)
                }
                (WriteMode::Update, _) => {}
                // Insert new: an id already there stays as it is.
                (WriteMode::InsertNew, Some(id)) if present.contains(&id) => {}
                _ => inserts.push(r),
            }
        }
        if !updates.is_empty() {
            let with_vectors: Vec<&&Incoming> =
                updates.iter().filter(|r| r.vector.is_some()).collect();
            if !with_vectors.is_empty() {
                let ids: Vec<i64> = with_vectors
                    .iter()
                    .map(|r| r.id.unwrap_or_default())
                    .collect();
                let refs: Vec<&Incoming> = with_vectors.iter().map(|r| **r).collect();
                let data = vectors_data(&idx, &refs)?;
                let w = engine::width(&idx).max(1);
                let qs: Vec<Data> = match &data {
                    Data::F32(v) => v.chunks(w).map(|c| Data::F32(c.to_vec())).collect(),
                    Data::Bits(v) => v.chunks(w).map(|c| Data::Bits(c.to_vec())).collect(),
                };
                crate::exec::update_vectors(&mut idx, &ids, &qs, &mut self.rng)?;
            }
            let s = sc.get_or_insert_with(|| Sidecar::new(&e.path));
            for r in &updates {
                let id = r.id.unwrap_or_default();
                let mut m = Map::new();
                for k in &r.set {
                    m.insert(k.clone(), r.fields.get(k).cloned().unwrap_or(Value::Null));
                }
                s.merge(id, &m);
            }
            res.updated = updates.len() as u64;
        }
        self.add_incoming(&e, &mut idx, &inserts, &mut sc)?;
        res.inserted = inserts.len() as u64;
        self.store.save(&e.path, idx)?;
        if let Some(s) = sc {
            if !s.rows.is_empty() || s.path.exists() {
                self.store.save_sidecar(&e.path, s)?;
            }
        }
        progress(inc.len() as u64);
        Ok(res)
    }

    pub(crate) fn id_range(
        &mut self,
        table: &dbine_driver::ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        if !column.eq_ignore_ascii_case("id") {
            return Err(Error::Query(
                "La clave de un índice de Faiss es su «id».".into(),
            ));
        }
        let e = self.entry(&table.name)?;
        let peek = self.store.peek(&e.path)?;
        if describe::positional(&peek) {
            let n = peek.ntotal().max(0);
            return Ok((n > 0).then(|| (0, n - 1, n as u64)));
        }
        let idx = self.loaded(&e)?;
        let ids = engine::ids(&idx)?;
        Ok(match (ids.iter().min(), ids.iter().max()) {
            (Some(&lo), Some(&hi)) => Some((lo, hi, ids.len() as u64)),
            _ => None,
        })
    }

    fn hashed_rows(&mut self, spec: &DeltaSpec) -> Result<(Entry, Hashed)> {
        if !(spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id")) {
            return Err(Error::Query(
                "La clave de un índice de Faiss es su «id».".into(),
            ));
        }
        let e = self.entry(&spec.table.name)?;
        let idx = self.loaded(&e)?;
        let sc = self.store.sidecar(&e.path)?;
        let all = transfer_columns(&idx, sc.as_deref());
        let wanted: Vec<String> = spec.columns.clone();
        let mut cols: Vec<TransferColumn> = Vec::new();
        for w in &wanted {
            match all.iter().find(|c| c.name.eq_ignore_ascii_case(w)) {
                Some(c) => cols.push(c.clone()),
                // A field this side doesn't have reads as empty.
                None => cols.push(TransferColumn {
                    name: w.clone(),
                    type_name: String::new(),
                    nullable: true,
                }),
            }
        }
        let stored = engine::stored(&idx)?;
        let mut out = HashMap::with_capacity(stored.len());
        for i in 0..stored.len() {
            let id = stored.ids[i];
            let cells = record_cells(&idx, &stored, i, sc.as_deref(), &cols);
            out.insert(
                id,
                (
                    bucket_of(id, &spec.buckets),
                    row_hash(id, &cells, spec.depth),
                ),
            );
        }
        Ok((e, out))
    }

    pub(crate) fn delta_sums(&mut self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        let (_, rows) = self.hashed_rows(spec)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        for (_, (b, h)) in rows {
            let s = sums.entry(b).or_default();
            s.0 += 1;
            s.1 = s.1.wrapping_add(h);
        }
        Ok(sums
            .into_iter()
            .map(|(bucket, (rows, sum))| BucketSum {
                bucket,
                rows,
                sum: sum.to_string(),
            })
            .collect())
    }

    pub(crate) fn delta_merge(
        &mut self,
        spec: &DeltaSpec,
        buckets: &[i64],
        columns: &[TransferColumn],
        rows: Vec<Vec<Cell>>,
        progress: Progress<'_>,
    ) -> Result<DeltaResult> {
        let (e, target) = self.hashed_rows(spec)?;
        let peek = self.loaded(&e)?;
        if describe::positional(&peek) {
            return Err(Error::Unsupported(
                "Sincronizar por filas necesita ids propios, y este índice numera sus vectores por posición: para dejarlo igual hay que copiarlo entero.".into(),
            ));
        }
        let in_scope = |b: i64| buckets.is_empty() || buckets.contains(&b);
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let idi = names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("id"))
            .ok_or_else(|| Error::Query("La clave de un índice de Faiss es su «id».".into()))?;
        let mut source_ids = HashSet::new();
        let mut changed: Vec<Vec<Cell>> = Vec::new();
        let mut res = DeltaResult::default();
        for r in rows {
            let Some(id) = cell_id(&r[idi])? else {
                continue;
            };
            source_ids.insert(id);
            // The source's row hashed the way the target hashes its own.
            let ordered: Vec<Cell> = spec
                .columns
                .iter()
                .map(|c| {
                    names
                        .iter()
                        .position(|n| n.eq_ignore_ascii_case(c))
                        .map(|p| r[p].clone())
                        .unwrap_or(Cell::Null)
                })
                .collect();
            let h = row_hash(id, &ordered, spec.depth);
            match target.get(&id) {
                Some((_, th)) if *th == h => {}
                Some(_) => {
                    res.updated += 1;
                    changed.push(r);
                }
                None => {
                    res.inserted += 1;
                    changed.push(r);
                }
            }
        }
        let gone: Vec<i64> = target
            .iter()
            .filter(|(id, (b, _))| in_scope(*b) && !source_ids.contains(id))
            .map(|(id, _)| *id)
            .collect();
        res.deleted = gone.len() as u64;
        let mut idx = (*self.loaded(&e)?).clone();
        let replaced: Vec<i64> = changed
            .iter()
            .filter_map(|r| cell_id(&r[idi]).ok().flatten())
            .filter(|id| target.contains_key(id))
            .collect();
        let mut out_ids: HashSet<i64> = gone.iter().copied().collect();
        out_ids.extend(replaced);
        let mut sc: Option<Sidecar> = self.store.sidecar(&e.path)?.map(|s| (*s).clone());
        if !out_ids.is_empty() {
            engine::remove(&mut idx, &out_ids)?;
            if let Some(s) = &mut sc {
                for id in &out_ids {
                    s.remove(*id);
                }
            }
        }
        let inc = incoming(&names, &changed, idx.is_binary())?;
        let refs: Vec<&Incoming> = inc.iter().collect();
        self.add_incoming(&e, &mut idx, &refs, &mut sc)?;
        self.store.save(&e.path, idx)?;
        if let Some(s) = sc {
            self.store.save_sidecar(&e.path, s)?;
        }
        progress(res.inserted + res.updated);
        Ok(res)
    }
}

/// A record's hash: FNV-1a of its cells' text (the id alone for `Keys`,
/// a vector by its length for `Sizes`).
fn row_hash(id: i64, cells: &[Cell], depth: DeltaDepth) -> u128 {
    if depth == DeltaDepth::Keys {
        return fnv(id.to_string().as_bytes()) as u128;
    }
    let mut text = id.to_string();
    for c in cells {
        text.push('\u{1f}');
        let t = match c {
            Cell::Null => "\u{0}".to_string(),
            Cell::Text(s) if depth == DeltaDepth::Sizes && s.starts_with('[') => {
                format!("len:{}", s.len())
            }
            Cell::Json(s) => canonical(s),
            other => cell_value(other).to_string(),
        };
        text.push_str(&t);
    }
    fnv(text.as_bytes()) as u128
}

/// JSON with its keys sorted, so two writers' texts compare.
fn canonical(s: &str) -> String {
    fn sort(v: Value) -> Value {
        match v {
            Value::Object(m) => {
                let sorted: BTreeMap<String, Value> =
                    m.into_iter().map(|(k, v)| (k, sort(v))).collect();
                Value::Object(sorted.into_iter().collect())
            }
            Value::Array(a) => Value::Array(a.into_iter().map(sort).collect()),
            o => o,
        }
    }
    serde_json::from_str::<Value>(s)
        .map(|v| sort(v).to_string())
        .unwrap_or_else(|_| s.to_string())
}

/// Faiss to Faiss inside the driver (see the module doc).
pub fn copy_native(
    source: &mut dyn dbine_driver::Session,
    target: &mut dyn dbine_driver::Session,
    spec: &CopySpec,
    progress: Progress<'_>,
) -> Result<u64> {
    let not_faiss =
        || Error::Unsupported("La copia directa es entre dos conexiones de Faiss.".into());
    let src = source
        .as_any()
        .and_then(|a| a.downcast_mut::<FaissSession>())
        .ok_or_else(not_faiss)?;
    let se = src.entry(&spec.source.table.name)?;
    let sidx = src.loaded(&se)?;
    let ssc = src.store.sidecar(&se.path)?;
    let keep = Keep::parse(spec.source.filter.as_deref())?;
    // Some columns only: the app copies by batches instead.
    if let Some(cols) = &spec.source.columns {
        let all = transfer_columns(&sidx, ssc.as_deref());
        let every = all
            .iter()
            .all(|c| cols.iter().any(|w| w.eq_ignore_ascii_case(&c.name)));
        if !every {
            return Err(Error::Unsupported(
                "La copia directa de Faiss lleva el índice con todos sus campos; para algunas columnas se copia por lotes.".into(),
            ));
        }
    }
    let dst = target
        .as_any()
        .and_then(|a| a.downcast_mut::<FaissSession>())
        .ok_or_else(not_faiss)?;
    if dst.read_only {
        return Err(crate::exec::read_only_refusal(crate::console::Verb::Add));
    }
    let dpath = match dst.store.find(&spec.target.table.name) {
        Ok(e) => e.path,
        Err(_) => dst.store.new_path(&spec.target.table.name)?,
    };
    let dentry = Entry {
        name: spec.target.table.name.clone(),
        path: dpath.clone(),
    };
    if matches!(keep, Keep::All) {
        crate::backup::copy(&se.path, &dpath)?;
        for (p, _) in crate::sidecar::candidates(&dpath) {
            if p.is_file() {
                let _ = std::fs::remove_file(&p);
            }
        }
        if let Some(s) = ssc {
            let mut copy = (*s).clone();
            let ext = copy.path.extension().map(|x| x.to_owned());
            copy.path = crate::sidecar::candidates(&dpath)
                .into_iter()
                .map(|(p, _)| p)
                .find(|p| p.extension().map(|x| x.to_owned()) == ext)
                .unwrap_or_else(|| Sidecar::new(&dpath).path);
            dst.store.save_sidecar(&dpath, copy)?;
        }
        dst.store.forget(&dpath);
        let n = sidx.ntotal().max(0) as u64;
        progress(n);
        return Ok(n);
    }
    // Some of the records: the source's index, emptied, takes them again.
    let stored = engine::stored(&sidx)?;
    let mut idx = (*sidx).clone();
    engine::reset(&mut idx);
    let chosen: Vec<usize> = (0..stored.len())
        .filter(|&i| keep.keeps(stored.ids[i]))
        .collect();
    let data = match &stored.data {
        Data::F32(_) => Data::F32(
            chosen
                .iter()
                .flat_map(|&i| stored.f32_at(i).unwrap_or(&[]).to_vec())
                .collect(),
        ),
        Data::Bits(_) => Data::Bits(
            chosen
                .iter()
                .flat_map(|&i| stored.bits_at(i).unwrap_or(&[]).to_vec())
                .collect(),
        ),
    };
    let ids: Vec<i64> = chosen.iter().map(|&i| stored.ids[i]).collect();
    let mut sc = None;
    let fields: Vec<Map<String, Value>> = ids
        .iter()
        .map(|id| {
            ssc.as_ref()
                .and_then(|s| s.rows.get(id).cloned())
                .unwrap_or_default()
        })
        .collect();
    let with_ids = (!describe::positional(&idx)).then_some(ids.as_slice());
    dst.add_rows(&dentry, &mut idx, &data, with_ids, Some(&fields), &mut sc)?;
    dst.store.save(&dpath, idx)?;
    if let Some(s) = sc {
        dst.store.save_sidecar(&dpath, s)?;
    }
    progress(ids.len() as u64);
    Ok(ids.len() as u64)
}

/// What makes a Faiss target identical to the source: each index's
/// `create` with its factory string, metric and search settings, as its
/// definition says; the data then goes by the native copy, the whole file.
pub fn clone_script(
    source: &mut dyn dbine_driver::Session,
    tables: &[dbine_driver::ObjectRef],
) -> Result<dbine_driver::transfer::CloneScript> {
    let src = source
        .as_any()
        .and_then(|a| a.downcast_mut::<FaissSession>())
        .ok_or_else(|| {
            Error::Unsupported("La copia directa es entre dos conexiones de Faiss.".into())
        })?;
    let mut out = dbine_driver::transfer::CloneScript::default();
    for t in tables {
        let e = src.entry(&t.name)?;
        let idx = src.store.peek(&e.path)?;
        let create = describe::create_command(&e.name, &idx, true);
        out.tables.push(dbine_driver::transfer::CloneTable {
            table: t.clone(),
            create,
            before_data: Vec::new(),
            after_data: Vec::new(),
        });
    }
    out.notes.push(
        "Cada índice de Faiss se copia entero, archivo y campos: el grafo, las listas y el entrenamiento quedan iguales.".into(),
    );
    Ok(out)
}
