//! The console's commands on an index (see `console`): Faiss's methods,
//! with the sidecar's fields kept beside each vector.

use crate::algo::hnsw::Rng;
use crate::console::{Command, Verb};
use crate::describe;
use crate::engine::{self, Data, Params, Query};
use crate::factory;
use crate::format::model::{Index, IvfCodec, Metric};
use crate::rows::{self, Layout, Record};
use crate::sidecar::Sidecar;
use crate::store::Entry;
use crate::FaissSession;
use dbine_driver::{Error, QueryOutcome, Result, ResultColumn};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::Arc;

pub const READ_ONLY: &str = "Conexión de solo lectura: {} cambia el índice.\nSolo se permiten list, info, search, range_search, reconstruct y reconstruct_n.";

pub fn read_only_refusal(verb: Verb) -> Error {
    Error::Query(READ_ONLY.replacen("{}", verb.name(), 1))
}

fn num_err(key: &str) -> Error {
    Error::Query(format!(
        "«{key}» tiene que ser un número entero mayor o igual que cero."
    ))
}

fn usize_of(body: &Value, keys: &[&str], default: Option<usize>) -> Result<Option<usize>> {
    for k in keys {
        if let Some(v) = body.get(*k) {
            return v
                .as_u64()
                .map(|n| Some(n as usize))
                .ok_or_else(|| num_err(k));
        }
    }
    Ok(default)
}

fn bool_of(body: &Value, key: &str) -> Result<bool> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(Error::Query(format!("«{key}» tiene que ser true o false."))),
    }
}

/// The ids of `ids` (a list) or `id` (one).
fn ids_of(body: &Value) -> Result<Option<Vec<i64>>> {
    if let Some(v) = body.get("ids") {
        let list = v.as_array().ok_or_else(ids_err)?;
        return list
            .iter()
            .map(|x| x.as_i64().ok_or_else(ids_err))
            .collect::<Result<Vec<i64>>>()
            .map(Some);
    }
    if let Some(v) = body.get("id") {
        return v.as_i64().map(|i| Some(vec![i])).ok_or_else(ids_err);
    }
    Ok(None)
}

fn ids_err() -> Error {
    Error::Query(
        "«ids» tiene que ser una lista de números enteros (los ids de Faiss son int64).".into(),
    )
}

fn vectors_err() -> Error {
    Error::Query(
        "«vectors» tiene que ser una lista de vectores, cada uno una lista de números (en un índice binario, de 0 y 1).".into(),
    )
}

/// One vector of the console as the index takes it.
fn one_vector(idx: &Index, v: &Value) -> Result<Vec<f64>> {
    let nums = dbine_driver::vector::parse_value(v).ok_or_else(vectors_err)?;
    if nums.len() != idx.d() {
        return Err(Error::Query(format!(
            "El vector tiene {} dimensiones y el índice, {}.",
            nums.len(),
            idx.d()
        )));
    }
    if idx.is_binary() && nums.iter().any(|&x| x != 0.0 && x != 1.0) {
        return Err(Error::Query(
            "Un vector binario son bits: cada número tiene que ser 0 o 1.".into(),
        ));
    }
    Ok(nums)
}

pub fn data_of(idx: &Index, vectors: &[Value]) -> Result<Data> {
    if idx.is_binary() {
        let mut out = Vec::with_capacity(vectors.len() * idx.d() / 8);
        for v in vectors {
            out.extend(dbine_driver::vector::to_bits(&one_vector(idx, v)?));
        }
        Ok(Data::Bits(out))
    } else {
        let mut out = Vec::with_capacity(vectors.len() * idx.d());
        for v in vectors {
            out.extend(one_vector(idx, v)?.into_iter().map(|x| x as f32));
        }
        Ok(Data::F32(out))
    }
}

/// `vectors` (a list) or `vector` (one).
fn vectors_of(idx: &Index, body: &Value) -> Result<Option<Data>> {
    if let Some(v) = body.get("vectors") {
        let list = v.as_array().ok_or_else(vectors_err)?;
        return data_of(idx, list).map(Some);
    }
    if let Some(v) = body.get("vector") {
        return data_of(idx, std::slice::from_ref(v)).map(Some);
    }
    Ok(None)
}

fn fields_of(body: &Value, n: usize) -> Result<Option<Vec<Map<String, Value>>>> {
    let Some(v) = body.get("fields") else {
        return Ok(None);
    };
    let bad =
        || Error::Query("«fields» tiene que ser una lista de objetos, uno por vector.".into());
    let list = v.as_array().ok_or_else(bad)?;
    if list.len() != n {
        return Err(bad());
    }
    list.iter()
        .map(|x| x.as_object().cloned().ok_or_else(bad))
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

fn params_of(body: &Value) -> Result<Params> {
    Ok(Params {
        nprobe: usize_of(body, &["nprobe"], None)?,
        ef_search: usize_of(body, &["efSearch", "ef_search"], None)?,
        exact: bool_of(body, "exact")?,
    })
}

/// Each row of `data` as a query.
fn queries(idx: &Index, data: &Data) -> Vec<Data> {
    let w = engine::width(idx).max(1);
    match data {
        Data::F32(v) => v.chunks(w).map(|c| Data::F32(c.to_vec())).collect(),
        Data::Bits(v) => v.chunks(w).map(|c| Data::Bits(c.to_vec())).collect(),
    }
}

fn query_ref(d: &Data) -> Query<'_> {
    match d {
        Data::F32(v) => Query::F32(v),
        Data::Bits(v) => Query::Bits(v),
    }
}

fn vector_cell(idx: &Index, d: &Data) -> Value {
    match d {
        Data::F32(v) => rows::float_cell(v),
        Data::Bits(b) => rows::bits_cell(b, idx.d()),
    }
}

impl FaissSession {
    pub(crate) fn entry(&self, name: &str) -> Result<Entry> {
        self.store.find(name)
    }

    pub(crate) fn loaded(&self, e: &Entry) -> Result<Arc<Index>> {
        self.store.load(&e.path)
    }

    pub(crate) fn fields(&self, e: &Entry) -> Option<Arc<Sidecar>> {
        self.store.sidecar(&e.path).ok().flatten()
    }

    /// The sidecar, or why it can't be read, said once in the results.
    fn fields_or_warn(&self, e: &Entry, out: &mut QueryOutcome) -> Option<Arc<Sidecar>> {
        match self.store.sidecar(&e.path) {
            Ok(s) => s,
            Err(err) => {
                out.warning(err.to_string());
                None
            }
        }
    }

    pub(crate) fn run_command(
        &mut self,
        cmd: &Command,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if self.read_only && !cmd.verb.reads() {
            return Err(read_only_refusal(cmd.verb));
        }
        let name = cmd.index.clone().unwrap_or_default();
        let body = &cmd.body;
        match cmd.verb {
            Verb::List => self.list(max_rows, out),
            Verb::Info => self.info(&name, max_rows, out),
            Verb::Search => self.search(&name, body, max_rows, out, false),
            Verb::RangeSearch => self.search(&name, body, max_rows, out, true),
            Verb::Reconstruct => self.reconstruct(&name, body, max_rows, out),
            Verb::ReconstructN => self.reconstruct_n(&name, body, max_rows, out),
            Verb::Add => self.add(&name, body, out),
            Verb::Update => self.update(&name, body, out),
            Verb::RemoveIds => self.remove_ids(&name, body, out),
            Verb::DropField => self.drop_field(&name, body, out),
            Verb::Train => self.train(&name, body, out),
            Verb::Create => self.create(&name, body, out),
            Verb::Set => self.set(&name, body, out),
            Verb::Rename => self.rename(&name, body),
            Verb::Drop => self.drop_index(&name, body),
            Verb::Backup => self.backup_cmd(cmd.index.as_deref(), body, out),
            Verb::Restore => self.restore_cmd(body, out),
            Verb::DeleteBackup => self.delete_backup_cmd(body, out),
        }
    }

    fn list(&mut self, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let cols = [
            ("name", "text"),
            ("class", "text"),
            ("factory", "text"),
            ("d", "bigint"),
            ("ntotal", "bigint"),
            ("metric_type", "text"),
            ("is_trained", "boolean"),
            ("file", "text"),
            ("file_size", "bigint"),
        ];
        out.begin_result(
            cols.iter()
                .map(|(n, t)| ResultColumn::new(*n, *t))
                .collect(),
        );
        for e in self.store.entries()? {
            let size = std::fs::metadata(&e.path).map(|m| m.len()).unwrap_or(0);
            let file = Value::String(e.path.display().to_string());
            let row = match self.store.peek(&e.path) {
                Ok(idx) => vec![
                    Value::String(e.name.clone()),
                    Value::String(factory::classes(&idx)),
                    Value::String(factory::describe(&idx)),
                    Value::from(idx.d() as u64),
                    rows::id_cell(idx.ntotal()),
                    Value::String(if idx.is_binary() {
                        "hamming".into()
                    } else {
                        idx.metric().faiss_name().into()
                    }),
                    Value::Bool(idx.is_trained()),
                    file,
                    Value::from(size),
                ],
                Err(err) => vec![
                    Value::String(e.name.clone()),
                    Value::String(err.to_string()),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    file,
                    Value::from(size),
                ],
            };
            out.push_row(row, max_rows);
        }
        Ok(())
    }

    fn info(&mut self, name: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let e = self.entry(name)?;
        let idx = self.store.peek(&e.path)?;
        let sc = self.fields_or_warn(&e, out);
        out.begin_result(vec![
            ResultColumn::new("property", "text"),
            ResultColumn::new("value", "text"),
        ]);
        for (k, v) in describe::properties(&idx, &e.path, sc.as_deref()) {
            out.push_row(vec![Value::String(k), Value::String(v)], max_rows);
        }
        Ok(())
    }

    fn search(
        &mut self,
        name: &str,
        body: &Value,
        max_rows: usize,
        out: &mut QueryOutcome,
        range: bool,
    ) -> Result<()> {
        let e = self.entry(name)?;
        let idx = self.loaded(&e)?;
        let p = params_of(body)?;
        let data = match vectors_of(&idx, body)? {
            Some(d) => d,
            None => match ids_of(body)? {
                Some(ids) => self.stored_vectors(&e, &idx, &ids)?,
                None => {
                    return Err(Error::Query(
                        "Falta el vector de la búsqueda: «vector», «vectors» (varios) o «id» (el de un vector guardado).".into(),
                    ))
                }
            },
        };
        let qs = queries(&idx, &data);
        // `search` keeps the `k` closest (10 by default); `range_search`
        // everything within the radius, or its `k` closest when given.
        let k = usize_of(body, &["k"], (!range).then_some(10))?;
        if k == Some(0) {
            return Err(Error::Query(
                "«k» tiene que ser un número entero mayor que cero.".into(),
            ));
        }
        let radius = if range {
            Some(body.get("radius").and_then(Value::as_f64).ok_or_else(|| {
                Error::Query("Falta «radius», el radio de la búsqueda (un número).".into())
            })? as f32)
        } else {
            None
        };
        let with_vector = !matches!(body.get("with_vector"), Some(Value::Bool(false)));
        let sc = self.fields_or_warn(&e, out);
        let mut layout = Layout::new(&idx, sc.as_deref());
        layout.query = qs.len() > 1;
        layout.vector = with_vector;
        layout.score = Some(rows::score_column(
            !idx.is_binary() && idx.metric().is_similarity(),
        ));
        let mut all = Vec::with_capacity(qs.len());
        for q in &qs {
            let hits = match radius {
                Some(r) => {
                    // Closest first: the cut keeps the `k` closest.
                    let mut hits = engine::range_search(&idx, &query_ref(q), r, &p)?;
                    hits.truncate(k.unwrap_or(usize::MAX));
                    hits
                }
                None => engine::search(&idx, &query_ref(q), k.unwrap_or(10), &p)?,
            };
            all.push(hits);
        }
        let ids: Vec<i64> = all.iter().flatten().map(|h| h.id).collect();
        let vectors = if with_vector {
            engine::reconstruct(&idx, &ids)?
        } else {
            Vec::new()
        };
        out.begin_result(layout.columns(&idx));
        let mut vi = 0;
        for (qi, hits) in all.iter().enumerate() {
            for h in hits {
                let vector = vectors
                    .get(vi)
                    .and_then(Option::as_ref)
                    .map(|d| vector_cell(&idx, d))
                    .unwrap_or(Value::Null);
                vi += 1;
                rows::push(
                    out,
                    &layout,
                    Record {
                        query: Some(qi),
                        id: h.id,
                        score: Some(h.score),
                        vector,
                        sidecar: sc.as_deref(),
                    },
                    max_rows,
                );
            }
        }
        Ok(())
    }

    /// The stored vectors of these ids, as queries.
    fn stored_vectors(&self, e: &Entry, idx: &Index, ids: &[i64]) -> Result<Data> {
        let got = engine::reconstruct(idx, ids)?;
        let mut data = Data::empty_like(idx);
        for (id, v) in ids.iter().zip(got) {
            let v =
                v.ok_or_else(|| Error::Query(format!("No existe el id {id} en «{}».", e.name)))?;
            match (&mut data, v) {
                (Data::F32(a), Data::F32(b)) => a.extend(b),
                (Data::Bits(a), Data::Bits(b)) => a.extend(b),
                _ => {}
            }
        }
        Ok(data)
    }

    fn reconstruct(
        &mut self,
        name: &str,
        body: &Value,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let e = self.entry(name)?;
        let idx = self.loaded(&e)?;
        let ids = ids_of(body)?
            .ok_or_else(|| Error::Query("Falta «ids», la lista de ids que leer.".into()))?;
        let got = engine::reconstruct(&idx, &ids)?;
        let sc = self.fields_or_warn(&e, out);
        let layout = Layout::new(&idx, sc.as_deref());
        out.begin_result(layout.columns(&idx));
        for (id, v) in ids.iter().zip(got) {
            if let Some(v) = v {
                rows::push(
                    out,
                    &layout,
                    Record {
                        query: None,
                        id: *id,
                        score: None,
                        vector: vector_cell(&idx, &v),
                        sidecar: sc.as_deref(),
                    },
                    max_rows,
                );
            }
        }
        Ok(())
    }

    fn reconstruct_n(
        &mut self,
        name: &str,
        body: &Value,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let e = self.entry(name)?;
        let idx = self.loaded(&e)?;
        let start = usize_of(body, &["start", "i0"], Some(0))?.unwrap_or(0);
        let n = usize_of(body, &["n", "ni"], Some(100))?.unwrap_or(100);
        let stored = engine::stored_page(&idx, start, n)?;
        let sc = self.fields_or_warn(&e, out);
        let layout = Layout::new(&idx, sc.as_deref());
        out.begin_result(layout.columns(&idx));
        for i in 0..stored.len() {
            let vector = match &stored.data {
                Data::F32(_) => rows::float_cell(stored.f32_at(i).unwrap_or(&[])),
                Data::Bits(_) => rows::bits_cell(stored.bits_at(i).unwrap_or(&[]), idx.d()),
            };
            rows::push(
                out,
                &layout,
                Record {
                    query: None,
                    id: stored.ids[i],
                    score: None,
                    vector,
                    sidecar: sc.as_deref(),
                },
                max_rows,
            );
        }
        Ok(())
    }

    /// The index to change: read whole again from the file (another tab
    /// may have written it), as an owned copy.
    fn editable(&self, e: &Entry) -> Result<Index> {
        if let Some(why) = self.unwritable(&e.path) {
            return Err(Error::Query(why));
        }
        Ok((*self.loaded(e)?).clone())
    }

    fn unwritable(&self, path: &std::path::Path) -> Option<String> {
        match std::fs::metadata(path) {
            Ok(m) if m.permissions().readonly() => Some(format!(
                "El archivo «{}» es de solo lectura: el sistema no deja escribirlo.",
                path.display()
            )),
            _ => None,
        }
    }

    fn sidecar_for_write(&self, e: &Entry) -> Result<Sidecar> {
        Ok(match self.store.sidecar(&e.path)? {
            Some(s) => (*s).clone(),
            None => Sidecar::new(&e.path),
        })
    }

    pub(crate) fn add_rows(
        &mut self,
        e: &Entry,
        idx: &mut Index,
        data: &Data,
        ids: Option<&[i64]>,
        fields: Option<&[Map<String, Value>]>,
        sc: &mut Option<Sidecar>,
    ) -> Result<Vec<i64>> {
        let new_ids = engine::add(idx, data, ids, &mut self.rng)?;
        if let Some(fields) = fields {
            if fields.iter().any(|m| !m.is_empty()) || sc.is_some() {
                let s = match sc {
                    Some(s) => s,
                    None => sc.insert(self.sidecar_for_write(e)?),
                };
                for (id, m) in new_ids.iter().zip(fields) {
                    s.remove(*id);
                    if !m.is_empty() {
                        s.put(*id, m.clone());
                    }
                }
            }
        }
        Ok(new_ids)
    }

    fn add(&mut self, name: &str, body: &Value, out: &mut QueryOutcome) -> Result<()> {
        let e = self.entry(name)?;
        let mut idx = self.editable(&e)?;
        let data = vectors_of(&idx, body)?.ok_or_else(|| {
            Error::Query("Falta «vectors», la lista de vectores que agregar.".into())
        })?;
        let n = queries(&idx, &data).len();
        let ids = ids_of(body)?;
        let fields = fields_of(body, n)?;
        let mut sc = None;
        self.add_rows(
            &e,
            &mut idx,
            &data,
            ids.as_deref(),
            fields.as_deref(),
            &mut sc,
        )?;
        self.store.save(&e.path, idx)?;
        if let Some(s) = sc {
            self.store.save_sidecar(&e.path, s)?;
        }
        out.push_affected(n as u64);
        Ok(())
    }

    fn update(&mut self, name: &str, body: &Value, out: &mut QueryOutcome) -> Result<()> {
        let e = self.entry(name)?;
        let mut idx = self.editable(&e)?;
        let ids = ids_of(body)?.ok_or_else(|| {
            Error::Query("Falta «ids», los ids de los vectores que cambiar.".into())
        })?;
        let data = vectors_of(&idx, body)?;
        let fields = fields_of(body, ids.len())?;
        let present: HashSet<i64> = engine::ids(&idx)?.into_iter().collect();
        if let Some(missing) = ids.iter().find(|i| !present.contains(i)) {
            return Err(Error::Query(format!(
                "No existe el id {missing} en «{}».",
                e.name
            )));
        }
        let mut changed_index = false;
        if let Some(data) = &data {
            let qs = queries(&idx, data);
            if qs.len() != ids.len() {
                return Err(Error::Query(format!(
                    "Hay {} vectores y {} ids: tiene que haber un id por vector.",
                    qs.len(),
                    ids.len()
                )));
            }
            update_vectors(&mut idx, &ids, &qs, &mut self.rng)?;
            changed_index = true;
        }
        let mut sc = None;
        if let Some(fields) = &fields {
            let mut s = self.sidecar_for_write(&e)?;
            for (id, m) in ids.iter().zip(fields) {
                s.merge(*id, m);
            }
            sc = Some(s);
        }
        if changed_index {
            self.store.save(&e.path, idx)?;
        }
        if let Some(s) = sc {
            self.store.save_sidecar(&e.path, s)?;
        }
        out.push_affected(ids.len() as u64);
        Ok(())
    }

    fn remove_ids(&mut self, name: &str, body: &Value, out: &mut QueryOutcome) -> Result<()> {
        let e = self.entry(name)?;
        let mut idx = self.editable(&e)?;
        let ids = ids_of(body)?.ok_or_else(|| {
            Error::Query("Falta «ids», los ids de los vectores que borrar.".into())
        })?;
        let removed = self.remove_rows(&e, &mut idx, &ids)?;
        out.push_affected(removed as u64);
        Ok(())
    }

    /// `remove_ids` and the fields of those ids; saves both.
    pub(crate) fn remove_rows(&mut self, e: &Entry, idx: &mut Index, ids: &[i64]) -> Result<usize> {
        let set: HashSet<i64> = ids.iter().copied().collect();
        let present: Vec<i64> = engine::ids(idx)?
            .into_iter()
            .filter(|i| set.contains(i))
            .collect();
        let positional = describe::positional(idx);
        let removed = engine::remove(idx, &set)?;
        let sc = self.store.sidecar(&e.path)?;
        self.store.save(&e.path, idx.clone())?;
        if let Some(sc) = sc {
            let mut s = (*sc).clone();
            if positional {
                s.renumber_after_removal(&present);
            } else {
                for id in &present {
                    s.remove(*id);
                }
            }
            self.store.save_sidecar(&e.path, s)?;
        }
        Ok(removed)
    }

    fn drop_field(&mut self, name: &str, body: &Value, out: &mut QueryOutcome) -> Result<()> {
        let e = self.entry(name)?;
        let field = body
            .get("field")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Query("Falta «field», el campo que borrar.".into()))?;
        let Some(sc) = self.store.sidecar(&e.path)? else {
            out.push_affected(0);
            return Ok(());
        };
        let mut s = (*sc).clone();
        let mut n = 0u64;
        for m in s.rows.values_mut() {
            if crate::sidecar::take_key(m, field).is_some() {
                n += 1;
            }
        }
        s.keys.retain(|k| k != field);
        self.store.save_sidecar(&e.path, s)?;
        out.push_affected(n);
        Ok(())
    }

    fn train(&mut self, name: &str, body: &Value, out: &mut QueryOutcome) -> Result<()> {
        let e = self.entry(name)?;
        let mut idx = self.editable(&e)?;
        let data = vectors_of(&idx, body)?.ok_or_else(|| {
            Error::Query("Falta «vectors», los vectores de ejemplo con que entrenar.".into())
        })?;
        if idx.is_trained() {
            out.info(format!(
                "«{}» ya está entrenado: Faiss no lo entrena de nuevo.",
                e.name
            ));
            return Ok(());
        }
        engine::train(&mut idx, &data, 1234)?;
        self.store.save(&e.path, idx)?;
        Ok(())
    }

    fn create(&mut self, name: &str, body: &Value, out: &mut QueryOutcome) -> Result<()> {
        if self.store.exists(name) {
            if bool_of(body, "if_not_exists")? {
                return Ok(());
            }
            return Err(Error::Query(format!("Ya existe el índice «{name}».")));
        }
        let path = self.store.new_path(name)?;
        let idx = new_index(body)?;
        if describe::needs_training(&idx) {
            out.info(format!(
                "«{name}» necesita entrenarse antes de recibir vectores: train {} {{\"vectors\": […]}}.",
                crate::console::quote(name)
            ));
        }
        self.store.save(&path, idx)?;
        Ok(())
    }

    fn set(&mut self, name: &str, body: &Value, _out: &mut QueryOutcome) -> Result<()> {
        let e = self.entry(name)?;
        let mut idx = self.editable(&e)?;
        let nprobe = usize_of(body, &["nprobe"], None)?;
        let ef_search = usize_of(body, &["efSearch", "ef_search"], None)?;
        let ef_construction = usize_of(body, &["efConstruction", "ef_construction"], None)?;
        if nprobe.is_none() && ef_search.is_none() && ef_construction.is_none() {
            return Err(Error::Query(
                "set cambia «nprobe» (IVF), «efSearch» y «efConstruction» (HNSW): falta alguno."
                    .into(),
            ));
        }
        apply_settings(&mut idx, nprobe, ef_search, ef_construction, &e.name)?;
        self.store.save(&e.path, idx)?;
        Ok(())
    }

    fn rename(&mut self, name: &str, body: &Value) -> Result<()> {
        let e = self.entry(name)?;
        let to = body
            .get("to")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Query("Falta «to», el nombre nuevo del índice.".into()))?;
        if self.store.single.is_some() {
            return Err(Error::Query(
                "Esta conexión es un solo índice: para renombrarlo, conectá su carpeta.".into(),
            ));
        }
        if self.store.exists(to) {
            return Err(Error::Query(format!("Ya existe el índice «{to}».")));
        }
        let ext = e
            .path
            .extension()
            .map(|x| x.to_string_lossy().into_owned())
            .unwrap_or_else(|| "faiss".into());
        crate::store::check_name(to)?;
        let new_path = self.store.root.join(format!("{to}.{ext}"));
        let sidecars = crate::sidecar::candidates(&e.path);
        std::fs::rename(&e.path, &new_path).map_err(crate::format::io::write_err)?;
        for (old, _) in sidecars {
            if old.is_file() {
                let new = crate::sidecar::candidates(&new_path)
                    .into_iter()
                    .find(|(p, _)| p.extension() == old.extension())
                    .map(|(p, _)| p);
                if let Some(new) = new {
                    std::fs::rename(&old, &new).map_err(crate::format::io::write_err)?;
                }
            }
        }
        self.store.forget(&e.path);
        Ok(())
    }

    fn drop_index(&mut self, name: &str, body: &Value) -> Result<()> {
        let e = match self.entry(name) {
            Ok(e) => e,
            Err(_) if bool_of(body, "if_exists")? => return Ok(()),
            Err(err) => return Err(err),
        };
        if self.store.single.is_some() {
            return Err(Error::Query(
                "Esta conexión es un solo índice: para borrarlo, conectá su carpeta.".into(),
            ));
        }
        std::fs::remove_file(&e.path).map_err(crate::format::io::write_err)?;
        for (p, _) in crate::sidecar::candidates(&e.path) {
            if p.is_file() {
                let _ = std::fs::remove_file(&p);
            }
        }
        self.store.forget(&e.path);
        Ok(())
    }
}

/// `set`: the search and build settings Faiss stores in the file.
pub fn apply_settings(
    idx: &mut Index,
    nprobe: Option<usize>,
    ef_search: Option<usize>,
    ef_construction: Option<usize>,
    name: &str,
) -> Result<()> {
    let inner = match idx {
        Index::IdMap { inner, .. } | Index::BinIdMap { inner, .. } => inner.as_mut(),
        other => other,
    };
    if let Some(n) = nprobe {
        match inner {
            Index::Ivf { nprobe, .. } | Index::BinIvf { nprobe, .. } => *nprobe = n.max(1) as u64,
            _ => {
                return Err(Error::Query(format!(
                    "«nprobe» es de los índices IVF, y «{name}» no lo es."
                )))
            }
        }
    }
    if ef_search.is_some() || ef_construction.is_some() {
        match inner {
            Index::Hnsw { graph, .. } | Index::BinHnsw { graph, .. } => {
                if let Some(v) = ef_search {
                    graph.ef_search = v.max(1) as i32;
                }
                if let Some(v) = ef_construction {
                    graph.ef_construction = v.max(1) as i32;
                }
            }
            _ => {
                return Err(Error::Query(format!(
                    "«efSearch» y «efConstruction» son de los índices HNSW, y «{name}» no lo es."
                )))
            }
        }
    }
    Ok(())
}

/// A new index from `create`'s body.
pub fn new_index(body: &Value) -> Result<Index> {
    let f = body
        .get("factory")
        .and_then(Value::as_str)
        .unwrap_or("Flat");
    let d = body
        .get("d")
        .and_then(Value::as_i64)
        .ok_or_else(|| Error::Query("Falta «d», las dimensiones de los vectores.".into()))?;
    let metric = match body.get("metric").and_then(Value::as_str) {
        None => Metric::L2,
        Some(m) => Metric::from_short(m).ok_or_else(|| {
            Error::Query(format!(
                "Faiss no tiene la distancia «{m}»: tiene l2, ip, l1, linf, lp, canberra, braycurtis, jensenshannon, jaccard y naneuclidean.\nPara el coseno, usá ip con vectores normalizados."
            ))
        })?,
    };
    let mut idx = factory::create(f, d.clamp(i32::MIN as i64, i32::MAX as i64) as i32, metric)?;
    if let Some(arg) = body.get("metric_arg").and_then(Value::as_f64) {
        set_metric_arg(&mut idx, arg as f32);
    }
    let ef_search = usize_of(body, &["efSearch", "ef_search"], None)?;
    let ef_construction = usize_of(body, &["efConstruction", "ef_construction"], None)?;
    let nprobe = usize_of(body, &["nprobe"], None)?;
    let name = String::new();
    let ignore_missing = |r: Result<()>| match r {
        Err(Error::Query(_)) => Ok(()),
        other => other,
    };
    if nprobe.is_some() {
        ignore_missing(apply_settings(&mut idx, nprobe, None, None, &name))?;
    }
    if ef_search.is_some() || ef_construction.is_some() {
        ignore_missing(apply_settings(
            &mut idx,
            None,
            ef_search,
            ef_construction,
            &name,
        ))?;
    }
    if matches!(body.get("by_residual"), Some(Value::Bool(false))) {
        let inner = match &mut idx {
            Index::IdMap { inner, .. } => inner.as_mut(),
            other => other,
        };
        if let Index::Ivf { codec, .. } = inner {
            match codec {
                IvfCodec::Pq { by_residual, .. } | IvfCodec::Sq { by_residual, .. } => {
                    *by_residual = false
                }
                IvfCodec::Flat => {}
            }
        }
    }
    Ok(idx)
}

fn set_metric_arg(idx: &mut Index, arg: f32) {
    match idx {
        Index::Flat { h, .. } => h.metric_arg = arg,
        Index::IdMap { h, inner, .. } => {
            h.metric_arg = arg;
            set_metric_arg(inner, arg);
        }
        Index::Hnsw { h, storage, .. } => {
            h.metric_arg = arg;
            if let Some(s) = storage {
                set_metric_arg(s, arg);
            }
        }
        _ => {}
    }
}

/// Replace vectors: in place where the index keeps them in an array, or
/// out and in again for an IVF (the vector may belong to another list).
pub fn update_vectors(idx: &mut Index, ids: &[i64], qs: &[Data], rng: &mut Rng) -> Result<()> {
    match idx.core() {
        Index::Hnsw { .. } | Index::BinHnsw { .. } => {
            return Err(Error::Unsupported(NO_UPDATE_HNSW.into()))
        }
        Index::Ivf { .. } | Index::BinIvf { .. } => {
            if let Some(why) = engine::remove_refusal(idx) {
                return Err(Error::Unsupported(why.into()));
            }
            let set: HashSet<i64> = ids.iter().copied().collect();
            engine::remove(idx, &set)?;
            let mut data = Data::empty_like(idx);
            for q in qs {
                match (&mut data, q) {
                    (Data::F32(a), Data::F32(b)) => a.extend_from_slice(b),
                    (Data::Bits(a), Data::Bits(b)) => a.extend_from_slice(b),
                    _ => {}
                }
            }
            engine::add(idx, &data, Some(ids), rng)?;
            return Ok(());
        }
        _ => {}
    }
    for (id, q) in ids.iter().zip(qs) {
        if !engine::replace_at(idx, *id, q)? {
            return Err(Error::Query(format!("No existe el id {id} en el índice.")));
        }
    }
    Ok(())
}

pub const NO_UPDATE_HNSW: &str = "Faiss no cambia un vector de un índice HNSW: su grafo lo enlaza por ese vector, y tampoco lo borra.\nLos campos sí se cambian; el vector, creando el índice de nuevo.";
