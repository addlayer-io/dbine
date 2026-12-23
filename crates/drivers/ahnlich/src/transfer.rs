//! Bulk transfer (see `dbine_driver::transfer`) and the notebook's write
//! cell (`dbine_driver::write`) for Ahnlich.
//!
//! - **Reading** pages the store with `LISTSTOREENTRIES` and its cursor
//!   ([`PAGE`] entries per page). Without asked-for columns, a first pass
//!   gathers every field of the values (the predicate indexes' first, then
//!   in order of appearance), so the read hands over every field (one that
//!   shows up only during the copy fails the read: the store changed
//!   meanwhile). Columns: `key`, the vector, as its JSON array text; then
//!   the fields, text (`Cell::Text`) or bytes for an image or audio clip; a
//!   field an entry lacks is a null cell. `ReadSpec::filter` is a
//!   condition, as `WHERE` takes it: `(lang = es)`.
//! - **Loading** is `SET` of [`LOAD_ENTRIES`] entries or [`LOAD_BYTES`]
//!   per command (the server takes 10 MB per request by default). The key is
//!   the `key` column, or the first column typed as a dense vector; every
//!   other column is a field, as text (numbers and booleans as their text,
//!   JSON as JSON, bytes as an image, or audio when the column says so).
//!   A vector of another size than the store's is refused with its row.
//!   Ahnlich has no transactions: what was loaded before a failure stays.
//! - **Writing by mode** goes by the vector, the only key an entry has.
//!   Insert sets after checking none of the batch's keys exists (`SET`
//!   would replace it); Update sets the given fields of the entries that
//!   exist, kept with the others (a null removes the field); Upsert does
//!   that and inserts the rest; Replace clears the store and loads.

use crate::dsl;
use crate::edit::{slots, Slot};
use crate::proto::db::query as q;
use crate::proto::keyval::{DbStoreEntry, StoreKey, StoreValue};
use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};
use crate::proto::predicates::PredicateCondition;
use crate::{rows, AhnlichSession};
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, Cell, LoadSpec, Progress, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{
    vector, Error, ObjectRef, Result, ResultColumn, WriteMode, WriteResult, WriteSpec,
};
use std::collections::{BTreeMap, HashMap};

/// Entries per read page…
pub const PAGE: u32 = 512;
/// …and per page of the fields' pass.
pub const KEY_PAGE: u32 = 1_000;
/// Entries per `SET` of a load…
pub const LOAD_ENTRIES: usize = 512;
/// …and bytes of its request.
pub const LOAD_BYTES: usize = 4 * 1024 * 1024;

/// What a column of a read is.
#[derive(Debug, Clone, PartialEq)]
pub enum Col {
    Key,
    Value(String),
}

/// The read's columns: the asked ones, or `key` and the fields.
pub fn layout(fields: &[String], asked: Option<&[String]>) -> Vec<(String, Col)> {
    let col = |n: &str| {
        if n == rows::KEY {
            Col::Key
        } else {
            Col::Value(rows::key_of(n).to_string())
        }
    };
    match asked {
        Some(names) => names.iter().map(|n| (n.clone(), col(n))).collect(),
        None => std::iter::once((rows::KEY.to_string(), Col::Key))
            .chain(
                fields
                    .iter()
                    .map(|k| (rows::column_of(k), Col::Value(k.clone()))),
            )
            .collect(),
    }
}

/// A field as a cell.
pub fn value_cell(v: Option<&MetadataValue>) -> Cell {
    match v.and_then(|v| v.value.as_ref()) {
        None => Cell::Null,
        Some(Mv::RawString(s)) => Cell::Text(s.clone()),
        Some(Mv::Image(b) | Mv::Audio(b)) => Cell::Bytes(b.clone()),
    }
}

/// An entry as a row of `layout`'s columns.
pub fn row_of(e: &DbStoreEntry, layout: &[(String, Col)]) -> Vec<Cell> {
    layout
        .iter()
        .map(|(_, c)| match c {
            Col::Key => e.key.as_ref().map_or(Cell::Null, |k| {
                Cell::Text(vector::text(k.key.iter().copied()))
            }),
            Col::Value(k) => value_cell(e.value.as_ref().and_then(|v| v.value.get(k))),
        })
        .collect()
}

/// The read's columns with their types.
pub fn transfer_columns(
    layout: &[(String, Col)],
    dims: u32,
    types: &[(String, &'static str)],
) -> Vec<TransferColumn> {
    layout
        .iter()
        .map(|(name, c)| TransferColumn {
            name: name.clone(),
            type_name: match c {
                Col::Key => rows::vector_type(Some(dims)),
                Col::Value(k) => types
                    .iter()
                    .find(|(n, _)| n == k)
                    .map_or("string", |(_, t)| t)
                    .to_string(),
            },
            nullable: !matches!(c, Col::Key),
        })
        .collect()
}

/// A cell as a field's value (`None`: no field). `audio`: bytes are an
/// audio clip, not an image.
pub fn field_of(c: &Cell, audio: bool) -> Option<MetadataValue> {
    let v = match c {
        Cell::Null => return None,
        Cell::Bool(b) => Mv::RawString(b.to_string()),
        Cell::Int(i) => Mv::RawString(i.to_string()),
        Cell::UInt(u) => Mv::RawString(u.to_string()),
        Cell::Float(f) => Mv::RawString(f.to_string()),
        Cell::Bytes(b) if audio => Mv::Audio(b.clone()),
        Cell::Bytes(b) => Mv::Image(b.clone()),
        Cell::Decimal(s)
        | Cell::Text(s)
        | Cell::Date(s)
        | Cell::Time(s)
        | Cell::DateTime(s)
        | Cell::DateTimeTz(s)
        | Cell::Uuid(s)
        | Cell::Json(s) => Mv::RawString(s.clone()),
    };
    Some(MetadataValue { value: Some(v) })
}

/// A cell as a key vector (`None`: null).
pub fn key_cell(c: &Cell, column: &str) -> Result<Option<StoreKey>> {
    match c {
        Cell::Null => Ok(None),
        Cell::Text(s) | Cell::Json(s) => {
            crate::edit::key_of(column, &serde_json::Value::String(s.clone())).map(Some)
        }
        _ => Err(Error::Query(format!(
            "«{column}»: el vector llega como texto JSON, por ejemplo [0.1, 0.2]."
        ))),
    }
}

/// The slots of a load's columns, typed by the source's columns.
pub fn load_slots(names: &[String], columns: &[TransferColumn]) -> Vec<Slot> {
    let types: Vec<ResultColumn> = columns
        .iter()
        .map(|c| ResultColumn::new(c.name.clone(), c.type_name.clone()))
        .collect();
    // The load's names are the target's, in the batches' order: type them
    // by position.
    let types: Vec<ResultColumn> = names
        .iter()
        .zip(types.iter().map(Some).chain(std::iter::repeat(None)))
        .map(|(n, t)| ResultColumn {
            name: n.clone(),
            ..t.cloned()
                .unwrap_or_else(|| ResultColumn::new(n.clone(), ""))
        })
        .collect();
    slots(names, &types)
}

/// One row as an entry, by `slots`.
pub fn entry_of(
    row: &[Cell],
    names: &[String],
    slots: &[Slot],
) -> Result<(Option<StoreKey>, StoreValue)> {
    let mut key = None;
    let mut value = BTreeMap::new();
    for ((c, n), s) in row.iter().zip(names).zip(slots) {
        match s {
            Slot::Key => key = key_cell(c, n)?,
            Slot::Similarity => {}
            Slot::Value { key: k, binary } => {
                if let Some(v) = field_of(c, *binary == Some(false)) {
                    value.insert(k.clone(), v);
                }
            }
        }
    }
    Ok((key, StoreValue { value }))
}

/// A key as a map key: its numbers' bits.
pub fn bits(k: &StoreKey) -> Vec<u32> {
    k.key.iter().map(|x| x.to_bits()).collect()
}

fn entry_bytes(e: &DbStoreEntry) -> usize {
    use prost::Message;
    e.encoded_len()
}

impl AhnlichSession {
    fn refuse_writes(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir entradas.".into(),
            ));
        }
        Ok(())
    }

    /// Every page of a store's entries, handed to `each`.
    pub(crate) async fn each_page(
        &self,
        table: &ObjectRef,
        condition: Option<&PredicateCondition>,
        limit: u32,
        mut each: impl FnMut(Vec<DbStoreEntry>) -> Result<()>,
    ) -> Result<()> {
        let (store, schema) = crate::target(table);
        let mut cursor = None;
        loop {
            let page = self
                .client
                .list_entries(q::ListStoreEntries {
                    store: store.to_string(),
                    cursor: cursor.take(),
                    limit: Some(limit),
                    condition: condition.cloned(),
                    schema: schema.map(str::to_string),
                })
                .await?;
            each(page.entries)?;
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => return Ok(()),
            }
        }
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let (store, schema) = crate::target(&spec.table);
        let info = self.client.get_store(store, schema).await?;
        let filter = crate::delta::read_filter(spec.filter.as_deref())?;
        let (condition, buckets) = (filter.condition.as_ref(), filter.buckets.as_ref());
        let asked = spec.columns.as_deref();
        // Without asked-for columns: every field, the indexed ones first.
        let mut fields: Vec<String> = info.predicate_indices.clone();
        let mut types: Vec<(String, &'static str)> = Vec::new();
        if asked.is_none() {
            self.each_page(&spec.table, condition, KEY_PAGE, |entries| {
                for e in entries
                    .iter()
                    .filter(|e| buckets.is_none_or(|b| b.holds(e)))
                {
                    for (k, v) in e.value.iter().flat_map(|v| v.value.iter()) {
                        if !fields.contains(k) {
                            fields.push(k.clone());
                        }
                        if !types.iter().any(|(n, _)| n == k) {
                            types.push((k.clone(), rows::value_type(v)));
                        }
                    }
                }
                Ok(())
            })
            .await?;
        }
        let cols = layout(&fields, asked);
        let tcols = transfer_columns(&cols, info.dimension, &types);
        sink.lock()
            .map_err(|_| Error::State("destino de lotes".into()))?
            .begin(&tcols)?;
        let mut builder = BatchBuilder::new();
        self.each_page(&spec.table, condition, PAGE, |entries| {
            let mut s = sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?;
            for e in entries.iter().filter(|e| buckets.is_none_or(|b| b.holds(e))) {
                if asked.is_none() {
                    if let Some(k) = e.value.iter().flat_map(|v| v.value.keys()).find(|k| !fields.contains(k)) {
                        return Err(Error::Query(format!(
                            "una entrada tiene el campo «{k}», que apareció mientras se copiaba (el almacén cambió durante la copia); volvé a copiarlo"
                        )));
                    }
                }
                builder.push(row_of(e, &cols), &mut *s)?;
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

    /// `SET` of `entries` into the store.
    pub(crate) async fn set_entries(
        &self,
        table: &ObjectRef,
        entries: Vec<DbStoreEntry>,
    ) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let (store, schema) = crate::target(table);
        self.client
            .set(q::Set {
                store: store.to_string(),
                inputs: entries,
                schema: schema.map(str::to_string),
            })
            .await?;
        Ok(())
    }

    /// `SET`s of [`LOAD_ENTRIES`] / [`LOAD_BYTES`]; the entries written so
    /// far (from `done`).
    async fn set_in_chunks(
        &self,
        table: &ObjectRef,
        entries: Vec<DbStoreEntry>,
        mut done: u64,
        progress: Progress<'_>,
    ) -> Result<u64> {
        let (mut chunk, mut bytes) = (Vec::new(), 0usize);
        for e in entries {
            bytes += entry_bytes(&e);
            chunk.push(e);
            if chunk.len() >= LOAD_ENTRIES || bytes >= LOAD_BYTES {
                let n = chunk.len() as u64;
                self.set_entries(table, std::mem::take(&mut chunk)).await?;
                bytes = 0;
                done += n;
                progress(done);
            }
        }
        if !chunk.is_empty() {
            let n = chunk.len() as u64;
            self.set_entries(table, chunk).await?;
            done += n;
            progress(done);
        }
        Ok(done)
    }

    /// A batch's rows as entries, each with its key, checked against the
    /// store's dimension.
    fn entries_of(
        batch: &RowBatch,
        names: &[String],
        slots: &[Slot],
        dims: u32,
        before: u64,
    ) -> Result<Vec<(StoreKey, StoreValue)>> {
        batch
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let at = before + i as u64 + 1;
                let (key, value) = entry_of(row, names, slots)
                    .map_err(|e| Error::Query(format!("Fila {at}: {e}")))?;
                let Some(key) = key else {
                    return Err(Error::Query(format!(
                        "Fila {at}: falta el vector, la clave de la entrada en Ahnlich."
                    )));
                };
                if key.key.len() != dims as usize {
                    return Err(Error::Query(format!(
                        "Fila {at}: el vector tiene {} dimensiones y el almacén {dims}.",
                        key.key.len()
                    )));
                }
                Ok((key, value))
            })
            .collect()
    }

    /// The load's columns and the store's dimension.
    async fn load_setup(
        &self,
        table: &ObjectRef,
        names: &[String],
        columns: &[TransferColumn],
    ) -> Result<(Vec<Slot>, u32)> {
        let (store, schema) = crate::target(table);
        let dims = self.client.get_store(store, schema).await?.dimension;
        let slots = load_slots(names, columns);
        if !slots.contains(&Slot::Key) {
            return Err(Error::Query(
                "Falta la columna del vector (key): en Ahnlich es la clave de cada entrada.".into(),
            ));
        }
        Ok((slots, dims))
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
        let (slots, dims) = self.load_setup(&spec.table, &names, columns).await?;
        let mut loaded = 0u64;
        while let Some(batch) = source.next().await {
            let entries = Self::entries_of(&batch, &names, &slots, dims, loaded)?
                .into_iter()
                .map(|(k, v)| DbStoreEntry {
                    key: Some(k),
                    value: Some(v),
                })
                .collect();
            loaded = self
                .set_in_chunks(&spec.table, entries, loaded, progress)
                .await?;
        }
        Ok(loaded)
    }

    /// The entries of `keys` the store has, by their bits.
    pub(crate) async fn existing(
        &self,
        table: &ObjectRef,
        keys: Vec<StoreKey>,
    ) -> Result<HashMap<Vec<u32>, StoreValue>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let (store, schema) = crate::target(table);
        let got = self
            .client
            .get_key(q::GetKey {
                store: store.to_string(),
                keys,
                schema: schema.map(str::to_string),
            })
            .await?;
        Ok(got
            .entries
            .into_iter()
            .filter_map(|e| Some((bits(e.key.as_ref()?), e.value.unwrap_or_default())))
            .collect())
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
        let (slots, dims) = self.load_setup(&spec.table, &spec.columns, columns).await?;
        let key_column = spec
            .columns
            .iter()
            .zip(&slots)
            .find(|(_, s)| **s == Slot::Key)
            .map(|(c, _)| c.clone())
            .unwrap_or_default();
        if spec.mode.needs_key() && !(spec.key.len() == 1 && spec.key[0] == key_column) {
            return Err(Error::Unsupported(format!(
                "Ahnlich escribe cada entrada por su vector: la clave tiene que ser la columna «{key_column}»"
            )));
        }
        // The fields this write gives: a null among them removes the field.
        let given: Vec<String> = slots
            .iter()
            .filter_map(|s| match s {
                Slot::Value { key, .. } => Some(key.clone()),
                _ => None,
            })
            .collect();
        let mut out = WriteResult::default();
        if spec.mode == WriteMode::Replace {
            let (store, schema) = crate::target(&spec.table);
            let del = self
                .client
                .clear_store(q::ClearStore {
                    store: store.to_string(),
                    schema: schema.map(str::to_string),
                })
                .await?;
            out.deleted = del.deleted_count;
        }
        let mut done = 0u64;
        while let Some(batch) = source.next().await {
            let rows = Self::entries_of(&batch, &spec.columns, &slots, dims, done)?;
            let found = match spec.mode {
                WriteMode::Replace => HashMap::new(),
                _ => self
                    .existing(&spec.table, rows.iter().map(|(k, _)| k.clone()).collect())
                    .await
                    .map_err(|e| with_written(e, &out))?,
            };
            let mut writes = Vec::with_capacity(rows.len());
            for (key, value) in rows {
                let old = found.get(&bits(&key));
                match (spec.mode, old) {
                    (WriteMode::Insert, Some(_)) => {
                        return Err(with_written(
                            Error::Query(format!(
                                "la entrada con el vector {} ya existe: «Insertar» no cambia las que ya están (usá «Actualizar o insertar»)",
                                dsl::vector(&key.key)
                            )),
                            &out,
                        ));
                    }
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
                        writes.push(DbStoreEntry {
                            key: Some(key),
                            value: Some(value),
                        });
                    }
                    (WriteMode::Update, None) => {}
                    (_, Some(old)) => {
                        let mut merged = old.value.clone();
                        for k in &given {
                            match value.value.get(k) {
                                Some(v) => merged.insert(k.clone(), v.clone()),
                                None => merged.remove(k),
                            };
                        }
                        out.updated += 1;
                        writes.push(DbStoreEntry {
                            key: Some(key),
                            value: Some(StoreValue { value: merged }),
                        });
                    }
                }
            }
            self.set_in_chunks(&spec.table, writes, 0, &|_| {})
                .await
                .map_err(|e| with_written(e, &out))?;
            done += batch.rows.len() as u64;
            progress(done);
        }
        Ok(out)
    }
}

/// A failing write's error, with what it already did (one whole sentence
/// per case: the UI translates whole messages).
fn with_written(e: Error, out: &WriteResult) -> Error {
    let (n, d) = (out.inserted + out.updated, out.deleted);
    Error::Query(match (n, d) {
        (0, 0) => return e,
        (n, 0) => format!("{e} (Ahnlich no tiene transacciones: ya se escribieron {n} entradas)"),
        (0, d) => format!("{e} (Ahnlich no tiene transacciones: ya se borraron {d} entradas)"),
        (n, d) => format!(
            "{e} (Ahnlich no tiene transacciones: ya se escribieron {n} entradas y se borraron {d})"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed write says what it already did in one whole sentence per
    /// case (the UI translates whole messages).
    #[test]
    fn a_failed_write_says_what_it_did() {
        let said = |inserted, deleted| {
            let out = WriteResult {
                inserted,
                deleted,
                ..Default::default()
            };
            with_written(Error::Query("falló".into()), &out).to_string()
        };
        assert_eq!(said(0, 0), "falló");
        assert_eq!(
            said(3, 0),
            "falló (Ahnlich no tiene transacciones: ya se escribieron 3 entradas)"
        );
        assert_eq!(
            said(0, 5),
            "falló (Ahnlich no tiene transacciones: ya se borraron 5 entradas)"
        );
        assert_eq!(
            said(3, 5),
            "falló (Ahnlich no tiene transacciones: ya se escribieron 3 entradas y se borraron 5)"
        );
    }

    fn entry(key: &[f32], pairs: &[(&str, Mv)]) -> DbStoreEntry {
        DbStoreEntry {
            key: Some(StoreKey { key: key.to_vec() }),
            value: Some(StoreValue {
                value: pairs
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.to_string(),
                            MetadataValue {
                                value: Some(v.clone()),
                            },
                        )
                    })
                    .collect(),
            }),
        }
    }

    #[test]
    fn an_entry_as_a_row_and_back() {
        let fields = vec!["lang".to_string(), "img".to_string(), "key".to_string()];
        let cols = layout(&fields, None);
        let names: Vec<&str> = cols.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["key", "lang", "img", "metadata.key"]);
        let e = entry(
            &[0.1, -2.5],
            &[
                ("lang", Mv::RawString("es".into())),
                ("img", Mv::Image(vec![1, 2])),
                ("key", Mv::RawString("k".into())),
            ],
        );
        let row = row_of(&e, &cols);
        assert_eq!(
            row,
            [
                Cell::Text("[0.1,-2.5]".into()),
                Cell::Text("es".into()),
                Cell::Bytes(vec![1, 2]),
                Cell::Text("k".into())
            ]
        );
        let types = [("img".to_string(), "image"), ("lang".to_string(), "string")];
        let tcols = transfer_columns(&cols, 2, &types);
        let t: Vec<(&str, &str, bool)> = tcols
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable))
            .collect();
        assert_eq!(
            t,
            [
                ("key", "vector(2)", false),
                ("lang", "string", true),
                ("img", "image", true),
                ("metadata.key", "string", true)
            ]
        );
        // Read back: the same entry.
        let names: Vec<String> = cols.iter().map(|(n, _)| n.clone()).collect();
        let slots = load_slots(&names, &tcols);
        let (k, v) = entry_of(&row, &names, &slots).unwrap();
        assert_eq!(k, e.key);
        assert_eq!(Some(v), e.value);
        // A missing field is a null cell, and no field on the way back.
        let bare = entry(&[1.0, 2.0], &[]);
        let row = row_of(&bare, &cols);
        assert_eq!(row[1], Cell::Null);
        assert!(entry_of(&row, &names, &slots).unwrap().1.value.is_empty());
    }

    #[test]
    fn another_engine_s_rows_load() {
        // pgvector: id, an embedding (the key), a number, a date, JSON.
        let columns = vec![
            TransferColumn {
                name: "id".into(),
                type_name: "bigint".into(),
                nullable: false,
            },
            TransferColumn {
                name: "embedding".into(),
                type_name: "vector(2)".into(),
                nullable: true,
            },
            TransferColumn {
                name: "price".into(),
                type_name: "numeric".into(),
                nullable: true,
            },
            TransferColumn {
                name: "meta".into(),
                type_name: "jsonb".into(),
                nullable: true,
            },
            TransferColumn {
                name: "ok".into(),
                type_name: "boolean".into(),
                nullable: true,
            },
        ];
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let slots = load_slots(&names, &columns);
        assert_eq!(slots[1], Slot::Key);
        let (k, v) = entry_of(
            &[
                Cell::Int(7),
                Cell::Text("[0.5,1]".into()),
                Cell::Decimal("3.50".into()),
                Cell::Json("{\"a\":1}".into()),
                Cell::Bool(true),
            ],
            &names,
            &slots,
        )
        .unwrap();
        assert_eq!(k.unwrap().key, [0.5, 1.0]);
        let text = |k: &str| match &v.value[k].value {
            Some(Mv::RawString(s)) => s.clone(),
            other => format!("{other:?}"),
        };
        assert_eq!(
            (text("id"), text("price"), text("meta"), text("ok")),
            ("7".into(), "3.50".into(), "{\"a\":1}".into(), "true".into())
        );
        // A key that isn't a vector: refused.
        assert!(entry_of(
            &[
                Cell::Int(1),
                Cell::Int(2),
                Cell::Null,
                Cell::Null,
                Cell::Null
            ],
            &names,
            &slots
        )
        .is_err());
        // An audio column keeps its bytes as audio.
        assert_eq!(
            field_of(&Cell::Bytes(vec![9]), true).unwrap().value,
            Some(Mv::Audio(vec![9]))
        );
        assert_eq!(
            field_of(&Cell::Bytes(vec![9]), false).unwrap().value,
            Some(Mv::Image(vec![9]))
        );
    }
}
