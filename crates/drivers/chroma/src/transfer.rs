//! Bulk transfer (see `dbine_driver::transfer`) and the notebook's write
//! cell (`dbine_driver::write`) for Chroma.
//!
//! - **Reading** pages the collection with `get` ([`PAGE`] records per
//!   request, by `limit` and `offset`: Chroma has no cursor), asking only
//!   for the fields the columns need. Without asked-for columns, a first
//!   pass (metadata and uris only, [`KEY_PAGE`] per request) gathers every
//!   metadata key (with the schema's, which Chroma keeps of every key
//!   written) and whether any record has a uri, so the read hands over every
//!   field. Columns, as the browse shows them: `id`, `document`, `uri`, the
//!   metadata keys by name, `embedding`, then the sparse vectors. Cells: the
//!   id and document as text, metadata values with their JSON type (lists
//!   as JSON), the embedding as its JSON array text
//!   (`dbine_driver::vector`), a sparse vector as its JSON. A missing key is
//!   a null cell: Chroma keeps no null in metadata. `ReadSpec::filter` is
//!   Chroma's own, as JSON: `{"where": …, "where_document": …, "ids": […]}`,
//!   or a `where` alone.
//! - **Loading** upserts [`LOAD_RECORDS`] records or [`LOAD_BYTES`] per
//!   request (and never more than the server's `max_batch_size`): the same
//!   columns, read back. A row without an id gets a new UUID; every row
//!   needs its embedding. Chroma has no transactions: what was loaded
//!   before a failure stays.
//! - **Writing by mode** goes by `id`, the only key Chroma has: Insert adds
//!   after checking none of the batch's ids exists (`add` would skip it
//!   quietly), Update changes the given fields of the records that exist
//!   (one `update` per batch: a null metadata value removes the key, as
//!   Chroma does; a null document, uri or embedding leaves it as it was,
//!   since Chroma can't remove those), Upsert does that and adds the rest,
//!   Replace deletes every record and loads.

use crate::collection::{dimension, metadata_keys, Info};
use crate::edit::{embedding, metadata_value, record_id, slot, text_of_value, Slot, DELETE_BATCH};
use crate::rows::{dense_type, is_sparse, metadata_column, sparse_cell};
use crate::ChromaSession;
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, Cell, LoadSpec, Progress, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{vector, Error, Result, ResultColumn, WriteMode, WriteResult, WriteSpec};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Records per read page (with their embeddings).
pub const PAGE: usize = 256;
/// Records per page of the metadata keys' pass (no embeddings).
pub const KEY_PAGE: usize = 1_000;
/// Records per upsert…
pub const LOAD_RECORDS: usize = 256;
/// …and bytes of request body.
pub const LOAD_BYTES: usize = 8 * 1024 * 1024;

/// What column `name` of a transfer is, by its type when known.
pub fn col_of(name: &str, type_name: &str) -> Slot {
    let ty = ResultColumn {
        name: name.to_string(),
        type_name: type_name.to_string(),
        vector: None,
    };
    slot(name, Some(&ty))
}

/// The columns of a whole-collection read: `id`, `document`, `uri` (when a
/// record has one), the metadata keys (by name), `embedding`, then the
/// sparse vectors. `keys`: each key with its column type.
pub fn layout(keys: &[(String, String)], uris: bool) -> Vec<(String, Slot)> {
    let mut out = vec![
        ("id".to_string(), Slot::Id),
        ("document".to_string(), Slot::Document),
    ];
    if uris {
        out.push(("uri".into(), Slot::Uri));
    }
    let meta = |sparse: bool| {
        keys.iter()
            .filter(move |(_, t)| (t == "sparse_vector") == sparse)
            .map(move |(k, _)| {
                (
                    metadata_column(k),
                    Slot::Metadata {
                        key: k.clone(),
                        sparse,
                    },
                )
            })
    };
    out.extend(meta(false));
    out.push(("embedding".into(), Slot::Embedding));
    out.extend(meta(true));
    out
}

/// The read's columns with their types.
pub fn transfer_columns(
    layout: &[(String, Slot)],
    keys: &[(String, String)],
    dims: Option<u32>,
) -> Vec<TransferColumn> {
    layout
        .iter()
        .map(|(name, s)| {
            let type_name = match s {
                Slot::Id | Slot::Document | Slot::Uri => "string".to_string(),
                Slot::Embedding => dense_type(dims),
                Slot::Metadata { sparse: true, .. } => "sparse_vector".into(),
                Slot::Metadata { key, .. } => keys
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_default(),
                Slot::Computed => "float".into(),
            };
            TransferColumn {
                name: name.clone(),
                type_name,
                nullable: !matches!(s, Slot::Id | Slot::Embedding),
            }
        })
        .collect()
}

/// What `get` must include for these columns.
pub fn include(layout: &[(String, Slot)]) -> Vec<J> {
    let mut out = Vec::new();
    let mut add = |f: &str| {
        if !out.iter().any(|x: &J| x.as_str() == Some(f)) {
            out.push(J::Str(f.into()));
        }
    };
    for (_, s) in layout {
        match s {
            Slot::Document => add("documents"),
            Slot::Uri => add("uris"),
            Slot::Embedding => add("embeddings"),
            Slot::Metadata { .. } => add("metadatas"),
            Slot::Id | Slot::Computed => {}
        }
    }
    out
}

/// A metadata value as a cell (`None`: the record hasn't the key).
pub fn metadata_cell(v: Option<&J>) -> Cell {
    match v {
        None | Some(J::Null) => Cell::Null,
        Some(J::Bool(b)) => Cell::Bool(*b),
        Some(J::Num(n)) => {
            if let Some(i) = n.as_i64() {
                Cell::Int(i)
            } else if let Some(u) = n.as_u64() {
                Cell::UInt(u)
            } else {
                Cell::Float(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Some(J::Str(s)) => Cell::Text(s.clone()),
        Some(j) if is_sparse(j) => match sparse_cell(j) {
            serde_json::Value::String(s) => Cell::Json(s),
            other => Cell::Json(other.to_string()),
        },
        Some(j) => Cell::Json(j.compact()),
    }
}

fn text_cell(v: Option<&J>) -> Cell {
    match v {
        None | Some(J::Null) => Cell::Null,
        Some(J::Str(s)) => Cell::Text(s.clone()),
        Some(other) => Cell::Text(other.text()),
    }
}

fn embedding_cell(v: Option<&J>) -> Cell {
    let Some(v) = v.filter(|v| !matches!(v, J::Null)) else {
        return Cell::Null;
    };
    let nums: Option<Vec<f64>> = v.as_arr().and_then(|a| {
        a.iter()
            .map(|x| match x {
                J::Num(n) => n.as_f64(),
                _ => None,
            })
            .collect()
    });
    match nums {
        Some(n) => Cell::Text(vector::text(n)),
        None => Cell::Json(v.compact()),
    }
}

/// The rows of a `get` answer, in `layout`'s columns.
pub fn rows_of(answer: &J, layout: &[(String, Slot)]) -> Vec<Vec<Cell>> {
    let list = |k: &str| answer.get(k).and_then(J::as_arr).unwrap_or_default();
    let (ids, docs, uris, metas, embs) = (
        list("ids"),
        list("documents"),
        list("uris"),
        list("metadatas"),
        list("embeddings"),
    );
    (0..ids.len())
        .map(|i| {
            layout
                .iter()
                .map(|(_, s)| match s {
                    Slot::Id => text_cell(ids.get(i)),
                    Slot::Document => text_cell(docs.get(i)),
                    Slot::Uri => text_cell(uris.get(i)),
                    Slot::Embedding => embedding_cell(embs.get(i)),
                    Slot::Metadata { key, .. } => {
                        metadata_cell(metas.get(i).and_then(|m| m.get(key)))
                    }
                    Slot::Computed => Cell::Null,
                })
                .collect()
        })
        .collect()
}

/// A read's filter: Chroma's `where`, `where_document` and `ids`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ChromaFilter {
    pub fields: Obj,
}

/// The read's filter: `{"where": …, "where_document": …, "ids": […]}`, or
/// a `where` alone.
pub fn chroma_filter(j: J) -> Result<ChromaFilter> {
    let J::Obj(o) = j else {
        return Err(bad_filter());
    };
    let own = ["where", "where_document", "ids"];
    if o.iter().any(|(k, _)| own.contains(&k.as_str())) {
        if let Some((k, _)) = o.iter().find(|(k, _)| !own.contains(&k.as_str())) {
            return Err(Error::Query(format!(
                "el filtro de la lectura no puede tener «{k}»: solo where, where_document e ids"
            )));
        }
        return Ok(ChromaFilter { fields: o });
    }
    Ok(ChromaFilter {
        fields: vec![("where".into(), J::Obj(o))],
    })
}

pub fn bad_filter() -> Error {
    Error::Query(
        "el filtro de la lectura tiene que ser un filtro de Chroma en JSON, por ejemplo {\"where\": {\"color\": \"rojo\"}}".into(),
    )
}

/// A list Chroma keeps as one in metadata: every item a scalar of one type.
fn flat_list(items: &[J]) -> bool {
    let kind = |j: &J| match j {
        J::Str(_) => Some(0),
        J::Num(_) => Some(1),
        J::Bool(_) => Some(2),
        _ => None,
    };
    let first = items.first().and_then(kind);
    first.is_some() && items.iter().all(|i| kind(i) == first)
}

/// A cell as a metadata value (`None`: null). Metadata is flat: a JSON
/// object goes as its text (Chroma refuses objects), unless it's a sparse
/// vector; a list of one scalar type as a list, any other as its text; a
/// text as a text, even when it reads as JSON.
pub fn metadata_json(c: &Cell, column: &str, sparse: bool) -> Result<Option<J>> {
    let v = match c {
        Cell::Null => return Ok(None),
        Cell::Bool(b) => serde_json::Value::Bool(*b),
        Cell::Int(i) => serde_json::Value::from(*i),
        Cell::UInt(u) => serde_json::Value::from(*u),
        Cell::Float(f) => serde_json::Number::from_f64(*f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Cell::Decimal(s) => serde_json::from_str::<serde_json::Number>(s).map_or_else(
            |_| serde_json::Value::String(s.clone()),
            serde_json::Value::Number,
        ),
        Cell::Text(s) if !sparse => return Ok(Some(J::Str(s.clone()))),
        Cell::Json(s) if !sparse => {
            return Ok(match J::parse(s) {
                Ok(J::Null) => None,
                Ok(j @ J::Obj(_)) if crate::rows::is_sparse(&j) => {
                    Some(metadata_value(column, &j.cell(), true)?)
                }
                Ok(J::Arr(items)) if flat_list(&items) => Some(J::Arr(items)),
                Ok(other) => Some(J::Str(other.compact())),
                Err(_) => Some(J::Str(s.clone())),
            })
        }
        Cell::Json(s) => match serde_json::from_str::<serde_json::Value>(s) {
            Ok(v) if !v.is_null() => serde_json::Value::String(v.to_string()),
            Ok(_) => return Ok(None),
            Err(_) => serde_json::Value::String(s.clone()),
        },
        other => other.to_json(),
    };
    metadata_value(column, &v, sparse).map(Some)
}

/// A row as one record.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Record {
    pub id: Option<J>,
    pub document: Option<J>,
    pub uri: Option<J>,
    pub embedding: Option<J>,
    /// The metadata keys with a value…
    pub metadata: Obj,
    /// …and those the row gives as null.
    pub nulls: Vec<String>,
}

/// A row of `cols` as a record.
pub fn record_of(row: &[Cell], cols: &[(String, Slot)]) -> Result<Record> {
    let mut r = Record::default();
    for (c, (name, s)) in row.iter().zip(cols) {
        let given = !matches!(c, Cell::Null);
        match s {
            Slot::Id if given => r.id = Some(record_id(&c.to_json())?),
            Slot::Id | Slot::Computed => {}
            Slot::Document if given => r.document = Some(text_of_value(&c.to_json())),
            Slot::Uri if given => r.uri = Some(text_of_value(&c.to_json())),
            Slot::Document | Slot::Uri => {}
            Slot::Embedding if given => {
                let v = match c {
                    Cell::Text(t) | Cell::Json(t) => serde_json::Value::String(t.clone()),
                    other => other.to_json(),
                };
                r.embedding = Some(embedding(name, &v)?);
            }
            Slot::Embedding => {}
            Slot::Metadata { key, sparse } => match metadata_json(c, name, *sparse)? {
                Some(v) => r.metadata.push((key.clone(), v)),
                None => r.nulls.push(key.clone()),
            },
        }
    }
    Ok(r)
}

/// What records an `add` or `upsert` sends.
pub fn add_body(records: &[Record]) -> String {
    let any = |f: fn(&Record) -> bool| records.iter().any(f);
    let list = |f: fn(&Record) -> J| J::Arr(records.iter().map(f).collect());
    let mut fields: Vec<(&str, J)> = vec![
        ("ids", list(|r| r.id.clone().unwrap_or(J::Null))),
        (
            "embeddings",
            list(|r| r.embedding.clone().unwrap_or(J::Null)),
        ),
    ];
    if any(|r| r.document.is_some()) {
        fields.push(("documents", list(|r| r.document.clone().unwrap_or(J::Null))));
    }
    if any(|r| r.uri.is_some()) {
        fields.push(("uris", list(|r| r.uri.clone().unwrap_or(J::Null))));
    }
    if any(|r| !r.metadata.is_empty()) {
        fields.push((
            "metadatas",
            list(|r| {
                if r.metadata.is_empty() {
                    J::Null
                } else {
                    J::Obj(r.metadata.clone())
                }
            }),
        ));
    }
    J::Obj(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
    .compact()
}

/// What an `update` of existing records sends: only what each row gives (a
/// null metadata value removes the key; a null document, uri or embedding
/// is no change).
pub fn update_body(records: &[Record]) -> String {
    let any = |f: fn(&Record) -> bool| records.iter().any(f);
    let list = |f: fn(&Record) -> J| J::Arr(records.iter().map(f).collect());
    let mut fields: Vec<(&str, J)> = vec![("ids", list(|r| r.id.clone().unwrap_or(J::Null)))];
    if any(|r| r.embedding.is_some()) {
        fields.push((
            "embeddings",
            list(|r| r.embedding.clone().unwrap_or(J::Null)),
        ));
    }
    if any(|r| r.document.is_some()) {
        fields.push(("documents", list(|r| r.document.clone().unwrap_or(J::Null))));
    }
    if any(|r| r.uri.is_some()) {
        fields.push(("uris", list(|r| r.uri.clone().unwrap_or(J::Null))));
    }
    if any(|r| !r.metadata.is_empty() || !r.nulls.is_empty()) {
        fields.push((
            "metadatas",
            list(|r| {
                let mut m = r.metadata.clone();
                m.extend(r.nulls.iter().map(|k| (k.clone(), J::Null)));
                if m.is_empty() {
                    J::Null
                } else {
                    J::Obj(m)
                }
            }),
        ));
    }
    J::Obj(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
    .compact()
}

/// A record ready to be added: a new UUID when it has no id; its embedding,
/// or why not.
pub fn ready(mut r: Record, row: u64) -> Result<Record> {
    if r.embedding.is_none() {
        return Err(Error::Query(format!(
            "Fila {row}: Chroma necesita el embedding de cada registro, y la fila no lo trae"
        )));
    }
    r.id.get_or_insert_with(|| J::Str(uuid::Uuid::new_v4().to_string()));
    Ok(r)
}

impl ChromaSession {
    fn refuse_writes(&self) -> Result<()> {
        self.writable(crate::READ_ONLY_WRITE_RECORDS)
    }

    /// `POST …/<op>` on the collection of `info`.
    pub(crate) async fn op(&self, info: &Info, op: &str, body: &str) -> Result<J> {
        self.call(
            "POST",
            &format!("{}/{}/{op}", self.collections(), info.id),
            Some(body),
        )
        .await
    }

    /// Every page of the collection's records (`get` with `filter` and
    /// `include`), handed to `each`.
    pub(crate) async fn get_all(
        &self,
        info: &Info,
        filter: &Obj,
        include: &[J],
        limit: usize,
        mut each: impl FnMut(&J) -> Result<()>,
    ) -> Result<()> {
        let mut offset = 0usize;
        loop {
            let mut body: Obj = filter.clone();
            body.push(("include".into(), J::Arr(include.to_vec())));
            body.push(("limit".into(), J::Num(limit.into())));
            body.push(("offset".into(), J::Num(offset.into())));
            let page = self.op(info, "get", &J::Obj(body).compact()).await?;
            let n = page.get("ids").and_then(J::as_arr).map_or(0, <[J]>::len);
            each(&page)?;
            if n < limit {
                return Ok(());
            }
            offset += n;
        }
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let info = self.info(&spec.table.name).await?;
        let filter = crate::delta::read_filter(spec.filter.as_deref())?;
        let (where_, buckets) = (&filter.chroma.fields, filter.buckets.as_ref());
        let keep = |id: &J| buckets.is_none_or(|b| b.holds(id));
        let mut keys = metadata_keys(&info.raw, &J::Null);
        let cols = match spec.columns.as_deref() {
            Some(names) => names
                .iter()
                .map(|n| {
                    let key = n.strip_prefix("metadata.").unwrap_or(n);
                    let sparse = keys.iter().any(|(k, t)| k == key && t == "sparse_vector");
                    let t = if sparse { "sparse_vector" } else { "" };
                    (n.clone(), col_of(n, t))
                })
                .collect(),
            None => {
                // Every metadata key, and whether any record has a uri.
                let mut uris = false;
                let inc = [J::Str("metadatas".into()), J::Str("uris".into())];
                self.get_all(&info, where_, &inc, KEY_PAGE, |page| {
                    let ids = page.get("ids").and_then(J::as_arr).unwrap_or_default();
                    let metas = page
                        .get("metadatas")
                        .and_then(J::as_arr)
                        .unwrap_or_default();
                    let us = page.get("uris").and_then(J::as_arr).unwrap_or_default();
                    for (i, id) in ids.iter().enumerate() {
                        if !keep(id) {
                            continue;
                        }
                        uris |= us.get(i).is_some_and(|u| !matches!(u, J::Null));
                        for (k, v) in metas
                            .get(i)
                            .and_then(J::as_obj)
                            .map(Vec::as_slice)
                            .unwrap_or_default()
                        {
                            let seen = crate::rows::type_of(v);
                            match keys.iter_mut().find(|(n, _)| n == k) {
                                Some((_, t)) if seen == "array" || t.is_empty() => {
                                    *t = seen.to_string()
                                }
                                Some(_) => {}
                                None => keys.push((k.clone(), seen.to_string())),
                            }
                        }
                    }
                    Ok(())
                })
                .await?;
                keys.sort_by(|a, b| a.0.cmp(&b.0));
                layout(&keys, uris)
            }
        };
        let tcols = transfer_columns(&cols, &keys, dimension(&info.raw));
        sink.lock()
            .map_err(|_| Error::State("destino de lotes".into()))?
            .begin(&tcols)?;
        let inc = include(&cols);
        let mut builder = BatchBuilder::new();
        let whole = spec.columns.is_none();
        self.get_all(&info, where_, &inc, PAGE, |page| {
            let mut s = sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?;
            let ids = page.get("ids").and_then(J::as_arr).unwrap_or_default();
            let metas = page.get("metadatas").and_then(J::as_arr).unwrap_or_default();
            for (i, row) in rows_of(page, &cols).into_iter().enumerate() {
                if !ids.get(i).is_some_and(keep) {
                    continue;
                }
                if whole {
                    if let Some(k) = metas
                        .get(i)
                        .and_then(J::as_obj)
                        .and_then(|o| o.iter().map(|(k, _)| k).find(|k| !keys.iter().any(|(n, _)| n == *k)))
                    {
                        return Err(Error::Query(format!(
                            "el registro {} tiene la clave «{k}», que apareció mientras se copiaba (la colección cambió durante la copia); volvé a copiarla",
                            ids.get(i).map(J::text).unwrap_or_default()
                        )));
                    }
                }
                builder.push(row, &mut *s)?;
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

    /// The columns of a load, by name and type.
    pub(crate) fn load_columns(
        names: &[String],
        columns: &[TransferColumn],
    ) -> Vec<(String, Slot)> {
        names
            .iter()
            .map(|n| {
                let t = columns
                    .iter()
                    .find(|c| &c.name == n)
                    .map(|c| c.type_name.as_str())
                    .unwrap_or_default();
                (n.clone(), col_of(n, t))
            })
            .collect()
    }

    /// The most records a request may carry (the server's `max_batch_size`).
    pub(crate) async fn batch_limit(&self) -> usize {
        let checks = self
            .call(
                "GET",
                &format!("{}/pre-flight-checks", crate::paths::API),
                None,
            )
            .await
            .ok();
        checks
            .and_then(|c| c.get("max_batch_size").and_then(J::as_u64))
            .map_or(LOAD_RECORDS, |m| (m as usize).clamp(1, LOAD_RECORDS))
    }

    /// Sends `records` in requests of the batch limit and [`LOAD_BYTES`].
    pub(crate) async fn send_records(
        &self,
        info: &Info,
        op: &str,
        records: Vec<Record>,
        limit: usize,
    ) -> Result<()> {
        let mut chunk: Vec<Record> = Vec::new();
        let mut bytes = 0usize;
        for r in records {
            bytes += r.embedding.as_ref().map_or(0, |e| e.compact().len()) + 64;
            chunk.push(r);
            if chunk.len() >= limit || bytes >= LOAD_BYTES {
                self.send_chunk(info, op, &std::mem::take(&mut chunk))
                    .await?;
                bytes = 0;
            }
        }
        self.send_chunk(info, op, &chunk).await
    }

    async fn send_chunk(&self, info: &Info, op: &str, chunk: &[Record]) -> Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        let body = if op == "update" {
            update_body(chunk)
        } else {
            add_body(chunk)
        };
        self.op(info, op, &body).await.map(|_| ())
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
        let cols = Self::load_columns(&names, columns);
        if !cols.iter().any(|(_, s)| *s == Slot::Embedding) {
            return Err(Error::Unsupported(
                "Chroma necesita el embedding de cada registro: la carga no trae la columna «embedding»".into(),
            ));
        }
        let info = self.info(&spec.table.name).await?;
        let limit = self.batch_limit().await;
        let mut loaded = 0u64;
        while let Some(batch) = source.next().await {
            loaded = self.load_batch(&info, &cols, batch, loaded, limit).await?;
            progress(loaded);
        }
        Ok(loaded)
    }

    async fn load_batch(
        &self,
        info: &Info,
        cols: &[(String, Slot)],
        batch: RowBatch,
        loaded: u64,
        limit: usize,
    ) -> Result<u64> {
        let mut records = Vec::with_capacity(batch.rows.len());
        for (i, row) in batch.rows.iter().enumerate() {
            let n = loaded + i as u64 + 1;
            let r = record_of(row, cols).map_err(|e| Error::Query(format!("Fila {n}: {e}")))?;
            records.push(ready(r, n)?);
        }
        let n = records.len() as u64;
        self.send_records(info, "upsert", records, limit).await?;
        Ok(loaded + n)
    }

    /// Which of `ids` the collection has.
    pub(crate) async fn existing(&self, info: &Info, ids: &[J]) -> Result<Vec<J>> {
        let mut out = Vec::new();
        for chunk in ids.chunks(DELETE_BATCH) {
            let body = J::Obj(vec![
                ("ids".into(), J::Arr(chunk.to_vec())),
                ("include".into(), J::Arr(Vec::new())),
            ]);
            let answer = self.op(info, "get", &body.compact()).await?;
            out.extend(
                answer
                    .get("ids")
                    .and_then(J::as_arr)
                    .unwrap_or_default()
                    .iter()
                    .cloned(),
            );
        }
        Ok(out)
    }

    /// Deletes these ids, in requests of [`DELETE_BATCH`].
    pub(crate) async fn delete_ids(&self, info: &Info, ids: &[J]) -> Result<u64> {
        for chunk in ids.chunks(DELETE_BATCH) {
            let body = J::Obj(vec![("ids".into(), J::Arr(chunk.to_vec()))]);
            self.op(info, "delete", &body.compact()).await?;
        }
        Ok(ids.len() as u64)
    }

    /// Every record's id.
    async fn all_ids(&self, info: &Info) -> Result<Vec<J>> {
        let mut ids = Vec::new();
        self.get_all(info, &Obj::new(), &[], KEY_PAGE, |page| {
            ids.extend(
                page.get("ids")
                    .and_then(J::as_arr)
                    .unwrap_or_default()
                    .iter()
                    .cloned(),
            );
            Ok(())
        })
        .await?;
        Ok(ids)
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
        if spec.mode.needs_key() && !(spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id"))
        {
            return Err(Error::Unsupported(
                "Chroma actualiza registros por su id: la clave tiene que ser la columna «id»"
                    .into(),
            ));
        }
        let cols = Self::load_columns(&spec.columns, columns);
        let info = self.info(&spec.table.name).await?;
        let limit = self.batch_limit().await;
        let mut out = WriteResult::default();
        if spec.mode == WriteMode::Replace {
            let ids = self.all_ids(&info).await?;
            out.deleted = self.delete_ids(&info, &ids).await?;
        }
        let mut done = 0u64;
        let mut kept_fields = false;
        while let Some(batch) = source.next().await {
            let mut rows = Vec::with_capacity(batch.rows.len());
            for (i, row) in batch.rows.iter().enumerate() {
                let r = record_of(row, &cols)
                    .map_err(|e| Error::Query(format!("Fila {}: {e}", done + i as u64 + 1)))?;
                rows.push(r);
            }
            let ids: Vec<J> = rows.iter().filter_map(|r| r.id.clone()).collect();
            let found = match spec.mode {
                WriteMode::Replace => Vec::new(),
                _ => self.existing(&info, &ids).await?,
            };
            match spec.mode {
                // The import's "insert only the new rows" isn't one of this
                // engine's modes: the app looks the keys up itself.
                WriteMode::InsertNew => {
                    return Err(Error::Unsupported(
                        "Chroma no escribe en modo «insertar solo las filas nuevas»".into(),
                    ));
                }
                WriteMode::Insert | WriteMode::Replace => {
                    if let Some(id) = found.first() {
                        return Err(Error::Query(format!(
                            "el registro {} ya existe: «Insertar» no cambia registros que ya están (usá «Actualizar o insertar»){}",
                            id.text(),
                            written(&out)
                        )));
                    }
                    let mut adds = Vec::with_capacity(rows.len());
                    for (i, r) in rows.into_iter().enumerate() {
                        adds.push(ready(r, done + i as u64 + 1)?);
                    }
                    let n = adds.len() as u64;
                    self.send_records(&info, "add", adds, limit)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.inserted += n;
                }
                WriteMode::Update | WriteMode::Upsert => {
                    let (mut updates, mut adds) = (Vec::new(), Vec::new());
                    for (i, r) in rows.into_iter().enumerate() {
                        let Some(id) = r.id.clone() else {
                            return Err(Error::Query(format!(
                                "una fila no tiene id: «Actualizar» va por el id de cada registro{}",
                                written(&out)
                            )));
                        };
                        if found.contains(&id) {
                            kept_fields |= cols.iter().any(|(_, s)| match s {
                                Slot::Document => r.document.is_none(),
                                Slot::Uri => r.uri.is_none(),
                                Slot::Embedding => r.embedding.is_none(),
                                _ => false,
                            });
                            updates.push(r);
                        } else if spec.mode == WriteMode::Upsert {
                            adds.push(ready(r, done + i as u64 + 1)?);
                        }
                    }
                    let (u, a) = (updates.len() as u64, adds.len() as u64);
                    self.send_records(&info, "update", updates, limit)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.updated += u;
                    self.send_records(&info, "add", adds, limit)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.inserted += a;
                }
            }
            done += batch.rows.len() as u64;
            progress(done);
        }
        if kept_fields {
            out.notes.push(
                "Chroma no quita el documento, la uri ni el embedding de un registro: un valor nulo los dejó como estaban."
                    .into(),
            );
        }
        Ok(out)
    }
}

/// What a failing write already wrote, for its message.
fn written(out: &WriteResult) -> String {
    let n = out.inserted + out.updated;
    if n == 0 && out.deleted == 0 {
        String::new()
    } else {
        format!(
            " (Chroma no tiene transacciones: ya se escribieron {n} registros{})",
            if out.deleted > 0 {
                format!(" y se borraron {}", out.deleted)
            } else {
                String::new()
            }
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    const PAGE_ANSWER: &str = r##"{"ids":["a","b"],
      "documents":["uno",null],"uris":[null,"s3://b"],
      "embeddings":[[0.5,1.0],[2.0,-1.0]],
      "metadatas":[{"n":1,"t":"x","f":1.5,"ok":true,"tags":["p","q"],"sp":{"#type":"sparse_vector","indices":[1],"values":[0.5]}},null],
      "include":["documents","uris","embeddings","metadatas"]}"##;

    fn keys() -> Vec<(String, String)> {
        [
            ("f", "float"),
            ("n", "integer"),
            ("ok", "boolean"),
            ("sp", "sparse_vector"),
            ("t", "string"),
            ("tags", "array"),
            ("id", "string"),
        ]
        .iter()
        .map(|(k, t)| (k.to_string(), t.to_string()))
        .collect()
    }

    #[test]
    fn the_whole_collection_s_columns() {
        let cols = layout(&keys(), true);
        let names: Vec<&str> = cols.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "id",
                "document",
                "uri",
                "f",
                "n",
                "ok",
                "t",
                "tags",
                "metadata.id",
                "embedding",
                "sp"
            ]
        );
        let t = transfer_columns(&cols, &keys(), Some(2));
        let ty = |n: &str| t.iter().find(|c| c.name == n).unwrap().type_name.clone();
        assert_eq!(ty("id"), "string");
        assert_eq!(ty("embedding"), "vector(2)");
        assert_eq!(ty("sp"), "sparse_vector");
        assert_eq!(ty("n"), "integer");
        assert!(!t[0].nullable);
        assert_eq!(
            include(&cols),
            [
                J::Str("documents".into()),
                J::Str("uris".into()),
                J::Str("metadatas".into()),
                J::Str("embeddings".into())
            ]
        );
        // Without uris, no uri column.
        assert!(!layout(&keys(), false).iter().any(|(n, _)| n == "uri"));
    }

    #[test]
    fn a_page_as_typed_rows() {
        let cols = layout(&keys(), true);
        let rows = rows_of(&j(PAGE_ANSWER), &cols);
        assert_eq!(rows.len(), 2);
        let at = |n: &str| cols.iter().position(|(c, _)| c == n).unwrap();
        let a = &rows[0];
        assert_eq!(a[at("id")], Cell::Text("a".into()));
        assert_eq!(a[at("document")], Cell::Text("uno".into()));
        assert_eq!(a[at("uri")], Cell::Null);
        assert_eq!(a[at("n")], Cell::Int(1));
        assert_eq!(a[at("f")], Cell::Float(1.5));
        assert_eq!(a[at("ok")], Cell::Bool(true));
        assert_eq!(a[at("tags")], Cell::Json(r#"["p","q"]"#.into()));
        assert_eq!(a[at("embedding")], Cell::Text("[0.5,1]".into()));
        assert_eq!(
            a[at("sp")],
            Cell::Json(r#"{"indices":[1],"values":[0.5]}"#.into())
        );
        let b = &rows[1];
        assert_eq!(b[at("uri")], Cell::Text("s3://b".into()));
        assert_eq!(b[at("n")], Cell::Null);
        assert_eq!(b[at("document")], Cell::Null);
    }

    #[test]
    fn rows_read_back_as_the_records_they_were() {
        let cols = layout(&keys(), true);
        let rows = rows_of(&j(PAGE_ANSWER), &cols);
        let a = record_of(&rows[0], &cols).unwrap();
        assert_eq!(a.id, Some(J::Str("a".into())));
        assert_eq!(a.document, Some(J::Str("uno".into())));
        assert_eq!(a.uri, None);
        assert_eq!(a.embedding.as_ref().unwrap().compact(), "[0.5,1]");
        let meta = J::Obj(a.metadata.clone()).compact();
        assert_eq!(
            meta,
            r##"{"f":1.5,"n":1,"ok":true,"t":"x","tags":["p","q"],"sp":{"#type":"sparse_vector","indices":[1],"values":[0.5]}}"##
        );
        assert_eq!(a.nulls, ["id"]);
        let b = record_of(&rows[1], &cols).unwrap();
        assert!(b.metadata.is_empty());
        let body = j(&add_body(&[a.clone(), b.clone()]));
        assert_eq!(body.get("ids").unwrap().compact(), r#"["a","b"]"#);
        assert_eq!(
            body.get("embeddings").unwrap().compact(),
            "[[0.5,1],[2,-1]]"
        );
        assert_eq!(body.get("documents").unwrap().compact(), r#"["uno",null]"#);
        assert_eq!(body.get("uris").unwrap().compact(), r#"[null,"s3://b"]"#);
        assert_eq!(
            body.at(&["metadatas"]).and_then(J::as_arr).unwrap()[1],
            J::Null
        );
        // An update sends the nulls of metadata keys, never of the rest.
        let up = j(&update_body(&[b]));
        assert_eq!(
            up.get("metadatas").unwrap().compact(),
            r#"[{"f":null,"n":null,"ok":null,"t":null,"tags":null,"id":null,"sp":null}]"#
        );
        assert!(up.get("documents").is_none());
    }

    #[test]
    fn a_record_needs_its_embedding_and_gets_an_id() {
        let cols = vec![("embedding".to_string(), Slot::Embedding)];
        let r = record_of(&[Cell::Text("[1,2]".into())], &cols).unwrap();
        let r = ready(r, 1).unwrap();
        assert!(crate::paths::is_uuid(&r.id.unwrap().text()));
        let r = record_of(&[Cell::Null], &cols).unwrap();
        assert!(ready(r, 3).unwrap_err().to_string().contains("Fila 3"));
        // Other engines' cells: a UUID or number id, a pgvector sparse vector.
        let cols = vec![
            ("id".to_string(), Slot::Id),
            (
                "sp".to_string(),
                Slot::Metadata {
                    key: "sp".into(),
                    sparse: true,
                },
            ),
        ];
        let r = record_of(&[Cell::UInt(7), Cell::Text("{1:0.5}/3".into())], &cols).unwrap();
        assert_eq!(r.id, Some(J::Str("7".into())));
        assert_eq!(
            J::Obj(r.metadata).compact(),
            r##"{"sp":{"#type":"sparse_vector","indices":[0],"values":[0.5]}}"##
        );
    }

    /// Other engines' cells as flat metadata: JSON objects as their text
    /// (Chroma refuses objects), lists of one scalar type as lists, other
    /// lists as their text, and text as text even when it reads as JSON.
    #[test]
    fn other_engines_cells_as_flat_metadata() {
        let meta = |c: Cell| metadata_json(&c, "m", false).unwrap();
        assert_eq!(
            meta(Cell::Json(r#"{"a": 1, "tags": ["x"]}"#.into())),
            Some(J::Str(r#"{"a":1,"tags":["x"]}"#.into()))
        );
        assert_eq!(meta(Cell::Json("{}".into())), Some(J::Str("{}".into())));
        assert_eq!(
            meta(Cell::Json("[1, 2]".into())).unwrap().compact(),
            "[1,2]"
        );
        assert_eq!(
            meta(Cell::Json("[0.5,0.25,1]".into())).unwrap().compact(),
            "[0.5,0.25,1]"
        );
        assert_eq!(
            meta(Cell::Json(r#"[1, "a"]"#.into())),
            Some(J::Str(r#"[1,"a"]"#.into()))
        );
        assert_eq!(
            meta(Cell::Json("[[1, 2]]".into())),
            Some(J::Str("[[1,2]]".into()))
        );
        assert_eq!(meta(Cell::Json("null".into())), None);
        assert_eq!(
            meta(Cell::Text("[1,2]".into())),
            Some(J::Str("[1,2]".into()))
        );
        assert_eq!(
            meta(Cell::Text(r#"{"a":1}"#.into())),
            Some(J::Str(r#"{"a":1}"#.into()))
        );
        assert_eq!(meta(Cell::Int(3)), Some(J::Num(3.into())));
        // A sparse vector of another engine is still one.
        assert_eq!(
            meta(Cell::Json(r#"{"indices":[1],"values":[0.5]}"#.into()))
                .unwrap()
                .compact(),
            r##"{"#type":"sparse_vector","indices":[1],"values":[0.5]}"##
        );
    }

    #[test]
    fn the_read_filter_is_chromas() {
        let f = chroma_filter(j(r#"{"color":"rojo"}"#)).unwrap();
        assert_eq!(J::Obj(f.fields).compact(), r#"{"where":{"color":"rojo"}}"#);
        let f = chroma_filter(j(r#"{"where_document":{"$contains":"x"},"ids":["a"]}"#)).unwrap();
        assert_eq!(f.fields.len(), 2);
        assert!(chroma_filter(j(r#"{"where":{},"limit":3}"#)).is_err());
        assert!(chroma_filter(j("[1]")).is_err());
    }
}
