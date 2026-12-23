//! Bulk transfer (see `dbine_driver::transfer`) and the notebook's write
//! cell (`dbine_driver::write`) for Milvus.
//!
//! - **Reading** pages through the collection by its primary key, as
//!   Milvus's own query iterator does: each page is `pk > <last>` with
//!   [`PAGE`] entities (Milvus returns a page in primary key order; from
//!   3.0 the request also says `orderByFields`). Without asked-for columns,
//!   a first pass over the dynamic field (`$meta`) gathers its keys, so the
//!   read hands over every field and key (a key that shows up only during
//!   the copy fails the read: the collection changed meanwhile). Columns:
//!   the fields (a function's output, such as BM25's sparse vector, can't
//!   be read and is left out), then the dynamic keys (`$meta.<key>` for one
//!   named like a field). Cells keep their types; vectors are their JSON
//!   array text (binary vectors one 0 or 1 per dimension), sparse vectors
//!   Milvus's dict. `ReadSpec::filter` is a Milvus boolean expression. The
//!   collection has to be loaded.
//! - **Loading** inserts [`LOAD_ROWS`] entities or [`LOAD_BYTES`] per
//!   request: each column goes to its field (encoded as the field takes
//!   it), or to the dynamic field when there's none. An `autoID` key is left
//!   for Milvus to make unless the load keeps identities. Milvus has no
//!   transactions: what was loaded before a failure stays.
//! - **Writing by mode** goes by the primary key, the only key Milvus has:
//!   Insert checks none of the batch's keys exists first (an insert would
//!   add a second entity with the same key), Update changes the given
//!   fields of the entities that exist (`upsert` with `partialUpdate`),
//!   Upsert does that and inserts the rest, Replace deletes every entity
//!   and loads.

use crate::collection::{dynamic_column, observed_type, Collection, Field};
use crate::values::{self, cell_to_milvus};
use crate::MilvusSession;
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, Cell, LoadSpec, Progress, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{Error, Result, WriteMode, WriteResult, WriteSpec};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The property that lets an autoID collection take the keys it's given.
pub const ALLOW_GIVEN_KEYS: &str = "allow_insert_auto_id";

/// Whether writing `columns` into `c` gives keys its autoID primary key
/// would refuse (it lacks [`ALLOW_GIVEN_KEYS`]).
pub fn needs_given_keys(c: &Collection, columns: &[String]) -> bool {
    let Some(pk) = c.pk() else { return false };
    (pk.auto_id || c.auto_id)
        && columns.contains(&pk.name)
        && c.property(ALLOW_GIVEN_KEYS) != Some("true")
}

/// Entities per read page.
pub const PAGE: u64 = 512;
/// Entities per page of the dynamic keys' pass.
pub const KEY_PAGE: u64 = 2_000;
/// Entities per insert…
pub const LOAD_ROWS: usize = 512;
/// …and bytes of request body (Milvus takes 64 MB by default).
pub const LOAD_BYTES: usize = 8 * 1024 * 1024;

/// What a column of the transfer is.
#[derive(Debug, Clone, PartialEq)]
pub enum Col {
    Field(Field),
    /// A key of the dynamic field.
    Key(String),
}

/// The read's columns: the asked ones, or every readable field and the
/// dynamic keys.
pub fn layout(c: &Collection, keys: &[String], asked: Option<&[String]>) -> Vec<(String, Col)> {
    match asked {
        Some(names) => names.iter().map(|n| (n.clone(), col_of(c, n))).collect(),
        None => c
            .fields
            .iter()
            .filter(|f| !f.function_output)
            .map(|f| (f.name.clone(), Col::Field(f.clone())))
            .chain(
                keys.iter()
                    .map(|k| (dynamic_column(c, k), Col::Key(k.clone()))),
            )
            .collect(),
    }
}

/// What column `name` is: a field, or a dynamic key (`$meta.<key>`).
pub fn col_of(c: &Collection, name: &str) -> Col {
    if let Some(key) = name.strip_prefix("$meta.") {
        return Col::Key(key.to_string());
    }
    match c.field(name) {
        Some(f) => Col::Field(f.clone()),
        None => Col::Key(name.to_string()),
    }
}

/// An entity as a row of `layout`'s columns.
pub fn row_of(e: &J, layout: &[(String, Col)]) -> Vec<Cell> {
    layout
        .iter()
        .map(|(_, c)| match c {
            Col::Field(f) => values::transfer_cell(e.get(&f.name), Some(f)),
            Col::Key(k) => values::transfer_cell(e.get(k), None),
        })
        .collect()
}

/// The read's columns with their types.
pub fn transfer_columns(
    layout: &[(String, Col)],
    types: &[(String, &'static str)],
) -> Vec<TransferColumn> {
    layout
        .iter()
        .map(|(name, c)| match c {
            Col::Field(f) => TransferColumn {
                name: name.clone(),
                type_name: f.type_text(),
                nullable: !f.primary,
            },
            Col::Key(k) => TransferColumn {
                name: name.clone(),
                type_name: types
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, t)| t.to_string())
                    .unwrap_or_default(),
                nullable: true,
            },
        })
        .collect()
}

/// The fields to ask for: the layout's, and `$meta` for its dynamic keys.
fn output_fields(layout: &[(String, Col)], pk: &str) -> Vec<J> {
    let mut out: Vec<J> = vec![J::Str(pk.into())];
    let mut meta = false;
    for (_, c) in layout {
        match c {
            Col::Field(f) if f.name != pk => out.push(J::Str(f.name.clone())),
            Col::Field(_) => {}
            Col::Key(_) => meta = true,
        }
    }
    if meta {
        out.push(J::Str("$meta".into()));
    }
    out
}

/// A dynamic value from a cell (`None`: left out).
pub fn dynamic_json(c: &Cell) -> Option<J> {
    Some(match c {
        Cell::Null => return None,
        Cell::Json(s) => J::parse(s).unwrap_or_else(|_| J::Str(s.clone())),
        Cell::Bool(b) => J::Bool(*b),
        Cell::Int(i) => J::Num((*i).into()),
        Cell::UInt(u) => J::Num((*u).into()),
        Cell::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Num),
        Cell::Decimal(s) => {
            serde_json::from_str::<serde_json::Number>(s).map_or_else(|_| J::Str(s.clone()), J::Num)
        }
        other => match other.to_json() {
            serde_json::Value::String(s) => J::Str(s),
            v => J::from_cell(&v),
        },
    })
}

/// A row as an entity of the target's `cols`. Columns that aren't written
/// (`None`) are skipped.
pub fn entity_of(row: &[Cell], cols: &[Option<Col>]) -> Result<Obj> {
    let mut e = Obj::new();
    for (c, col) in row.iter().zip(cols) {
        match col {
            None => {}
            Some(Col::Field(f)) => {
                if let Some(v) = cell_to_milvus(c, f)? {
                    e.push((f.name.clone(), v));
                }
            }
            Some(Col::Key(k)) => {
                if let Some(v) = dynamic_json(c) {
                    e.push((k.clone(), v));
                }
            }
        }
    }
    Ok(e)
}

/// The primary key's literal in a filter.
pub fn pk_literal(pk: &Field, v: &J) -> String {
    match (pk.ty.as_str(), v) {
        ("VarChar", J::Str(s)) => J::Str(s.clone()).compact(),
        ("VarChar", other) => J::Str(other.text()).compact(),
        (_, other) => other.text(),
    }
}

fn and(a: Option<&str>, b: Option<String>) -> String {
    match (a.map(str::trim).filter(|a| !a.is_empty()), b) {
        (Some(a), Some(b)) => format!("({a}) and {b}"),
        (Some(a), None) => a.to_string(),
        (None, Some(b)) => b,
        (None, None) => String::new(),
    }
}

/// What a failing write already wrote, for its message.
fn written(out: &WriteResult) -> String {
    let n = out.inserted + out.updated;
    if n == 0 && out.deleted == 0 {
        String::new()
    } else if out.deleted > 0 {
        format!(
            " (Milvus no tiene transacciones: ya se escribieron {n} entidades y se borraron {})",
            out.deleted
        )
    } else {
        format!(" (Milvus no tiene transacciones: ya se escribieron {n} entidades)")
    }
}

fn with_written(e: Error, out: &WriteResult) -> Error {
    let w = written(out);
    if w.is_empty() {
        e
    } else {
        Error::Query(format!("{e}{w}"))
    }
}

fn no_key(c: &Collection) -> Error {
    Error::Query(format!("la colección «{}» no tiene clave primaria", c.name))
}

impl MilvusSession {
    fn refuse_writes(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir entidades.".into(),
            ));
        }
        Ok(())
    }

    /// Every page of the collection's entities (those `filter` keeps),
    /// in primary key order, handed to `each`.
    pub(crate) async fn scan(
        &self,
        c: &Collection,
        filter: Option<&str>,
        output: &[J],
        page: u64,
        mut each: impl FnMut(&[J]) -> Result<()>,
    ) -> Result<()> {
        let pk = c.pk().ok_or_else(|| no_key(c))?;
        let id = crate::browse::identifier(&pk.name);
        let mut last: Option<String> = None;
        loop {
            let mut body: Obj = vec![
                ("collectionName".into(), J::Str(c.name.clone())),
                (
                    "filter".into(),
                    J::Str(and(filter, last.as_ref().map(|l| format!("{id} > {l}")))),
                ),
                ("outputFields".into(), J::Arr(output.to_vec())),
                ("limit".into(), J::Num(page.into())),
                ("consistencyLevel".into(), J::Str("Strong".into())),
            ];
            if self.major.is_some_and(|m| m >= 3) {
                body.push((
                    "orderByFields".into(),
                    J::Arr(vec![J::Str(format!("{}:asc", pk.name))]),
                ));
            }
            let data = self
                .data("entities/query", &J::Obj(body))
                .await
                .map_err(|e| crate::explain_not_loaded(e, Some(&c.name), self.read_only))?;
            let rows = data.as_arr().unwrap_or_default();
            each(rows)?;
            if (rows.len() as u64) < page {
                return Ok(());
            }
            // The page's largest key (they come in key order).
            let max = rows
                .iter()
                .filter_map(|r| r.get(&pk.name))
                .max_by(|a, b| match (a, b) {
                    (J::Num(x), J::Num(y)) => x
                        .as_i64()
                        .cmp(&y.as_i64())
                        .then(x.as_u64().cmp(&y.as_u64())),
                    _ => a.text().cmp(&b.text()),
                })
                .cloned();
            match max {
                Some(m) => last = Some(pk_literal(pk, &m)),
                None => return Ok(()),
            }
        }
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let c = self.describe(&spec.table.name).await?;
        let filter = crate::delta::read_filter(spec.filter.as_deref())?;
        let (expr, buckets) = (filter.expr.as_deref(), filter.buckets.as_ref());
        let pk = c.pk().ok_or_else(|| no_key(&c))?.name.clone();
        let asked = spec.columns.as_deref();
        let mut keys: Vec<String> = Vec::new();
        let mut types: Vec<(String, &'static str)> = Vec::new();
        if asked.is_none() && c.dynamic {
            self.scan(&c, expr, &[J::Str("$meta".into())], KEY_PAGE, |rows| {
                for r in rows
                    .iter()
                    .filter(|r| buckets.is_none_or(|b| b.holds(r, &pk)))
                {
                    for (k, v) in r.as_obj().map(Vec::as_slice).unwrap_or_default() {
                        if c.field(k).is_some() {
                            continue;
                        }
                        if !keys.contains(k) {
                            keys.push(k.clone());
                        }
                        if !types.iter().any(|(n, _)| n == k) && !matches!(v, J::Null) {
                            types.push((k.clone(), observed_type(v)));
                        }
                    }
                }
                Ok(())
            })
            .await?;
        }
        let cols = layout(&c, &keys, asked);
        let tcols = transfer_columns(&cols, &types);
        sink.lock()
            .map_err(|_| Error::State("destino de lotes".into()))?
            .begin(&tcols)?;
        let output = output_fields(&cols, &pk);
        let mut builder = BatchBuilder::new();
        self.scan(&c, expr, &output, PAGE, |rows| {
            let mut s = sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?;
            for r in rows.iter().filter(|r| buckets.is_none_or(|b| b.holds(r, &pk))) {
                if asked.is_none() && c.dynamic {
                    if let Some(k) = r
                        .as_obj()
                        .and_then(|o| o.iter().map(|(k, _)| k).find(|k| c.field(k).is_none() && !keys.contains(k)))
                    {
                        return Err(Error::Query(format!(
                            "la entidad {} tiene la clave «{k}», que apareció mientras se copiaba (la colección cambió durante la copia); volvé a copiarla",
                            r.get(&pk).map(J::text).unwrap_or_default()
                        )));
                    }
                }
                builder.push(row_of(r, &cols), &mut *s)?;
            }
            Ok(())
        })
        .await?;
        builder.flush(
            &mut *sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?,
        )?;
        Ok(builder.rows)
    }

    /// Where each of `names` goes in collection `c` (`None`: not written).
    pub(crate) fn load_columns(
        &self,
        c: &Collection,
        names: &[String],
        keep_identity: bool,
    ) -> Result<Vec<Option<Col>>> {
        names
            .iter()
            .map(|n| match col_of(c, n) {
                Col::Field(f) if f.function_output => Ok(None),
                Col::Field(f) if f.primary && (f.auto_id || c.auto_id) && !keep_identity => {
                    Ok(None)
                }
                Col::Key(k) if !c.dynamic => Err(Error::Query(format!(
                    "la colección «{}» no tiene el campo «{k}» (ni campo dinámico para guardarlo)",
                    c.name
                ))),
                col => Ok(Some(col)),
            })
            .collect()
    }

    /// Inserts `entities`.
    pub(crate) async fn insert(&self, collection: &str, entities: Vec<J>) -> Result<()> {
        if entities.is_empty() {
            return Ok(());
        }
        let body = J::Obj(vec![
            ("collectionName".into(), J::Str(collection.into())),
            ("data".into(), J::Arr(entities)),
        ]);
        self.post("entities/insert", &body).await?;
        Ok(())
    }

    /// Upserts `entities` (`partial`: only the fields they carry).
    pub(crate) async fn upsert(
        &self,
        collection: &str,
        entities: Vec<J>,
        partial: bool,
    ) -> Result<()> {
        if entities.is_empty() {
            return Ok(());
        }
        let mut body: Obj = vec![("collectionName".into(), J::Str(collection.into()))];
        if partial {
            body.push(("partialUpdate".into(), J::Bool(true)));
        }
        body.push(("data".into(), J::Arr(entities)));
        self.post("entities/upsert", &J::Obj(body)).await?;
        Ok(())
    }

    pub(crate) async fn transfer_load(
        &self,
        spec: &LoadSpec,
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<u64> {
        self.refuse_writes()?;
        let names: Vec<String> = if spec.columns.is_empty() {
            columns.iter().map(|c| c.name.clone()).collect()
        } else {
            spec.columns.clone()
        };
        let c = self.describe(&spec.table.name).await?;
        let cols = self.load_columns(&c, &names, spec.keep_identity)?;
        // The source's keys into an autoID collection: allowed for the load,
        // then as it was.
        let given = spec.keep_identity && needs_given_keys(&c, &names);
        if given {
            self.given_keys(&c.name, true).await?;
        }
        let loaded = async {
            let mut loaded = 0u64;
            while let Some(batch) = source.next().await {
                loaded = self
                    .load_batch(&c.name, &cols, batch, loaded, progress)
                    .await?;
            }
            Ok(loaded)
        }
        .await;
        if given {
            let _ = self.given_keys(&c.name, false).await;
        }
        loaded
    }

    /// Turns `allow_insert_auto_id` on (or drops it) in `collection`.
    async fn given_keys(&self, collection: &str, on: bool) -> Result<()> {
        let mut body: Obj = vec![("collectionName".into(), J::Str(collection.into()))];
        let endpoint = if on {
            body.push((
                "properties".into(),
                J::Obj(vec![(ALLOW_GIVEN_KEYS.into(), J::Str("true".into()))]),
            ));
            "collections/alter_properties"
        } else {
            body.push((
                "propertyKeys".into(),
                J::Arr(vec![J::Str(ALLOW_GIVEN_KEYS.into())]),
            ));
            "collections/drop_properties"
        };
        self.post(endpoint, &J::Obj(body)).await?;
        self.forget_specs();
        Ok(())
    }

    /// Inserts one batch in requests of [`LOAD_ROWS`] / [`LOAD_BYTES`]; the
    /// rows loaded so far.
    async fn load_batch(
        &self,
        collection: &str,
        cols: &[Option<Col>],
        batch: RowBatch,
        mut loaded: u64,
        progress: Progress<'_>,
    ) -> Result<u64> {
        let (mut entities, mut bytes) = (Vec::new(), 0usize);
        for row in batch.rows {
            let e = entity_of(&row, cols).map_err(|e| {
                Error::Query(format!("Fila {}: {e}", loaded + entities.len() as u64 + 1))
            })?;
            let e = J::Obj(e);
            bytes += e.compact().len();
            entities.push(e);
            if entities.len() >= LOAD_ROWS || bytes >= LOAD_BYTES {
                let n = entities.len() as u64;
                self.insert(collection, std::mem::take(&mut entities))
                    .await?;
                bytes = 0;
                loaded += n;
                progress(loaded);
            }
        }
        if !entities.is_empty() {
            let n = entities.len() as u64;
            self.insert(collection, entities).await?;
            loaded += n;
            progress(loaded);
        }
        Ok(loaded)
    }

    /// Which of `keys` the collection has (as `pk_literal`s).
    pub(crate) async fn existing(&self, c: &Collection, keys: &[J]) -> Result<Vec<String>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let pk = c.pk().ok_or_else(|| no_key(c))?;
        let list: Vec<String> = keys.iter().map(|k| pk_literal(pk, k)).collect();
        let body = J::Obj(vec![
            ("collectionName".into(), J::Str(c.name.clone())),
            (
                "filter".into(),
                J::Str(format!(
                    "{} in [{}]",
                    crate::browse::identifier(&pk.name),
                    list.join(", ")
                )),
            ),
            ("outputFields".into(), J::Arr(vec![J::Str(pk.name.clone())])),
            ("limit".into(), J::Num((keys.len() as u64).into())),
            ("consistencyLevel".into(), J::Str("Strong".into())),
        ]);
        let data = self
            .data("entities/query", &body)
            .await
            .map_err(|e| crate::explain_not_loaded(e, Some(&c.name), self.read_only))?;
        Ok(data
            .as_arr()
            .unwrap_or_default()
            .iter()
            .filter_map(|r| r.get(&pk.name).map(|v| pk_literal(pk, v)))
            .collect())
    }

    /// The collection's entities, counted.
    pub(crate) async fn count(&self, c: &Collection) -> Result<u64> {
        let body = J::Obj(vec![
            ("collectionName".into(), J::Str(c.name.clone())),
            ("filter".into(), J::Str(String::new())),
            (
                "outputFields".into(),
                J::Arr(vec![J::Str("count(*)".into())]),
            ),
            ("consistencyLevel".into(), J::Str("Strong".into())),
        ]);
        let data = self
            .data("entities/query", &body)
            .await
            .map_err(|e| crate::explain_not_loaded(e, Some(&c.name), self.read_only))?;
        Ok(data
            .as_arr()
            .and_then(|a| a.first())
            .and_then(|r| r.get("count(*)"))
            .and_then(J::as_u64)
            .unwrap_or(0))
    }

    /// Deletes the entities with these keys (`pk_literal`s).
    pub(crate) async fn delete_keys(&self, c: &Collection, keys: &[String]) -> Result<()> {
        let pk = c.pk().ok_or_else(|| no_key(c))?;
        for chunk in keys.chunks(crate::edit::DELETE_BATCH) {
            let body = J::Obj(vec![
                ("collectionName".into(), J::Str(c.name.clone())),
                (
                    "filter".into(),
                    J::Str(format!(
                        "{} in [{}]",
                        crate::browse::identifier(&pk.name),
                        chunk.join(", ")
                    )),
                ),
            ]);
            self.post("entities/delete", &body).await?;
        }
        Ok(())
    }

    pub(crate) async fn transfer_write(
        &self,
        spec: &WriteSpec,
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<WriteResult> {
        self.refuse_writes()?;
        spec.check()?;
        let _ = columns;
        let c = self.describe(&spec.table.name).await?;
        let pk = c.pk().ok_or_else(|| no_key(&c))?.clone();
        if spec.mode.needs_key() && !(spec.key.len() == 1 && spec.key[0] == pk.name) {
            return Err(Error::Unsupported(format!(
                "Milvus actualiza entidades por su clave primaria: la clave tiene que ser «{}»",
                pk.name
            )));
        }
        let Some(at) = spec.columns.iter().position(|n| *n == pk.name) else {
            if spec.mode == WriteMode::Insert || spec.mode == WriteMode::Replace {
                // Milvus makes the keys (autoID): plain inserts.
                return self.write_plain(&c, spec, source, progress).await;
            }
            return Err(Error::Query(format!(
                "para escribir por clave hace falta la columna «{}»",
                pk.name
            )));
        };
        let given = needs_given_keys(&c, &spec.columns);
        if given {
            self.given_keys(&c.name, true).await?;
        }
        let written = self.write_by_key(&c, &pk, at, spec, source, progress).await;
        if given {
            let _ = self.given_keys(&c.name, false).await;
        }
        let mut out = written?;
        if given {
            out.notes.push(format!(
                "«{}» genera sus claves (autoID): para escribir las dadas, DBine activó allow_insert_auto_id mientras escribía y lo volvió a dejar como estaba.",
                c.name
            ));
        }
        Ok(out)
    }

    /// The write by key of [`Self::transfer_write`].
    #[allow(clippy::too_many_arguments)]
    async fn write_by_key(
        &self,
        c: &Collection,
        pk: &Field,
        at: usize,
        spec: &WriteSpec,
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<WriteResult> {
        let cols = self.load_columns(c, &spec.columns, true)?;
        let mut out = WriteResult::default();
        if spec.mode == WriteMode::Replace {
            out.deleted = self.delete_all(c).await?;
        }
        let mut done = 0u64;
        while let Some(batch) = source.next().await {
            let mut rows = Vec::with_capacity(batch.rows.len());
            for (i, row) in batch.rows.iter().enumerate() {
                let e = entity_of(row, &cols)
                    .map_err(|e| Error::Query(format!("Fila {}: {e}", done + i as u64 + 1)))?;
                let key = row
                    .get(at)
                    .and_then(|k| cell_to_milvus(k, pk).ok().flatten())
                    .ok_or_else(|| {
                        Error::Query(format!(
                            "Fila {}: falta la clave «{}»{}",
                            done + i as u64 + 1,
                            pk.name,
                            written(&out)
                        ))
                    })?;
                rows.push((key, e));
            }
            let keys: Vec<J> = rows.iter().map(|(k, _)| k.clone()).collect();
            let found = match spec.mode {
                WriteMode::Replace => Vec::new(),
                _ => self
                    .existing(c, &keys)
                    .await
                    .map_err(|e| with_written(e, &out))?,
            };
            let has = |k: &J| found.contains(&pk_literal(pk, k));
            match spec.mode {
                // The import's "insert only the new rows" isn't one of this
                // engine's modes: the app looks the keys up itself.
                WriteMode::InsertNew => {
                    return Err(Error::Unsupported(
                        "Milvus no escribe en modo «insertar solo las filas nuevas»".into(),
                    ));
                }
                WriteMode::Insert | WriteMode::Replace => {
                    if let Some((k, _)) = rows.iter().find(|(k, _)| has(k)) {
                        return Err(Error::Query(format!(
                            "la entidad {} ya existe: «Insertar» no cambia entidades que ya están (usá «Actualizar o insertar»){}",
                            k.text(),
                            written(&out)
                        )));
                    }
                    let n = rows.len() as u64;
                    self.insert(&c.name, rows.into_iter().map(|(_, e)| J::Obj(e)).collect())
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.inserted += n;
                }
                WriteMode::Update | WriteMode::Upsert => {
                    let (mut updates, mut inserts) = (Vec::new(), Vec::new());
                    for (k, e) in rows {
                        if has(&k) {
                            // A column given as null sets the field to null.
                            let mut e = e;
                            for (n, col) in spec.columns.iter().zip(&cols) {
                                let key = match col {
                                    Some(Col::Field(f)) => f.name.clone(),
                                    Some(Col::Key(k)) => k.clone(),
                                    None => continue,
                                };
                                let _ = n;
                                if !e.iter().any(|(x, _)| *x == key) {
                                    e.push((key, J::Null));
                                }
                            }
                            updates.push(J::Obj(e));
                        } else if spec.mode == WriteMode::Upsert {
                            inserts.push(J::Obj(e));
                        }
                    }
                    let (u, i) = (updates.len() as u64, inserts.len() as u64);
                    self.upsert(&c.name, updates, true)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.updated += u;
                    self.insert(&c.name, inserts)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.inserted += i;
                }
            }
            done += batch.rows.len() as u64;
            progress(done);
        }
        out.notes.push(
            "Milvus no tiene transacciones: las entidades se escribieron a medida que llegaban."
                .into(),
        );
        Ok(out)
    }

    /// Every entity of `c`, deleted; how many there were.
    async fn delete_all(&self, c: &Collection) -> Result<u64> {
        let n = self.count(c).await?;
        let pk = c.pk().ok_or_else(|| no_key(c))?;
        let id = crate::browse::identifier(&pk.name);
        let all = if pk.ty == "VarChar" {
            format!("{id} >= \"\"")
        } else {
            format!("{id} >= {}", i64::MIN)
        };
        self.post(
            "entities/delete",
            &J::Obj(vec![
                ("collectionName".into(), J::Str(c.name.clone())),
                ("filter".into(), J::Str(all)),
            ]),
        )
        .await?;
        Ok(n)
    }

    /// Insert or Replace without the key column: Milvus makes the keys.
    async fn write_plain(
        &self,
        c: &Collection,
        spec: &WriteSpec,
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<WriteResult> {
        let cols = self.load_columns(c, &spec.columns, false)?;
        let mut out = WriteResult::default();
        if spec.mode == WriteMode::Replace {
            out.deleted = self.delete_all(c).await?;
        }
        while let Some(batch) = source.next().await {
            out.inserted = self
                .load_batch(&c.name, &cols, batch, out.inserted, progress)
                .await
                .map_err(|e| with_written(e, &out))?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::tests::{j, probe};

    /// Given keys go into an autoID collection only with
    /// `allow_insert_auto_id`: a load that keeps them turns it on for the
    /// load, unless the collection already has it.
    #[test]
    fn given_keys_into_an_autoid_collection_need_the_property() {
        let mut c = probe();
        assert!(!needs_given_keys(&c, &["id".into(), "title".into()]));
        c.auto_id = true;
        assert!(needs_given_keys(&c, &["id".into(), "title".into()]));
        // Without the key column, Milvus makes the keys.
        assert!(!needs_given_keys(&c, &["title".into()]));
        c.properties.push((ALLOW_GIVEN_KEYS.into(), "true".into()));
        assert!(!needs_given_keys(&c, &["id".into()]));
    }

    #[test]
    fn the_read_takes_every_readable_field_then_the_dynamic_keys() {
        let c = probe();
        let cols = layout(&c, &["extra".into(), "title".into()], None);
        let names: Vec<&str> = cols.iter().map(|(n, _)| n.as_str()).collect();
        // `sp` is BM25's output in the probe: it can't be read.
        assert_eq!(
            names,
            [
                "id",
                "title",
                "cat",
                "price",
                "n",
                "meta",
                "tags",
                "emb",
                "half",
                "bf",
                "bin",
                "i8",
                "extra",
                "$meta.title"
            ]
        );
        let tc = transfer_columns(&cols, &[("extra".into(), "VarChar")]);
        assert_eq!(tc[0].type_name, "Int64");
        assert!(!tc[0].nullable && tc[1].nullable);
        assert_eq!(tc[12].type_name, "VarChar");
        let out = output_fields(&cols, "id");
        assert_eq!(out.first().map(J::text).as_deref(), Some("id"));
        assert_eq!(out.last().map(J::text).as_deref(), Some("$meta"));
        let row = row_of(
            &j(r#"{"id":1,"half":"ADgANAA8","extra":"x","title":"t","meta":"{\"a\":1}"}"#),
            &cols,
        );
        assert_eq!(row[0], Cell::Int(1));
        assert_eq!(row[1], Cell::Text("t".into()));
        assert_eq!(row[5], Cell::Json(r#"{"a":1}"#.into()));
        assert_eq!(row[8], Cell::Text("[0.5,0.25,1]".into()));
        assert_eq!(row[12], Cell::Text("x".into()));
        assert_eq!(row[2], Cell::Null);
    }

    #[test]
    fn rows_become_entities() {
        let c = probe();
        let cols: Vec<Option<Col>> = ["id", "bin", "meta", "$meta.k", "other"]
            .iter()
            .map(|n| Some(col_of(&c, n)))
            .collect();
        let e = entity_of(
            &[
                Cell::Int(5),
                Cell::Text("[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]".into()),
                Cell::Json(r#"{"a":[1]}"#.into()),
                Cell::Float(1.5),
                Cell::Null,
            ],
            &cols,
        )
        .unwrap();
        assert_eq!(
            J::Obj(e).compact(),
            r#"{"id":5,"bin":[128,0],"meta":{"a":[1]},"k":1.5}"#
        );
    }

    #[test]
    fn keys_in_filters() {
        let c = probe();
        let pk = c.pk().unwrap();
        assert_eq!(pk_literal(pk, &j("9007199254740993")), "9007199254740993");
        let mut v = pk.clone();
        v.ty = "VarChar".into();
        assert_eq!(pk_literal(&v, &J::Str("a\"b".into())), r#""a\"b""#);
        assert_eq!(pk_literal(&v, &j("12")), r#""12""#);
        assert_eq!(
            and(Some("x > 1"), Some("id > 5".into())),
            "(x > 1) and id > 5"
        );
        assert_eq!(and(None, Some("id > 5".into())), "id > 5");
        assert_eq!(and(Some(" "), None), "");
    }
}
