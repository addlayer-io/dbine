//! Bulk transfer (see `dbine_driver::transfer`) and the notebook's write
//! cell (`dbine_driver::write`) for Pinecone, in the tab's namespace.
//!
//! - **Reading** lists the namespace's ids a page at a time and fetches
//!   their records ([`crate::records`]). With a filter (a Pinecone metadata
//!   filter, JSON) it fetches by metadata, page by page; where the server
//!   has no fetch by metadata (Pinecone Local, a pod index) it queries a
//!   fixed vector with the filter for the ids, at most [`QUERY_IDS`], and
//!   refuses a read that may hold more. A pod index without a filter is
//!   read the same way. Without asked-for columns, a first pass gathers
//!   every metadata key (the indexed ones first, then in order of
//!   appearance), so the read hands over every field (a key that shows up
//!   only during the copy fails the read: the index changed meanwhile).
//!   Columns: `id`, the metadata keys (one named like `id` or a vector is
//!   `metadata.<key>`) and the index's vectors. Cells: the id is text;
//!   metadata keep their JSON type (a list of text as its JSON); a missing
//!   key is a null cell (Pinecone keeps no nulls); a dense vector is its
//!   JSON array text, a sparse one its JSON.
//! - **Loading** upserts [`LOAD_RECORDS`] records or [`LOAD_BYTES`] per
//!   request (Pinecone takes 1,000 and 2 MB), after waiting for an index
//!   just created to be ready. `id` is the record's id (a row without one
//!   gets a new UUID), `values` and `sparse_values` (or a column typed as a
//!   vector of either kind) its vectors, the rest metadata: text, numbers,
//!   booleans and lists of text as they are, dates and decimals as text,
//!   other JSON as its text, nulls left out. Pinecone has no transactions:
//!   what was loaded before a failure stays.
//! - **Writing by mode** goes by `id`, the only key Pinecone has: Insert
//!   checks none of the batch's ids exists, Update and Upsert fetch the
//!   records that exist and write them again with the given metadata keys
//!   (a null removes the key) and vectors (a null sparse vector is
//!   dropped; a dense index's record keeps a vector), Upsert inserts the
//!   rest, Replace deletes the namespace's records and loads.

use crate::edit::{dense_value, metadata_value, record_json, sparse_of};
use crate::index::{metadata_column, observed_type, IndexInfo, VectorType, ID, SPARSE, VALUES};
use crate::PineconeSession;
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, Cell, Progress, ReadSpec, RowBatch, TransferColumn,
};
use dbine_driver::{vector, Error, LoadSpec, Result, WriteMode, WriteResult, WriteSpec};
use dbine_driver_elasticsearch::json::{Obj, J};

/// A query's `topK` when it asks only for ids (Pinecone's limit).
pub const QUERY_IDS: usize = 10_000;
/// Records per fetch-by-metadata page.
pub const METADATA_PAGE: usize = 1_000;
/// Records per upsert…
pub const LOAD_RECORDS: usize = 1_000;
/// …and bytes of request body (Pinecone takes 2 MB).
pub const LOAD_BYTES: usize = 1_800_000;

/// What a column of the transfer is.
#[derive(Debug, Clone, PartialEq)]
pub enum Col {
    Id,
    Metadata(String),
    /// A metadata key a PostgreSQL text array fills: its literal (`{a,b}`)
    /// is a list of texts.
    TextList(String),
    Values,
    Sparse,
    /// A document index's dense vector field, by its name.
    DenseField(String),
    /// A document index's sparse vector field.
    SparseField(String),
}

/// What column `name` is on a document index: `_id`, a vector field (the
/// schema's, or a column typed as a vector), or any other field.
pub fn doc_col(info: &IndexInfo, name: &str, type_name: Option<&str>) -> Col {
    if name == crate::index::DOC_ID {
        return Col::Id;
    }
    let declared = info
        .fields()
        .into_iter()
        .find(|(k, _)| *k == name)
        .and_then(|(_, v)| v.get("type").and_then(J::as_str).map(str::to_string));
    match declared.as_deref() {
        Some("dense_vector") => Col::DenseField(name.into()),
        Some("sparse_vector") => Col::SparseField(name.into()),
        Some(_) => Col::Metadata(name.into()),
        None => match col_of(name, type_name) {
            Col::Values => Col::DenseField(name.into()),
            Col::Sparse => Col::SparseField(name.into()),
            // `id` is a field like any other on a document index.
            Col::Id => Col::Metadata(name.into()),
            other => other,
        },
    }
}

/// A dense vector as a cell: its canonical JSON array text.
fn dense_cell_of(v: Option<&J>) -> Cell {
    match crate::rows::some_vector(v).and_then(J::as_arr) {
        Some(a) => {
            let nums: Option<Vec<f64>> = a
                .iter()
                .map(|x| match x {
                    J::Num(n) => n.as_f64(),
                    _ => None,
                })
                .collect();
            nums.map_or(Cell::Null, |n| Cell::Text(vector::text(n)))
        }
        None => Cell::Null,
    }
}

/// What column `name` is: `id`, a vector (by its name, or a vector type),
/// or metadata (a list of texts from a PostgreSQL text array).
pub fn col_of(name: &str, type_name: Option<&str>) -> Col {
    match name {
        ID => return Col::Id,
        VALUES => return Col::Values,
        SPARSE => return Col::Sparse,
        _ => {}
    }
    let list = type_name.is_some_and(text_array);
    if let Some(k) = name.strip_prefix("metadata.") {
        return if list {
            Col::TextList(k.to_string())
        } else {
            Col::Metadata(k.to_string())
        };
    }
    match type_name.and_then(crate::ddl::vector_type) {
        Some(v) if v.kind == crate::ddl::VecKind::Sparse => Col::Sparse,
        Some(_) => Col::Values,
        None if list => Col::TextList(name.to_string()),
        None => Col::Metadata(name.to_string()),
    }
}

/// A PostgreSQL array of texts, as its catalog spells it (`text[]`,
/// `character varying(20)[]`, `_text`).
fn text_array(type_name: &str) -> bool {
    let t = type_name.trim().to_ascii_lowercase();
    let Some(element) = t.strip_suffix("[]").or_else(|| t.strip_prefix('_')) else {
        return false;
    };
    [
        "text",
        "varchar",
        "character",
        "char",
        "bpchar",
        "citext",
        "name",
        "uuid",
    ]
    .iter()
    .any(|p| element.starts_with(p))
}

/// The texts of a one-dimensional PostgreSQL array literal (`{a,"b c",NULL}`,
/// its NULLs left out: a Pinecone list holds texts only); `None` when it
/// isn't one.
fn pg_text_list(s: &str) -> Option<Vec<J>> {
    let inner = s.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while chars.peek().is_some() {
        let mut item = String::new();
        let quoted = chars.peek() == Some(&'"');
        if quoted {
            chars.next();
            loop {
                match chars.next()? {
                    '\\' => item.push(chars.next()?),
                    '"' => break,
                    c => item.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                // A nested array or a quote inside a bare item: not one list.
                if matches!(c, '{' | '}' | '"') {
                    return None;
                }
                item.push(c);
                chars.next();
            }
            item = item.trim().to_string();
        }
        match chars.next() {
            None | Some(',') => {}
            Some(_) => return None,
        }
        if quoted || !item.eq_ignore_ascii_case("NULL") {
            out.push(J::Str(item));
        }
    }
    Some(out)
}

/// The read's columns: the asked ones, or `id`, `keys` and the vectors.
pub fn layout(info: &IndexInfo, keys: &[String], asked: Option<&[String]>) -> Vec<(String, Col)> {
    if info.document {
        return match asked {
            Some(names) => names
                .iter()
                .map(|n| (n.clone(), doc_col(info, n, None)))
                .collect(),
            None => {
                let mut out = vec![(crate::index::DOC_ID.to_string(), Col::Id)];
                for (k, _) in info.fields() {
                    out.push((k.to_string(), doc_col(info, k, None)));
                }
                for k in keys {
                    if !out.iter().any(|(n, _)| n == k) {
                        out.push((k.clone(), Col::Metadata(k.clone())));
                    }
                }
                out
            }
        };
    }
    match asked {
        Some(names) => names.iter().map(|n| (n.clone(), col_of(n, None))).collect(),
        None => {
            let mut out = vec![(ID.to_string(), Col::Id)];
            out.extend(
                keys.iter()
                    .map(|k| (metadata_column(k), Col::Metadata(k.clone()))),
            );
            if info.vector_type == VectorType::Dense {
                out.push((VALUES.into(), Col::Values));
            }
            if info.has_sparse() {
                out.push((SPARSE.into(), Col::Sparse));
            }
            out
        }
    }
}

/// A metadata value as a cell: a missing key is a null cell.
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
        Some(j) => Cell::Json(j.compact()),
    }
}

/// A record as a row of `layout`'s columns.
pub fn row_of(r: &J, layout: &[(String, Col)]) -> Vec<Cell> {
    layout
        .iter()
        .map(|(_, c)| match c {
            Col::Id => r.get("id").map_or(Cell::Null, |i| Cell::Text(i.text())),
            Col::Metadata(k) | Col::TextList(k) => metadata_cell(r.at(&["metadata", k])),
            Col::Values => dense_cell_of(r.get("values")),
            Col::Sparse => crate::rows::some_vector(r.get("sparseValues"))
                .map_or(Cell::Null, |s| Cell::Json(crate::rows::sparse_text(s))),
            Col::DenseField(k) => dense_cell_of(r.at(&["metadata", k])),
            Col::SparseField(k) => crate::rows::some_vector(r.at(&["metadata", k]))
                .map_or(Cell::Null, |s| Cell::Json(crate::rows::sparse_text(s))),
        })
        .collect()
}

/// The read's columns with their types: the first value's for metadata,
/// the index's for its vectors.
pub fn transfer_columns(
    layout: &[(String, Col)],
    info: &IndexInfo,
    types: &[(String, &'static str)],
) -> Vec<TransferColumn> {
    layout
        .iter()
        .map(|(name, c)| {
            let type_name = match c {
                Col::Id => "string".to_string(),
                Col::Metadata(k) | Col::TextList(k) => types
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, t)| t.to_string())
                    .unwrap_or_default(),
                Col::Values => match info.dimension {
                    Some(d) => format!("vector({d})"),
                    None => "vector".into(),
                },
                Col::Sparse | Col::SparseField(_) => "sparse_vector".into(),
                Col::DenseField(k) => match info
                    .fields()
                    .into_iter()
                    .find(|(n, _)| n == k)
                    .and_then(|(_, f)| f.get("dimension").and_then(J::as_u64))
                {
                    Some(d) => format!("vector({d})"),
                    None => "vector".into(),
                },
            };
            TransferColumn {
                name: name.clone(),
                type_name,
                nullable: !matches!(c, Col::Id),
            }
        })
        .collect()
}

/// The read's filter: a Pinecone metadata filter, as JSON.
pub fn read_filter(filter: Option<&str>) -> Result<Option<J>> {
    match filter.map(str::trim).filter(|f| !f.is_empty()) {
        None => Ok(None),
        Some(f) => match J::parse(f) {
            Ok(j @ J::Obj(_)) => Ok(Some(j)),
            _ => Err(Error::Query(
                "el filtro de la lectura tiene que ser un filtro de metadata de Pinecone en JSON, por ejemplo {\"genre\": {\"$eq\": \"drama\"}}".into(),
            )),
        },
    }
}

/// A cell as a metadata value (`None`: null, left out).
pub fn metadata_json(c: &Cell) -> Option<J> {
    let j = match c {
        Cell::Null => return None,
        Cell::Bool(b) => J::Bool(*b),
        Cell::Int(i) => J::Num((*i).into()),
        Cell::UInt(u) => J::Num((*u).into()),
        Cell::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Num),
        Cell::Decimal(s) => s
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| J::Str(s.clone()), J::Num),
        Cell::Text(s)
        | Cell::Date(s)
        | Cell::Time(s)
        | Cell::DateTime(s)
        | Cell::DateTimeTz(s)
        | Cell::Uuid(s) => J::Str(s.clone()),
        Cell::Json(s) => J::parse(s).unwrap_or_else(|_| J::Str(s.clone())),
        Cell::Bytes(_) => match c.to_json() {
            serde_json::Value::String(s) => J::Str(s),
            other => J::from_cell(&other),
        },
    };
    metadata_value(&j)
}

/// A cell as a vector (`None`: null).
fn vector_json(c: &Cell, sparse: bool, column: &str) -> Result<Option<J>> {
    let text = match c {
        Cell::Null => return Ok(None),
        Cell::Text(s) | Cell::Json(s) => s,
        _ => {
            return Err(Error::Query(format!(
                "«{column}»: un vector llega como texto JSON, por ejemplo [0.1, 0.2]."
            )))
        }
    };
    if sparse {
        // Another engine's sparse vector comes as its text (pgvector's
        // isn't JSON): Pinecone's own form from it.
        let j = J::parse(text).unwrap_or_else(|_| J::Str(text.clone()));
        return sparse_of(&j).map(Some).ok_or_else(|| {
            Error::Query(format!(
                "«{column}»: un vector disperso es {{\"indices\": […], \"values\": […]}}."
            ))
        });
    }
    dense_value(column, &serde_json::Value::String(text.clone()))
}

/// A row's parts: its id (`None`: none), its metadata keys (`None`: the
/// cell was null), and its vectors (`None`: not a column of the write;
/// `Some(None)`: null).
pub struct Parts {
    pub id: Option<J>,
    pub metadata: Vec<(String, Option<J>)>,
    pub values: Option<Option<J>>,
    pub sparse: Option<Option<J>>,
}

/// A row as a record's parts.
pub fn parts_of(row: &[Cell], cols: &[(String, Col)]) -> Result<Parts> {
    let mut p = Parts {
        id: None,
        metadata: Vec::new(),
        values: None,
        sparse: None,
    };
    for (c, (name, col)) in row.iter().zip(cols) {
        match col {
            Col::Id => {
                p.id = match c {
                    Cell::Null => None,
                    other => Some(crate::edit::record_id(&other.to_json())?),
                }
            }
            Col::Metadata(k) => p.metadata.push((k.clone(), metadata_json(c))),
            Col::TextList(k) => {
                let list = match c {
                    Cell::Text(s) => pg_text_list(s).map(J::Arr),
                    _ => None,
                };
                p.metadata
                    .push((k.clone(), list.or_else(|| metadata_json(c))));
            }
            Col::Values => p.values = Some(vector_json(c, false, name)?),
            Col::Sparse => p.sparse = Some(vector_json(c, true, name)?),
            Col::DenseField(k) => p.metadata.push((k.clone(), vector_json(c, false, name)?)),
            Col::SparseField(k) => p.metadata.push((k.clone(), vector_json(c, true, name)?)),
        }
    }
    Ok(p)
}

/// The record a load writes: the row's parts, a new UUID without an id.
pub fn new_record(p: Parts) -> J {
    let id =
        p.id.unwrap_or_else(|| J::Str(uuid::Uuid::new_v4().to_string()));
    let metadata: Obj = p
        .metadata
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect();
    record_json(id, metadata, p.values.flatten(), p.sparse.flatten())
}

/// An existing record with a write's parts on it.
pub fn merged(existing: &J, p: Parts) -> Result<J> {
    let id =
        p.id.clone()
            .or_else(|| existing.get("id").cloned())
            .unwrap_or(J::Null);
    let mut metadata: Obj = existing
        .get("metadata")
        .and_then(J::as_obj)
        .cloned()
        .unwrap_or_default();
    for (k, v) in p.metadata {
        match v {
            Some(v) => match metadata.iter_mut().find(|(n, _)| *n == k) {
                Some(slot) => slot.1 = v,
                None => metadata.push((k, v)),
            },
            None => metadata.retain(|(n, _)| *n != k),
        }
    }
    let values = match p.values {
        Some(Some(v)) => Some(v),
        Some(None) if crate::rows::some_vector(existing.get("values")).is_some() => {
            return Err(Error::Query(format!(
                "el registro {} no se queda sin su vector denso: Pinecone no deja un registro de un índice denso sin vector",
                id.text()
            )))
        }
        _ => crate::rows::some_vector(existing.get("values")).cloned(),
    };
    let sparse = match p.sparse {
        Some(s) => s,
        None => crate::rows::some_vector(existing.get("sparseValues")).cloned(),
    };
    Ok(record_json(id, metadata, values, sparse))
}

/// What a failing write already wrote, as its own line (empty when
/// nothing was): the UI translates a message line by line.
fn written(out: &WriteResult) -> String {
    let n = out.inserted + out.updated;
    if out.deleted > 0 {
        format!(
            "\nPinecone no tiene transacciones: ya se borraron {} registros y se escribieron {n}.",
            out.deleted
        )
    } else if n > 0 {
        format!("\nPinecone no tiene transacciones: ya se escribieron {n} registros.")
    } else {
        String::new()
    }
}

fn with_written(e: Error, out: &WriteResult) -> Error {
    let w = written(out);
    if w.is_empty() {
        e
    } else {
        // The written count goes on its own line.
        Error::Query(format!("{e}{w}"))
    }
}

fn lock_err() -> Error {
    Error::State("destino de lotes".into())
}

impl PineconeSession {
    pub(crate) fn refuse_writes(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir registros.".into(),
            ));
        }
        Ok(())
    }

    /// The tab's namespace in a body.
    fn with_ns(&self, mut body: Obj) -> J {
        if !self.namespace.is_empty() {
            body.push(("namespace".into(), J::Str(self.namespace.clone())));
        }
        J::Obj(body)
    }

    /// The ids of the records nearest to a fixed vector that pass `filter`,
    /// at most [`QUERY_IDS`]: the read of a pod index, or of a filter where
    /// the server has no fetch by metadata.
    async fn query_ids(&self, info: &IndexInfo, filter: Option<&J>) -> Result<Vec<String>> {
        let mut body = crate::records::fixed_query(info, &self.namespace, 1, filter)?;
        if let J::Obj(o) = &mut body {
            for (k, v) in o.iter_mut() {
                match k.as_str() {
                    "topK" => *v = J::Num(QUERY_IDS.into()),
                    "includeValues" | "includeMetadata" => *v = J::Bool(false),
                    _ => {}
                }
            }
        }
        let answer = self
            .data_call(info, "POST", "/query", Some(&body.compact()))
            .await?;
        let ids: Vec<String> = answer
            .get("matches")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|m| m.get("id").and_then(J::as_str).map(str::to_string))
            .collect();
        if ids.len() >= QUERY_IDS {
            return Err(Error::Unsupported(if filter.is_some() {
                format!(
                    "el índice «{}» no se puede leer entero: Pinecone no lista sus ids por metadata en este servidor y una búsqueda da a lo sumo {QUERY_IDS} registros",
                    info.name
                )
            } else {
                format!(
                    "el índice «{}» no se puede leer entero: Pinecone no lista los ids de un índice de pods y una búsqueda da a lo sumo {QUERY_IDS} registros",
                    info.name
                )
            }));
        }
        Ok(ids)
    }

    /// Every record of the tab's namespace (that passes `filter`), a page at
    /// a time.
    pub(crate) async fn scan(
        &self,
        info: &IndexInfo,
        filter: Option<&J>,
        mut each: impl FnMut(Vec<J>) -> Result<()>,
    ) -> Result<()> {
        if info.document {
            return self.scan_documents(info, filter, each).await;
        }
        let ns = self.namespace.clone();
        if filter.is_none() && info.lists() {
            let mut token: Option<String> = None;
            loop {
                let (ids, next) = self
                    .list_page(info, &ns, None, crate::records::LIST_PAGE, token.as_deref())
                    .await?;
                each(self.fetch(info, &ns, &ids).await?)?;
                match next {
                    Some(t) if !ids.is_empty() => token = Some(t),
                    _ => return Ok(()),
                }
            }
        }
        if let (Some(f), true) = (filter, info.lists()) {
            let mut token: Option<String> = None;
            loop {
                let mut body: Obj = vec![
                    ("filter".into(), f.clone()),
                    ("limit".into(), J::Num(METADATA_PAGE.into())),
                ];
                if let Some(t) = &token {
                    body.push(("paginationToken".into(), J::Str(t.clone())));
                }
                let answer = match self
                    .data_call(
                        info,
                        "POST",
                        "/vectors/fetch_by_metadata",
                        Some(&self.with_ns(body).compact()),
                    )
                    .await
                {
                    Ok(a) => a,
                    // A server without it (Pinecone Local): the query's way.
                    Err(e) if token.is_none() && no_endpoint(&e) => break,
                    Err(e) => return Err(e),
                };
                let records: Vec<J> = answer
                    .get("vectors")
                    .and_then(J::as_obj)
                    .map(|m| m.iter().map(|(_, r)| r.clone()).collect())
                    .unwrap_or_default();
                each(records)?;
                match answer.at(&["pagination", "next"]).and_then(J::as_str) {
                    Some(t) if !t.is_empty() => token = Some(t.to_string()),
                    _ => return Ok(()),
                }
            }
        }
        let ids = self.query_ids(info, filter).await?;
        for chunk in ids.chunks(crate::records::LIST_PAGE) {
            each(self.fetch(info, &ns, chunk).await?)?;
        }
        Ok(())
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let info = self.index(&spec.table.name, true).await?;
        let filter = crate::delta::read_filter(spec.filter.as_deref())?;
        let (pfilter, buckets) = (filter.pinecone.as_ref(), filter.buckets.as_ref());
        let asked = spec.columns.as_deref();
        // Without asked-for columns: every metadata key, indexed ones first.
        let mut keys: Vec<String> = Vec::new();
        let mut types: Vec<(String, &'static str)> = Vec::new();
        if asked.is_none() {
            keys.extend(info.filterable());
            self.scan(&info, pfilter, |records| {
                for r in records
                    .iter()
                    .filter(|r| buckets.is_none_or(|b| b.holds(r)))
                {
                    if let Some(J::Obj(m)) = r.get("metadata") {
                        for (k, v) in m {
                            if !keys.contains(k) {
                                keys.push(k.clone());
                            }
                            if !types.iter().any(|(n, _)| n == k) && !matches!(v, J::Null) {
                                types.push((k.clone(), observed_type(v)));
                            }
                        }
                    }
                }
                Ok(())
            })
            .await?;
        }
        let cols = layout(&info, &keys, asked);
        let tcols = transfer_columns(&cols, &info, &types);
        sink.lock().map_err(|_| lock_err())?.begin(&tcols)?;
        let mut builder = BatchBuilder::new();
        self.scan(&info, pfilter, |records| {
            let mut s = sink.lock().map_err(|_| lock_err())?;
            for r in records.iter().filter(|r| buckets.is_none_or(|b| b.holds(r))) {
                if asked.is_none() {
                    if let Some(k) = r
                        .get("metadata")
                        .and_then(J::as_obj)
                        .and_then(|o| o.iter().map(|(k, _)| k).find(|k| !keys.contains(k)))
                    {
                        return Err(Error::Query(format!(
                            "el registro {} tiene el campo «{k}», que apareció mientras se copiaba (el índice cambió durante la copia); volvé a copiarlo",
                            r.get("id").map(J::text).unwrap_or_default()
                        )));
                    }
                }
                builder.push(row_of(r, &cols), &mut *s)?;
            }
            Ok(())
        })
        .await?;
        builder.flush(&mut *sink.lock().map_err(|_| lock_err())?)?;
        Ok(builder.rows)
    }

    /// Upserts `records` into the tab's namespace.
    pub(crate) async fn upsert(&self, info: &IndexInfo, records: Vec<J>) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        if info.document {
            return self.upsert_documents(info, records).await;
        }
        let body = self.with_ns(vec![("vectors".into(), J::Arr(records))]);
        self.data_call(info, "POST", "/vectors/upsert", Some(&body.compact()))
            .await?;
        Ok(())
    }

    /// Upserts `records` in requests of [`LOAD_RECORDS`] / [`LOAD_BYTES`],
    /// calling `done` after each with how many went.
    pub(crate) async fn upsert_all(
        &self,
        info: &IndexInfo,
        records: Vec<J>,
        mut done: impl FnMut(u64),
    ) -> Result<()> {
        let (mut batch, mut bytes) = (Vec::new(), 0usize);
        let most = crate::documents::upsert_batch(info);
        for r in records {
            let size = r.compact().len() + 1;
            if !batch.is_empty() && (batch.len() >= most || bytes + size > LOAD_BYTES) {
                let n = batch.len() as u64;
                self.upsert(info, std::mem::take(&mut batch)).await?;
                bytes = 0;
                done(n);
            }
            bytes += size;
            batch.push(r);
        }
        let n = batch.len() as u64;
        self.upsert(info, batch).await?;
        if n > 0 {
            done(n);
        }
        Ok(())
    }

    /// The columns of a write: each target name with the type of its cell.
    fn write_columns(
        info: &IndexInfo,
        names: &[String],
        columns: &[TransferColumn],
    ) -> Vec<(String, Col)> {
        names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let ty = columns
                    .iter()
                    .find(|c| &c.name == n)
                    .or_else(|| columns.get(i))
                    .map(|c| c.type_name.as_str());
                let col = if info.document {
                    doc_col(info, n, ty)
                } else {
                    col_of(n, ty)
                };
                (n.clone(), col)
            })
            .collect()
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
        let info = self.index(&spec.table.name, true).await?;
        let cols = Self::write_columns(&info, &names, columns);
        let mut loaded = 0u64;
        while let Some(batch) = source.next().await {
            let records = self.records_of(batch, &cols, loaded)?;
            self.upsert_all(&info, records, |n| {
                loaded += n;
                progress(loaded);
            })
            .await?;
        }
        Ok(loaded)
    }

    fn records_of(&self, batch: RowBatch, cols: &[(String, Col)], before: u64) -> Result<Vec<J>> {
        batch
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                parts_of(row, cols)
                    .map(new_record)
                    .map_err(|e| Error::Query(format!("Fila {}: {e}", before + i as u64 + 1)))
            })
            .collect()
    }

    /// The records of the tab's namespace among `ids`, by id.
    pub(crate) async fn existing(&self, info: &IndexInfo, ids: &[String]) -> Result<Vec<J>> {
        if info.document {
            return self.existing_documents(info, ids).await;
        }
        self.fetch(info, &self.namespace, ids).await
    }

    /// The records in the tab's namespace (its stats).
    pub(crate) async fn count(&self, info: &IndexInfo) -> Result<u64> {
        Ok(self
            .namespaces(info)
            .await?
            .into_iter()
            .find(|(n, _)| *n == self.namespace)
            .map_or(0, |(_, c)| c))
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
        let info = self.index(&spec.table.name, true).await?;
        let id_name = if info.document {
            crate::index::DOC_ID
        } else {
            ID
        };
        if spec.mode.needs_key()
            && !(spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case(id_name))
        {
            return Err(Error::Unsupported(if info.document {
                "Pinecone escribe un documento por su _id: la clave tiene que ser la columna «_id»"
                    .into()
            } else {
                "Pinecone escribe por el id de cada registro: la clave tiene que ser la columna «id»".into()
            }));
        }
        let cols = Self::write_columns(&info, &spec.columns, columns);
        let mut out = WriteResult {
            notes: vec![
                "Pinecone no tiene transacciones: lo escrito antes de un error queda.".into(),
            ],
            ..Default::default()
        };
        if spec.mode == WriteMode::Replace {
            out.deleted = self.count(&info).await?;
            let (path, body) = if info.document {
                (
                    format!(
                        "{}/documents/delete",
                        crate::documents::ns_prefix(&self.namespace)
                    ),
                    J::Obj(vec![("delete_all".into(), J::Bool(true))]),
                )
            } else {
                (
                    "/vectors/delete".to_string(),
                    self.with_ns(vec![("deleteAll".into(), J::Bool(true))]),
                )
            };
            match self
                .data_call(&info, "POST", &path, Some(&body.compact()))
                .await
            {
                // A namespace without records isn't there to empty.
                Err(e) if no_endpoint(&e) => {}
                r => {
                    r?;
                }
            }
        }
        let mut done = 0u64;
        while let Some(batch) = source.next().await {
            let mut rows = Vec::with_capacity(batch.rows.len());
            for (i, row) in batch.rows.iter().enumerate() {
                rows.push(
                    parts_of(row, &cols)
                        .map_err(|e| Error::Query(format!("Fila {}: {e}", done + i as u64 + 1)))?,
                );
            }
            let ids: Vec<String> = rows
                .iter()
                .filter_map(|p| p.id.as_ref().map(J::text))
                .collect();
            let found = match spec.mode {
                WriteMode::Replace => Vec::new(),
                _ => self.existing(&info, &ids).await?,
            };
            let mut records = Vec::new();
            match spec.mode {
                // The import's "insert only the new rows" isn't one of this
                // engine's modes: the app looks the keys up itself.
                WriteMode::InsertNew => {
                    return Err(Error::Unsupported(
                        "Pinecone no escribe en modo «insertar solo las filas nuevas»".into(),
                    ));
                }
                WriteMode::Insert | WriteMode::Replace => {
                    if let Some(r) = found.first() {
                        return Err(Error::Query(
                            format!(
                                "el registro {} ya existe: «Insertar» no cambia registros que ya están (usá «Actualizar o insertar»)",
                                r.get("id").map(J::text).unwrap_or_default()
                            ) + &written(&out),
                        ));
                    }
                    records.extend(rows.into_iter().map(new_record));
                    out.inserted += records.len() as u64;
                }
                WriteMode::Update | WriteMode::Upsert => {
                    for p in rows {
                        let Some(id) = p.id.as_ref().map(J::text) else {
                            return Err(Error::Query(
                                "una fila no tiene id: «Actualizar» va por el id de cada registro"
                                    .to_string()
                                    + &written(&out),
                            ));
                        };
                        match found
                            .iter()
                            .find(|r| r.get("id").map(J::text).as_deref() == Some(id.as_str()))
                        {
                            Some(r) => {
                                records.push(merged(r, p).map_err(|e| with_written(e, &out))?);
                                out.updated += 1;
                            }
                            None if spec.mode == WriteMode::Upsert => {
                                records.push(new_record(p));
                                out.inserted += 1;
                            }
                            None => {}
                        }
                    }
                }
            }
            self.upsert_all(&info, records, |_| {})
                .await
                .map_err(|e| with_written(e, &out))?;
            done += batch.rows.len() as u64;
            progress(done);
        }
        Ok(out)
    }
}

/// The server has no such endpoint or namespace (Pinecone Local answers
/// 404 for an operation it doesn't have).
pub fn no_endpoint(e: &Error) -> bool {
    matches!(e, Error::Query(m) if m == "HTTP 404" || m.ends_with("(HTTP 404)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn info(s: &str) -> IndexInfo {
        IndexInfo::parse(&j(s))
    }

    const HYBRID: &str = r#"{"name":"m","dimension":3,"metric":"dotproduct","host":"h","spec":{"serverless":{}},"status":{"ready":true},"vector_type":"dense"}"#;

    /// A PostgreSQL text array comes as its literal (`{x,y}`): it's a list
    /// of texts here, the one list Pinecone keeps. Other arrays, and a
    /// literal that isn't one list of texts, stay as their text.
    #[test]
    fn a_postgres_text_array_is_a_list() {
        for ty in [
            "text[]",
            "character varying(20)[]",
            "_text",
            "_varchar",
            "uuid[]",
        ] {
            assert_eq!(
                col_of("tags", Some(ty)),
                Col::TextList("tags".into()),
                "{ty}"
            );
        }
        assert_eq!(
            col_of("metadata.id", Some("text[]")),
            Col::TextList("id".into())
        );
        assert_eq!(
            col_of("nums", Some("integer[]")),
            Col::Metadata("nums".into())
        );
        let cols = [("tags".to_string(), Col::TextList("tags".into()))];
        let list = |cell: Cell| parts_of(&[cell], &cols).unwrap().metadata[0].1.clone();
        assert_eq!(
            list(Cell::Text(r#"{x,"y z","q\"t",NULL,"NULL"}"#.into())),
            Some(j(r#"["x","y z","q\"t","NULL"]"#))
        );
        assert_eq!(list(Cell::Text("{}".into())), Some(j("[]")));
        assert_eq!(list(Cell::Null), None);
        // Not one list: as it came.
        assert_eq!(
            list(Cell::Text("{{a,b},{c,d}}".into())),
            Some(J::Str("{{a,b},{c,d}}".into()))
        );
        assert_eq!(
            list(Cell::Text("[1:2]={a,b}".into())),
            Some(J::Str("[1:2]={a,b}".into()))
        );
        // From an engine that sends it as JSON.
        assert_eq!(
            list(Cell::Json(r#"["a","b"]"#.into())),
            Some(j(r#"["a","b"]"#))
        );
    }

    #[test]
    fn columns_and_cells() {
        assert_eq!(col_of("id", None), Col::Id);
        assert_eq!(col_of("values", None), Col::Values);
        assert_eq!(col_of("sparse_values", None), Col::Sparse);
        assert_eq!(col_of("metadata.id", None), Col::Metadata("id".into()));
        assert_eq!(col_of("embedding", Some("vector(768)")), Col::Values);
        assert_eq!(col_of("bm25", Some("sparsevec(100)")), Col::Sparse);
        assert_eq!(col_of("title", Some("text")), Col::Metadata("title".into()));
        let ix = info(HYBRID);
        let l = layout(&ix, &["genre".into(), "values".into()], None);
        let names: Vec<&str> = l.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["id", "genre", "metadata.values", "values", "sparse_values"]
        );
        let asked = layout(&ix, &[], Some(&["values".to_string(), "id".to_string()]));
        assert_eq!(
            asked,
            [
                ("values".to_string(), Col::Values),
                ("id".to_string(), Col::Id)
            ]
        );
        let r = j(
            r#"{"id":"a","values":[1,0.5,0],"sparseValues":{"indices":[2],"values":[0.5]},"metadata":{"genre":"x","n":3,"f":1.5,"ok":true,"tags":["p"],"values":"v"}}"#,
        );
        let l = layout(
            &ix,
            &[
                "genre".into(),
                "n".into(),
                "f".into(),
                "ok".into(),
                "tags".into(),
                "gone".into(),
                "values".into(),
            ],
            None,
        );
        assert_eq!(
            row_of(&r, &l),
            vec![
                Cell::Text("a".into()),
                Cell::Text("x".into()),
                Cell::Int(3),
                Cell::Float(1.5),
                Cell::Bool(true),
                Cell::Json("[\"p\"]".into()),
                Cell::Null,
                Cell::Text("v".into()),
                Cell::Text("[1,0.5,0]".into()),
                Cell::Json(r#"{"indices":[2],"values":[0.5]}"#.into()),
            ]
        );
        let t = transfer_columns(
            &l,
            &ix,
            &[("genre".into(), "string"), ("n".into(), "number")],
        );
        let types: Vec<(&str, &str, bool)> = t
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable))
            .collect();
        assert_eq!(types[0], ("id", "string", false));
        assert_eq!(types[1], ("genre", "string", true));
        assert_eq!(types[2], ("n", "number", true));
        assert_eq!(types[8], ("values", "vector(3)", true));
        assert_eq!(types[9], ("sparse_values", "sparse_vector", true));
    }

    #[test]
    fn filters_are_pinecones() {
        assert_eq!(read_filter(None).unwrap(), None);
        assert_eq!(read_filter(Some("  ")).unwrap(), None);
        assert_eq!(
            read_filter(Some(r#"{"a":{"$eq":1}}"#))
                .unwrap()
                .unwrap()
                .compact(),
            r#"{"a":{"$eq":1}}"#
        );
        assert!(read_filter(Some("a > 1")).is_err());
    }

    #[test]
    fn rows_become_records() {
        assert_eq!(metadata_json(&Cell::Null), None);
        assert_eq!(metadata_json(&Cell::Int(3)), Some(J::Num(3.into())));
        assert_eq!(
            metadata_json(&Cell::Decimal("2.50".into()))
                .unwrap()
                .compact(),
            "2.5"
        );
        assert_eq!(
            metadata_json(&Cell::DateTime("2024-01-31 10:00:00".into())),
            Some(J::Str("2024-01-31 10:00:00".into()))
        );
        assert_eq!(
            metadata_json(&Cell::Json(r#"["a","b"]"#.into()))
                .unwrap()
                .compact(),
            r#"["a","b"]"#
        );
        assert_eq!(
            metadata_json(&Cell::Json(r#"{"a":1}"#.into())),
            Some(J::Str(r#"{"a":1}"#.into()))
        );
        assert_eq!(metadata_json(&Cell::Json("null".into())), None);
        let cols = vec![
            ("id".to_string(), Col::Id),
            ("genre".to_string(), Col::Metadata("genre".into())),
            ("embedding".to_string(), Col::Values),
            ("bm25".to_string(), Col::Sparse),
        ];
        let p = parts_of(
            &[
                Cell::Int(42),
                Cell::Null,
                Cell::Text("[0.5,1]".into()),
                Cell::Text("{2:0.5}/4".into()),
            ],
            &cols,
        )
        .unwrap();
        assert_eq!(p.id, Some(J::Str("42".into())));
        assert_eq!(p.metadata, vec![("genre".to_string(), None)]);
        assert_eq!(
            new_record(p).compact(),
            r#"{"id":"42","values":[0.5,1],"sparseValues":{"indices":[1],"values":[0.5]}}"#
        );
        assert!(parts_of(
            &[
                Cell::Null,
                Cell::Null,
                Cell::Text("nope".into()),
                Cell::Null
            ],
            &cols
        )
        .is_err());
        // Without an id, a new one.
        let p = parts_of(
            &[Cell::Null, Cell::Text("x".into()), Cell::Null, Cell::Null],
            &cols,
        )
        .unwrap();
        assert_eq!(new_record(p).get("id").unwrap().text().len(), 36);
    }

    #[test]
    fn a_write_on_a_record_that_exists() {
        let existing = j(
            r#"{"id":"a","values":[1,0,0],"sparseValues":{"indices":[1],"values":[2]},"metadata":{"genre":"x","year":2020}}"#,
        );
        let cols = vec![
            ("id".to_string(), Col::Id),
            ("genre".to_string(), Col::Metadata("genre".into())),
            ("seen".to_string(), Col::Metadata("seen".into())),
            ("values".to_string(), Col::Values),
        ];
        let p = parts_of(
            &[
                Cell::Text("a".into()),
                Cell::Null,
                Cell::Bool(true),
                Cell::Text("[2,2,2]".into()),
            ],
            &cols,
        )
        .unwrap();
        assert_eq!(
            merged(&existing, p).unwrap().compact(),
            r#"{"id":"a","values":[2,2,2],"sparseValues":{"indices":[1],"values":[2]},"metadata":{"year":2020,"seen":true}}"#
        );
        // A vector that isn't written stays; a null sparse one goes; a
        // null dense one can't.
        let cols = vec![
            ("id".to_string(), Col::Id),
            ("sparse_values".to_string(), Col::Sparse),
        ];
        let p = parts_of(&[Cell::Text("a".into()), Cell::Null], &cols).unwrap();
        assert_eq!(
            merged(&existing, p).unwrap().compact(),
            r#"{"id":"a","values":[1,0,0],"metadata":{"genre":"x","year":2020}}"#
        );
        let cols = vec![
            ("id".to_string(), Col::Id),
            ("values".to_string(), Col::Values),
        ];
        let p = parts_of(&[Cell::Text("a".into()), Cell::Null], &cols).unwrap();
        assert!(merged(&existing, p).is_err());
    }

    #[test]
    fn what_a_failed_write_wrote_goes_on_its_own_line() {
        let mut out = WriteResult::default();
        assert_eq!(written(&out), "");
        out.inserted = 2;
        out.updated = 1;
        assert_eq!(
            written(&out),
            "\nPinecone no tiene transacciones: ya se escribieron 3 registros."
        );
        out.deleted = 5;
        assert_eq!(
            written(&out),
            "\nPinecone no tiene transacciones: ya se borraron 5 registros y se escribieron 3."
        );
        let e = with_written(Error::Query("una fila no tiene id".into()), &out);
        assert_eq!(e.to_string().lines().count(), 2, "{e}");
    }
}
