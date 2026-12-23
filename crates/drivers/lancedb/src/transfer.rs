//! Transfers: a table read as typed cells (LanceDB's own scan, with the
//! read's filter as its SQL filter), and rows written as Arrow batches of
//! the table's own types (`add`, `merge_insert`, `delete`).
//!
//! Every LanceDB write is one atomic commit (a new version): a bulk load
//! commits every `commit_rows` rows; a notebook's write gathers its rows and
//! commits once, so a failure leaves the table as it was (except Replace,
//! which deletes and then adds: two versions).

use crate::arrow_cells::{batch_rows, record_batch};
use crate::delta;
use crate::query::{lance_err, resolve_field};
use crate::types;
use crate::LanceSession;
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, LoadSpec, Progress, ReadSpec, RowBatch, TransferColumn,
};
use dbine_driver::{Error, Result, WriteMode, WriteResult, WriteSpec};
use futures::TryStreamExt;
use lancedb::arrow::arrow_array::{
    new_null_array, ArrayRef, RecordBatch, RecordBatchIterator, RecordBatchReader,
};
use lancedb::arrow::arrow_schema::{Field, Schema, SchemaRef};
use lancedb::query::{ExecutableQuery, QueryBase, Select};
use std::sync::Arc;

pub fn transfer_columns(fields: &[Field]) -> Vec<TransferColumn> {
    fields
        .iter()
        .map(|f| TransferColumn {
            name: f.name().clone(),
            type_name: types::type_text(f.data_type()),
            nullable: f.is_nullable(),
        })
        .collect()
}

fn sink_err(e: std::io::Error) -> Error {
    Error::Query(e.to_string())
}

/// The fields `names` name in `schema` (any case), in that order.
pub fn fields_of(schema: &Schema, names: &[String]) -> Result<Vec<Field>> {
    names
        .iter()
        .map(|n| {
            resolve_field(schema, n)
                .cloned()
                .ok_or_else(|| Error::Query(format!("No existe la columna «{n}».")))
        })
        .collect()
}

/// Rows of `columns` (the batches' order) as batches of the table's types:
/// only those columns (`full`: false) or every column of the table, the
/// missing ones null (`full`: true).
pub fn to_batch(
    table: &SchemaRef,
    columns: &[Field],
    rows: &RowBatch,
    full: bool,
) -> Result<RecordBatch> {
    let part = Arc::new(Schema::new(columns.to_vec()));
    let given = record_batch(&part, rows).map_err(Error::Query)?;
    if !full {
        return Ok(given);
    }
    let n = given.num_rows();
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(table.fields().len());
    for f in table.fields() {
        match columns.iter().position(|c| c.name() == f.name()) {
            Some(i) => arrays.push(given.column(i).clone()),
            None if f.is_nullable() => arrays.push(new_null_array(f.data_type(), n)),
            None => {
                return Err(Error::Query(format!(
                    "Falta la columna «{}», que no acepta nulos.",
                    f.name()
                )))
            }
        }
    }
    RecordBatch::try_new(table.clone(), arrays).map_err(|e| Error::Query(e.to_string()))
}

fn reader(schema: SchemaRef, batches: Vec<RecordBatch>) -> Box<dyn RecordBatchReader + Send> {
    Box::new(RecordBatchIterator::new(
        batches.into_iter().map(Ok),
        schema,
    ))
}

impl LanceSession {
    fn refuse_writes(&self) -> Result<()> {
        if self.read_only {
            Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir filas.".into(),
            ))
        } else {
            Ok(())
        }
    }

    /// The table scanned with LanceDB's own reader: the requested columns,
    /// the read's SQL filter pushed into the scan (or a sync's buckets,
    /// kept while reading).
    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let t = self.open(&spec.table.name).await?;
        let schema = t.schema().await.map_err(lance_err)?;
        let fields: Vec<Field> = match &spec.columns {
            Some(cols) => fields_of(&schema, cols)?,
            None => schema.fields().iter().map(|f| f.as_ref().clone()).collect(),
        };
        let filter = delta::read_filter(spec.filter.as_deref())?;
        let mut names: Vec<String> = fields.iter().map(|f| f.name().clone()).collect();
        // A sync's buckets need the key, read even when not asked for.
        let key_at: Vec<usize> = match &filter.buckets {
            Some(b) => b
                .key
                .iter()
                .map(|k| {
                    let real = resolve_field(&schema, k)
                        .map(|f| f.name().clone())
                        .ok_or_else(|| Error::Query(format!("No existe la columna «{k}».")))?;
                    Ok(match names.iter().position(|n| *n == real) {
                        Some(i) => i,
                        None => {
                            names.push(real);
                            names.len() - 1
                        }
                    })
                })
                .collect::<Result<_>>()?,
            None => Vec::new(),
        };
        let mut q = t.query().select(Select::columns(&names));
        if let Some(f) = &filter.sql {
            q = q.only_if(f);
        }
        let mut stream = q.execute().await.map_err(lance_err)?;
        sink.lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin(&transfer_columns(&fields))
            .map_err(sink_err)?;
        let mut builder = BatchBuilder::new();
        let width = fields.len();
        while let Some(batch) = stream.try_next().await.map_err(lance_err)? {
            let rows = batch_rows(&batch)?;
            let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
            for mut row in rows {
                if let Some(b) = &filter.buckets {
                    let key: Vec<&dbine_driver::transfer::Cell> =
                        key_at.iter().map(|i| &row[*i]).collect();
                    if !b.holds(&key) {
                        continue;
                    }
                }
                row.truncate(width);
                builder.push(row, &mut *guard).map_err(sink_err)?;
            }
        }
        builder
            .flush(&mut *sink.lock().unwrap_or_else(|e| e.into_inner()))
            .map_err(sink_err)?;
        Ok(builder.rows)
    }

    /// Appends the rows, a commit (a version) every `commit_rows` rows or
    /// `commit_bytes` bytes.
    pub(crate) async fn transfer_load(
        &self,
        spec: &LoadSpec,
        _columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<u64> {
        self.refuse_writes()?;
        let t = self.open(&spec.table.name).await?;
        let schema = t.schema().await.map_err(lance_err)?;
        let fields = fields_of(&schema, &spec.columns)?;
        let (mut pending, mut rows, mut bytes, mut total) = (Vec::new(), 0u64, 0u64, 0u64);
        let commit_rows = spec.commit_rows.max(1);
        let commit_bytes = spec.commit_bytes.max(1);
        loop {
            let next = source.next().await;
            let done = next.is_none();
            if let Some(b) = next {
                if !b.is_empty() {
                    rows += b.len() as u64;
                    bytes += b.bytes as u64;
                    pending.push(to_batch(&schema, &fields, &b, true)?);
                }
            }
            if !pending.is_empty() && (done || rows >= commit_rows || bytes >= commit_bytes) {
                t.add(reader(schema.clone(), std::mem::take(&mut pending)))
                    .execute()
                    .await
                    .map_err(lance_err)?;
                total += rows;
                progress(total);
                rows = 0;
                bytes = 0;
            }
            if done {
                return Ok(total);
            }
        }
    }

    /// A notebook's write: one commit with every row (Replace: a delete,
    /// then that commit).
    pub(crate) async fn transfer_write(
        &self,
        spec: &WriteSpec,
        _columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<WriteResult> {
        self.refuse_writes()?;
        spec.check()?;
        // The import's "insert only the new rows" isn't one of this engine's
        // modes: the app looks the keys up itself.
        if spec.mode == WriteMode::InsertNew {
            return Err(Error::Unsupported(
                "LanceDB no escribe en modo «insertar solo las filas nuevas»".into(),
            ));
        }
        let t = self.open(&spec.table.name).await?;
        let schema = t.schema().await.map_err(lance_err)?;
        let fields = fields_of(&schema, &spec.columns)?;
        // Update touches only the given columns; the others keep their values.
        let full = spec.mode != WriteMode::Update;
        let load_schema = if full {
            schema.clone()
        } else {
            Arc::new(Schema::new(fields.clone()))
        };
        let mut batches = Vec::new();
        let mut n = 0u64;
        while let Some(b) = source.next().await {
            if b.is_empty() {
                continue;
            }
            n += b.len() as u64;
            batches.push(to_batch(&schema, &fields, &b, full)?);
        }
        let key: Vec<String> = fields_of(&schema, &spec.key)?
            .iter()
            .map(|f| f.name().clone())
            .collect();
        let key_refs: Vec<&str> = key.iter().map(String::as_str).collect();
        let mut out = WriteResult {
            atomic: true,
            ..Default::default()
        };
        match spec.mode {
            WriteMode::Insert => {
                if n > 0 {
                    t.add(reader(load_schema, batches))
                        .execute()
                        .await
                        .map_err(lance_err)?;
                }
                out.inserted = n;
            }
            WriteMode::Update | WriteMode::Upsert => {
                if n > 0 {
                    let mut m = t.merge_insert(&key_refs);
                    m.when_matched_update_all(None);
                    if spec.mode == WriteMode::Upsert {
                        m.when_not_matched_insert_all();
                    }
                    let r = m
                        .execute(reader(load_schema, batches))
                        .await
                        .map_err(lance_err)?;
                    out.inserted = r.num_inserted_rows;
                    out.updated = r.num_updated_rows;
                }
            }
            WriteMode::InsertNew => unreachable!("refused above"),
            WriteMode::Replace => {
                let before = t.count_rows(None).await.map_err(lance_err)? as u64;
                t.delete("true").await.map_err(lance_err)?;
                out.deleted = before;
                if n > 0 {
                    t.add(reader(load_schema, batches))
                        .execute()
                        .await
                        .map_err(lance_err)?;
                }
                out.inserted = n;
                out.atomic = false;
                out.notes.push(
                    "LanceDB borró las filas y agregó las nuevas en dos versiones: si algo fallaba entre las dos, la tabla quedaba vacía (la versión anterior sigue disponible para restaurarla)."
                        .into(),
                );
            }
        }
        progress(n);
        Ok(out)
    }
}
