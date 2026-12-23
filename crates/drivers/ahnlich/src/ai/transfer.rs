//! Transfers, writes by mode, sync by rows and the store's schema for the
//! AI proxy. A row is an entry: `key`, the raw input the index model
//! embeds (text, or an image or audio clip as bytes), then the fields.
//!
//! - **Reading** pages `LISTSTOREENTRIES` with its cursor. The input comes
//!   back only from a store made with `STOREORIGINAL`: from one without it
//!   the proxy has kept only the embedding, so asking for `key` fails with
//!   that reason (the fields alone still read).
//! - **Loading** is `SET` of raw inputs, [`LOAD_ENTRIES`] per command, each
//!   embedded by the store's model (`modelpreprocessing`).
//! - **Writing by mode** goes by the input: Insert checks with `GETKEY` that
//!   none of the batch's is there; Update and Upsert merge the given fields
//!   into the entries `GETKEY` finds, delete them by input (`DELKEY`) and
//!   `SET` them whole (the proxy's own `UPSERT` goes by a condition, not by
//!   key, and isn't used); Replace is `CLEARSTORE` and the load. The delete
//!   comes first because `SET` doesn't replace an entry by its input: the
//!   model's vector of the same text changes with the batch it's embedded
//!   in, so a second `SET` can add a second entry. `GETKEY` and `DELKEY` go
//!   by the original input. Pairing found entries needs their inputs:
//!   a store without `STOREORIGINAL` only takes Replace and plain loads.
//! - **Sync by rows** buckets entries by the FNV-1a of their input's bytes
//!   (the same filter text as the DB's), sums each row's hash per bucket,
//!   and applies with `SET` and `DELKEY` by input: it needs
//!   `STOREORIGINAL`, like `DELKEY` itself.

use super::{adsl, AiSession};
use crate::delta::{fnv, read_filter, row_hash};
use crate::proto::ai::query as aq;
use crate::proto::ai::server::{AiStoreInfo, Entries, Entry};
use crate::proto::ai::PreprocessAction;
use crate::proto::db::query as q;
use crate::proto::db::server as s;
use crate::proto::keyval::{store_input::Value as Iv, AiStoreEntry, StoreInput, StoreValue};
use crate::proto::predicates::PredicateCondition;
use crate::rows;
use crate::transfer::{field_of, value_cell};
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, BucketSum, Buckets, Cell, DeltaDepth, DeltaResult,
    DeltaSpec, LoadSpec, Progress, ReadSpec, TransferColumn,
};
use dbine_driver::{
    kinds, ColumnDef, Error, IndexDef, KeyDef, ObjectRef, Result, TableSchema, WriteMode,
    WriteResult, WriteSpec,
};
use std::collections::{BTreeMap, HashMap};

/// Entries per page of a read.
pub const PAGE: u32 = 512;
/// Inputs per `SET`: each one runs through the model.
pub const LOAD_ENTRIES: usize = 128;

/// What a store without its inputs (made without `STOREORIGINAL`) can't do.
enum Without {
    /// Read each entry's key.
    ReadKeys,
    /// Say which entries are there already.
    Existing,
    /// Find an entry by its input (`GETKEY`).
    FindByInput,
    /// Compare and sync by rows.
    SyncRows,
}

/// Why a store without its inputs can't do something: one whole sentence
/// per case (the UI translates whole messages).
fn no_originals(store: &str, why: Without) -> Error {
    Error::Unsupported(match why {
        Without::ReadKeys => format!(
            "el almacén «{store}» del proxy de IA no guarda sus entradas originales (se creó sin STOREORIGINAL): el proxy tiene solo sus vectores, en la base de Ahnlich que tiene detrás, y la clave de cada entrada (el texto o la imagen que el modelo convirtió en vector) no se puede leer: leé solo sus campos, o sus vectores desde la base"
        ),
        Without::Existing => format!(
            "el almacén «{store}» del proxy de IA no guarda sus entradas originales (se creó sin STOREORIGINAL): el proxy tiene solo sus vectores, en la base de Ahnlich que tiene detrás, y no dice cuáles de las entradas ya están: «Insertar», «Actualizar» y «Actualizar o insertar» necesitan saberlo («Reemplazar» y la carga sí funcionan)"
        ),
        Without::FindByInput => format!(
            "el almacén «{store}» del proxy de IA no guarda sus entradas originales (se creó sin STOREORIGINAL): el proxy tiene solo sus vectores, en la base de Ahnlich que tiene detrás, y GETKEY no encuentra sus entradas por su texto o su imagen: «Insertar», «Actualizar» y «Actualizar o insertar» no pueden saber cuáles ya están («Reemplazar» y la carga sí funcionan)"
        ),
        Without::SyncRows => format!(
            "el almacén «{store}» del proxy de IA no guarda sus entradas originales (se creó sin STOREORIGINAL): el proxy tiene solo sus vectores, en la base de Ahnlich que tiene detrás, y sin ellas no se puede sincronizar por filas"
        ),
    })
}

/// An insert that found its entry there already, with what it wrote before
/// (one whole sentence per case).
fn exists(key: &StoreInput, written: u64) -> Error {
    let key = adsl::input(key);
    Error::Query(if written == 0 {
        format!(
            "la entrada {key} ya existe: «Insertar» no cambia las que ya están (usá «Actualizar o insertar»)"
        )
    } else {
        format!(
            "la entrada {key} ya existe: «Insertar» no cambia las que ya están (usá «Actualizar o insertar») (Ahnlich no tiene transacciones: ya se escribieron {written} entradas)"
        )
    })
}

/// An input as the bytes its identity is: a tag, then its text or bytes.
pub fn input_bytes(i: &StoreInput) -> Vec<u8> {
    match &i.value {
        Some(Iv::RawString(s)) => [b"t".as_slice(), s.as_bytes()].concat(),
        Some(Iv::Image(b)) => [b"i".as_slice(), b].concat(),
        Some(Iv::Audio(b)) => [b"a".as_slice(), b].concat(),
        None => Vec::new(),
    }
}

/// The bucket of an input.
pub fn bucket_of(i: &StoreInput, n: u64) -> i64 {
    (fnv(&input_bytes(i)) % n.max(1)) as i64
}

/// An input as a cell.
pub fn input_cell(i: Option<&StoreInput>) -> Cell {
    match i.and_then(|i| i.value.as_ref()) {
        None => Cell::Null,
        Some(Iv::RawString(s)) => Cell::Text(s.clone()),
        Some(Iv::Image(b) | Iv::Audio(b)) => Cell::Bytes(b.clone()),
    }
}

/// A cell as an input of a store whose model takes `key_type`.
pub fn cell_input(c: &Cell, key_type: &str) -> Option<StoreInput> {
    let v = match c {
        Cell::Null => return None,
        Cell::Bytes(b) if key_type == "audio" => Iv::Audio(b.clone()),
        Cell::Bytes(b) => Iv::Image(b.clone()),
        other => match field_of(other, false)?.value? {
            crate::proto::metadata::metadata_value::Value::RawString(s) => Iv::RawString(s),
            _ => return None,
        },
    };
    Some(StoreInput { value: Some(v) })
}

/// An entry as a row of `cols` (`key`, then fields by their value key).
fn row_of(e: &Entry, cols: &[(String, Option<String>)]) -> Vec<Cell> {
    cols.iter()
        .map(|(_, field)| match field {
            None => input_cell(e.key.as_ref()),
            Some(k) => value_cell(e.value.as_ref().and_then(|v| v.value.get(k))),
        })
        .collect()
}

/// The columns of a read: `(name, None)` is the key, `Some(k)` a field.
fn layout(fields: &[String], asked: Option<&[String]>) -> Vec<(String, Option<String>)> {
    let col = |n: &str| {
        (
            n.to_string(),
            (n != rows::KEY).then(|| rows::key_of(n).to_string()),
        )
    };
    match asked {
        Some(names) => names.iter().map(|n| col(n)).collect(),
        None => std::iter::once((rows::KEY.to_string(), None))
            .chain(fields.iter().map(|k| (rows::column_of(k), Some(k.clone()))))
            .collect(),
    }
}

/// A store as a table: `key` (the index model's input), its fields from a
/// sample, its predicate and algorithm indexes, and its models and whether
/// it keeps its inputs as options (the designer's).
pub fn table_schema(name: &str, schema: &str, info: &AiStoreInfo, sample: &[Entry]) -> TableSchema {
    let columns = super::store::columns(info, sample)
        .into_iter()
        .map(|c| ColumnDef {
            nullable: c.nullable,
            name: c.name,
            data_type: c.data_type,
            ..Default::default()
        })
        .collect();
    let mut predicates = info.predicate_indices.clone();
    predicates.sort();
    let indexes: Vec<IndexDef> = predicates
        .iter()
        .map(|k| IndexDef {
            name: rows::column_of(k),
            columns: vec![rows::column_of(k)],
            ..Default::default()
        })
        .collect();
    let mut options = BTreeMap::new();
    // The algorithm indexes are of the keys' vectors, not of a column.
    if let Some(db) = info
        .db_info
        .as_ref()
        .filter(|d| !d.non_linear_indices.is_empty())
    {
        options.insert(
            super::edit::ALGORITHM_INDEXES.to_string(),
            rows::indexes_text(db),
        );
    }
    options.insert(
        super::edit::QUERY_MODEL.to_string(),
        adsl::model_name(info.query_model).to_string(),
    );
    options.insert(
        super::edit::INDEX_MODEL.to_string(),
        adsl::model_name(info.index_model).to_string(),
    );
    // Empty stores say nothing: kept as the designer's default.
    let original = sample.is_empty() || sample.iter().any(|e| e.key.is_some());
    options.insert(
        super::edit::STORE_ORIGINAL.to_string(),
        original.to_string(),
    );
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: Some(schema.to_string()),
        name: name.to_string(),
        columns,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec![rows::KEY.into()],
        }),
        indexes,
        options,
        ..Default::default()
    }
}

/// The sink, locked.
fn lock(
    s: &BatchSinkRef,
) -> Result<std::sync::MutexGuard<'_, dyn dbine_driver::BatchSink + 'static>> {
    s.lock()
        .map_err(|_| Error::State("destino de lotes".into()))
}

impl AiSession {
    fn refuse_writes(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir entradas.".into(),
            ));
        }
        Ok(())
    }

    /// Every page of a store's entries, handed to `each`.
    async fn each_page(
        &self,
        table: &ObjectRef,
        condition: Option<&PredicateCondition>,
        mut each: impl FnMut(Vec<Entry>) -> Result<()>,
    ) -> Result<()> {
        let (store, schema) = crate::target(table);
        let mut cursor = None;
        loop {
            let page: Entries = self
                .client
                .call(
                    "ListStoreEntries",
                    q::ListStoreEntries {
                        store: store.to_string(),
                        cursor: cursor.take(),
                        limit: Some(PAGE),
                        condition: condition.cloned(),
                        schema: schema.map(str::to_string),
                    },
                )
                .await?;
            each(page.entries)?;
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => return Ok(()),
            }
        }
    }

    /// Every store of the tree's schemas, with its fields from a sample.
    pub(crate) async fn all_tables(&self) -> Result<Vec<TableSchema>> {
        let mut out = Vec::new();
        for schema in &self.schemas {
            for info in self.stores_of(schema).await? {
                let s = (schema != crate::dsl::PUBLIC).then_some(schema.as_str());
                let sample = self.sample(&info.name, s).await?;
                out.push(table_schema(&info.name, schema, &info, &sample));
            }
        }
        Ok(out)
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let (store, schema) = crate::target(&spec.table);
        let info = self.get_store(store, schema).await?;
        let key_type = adsl::input_type(info.index_model);
        let filter = read_filter(spec.filter.as_deref())?;
        let buckets = filter.buckets.as_ref();
        let keep = |e: &Entry| {
            buckets.is_none_or(|b| {
                e.key
                    .as_ref()
                    .is_some_and(|k| b.keep.binary_search(&bucket_of(k, b.n)).is_ok())
            })
        };
        let asked = spec.columns.as_deref();
        let mut fields: Vec<String> = info.predicate_indices.clone();
        let mut types: Vec<(String, &'static str)> = Vec::new();
        if asked.is_none() {
            self.each_page(&spec.table, filter.condition.as_ref(), |entries| {
                for (k, v) in entries
                    .iter()
                    .flat_map(|e| e.value.iter().flat_map(|v| v.value.iter()))
                {
                    if !fields.contains(k) {
                        fields.push(k.clone());
                    }
                    if !types.iter().any(|(n, _)| n == k) {
                        types.push((k.clone(), rows::value_type(v)));
                    }
                }
                Ok(())
            })
            .await?;
        }
        let cols = layout(&fields, asked);
        let wants_key = cols.iter().any(|(_, f)| f.is_none());
        let tcols: Vec<TransferColumn> = cols
            .iter()
            .map(|(name, f)| TransferColumn {
                name: name.clone(),
                type_name: match f {
                    None => key_type.to_string(),
                    Some(k) => types
                        .iter()
                        .find(|(n, _)| n == k)
                        .map_or("string", |(_, t)| t)
                        .to_string(),
                },
                nullable: f.is_some(),
            })
            .collect();
        lock(&sink)?.begin(&tcols)?;
        let mut builder = BatchBuilder::new();
        self.each_page(&spec.table, filter.condition.as_ref(), |entries| {
            let mut s = lock(&sink)?;
            for e in entries.iter().filter(|e| keep(e)) {
                if wants_key && e.key.is_none() {
                    return Err(no_originals(store, Without::ReadKeys));
                }
                builder.push(row_of(e, &cols), &mut *s)?;
            }
            Ok(())
        })
        .await?;
        builder.flush(&mut *lock(&sink)?)?;
        Ok(builder.rows)
    }

    /// The load's key column and its input's type.
    async fn load_setup(
        &self,
        table: &ObjectRef,
        names: &[String],
    ) -> Result<(usize, &'static str)> {
        let (store, schema) = crate::target(table);
        let info = self.get_store(store, schema).await?;
        let at = names.iter().position(|n| n == rows::KEY).ok_or_else(|| {
            Error::Query(
                "Falta la columna key: en el proxy de IA cada entrada es el texto o la imagen que su modelo convierte en vector.".into(),
            )
        })?;
        Ok((at, adsl::input_type(info.index_model)))
    }

    /// A batch's rows as entries.
    fn entries_of(
        rows_in: &[Vec<Cell>],
        names: &[String],
        key_at: usize,
        key_type: &str,
        before: u64,
    ) -> Result<Vec<AiStoreEntry>> {
        rows_in
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let at = before + i as u64 + 1;
                let key = row.get(key_at).and_then(|c| cell_input(c, key_type)).ok_or_else(|| {
                    Error::Query(format!(
                        "Fila {at}: falta la clave, el texto o la imagen que el modelo convierte en vector."
                    ))
                })?;
                let mut value = BTreeMap::new();
                for (j, (c, n)) in row.iter().zip(names).enumerate() {
                    if j == key_at || n == rows::SIMILARITY {
                        continue;
                    }
                    if let Some(v) = field_of(c, false) {
                        value.insert(rows::key_of(n).to_string(), v);
                    }
                }
                Ok(AiStoreEntry {
                    key: Some(key),
                    value: Some(StoreValue { value }),
                })
            })
            .collect()
    }

    /// Refuses when the store's entries come without their
    /// inputs (made without `STOREORIGINAL`): `GETKEY` and `DELKEY` find
    /// nothing there, and a write by input would add a second entry. An
    /// empty store has nothing to find.
    async fn needs_inputs(&self, table: &ObjectRef) -> Result<()> {
        let (store, schema) = crate::target(table);
        let page: Entries = self
            .client
            .call(
                "ListStoreEntries",
                q::ListStoreEntries {
                    store: store.to_string(),
                    limit: Some(1),
                    schema: schema.map(str::to_string),
                    ..Default::default()
                },
            )
            .await?;
        if page.entries.iter().any(|e| e.key.is_none()) {
            return Err(no_originals(store, Without::FindByInput));
        }
        Ok(())
    }

    /// `DELKEY` of `keys`; how many went.
    async fn del_keys(&self, table: &ObjectRef, keys: Vec<StoreInput>) -> Result<u64> {
        let (store, schema) = crate::target(table);
        let mut deleted = 0;
        for chunk in keys.chunks(crate::edit::DELETE_BATCH) {
            let del: s::Del = self
                .client
                .call(
                    "DelKey",
                    aq::Keys {
                        store: store.to_string(),
                        keys: chunk.to_vec(),
                        schema: schema.map(str::to_string),
                    },
                )
                .await?;
            deleted += del.deleted_count;
        }
        Ok(deleted)
    }

    /// `SET` of `entries`, [`LOAD_ENTRIES`] per command.
    async fn set_all(&self, table: &ObjectRef, entries: Vec<AiStoreEntry>) -> Result<()> {
        let (store, schema) = crate::target(table);
        for chunk in entries.chunks(LOAD_ENTRIES) {
            let _: s::Set = self
                .client
                .call(
                    "Set",
                    aq::Set {
                        store: store.to_string(),
                        inputs: chunk.to_vec(),
                        preprocess_action: PreprocessAction::ModelPreprocessing as i32,
                        schema: schema.map(str::to_string),
                    },
                )
                .await?;
        }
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
        let (key_at, key_type) = self.load_setup(&spec.table, &names).await?;
        let mut loaded = 0u64;
        while let Some(batch) = source.next().await {
            let entries = Self::entries_of(&batch.rows, &names, key_at, key_type, loaded)?;
            let n = entries.len() as u64;
            self.set_all(&spec.table, entries).await?;
            loaded += n;
            progress(loaded);
        }
        Ok(loaded)
    }

    /// The entries of `keys` the store has, by their inputs.
    async fn existing(
        &self,
        table: &ObjectRef,
        keys: Vec<StoreInput>,
    ) -> Result<HashMap<Vec<u8>, StoreValue>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let (store, schema) = crate::target(table);
        let got: Entries = self
            .client
            .call(
                "GetKey",
                aq::Keys {
                    store: store.to_string(),
                    keys,
                    schema: schema.map(str::to_string),
                },
            )
            .await?;
        got.entries
            .into_iter()
            .map(|e| match e.key {
                Some(k) => Ok((input_bytes(&k), e.value.unwrap_or_default())),
                None => Err(no_originals(store, Without::Existing)),
            })
            .collect()
    }

    pub(crate) async fn transfer_write(
        &self,
        spec: &WriteSpec,
        _columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<WriteResult> {
        self.refuse_writes()?;
        spec.check()?;
        let (key_at, key_type) = self.load_setup(&spec.table, &spec.columns).await?;
        if spec.mode.needs_key() && spec.key != [rows::KEY] {
            return Err(Error::Unsupported(
                "el proxy de IA escribe cada entrada por su clave, el texto o la imagen que su modelo convierte en vector: la clave tiene que ser la columna «key»".into(),
            ));
        }
        let given: Vec<String> = spec
            .columns
            .iter()
            .enumerate()
            .filter(|(i, n)| *i != key_at && n.as_str() != rows::SIMILARITY)
            .map(|(_, n)| rows::key_of(n).to_string())
            .collect();
        if spec.mode != WriteMode::Replace {
            self.needs_inputs(&spec.table).await?;
        }
        let mut out = WriteResult::default();
        if spec.mode == WriteMode::Replace {
            let (store, schema) = crate::target(&spec.table);
            let del: s::Del = self
                .client
                .call(
                    "ClearStore",
                    q::ClearStore {
                        store: store.to_string(),
                        schema: schema.map(str::to_string),
                    },
                )
                .await?;
            out.deleted = del.deleted_count;
        }
        let mut done = 0u64;
        while let Some(batch) = source.next().await {
            let entries = Self::entries_of(&batch.rows, &spec.columns, key_at, key_type, done)?;
            let found = match spec.mode {
                WriteMode::Replace => HashMap::new(),
                _ => {
                    self.existing(
                        &spec.table,
                        entries.iter().filter_map(|e| e.key.clone()).collect(),
                    )
                    .await?
                }
            };
            let mut writes = Vec::with_capacity(entries.len());
            let mut replaced = Vec::new();
            for e in entries {
                let id = input_bytes(e.key.as_ref().expect("made with one"));
                match (spec.mode, found.get(&id)) {
                    (WriteMode::Insert, Some(_)) => {
                        return Err(exists(
                            e.key.as_ref().expect("made with one"),
                            out.inserted + out.updated,
                        ));
                    }
                    (WriteMode::Update, None) => {}
                    // Insert new: an entry already there stays as it is.
                    (WriteMode::InsertNew, Some(_)) => {}
                    (
                        WriteMode::Insert
                        | WriteMode::Replace
                        | WriteMode::Upsert
                        | WriteMode::InsertNew,
                        None,
                    ) => {
                        out.inserted += 1;
                        writes.push(e);
                    }
                    (_, Some(old)) => {
                        let mut merged = old.value.clone();
                        let new = e.value.clone().unwrap_or_default().value;
                        for k in &given {
                            match new.get(k) {
                                Some(v) => merged.insert(k.clone(), v.clone()),
                                None => merged.remove(k),
                            };
                        }
                        out.updated += 1;
                        replaced.extend(e.key.clone());
                        writes.push(AiStoreEntry {
                            key: e.key,
                            value: Some(StoreValue { value: merged }),
                        });
                    }
                }
            }
            if !replaced.is_empty() {
                self.del_keys(&spec.table, replaced).await?;
            }
            self.set_all(&spec.table, writes).await?;
            done += batch.rows.len() as u64;
            progress(done);
        }
        Ok(out)
    }

    /// Each entry of the store in `keep` (all when `None`): its input and
    /// the hash of its compared row.
    async fn entry_hashes(
        &self,
        spec: &DeltaSpec,
        n: u64,
        keep: Option<&[i64]>,
        mut each: impl FnMut(StoreInput, i64, u64),
    ) -> Result<()> {
        let cols = layout(&[], Some(&compared(spec)));
        let (store, _) = crate::target(&spec.table);
        self.each_page(&spec.table, None, |entries| {
            for e in entries {
                let Some(key) = e.key.clone() else {
                    return Err(no_originals(store, Without::SyncRows));
                };
                let bucket = bucket_of(&key, n);
                if keep.is_some_and(|k| k.binary_search(&bucket).is_err()) {
                    continue;
                }
                let row = row_of(&e, &cols);
                let cells: Vec<&Cell> = row.iter().collect();
                each(key, bucket, row_hash(&cells));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn delta_summary_of(&self, spec: &DeltaSpec) -> Result<Vec<BucketSum>> {
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut sums: BTreeMap<i64, (u64, u128)> = BTreeMap::new();
        self.entry_hashes(spec, n, None, |_, bucket, h| {
            let e = sums.entry(bucket).or_default();
            e.0 += 1;
            e.1 += h as u128;
        })
        .await?;
        Ok(sums
            .into_iter()
            .map(|(bucket, (rows, sum))| BucketSum {
                bucket,
                rows,
                sum: sum.to_string(),
            })
            .collect())
    }

    pub(crate) async fn delta_apply_to(
        &self,
        spec: &DeltaSpec,
        buckets: &[i64],
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<DeltaResult> {
        self.refuse_writes()?;
        check_key(spec)?;
        let n = hash_buckets(&spec.buckets)?;
        let mut keep = buckets.to_vec();
        keep.sort_unstable();
        let keep = (!keep.is_empty()).then_some(keep);
        let mut target: HashMap<Vec<u8>, (StoreInput, u64)> = HashMap::new();
        self.entry_hashes(spec, n, keep.as_deref(), |key, _, h| {
            target.insert(input_bytes(&key), (key, h));
        })
        .await?;
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let (key_at, key_type) = self.load_setup(&spec.table, &names).await?;
        let hash_cols = layout(&[], Some(&compared(spec)));
        let mut out = DeltaResult {
            notes: vec!["El proxy de IA no tiene transacciones: los cambios se aplican a medida que se leen; si la sincronización se corta, lo aplicado queda y volver a correrla la termina.".into()],
            ..Default::default()
        };
        let (mut reviewed, mut pending, mut replaced) = (0u64, Vec::new(), Vec::new());
        while let Some(batch) = source.next().await {
            for e in Self::entries_of(&batch.rows, &names, key_at, key_type, reviewed)? {
                reviewed += 1;
                let key = e.key.clone().expect("made with one");
                let entry = Entry {
                    key: Some(key.clone()),
                    value: e.value.clone(),
                    similarity: None,
                };
                let again = row_of(&entry, &hash_cols);
                let cells: Vec<&Cell> = again.iter().collect();
                let h = row_hash(&cells);
                match target.remove(&input_bytes(&key)) {
                    Some((_, t)) if t == h => continue,
                    Some(_) => {
                        out.updated += 1;
                        replaced.push(key);
                    }
                    None => out.inserted += 1,
                }
                pending.push(e);
            }
            progress(reviewed);
        }
        // A changed entry goes first (see the module's docs), then all of them.
        self.del_keys(&spec.table, replaced).await?;
        self.set_all(&spec.table, pending).await?;
        let gone: Vec<StoreInput> = target.into_values().map(|(k, _)| k).collect();
        out.deleted += self.del_keys(&spec.table, gone).await?;
        Ok(out)
    }
}

fn hash_buckets(b: &Buckets) -> Result<u64> {
    match b {
        Buckets::Hash { n } => Ok(*n),
        Buckets::Range { .. } => Err(Error::Unsupported(
            "el proxy de IA agrupa las entradas por un hash de su clave, no por rangos".into(),
        )),
    }
}

fn check_key(spec: &DeltaSpec) -> Result<()> {
    if spec.key == [rows::KEY] {
        Ok(())
    } else {
        Err(Error::Unsupported(
            "el proxy de IA sincroniza por la clave de cada entrada: tiene que ser «key»".into(),
        ))
    }
}

fn compared(spec: &DeltaSpec) -> Vec<String> {
    let mut names = vec![rows::KEY.to_string()];
    if spec.depth != DeltaDepth::Keys {
        names.extend(spec.columns.iter().filter(|c| *c != rows::KEY).cloned());
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::ai::AiModel;

    /// Each refusal and each conflict is one whole sentence per case (the
    /// UI translates whole messages; a tail put into a frame isn't one).
    #[test]
    fn messages_are_whole_sentences() {
        assert_eq!(
            no_originals("docs", Without::SyncRows).to_string(),
            "el almacén «docs» del proxy de IA no guarda sus entradas originales (se creó sin STOREORIGINAL): el proxy tiene solo sus vectores, en la base de Ahnlich que tiene detrás, y sin ellas no se puede sincronizar por filas"
        );
        let key = StoreInput {
            value: Some(Iv::RawString("hola".into())),
        };
        assert_eq!(
            exists(&key, 0).to_string(),
            "la entrada [hola] ya existe: «Insertar» no cambia las que ya están (usá «Actualizar o insertar»)"
        );
        assert_eq!(
            exists(&key, 4).to_string(),
            "la entrada [hola] ya existe: «Insertar» no cambia las que ya están (usá «Actualizar o insertar») (Ahnlich no tiene transacciones: ya se escribieron 4 entradas)"
        );
    }

    fn text(s: &str) -> StoreInput {
        StoreInput {
            value: Some(Iv::RawString(s.into())),
        }
    }

    #[test]
    fn inputs_cells_and_buckets() {
        assert_eq!(input_cell(Some(&text("perro"))), Cell::Text("perro".into()));
        assert_eq!(
            cell_input(&Cell::Text("perro".into()), "string"),
            Some(text("perro"))
        );
        assert_eq!(
            cell_input(&Cell::Bytes(vec![1, 2]), "image"),
            Some(StoreInput {
                value: Some(Iv::Image(vec![1, 2]))
            })
        );
        assert_eq!(cell_input(&Cell::Int(7), "string"), Some(text("7")));
        assert_eq!(cell_input(&Cell::Null, "string"), None);
        // A text and the same bytes as an image are two inputs.
        let img = StoreInput {
            value: Some(Iv::Image(b"perro".to_vec())),
        };
        assert_ne!(input_bytes(&text("perro")), input_bytes(&img));
        let b = bucket_of(&text("perro"), 7);
        assert_eq!(b, bucket_of(&text("perro"), 7));
        assert!((0..7).contains(&b));
    }

    #[test]
    fn a_store_as_a_table_with_its_models() {
        let info = AiStoreInfo {
            name: "docs".into(),
            query_model: AiModel::AllMiniLmL6V2 as i32,
            index_model: AiModel::ClipVitB32Image as i32,
            predicate_indices: vec!["lang".into()],
            dimension: 512,
            ..Default::default()
        };
        let t = table_schema("docs", "public", &info, &[]);
        assert_eq!(t.columns[0].data_type, "image");
        assert_eq!(t.primary_key.unwrap().columns, ["key"]);
        assert_eq!(t.options["index_model"], "clip-vit-b32-image");
        assert_eq!(t.options["store_original"], "true");
        assert!(t.indexes.iter().any(|i| i.columns == ["lang"]));
        let no_key = Entry::default();
        assert_eq!(
            table_schema("docs", "public", &info, &[no_key]).options["store_original"],
            "false"
        );
        assert_eq!(layout(&["lang".into()], None).len(), 2);
    }
}
