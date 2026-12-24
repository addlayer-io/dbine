//! Bulk transfer (see `dbine_driver::transfer`) and the notebook's write
//! cell (`dbine_driver::write`) for Weaviate.
//!
//! - **Reading** pages the collection (or the tenant) with Weaviate's
//!   cursor, a gRPC search with `after` (the last id; [`PAGE`] objects per
//!   request, every property by name and the vectors as bytes, see
//!   `search`). The columns come from the schema, which
//!   names every property (Weaviate adds a property an object brings): `id`,
//!   the properties (one named like a vector is `properties.<name>`, as the
//!   browse shows it) and one per vector. Cells keep each property's type:
//!   `int` an integer, `number` a float, `date` a timestamp with its zone,
//!   `blob` bytes, `uuid` a UUID; lists, objects, geo coordinates, phone
//!   numbers and references (their beacons) are JSON; a dense vector is its
//!   JSON array text (`dbine_driver::vector`), several vectors per object
//!   JSON. `ReadSpec::filter` is a sync's buckets, filtered while paging,
//!   or the user's filter: Weaviate's cursor doesn't take one, so that read
//!   pages by keyset on the id (see `filtered`).
//! - **Loading** writes `POST /v1/batch/objects`, [`LOAD_OBJECTS`] objects
//!   or [`LOAD_BYTES`] per request: the same columns, read back (`id` as the
//!   object's id, the collection's vectors by their columns, the rest as
//!   properties, each value as its property's data type takes it). A row
//!   without an id gets a new UUID. A batch writes an object whole, so an id
//!   that exists is replaced. Weaviate has no transactions: what was loaded
//!   before a failure stays, and a batch that fails part of its objects
//!   says which.
//! - **Writing by mode** goes by `id`, the only key Weaviate has: Insert
//!   loads after checking none of the batch's ids exists, Update patches the
//!   objects that exist (`PATCH`: only the given properties and vectors; a
//!   null property is removed, as Weaviate does, and a null vector is left
//!   as it is, said in a note: Weaviate can't remove one), Upsert does that
//!   and inserts the rest, Replace deletes every object and loads.

use crate::class::Class;
use crate::edit::{object_id, prop_value, vector_value};
use crate::grpc::proto::Filters;
use crate::rows::vector_type;
use crate::WeaviateSession;
use base64::Engine;
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, Cell, LoadSpec, Progress, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{vector, Error, Result, WriteMode, WriteResult, WriteSpec};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Objects per read page (with their vectors).
pub const PAGE: usize = 500;
/// Objects per batch request…
pub const LOAD_OBJECTS: usize = 200;
/// …and bytes of request body.
pub const LOAD_BYTES: usize = 8 * 1024 * 1024;

/// What a column of the transfer is.
#[derive(Debug, Clone, PartialEq)]
pub enum Col {
    Id,
    /// A property, with its data type when the collection has it.
    Prop {
        name: String,
        ty: Option<String>,
    },
    /// A vector by its name (`""`: the default one).
    Vector {
        name: String,
        multi: bool,
    },
}

/// What column `name` is: `id`, a vector of the collection, or a property.
pub fn col_of(name: &str, class: &Class) -> Col {
    if name == "id" {
        return Col::Id;
    }
    if let Some(v) = class.vectors.iter().find(|v| v.column() == name) {
        return Col::Vector {
            name: v.name.clone(),
            multi: v.multi,
        };
    }
    let p = name.strip_prefix("properties.").unwrap_or(name);
    Col::Prop {
        name: p.to_string(),
        ty: class
            .properties
            .iter()
            .find(|x| x.name == p)
            .map(|x| x.type_name()),
    }
}

/// The read's columns: the asked ones, or every one of the collection.
pub fn layout(class: &Class, asked: Option<&[String]>) -> Vec<(String, Col)> {
    match asked {
        Some(names) => names
            .iter()
            .map(|n| (n.clone(), col_of(n, class)))
            .collect(),
        None => {
            let vector_names: Vec<String> = class.vectors.iter().map(|v| v.column()).collect();
            std::iter::once(("id".to_string(), Col::Id))
                .chain(class.properties.iter().map(|p| {
                    let shown = if vector_names.contains(&p.name) {
                        format!("properties.{}", p.name)
                    } else {
                        p.name.clone()
                    };
                    let col = col_of(&shown, class);
                    (shown, col)
                }))
                .chain(class.vectors.iter().map(|v| {
                    (
                        v.column(),
                        Col::Vector {
                            name: v.name.clone(),
                            multi: v.multi,
                        },
                    )
                }))
                .collect()
        }
    }
}

/// The read's columns with their types (the vectors' with their size).
pub fn transfer_columns(
    layout: &[(String, Col)],
    dims: &dyn Fn(&str) -> Option<u32>,
) -> Vec<TransferColumn> {
    layout
        .iter()
        .map(|(name, c)| TransferColumn {
            name: name.clone(),
            type_name: match c {
                Col::Id => "uuid".into(),
                Col::Prop { ty, .. } => ty.clone().unwrap_or_default(),
                Col::Vector { name, multi } => vector_type(*multi, dims(name)),
            },
            nullable: !matches!(c, Col::Id),
        })
        .collect()
}

/// A date of Weaviate's (RFC 3339) as a timestamp with its zone.
fn date_cell(s: &str) -> Cell {
    match chrono::DateTime::parse_from_rfc3339(s.trim()) {
        Ok(d) => {
            let fmt = if d.timestamp_subsec_nanos() == 0 {
                "%Y-%m-%d %H:%M:%S%:z"
            } else {
                "%Y-%m-%d %H:%M:%S%.f%:z"
            };
            Cell::DateTimeTz(d.format(fmt).to_string())
        }
        Err(_) => Cell::Text(s.to_string()),
    }
}

/// A reference's beacons without the `href` REST adds (as the searches'
/// and the writes have them).
fn without_hrefs(v: &J) -> J {
    match v {
        J::Arr(items) => J::Arr(
            items
                .iter()
                .map(|i| match i {
                    J::Obj(o) => J::Obj(o.iter().filter(|(k, _)| k != "href").cloned().collect()),
                    other => other.clone(),
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A property's value as a cell, by its data type.
pub fn prop_cell(v: Option<&J>, ty: Option<&str>) -> Cell {
    let Some(v) = v.filter(|v| !matches!(v, J::Null)) else {
        return Cell::Null;
    };
    let is_ref = ty.is_some_and(|t| t.starts_with(|c: char| c.is_ascii_uppercase()));
    match (ty.unwrap_or(""), v) {
        _ if is_ref => Cell::Json(without_hrefs(v).compact()),
        ("int", J::Num(n)) => n
            .as_i64()
            .map_or_else(|| Cell::Float(n.as_f64().unwrap_or(f64::NAN)), Cell::Int),
        ("number", J::Num(n)) => Cell::Float(n.as_f64().unwrap_or(f64::NAN)),
        ("date", J::Str(s)) => date_cell(s),
        ("uuid", J::Str(s)) => Cell::Uuid(s.clone()),
        ("blob", J::Str(s)) => base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .map_or_else(|_| Cell::Text(s.clone()), Cell::Bytes),
        (_, J::Bool(b)) => Cell::Bool(*b),
        (_, J::Num(n)) => match n.as_i64() {
            Some(i) => Cell::Int(i),
            None => Cell::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        (_, J::Str(s)) => Cell::Text(s.clone()),
        (_, other) => Cell::Json(other.compact()),
    }
}

/// A vector as a cell: a dense one as its JSON array text, several per
/// object as JSON.
pub fn vector_cell(v: Option<&J>, multi: bool) -> Cell {
    let Some(v) = v.filter(|v| !matches!(v, J::Null)) else {
        return Cell::Null;
    };
    if multi {
        return Cell::Json(v.compact());
    }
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

/// An object of REST (`/v1/objects`) as a row of `layout`'s columns.
pub fn row_of(o: &J, layout: &[(String, Col)]) -> Vec<Cell> {
    layout
        .iter()
        .map(|(_, c)| match c {
            Col::Id => o
                .get("id")
                .and_then(J::as_str)
                .map_or(Cell::Null, |s| Cell::Uuid(s.to_string())),
            Col::Prop { name, ty } => prop_cell(o.at(&["properties", name]), ty.as_deref()),
            Col::Vector { name, multi } => {
                let v = if name.is_empty() {
                    o.get("vector")
                } else {
                    o.at(&["vectors", name])
                };
                vector_cell(v, *multi)
            }
        })
        .collect()
}

/// A cell as the value the edit scripts take (blobs as base64).
pub fn cell_value(c: &Cell) -> serde_json::Value {
    match c {
        Cell::Bytes(b) => {
            serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(b))
        }
        other => other.to_json(),
    }
}

/// A row as an object's parts: its id (`None` when it has none), its
/// properties (`nulls`: those given as null too, which a `PATCH` removes),
/// its named vectors and its default vector.
pub fn parts_of(
    row: &[Cell],
    cols: &[(String, Col)],
    nulls: bool,
) -> Result<(Option<String>, Obj, Obj, Option<J>)> {
    let (mut id, mut props, mut vectors, mut default) = (None, Obj::new(), Obj::new(), None);
    for (c, (column, col)) in row.iter().zip(cols) {
        match col {
            Col::Id => {
                if !matches!(c, Cell::Null) {
                    id = Some(object_id(&c.to_json())?);
                }
            }
            Col::Prop { name, ty } => match prop_value(column, ty.as_deref(), &cell_value(c))? {
                Some(v) => props.push((name.clone(), v)),
                None if nulls => props.push((name.clone(), J::Null)),
                None => {}
            },
            Col::Vector { name, multi } => {
                let v = match c {
                    Cell::Text(s) | Cell::Json(s) => serde_json::Value::String(s.clone()),
                    Cell::Null => serde_json::Value::Null,
                    _ => {
                        return Err(Error::Query(format!(
                            "«{column}»: un vector llega como texto JSON, por ejemplo [0.1, 0.2]."
                        )))
                    }
                };
                match vector_value(column, &v, *multi)? {
                    Some(x) if name.is_empty() => default = Some(x),
                    Some(x) => vectors.push((name.clone(), x)),
                    None => {}
                }
            }
        }
    }
    Ok((id, props, vectors, default))
}

/// An object as the batch takes it, a new UUID when it has no id.
pub fn batch_object(
    class: &str,
    tenant: Option<&str>,
    id: Option<String>,
    props: Obj,
    vectors: Obj,
    default: Option<J>,
) -> J {
    let mut o: Obj = vec![("class".into(), J::Str(class.into()))];
    if let Some(t) = tenant {
        o.push(("tenant".into(), J::Str(t.into())));
    }
    o.push((
        "id".into(),
        J::Str(id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string())),
    ));
    if !props.is_empty() {
        o.push(("properties".into(), J::Obj(props)));
    }
    if !vectors.is_empty() {
        o.push(("vectors".into(), J::Obj(vectors)));
    }
    if let Some(d) = default {
        o.push(("vector".into(), d));
    }
    J::Obj(o)
}

/// The objects a batch couldn't write, from its answer.
pub fn batch_errors(answer: &J) -> Vec<String> {
    answer
        .as_arr()
        .unwrap_or_default()
        .iter()
        .flat_map(|i| {
            let id = i.get("id").map(J::text).unwrap_or_default();
            i.at(&["result", "errors", "error"])
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(move |e| e.get("message").map(|m| format!("{id}: {}", m.text())))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// What a failing write already wrote (Weaviate has no transactions), as a
/// sentence of its own; `None` when it wrote nothing.
fn written(out: &WriteResult) -> Option<String> {
    let n = out.inserted + out.updated;
    match (n, out.deleted) {
        (0, 0) => None,
        (n, 0) => Some(format!(
            "Weaviate no tiene transacciones: ya se escribieron {n} objetos."
        )),
        (0, d) => Some(format!(
            "Weaviate no tiene transacciones: ya se borraron {d} objetos."
        )),
        (n, d) => Some(format!(
            "Weaviate no tiene transacciones: ya se escribieron {n} objetos y se borraron {d}."
        )),
    }
}

/// `e`, and on its own line what the write already wrote.
fn with_written(e: Error, out: &WriteResult) -> Error {
    match written(out) {
        None => e,
        Some(w) => Error::Query(format!("{e}\n{w}")),
    }
}

impl WeaviateSession {
    pub(crate) fn refuse_writes(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir objetos.".into(),
            ));
        }
        Ok(())
    }

    /// Every page of a collection's (or tenant's) objects, by the cursor
    /// (a gRPC search with `after`, in id order), in REST's shape (see
    /// `search`), handed to `each`.
    pub(crate) async fn pages(
        &self,
        class: &Class,
        tenant: Option<&str>,
        vectors: bool,
        mut each: impl FnMut(&[J]) -> Result<()>,
    ) -> Result<()> {
        let mut after = String::new();
        loop {
            let mut req = crate::search::request(&class.name, tenant);
            req.limit = PAGE as u32;
            req.after = after.clone();
            req.properties = Some(crate::search::properties_request(class));
            req.metadata = Some(crate::search::metadata_request(class, vectors));
            let reply = self.grpc.search(req).await?;
            let objects: Vec<J> = reply
                .results
                .iter()
                .map(crate::search::rest_object)
                .collect();
            each(&objects)?;
            match reply.results.last().and_then(|r| r.metadata.as_ref()) {
                Some(m) if reply.results.len() >= PAGE => after = m.id.clone(),
                _ => return Ok(()),
            }
        }
    }

    /// The cursor's next [`PAGE`] ids after `after` (the first ones with
    /// an empty one).
    async fn next_ids(
        &self,
        class: &str,
        tenant: Option<&str>,
        after: &str,
    ) -> Result<Vec<String>> {
        let mut req = crate::search::request(class, tenant);
        req.limit = PAGE as u32;
        req.after = after.to_string();
        (req.properties, req.metadata) = crate::search::ids_only();
        let reply = self.grpc.search(req).await?;
        Ok(reply
            .results
            .iter()
            .filter_map(|r| r.metadata.as_ref().map(|m| m.id.clone()))
            .collect())
    }

    /// Every page of the objects that pass `filter`, by keyset on the id
    /// (see `filtered`), in REST's shape and in id order, handed to `each`.
    pub(crate) async fn filtered_pages(
        &self,
        class: &Class,
        tenant: Option<&str>,
        filter: &Filters,
        vectors: bool,
        mut each: impl FnMut(&[J]) -> Result<()>,
    ) -> Result<()> {
        let mut after = String::new();
        loop {
            let ids = self.next_ids(&class.name, tenant, &after).await?;
            if ids.is_empty() {
                return Ok(());
            }
            let mut req = crate::search::request(&class.name, tenant);
            req.limit = ids.len() as u32;
            req.filters = Some(crate::filtered::and(
                filter.clone(),
                crate::grpc::id_in(&ids),
            ));
            req.properties = Some(crate::search::properties_request(class));
            req.metadata = Some(crate::search::metadata_request(class, vectors));
            let reply = self.grpc.search(req).await?;
            let mut objects: Vec<J> = reply
                .results
                .iter()
                .map(crate::search::rest_object)
                .collect();
            objects.sort_by_key(|o| o.get("id").map(J::text));
            each(&objects)?;
            if ids.len() < PAGE {
                return Ok(());
            }
            after = ids.last().cloned().unwrap_or_default();
        }
    }

    /// The collection of a transfer, as the server has it now.
    pub(crate) async fn transfer_class(
        &self,
        table: &dbine_driver::ObjectRef,
    ) -> Result<(Class, Option<String>)> {
        let (name, tenant) = crate::edit::target_of(table)?;
        Ok((self.class_of(&name).await?, tenant))
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let (class, tenant) = self.transfer_class(&spec.table).await?;
        let filter = crate::delta::read_filter(spec.filter.as_deref())?;
        let cols = layout(&class, spec.columns.as_deref());
        let dims = self.vector_dims(&class, tenant.as_deref()).await;
        let tcols = transfer_columns(&cols, &|v| {
            dims.iter().find(|(n, _)| n == v).map(|(_, d)| *d)
        });
        sink.lock()
            .map_err(|_| Error::State("destino de lotes".into()))?
            .begin(&tcols)?;
        let wants_vectors = cols.iter().any(|(_, c)| matches!(c, Col::Vector { .. }));
        let mut builder = BatchBuilder::new();
        let push = |objects: &[J]| -> Result<()> {
            let mut s = sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?;
            for o in objects {
                if let crate::delta::ReadFilter::Buckets(b) = &filter {
                    if !b.holds(o) {
                        continue;
                    }
                }
                builder.push(row_of(o, &cols), &mut *s)?;
            }
            Ok(())
        };
        match &filter {
            crate::delta::ReadFilter::Where(w) => {
                self.filtered_pages(&class, tenant.as_deref(), w, wants_vectors, push)
                    .await?
            }
            _ => {
                self.pages(&class, tenant.as_deref(), wants_vectors, push)
                    .await?
            }
        }
        builder.flush(
            &mut *sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?,
        )?;
        Ok(builder.rows)
    }

    /// Writes `objects` in one batch; the objects it couldn't write are the
    /// error.
    pub(crate) async fn batch(&self, objects: Vec<J>) -> Result<()> {
        if objects.is_empty() {
            return Ok(());
        }
        let n = objects.len();
        let body = J::Obj(vec![("objects".into(), J::Arr(objects))]).compact();
        let answer = self
            .call("POST", "/v1/batch/objects", Some(&body))
            .await?
            .body;
        let errors = batch_errors(&answer);
        if errors.is_empty() {
            return Ok(());
        }
        let shown: Vec<&str> = errors.iter().take(3).map(String::as_str).collect();
        Err(Error::Query(format!(
            "Weaviate no escribió {} de los {n} objetos del lote: {}",
            errors.len(),
            shown.join("; ")
        )))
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
        let (class, tenant) = self.transfer_class(&spec.table).await?;
        let cols: Vec<(String, Col)> = names
            .iter()
            .map(|n| (n.clone(), col_of(n, &class)))
            .collect();
        let mut loaded = 0u64;
        while let Some(batch) = source.next().await {
            loaded = self
                .load_batch(
                    &class.name,
                    tenant.as_deref(),
                    &cols,
                    batch,
                    loaded,
                    progress,
                )
                .await?;
        }
        Ok(loaded)
    }

    /// Loads one batch in requests of [`LOAD_OBJECTS`] / [`LOAD_BYTES`]; the
    /// rows loaded so far.
    async fn load_batch(
        &self,
        class: &str,
        tenant: Option<&str>,
        cols: &[(String, Col)],
        batch: RowBatch,
        mut loaded: u64,
        progress: Progress<'_>,
    ) -> Result<u64> {
        let (mut objects, mut bytes) = (Vec::new(), 0usize);
        for row in batch.rows {
            let (id, props, vectors, default) = parts_of(&row, cols, false).map_err(|e| {
                Error::Query(format!("Fila {}: {e}", loaded + objects.len() as u64 + 1))
            })?;
            let o = batch_object(class, tenant, id, props, vectors, default);
            bytes += o.compact().len();
            objects.push(o);
            if objects.len() >= LOAD_OBJECTS || bytes >= LOAD_BYTES {
                let n = objects.len() as u64;
                self.batch(std::mem::take(&mut objects)).await?;
                bytes = 0;
                loaded += n;
                progress(loaded);
            }
        }
        if !objects.is_empty() {
            let n = objects.len() as u64;
            self.batch(objects).await?;
            loaded += n;
            progress(loaded);
        }
        Ok(loaded)
    }

    /// Which of `ids` the collection (or tenant) has.
    pub(crate) async fn existing(
        &self,
        class: &str,
        tenant: Option<&str>,
        ids: &[String],
    ) -> Result<Vec<String>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut req = crate::search::request(class, tenant);
        req.limit = ids.len() as u32;
        req.filters = Some(crate::grpc::id_in(ids));
        (req.properties, req.metadata) = crate::search::ids_only();
        let reply = self.grpc.search(req).await?;
        Ok(reply
            .results
            .iter()
            .filter_map(|r| r.metadata.as_ref().map(|m| m.id.clone()))
            .collect())
    }

    /// Deletes every object of the collection (or tenant): the objects
    /// deleted.
    pub(crate) async fn delete_all(&self, class: &str, tenant: Option<&str>) -> Result<u64> {
        let body = J::Obj(vec![(
            "match".into(),
            J::Obj(vec![
                ("class".into(), J::Str(class.into())),
                (
                    "where".into(),
                    J::Obj(vec![
                        ("path".into(), J::Arr(vec![J::Str("id".into())])),
                        ("operator".into(), J::Str("Like".into())),
                        ("valueText".into(), J::Str("*".into())),
                    ]),
                ),
            ]),
        )])
        .compact();
        let path = format!(
            "/v1/batch/objects{}",
            tenant.map(|t| format!("?tenant={t}")).unwrap_or_default()
        );
        let mut deleted = 0u64;
        // Weaviate deletes at most its query limit per request.
        loop {
            let answer = self.call("DELETE", &path, Some(&body)).await?.body;
            let n = answer
                .at(&["results", "successful"])
                .and_then(J::as_u64)
                .unwrap_or(0);
            deleted += n;
            let matches = answer
                .at(&["results", "matches"])
                .and_then(J::as_u64)
                .unwrap_or(0);
            let limit = answer
                .at(&["results", "limit"])
                .and_then(J::as_u64)
                .unwrap_or(0);
            if n == 0 || matches < limit {
                return Ok(deleted);
            }
        }
    }

    /// Patches one object: the given properties and vectors.
    pub(crate) async fn patch(
        &self,
        class: &str,
        tenant: Option<&str>,
        id: &str,
        props: Obj,
        vectors: Obj,
        default: Option<J>,
    ) -> Result<()> {
        let mut body: Obj = vec![("class".into(), J::Str(class.into()))];
        if let Some(t) = tenant {
            body.push(("tenant".into(), J::Str(t.into())));
        }
        if !props.is_empty() {
            body.push(("properties".into(), J::Obj(props)));
        }
        if !vectors.is_empty() {
            body.push(("vectors".into(), J::Obj(vectors)));
        }
        if let Some(d) = default {
            body.push(("vector".into(), d));
        }
        let path = format!(
            "/v1/objects/{class}/{id}{}",
            tenant.map(|t| format!("?tenant={t}")).unwrap_or_default()
        );
        self.call("PATCH", &path, Some(&J::Obj(body).compact()))
            .await?;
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
        if spec.mode.needs_key() && !(spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id"))
        {
            return Err(Error::Unsupported(
                "Weaviate actualiza objetos por su id: la clave tiene que ser la columna «id»"
                    .into(),
            ));
        }
        let _ = columns;
        let (class, tenant) = self.transfer_class(&spec.table).await?;
        let tenant = tenant.as_deref();
        let cols: Vec<(String, Col)> = spec
            .columns
            .iter()
            .map(|n| (n.clone(), col_of(n, &class)))
            .collect();
        let mut out = WriteResult::default();
        if spec.mode == WriteMode::Replace {
            out.deleted = self.delete_all(&class.name, tenant).await?;
        }
        let mut kept_vectors = false;
        let mut done = 0u64;
        while let Some(batch) = source.next().await {
            let nulls = matches!(spec.mode, WriteMode::Update | WriteMode::Upsert);
            let mut rows = Vec::with_capacity(batch.rows.len());
            for (i, row) in batch.rows.iter().enumerate() {
                let p = parts_of(row, &cols, nulls)
                    .map_err(|e| Error::Query(format!("Fila {}: {e}", done + i as u64 + 1)))?;
                kept_vectors |= nulls
                    && row.iter().zip(&cols).any(|(c, (_, col))| {
                        matches!(c, Cell::Null) && matches!(col, Col::Vector { .. })
                    });
                rows.push(p);
            }
            let ids: Vec<String> = rows.iter().filter_map(|(id, ..)| id.clone()).collect();
            let found = match spec.mode {
                WriteMode::Replace => Vec::new(),
                _ => self.existing(&class.name, tenant, &ids).await?,
            };
            match spec.mode {
                // The import's "insert only the new rows" isn't one of this
                // engine's modes: the app looks the keys up itself.
                WriteMode::InsertNew => {
                    return Err(Error::Unsupported(
                        "Weaviate no escribe en modo «insertar solo las filas nuevas»".into(),
                    ));
                }
                WriteMode::Insert | WriteMode::Replace => {
                    if let Some(id) = found.first() {
                        return Err(with_written(
                            Error::Query(format!(
                                "el objeto {id} ya existe: «Insertar» no cambia objetos que ya están (usá «Actualizar o insertar»)."
                            )),
                            &out,
                        ));
                    }
                    let n = rows.len() as u64;
                    let objects = rows
                        .into_iter()
                        .map(|(id, p, v, d)| batch_object(&class.name, tenant, id, p, v, d))
                        .collect();
                    self.batch(objects)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.inserted += n;
                }
                WriteMode::Update | WriteMode::Upsert => {
                    let mut inserts = Vec::new();
                    for (id, props, vectors, default) in rows {
                        let Some(id) = id else {
                            return Err(with_written(
                                Error::Query(
                                    "una fila no tiene id: «Actualizar» va por el id de cada objeto."
                                        .into(),
                                ),
                                &out,
                            ));
                        };
                        if found.contains(&id) {
                            self.patch(&class.name, tenant, &id, props, vectors, default)
                                .await
                                .map_err(|e| with_written(e, &out))?;
                            out.updated += 1;
                        } else if spec.mode == WriteMode::Upsert {
                            // A new object takes no nulls.
                            let props = props
                                .into_iter()
                                .filter(|(_, v)| !matches!(v, J::Null))
                                .collect();
                            inserts.push(batch_object(
                                &class.name,
                                tenant,
                                Some(id),
                                props,
                                vectors,
                                default,
                            ));
                        }
                    }
                    let n = inserts.len() as u64;
                    self.batch(inserts)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.inserted += n;
                }
            }
            done += batch.rows.len() as u64;
            progress(done);
        }
        if kept_vectors {
            out.notes.push(
                "Weaviate no borra un vector de un objeto: los vectores vacíos de la escritura dejaron el que el objeto tenía.".into(),
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::tests::article;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn the_columns_come_from_the_schema() {
        let c = article();
        let cols = layout(&c, None);
        let names: Vec<&str> = cols.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "id", "title", "n", "price", "tags", "geo", "phone", "meta", "by", "when", "text",
                "colbert", "image"
            ]
        );
        let t = transfer_columns(&cols, &|v| (v == "text").then_some(4));
        assert_eq!(t[0].type_name, "uuid");
        assert!(!t[0].nullable);
        assert_eq!(t[2].type_name, "int");
        assert_eq!(t[8].type_name, "Author, Editor");
        assert_eq!(t[10].type_name, "vector(4)");
        assert_eq!(t[11].type_name, "multivector");
        let asked = layout(
            &c,
            Some(&["id".into(), "text".into(), "properties.x".into()]),
        );
        assert_eq!(
            asked[1].1,
            Col::Vector {
                name: "text".into(),
                multi: false
            }
        );
        assert_eq!(
            asked[2].1,
            Col::Prop {
                name: "x".into(),
                ty: None
            }
        );
    }

    #[test]
    fn objects_become_typed_rows() {
        let c = article();
        let cols = layout(&c, None);
        let o = j(
            r#"{"class":"Article","id":"00000000-0000-0000-0000-000000000001",
            "properties":{"title":"uno","n":3,"price":7,"tags":["x"],"geo":{"latitude":1.5,"longitude":2},
                          "by":[{"beacon":"weaviate://localhost/Author/00000000-0000-0000-0000-0000000000a1","href":"/v1/objects/Author/00000000-0000-0000-0000-0000000000a1"}],
                          "when":"2024-01-31T10:00:00Z"},
            "vectors":{"text":[0.5,1],"colbert":[[1,0]]}}"#,
        );
        let row = row_of(&o, &cols);
        assert_eq!(
            row[0],
            Cell::Uuid("00000000-0000-0000-0000-000000000001".into())
        );
        assert_eq!(row[1], Cell::Text("uno".into()));
        assert_eq!(row[2], Cell::Int(3));
        assert_eq!(row[3], Cell::Float(7.0));
        assert_eq!(row[4], Cell::Json("[\"x\"]".into()));
        assert_eq!(row[6], Cell::Null);
        assert_eq!(
            row[8],
            Cell::Json(r#"[{"beacon":"weaviate://localhost/Author/00000000-0000-0000-0000-0000000000a1"}]"#.into())
        );
        assert_eq!(row[9], Cell::DateTimeTz("2024-01-31 10:00:00+00:00".into()));
        assert_eq!(row[10], Cell::Text("[0.5,1]".into()));
        assert_eq!(row[11], Cell::Json("[[1,0]]".into()));
        assert_eq!(row[12], Cell::Null);
        assert_eq!(
            prop_cell(Some(&J::Str("aGVsbG8=".into())), Some("blob")),
            Cell::Bytes(b"hello".to_vec())
        );
        // Read back: the same object.
        let (id, props, vectors, default) = parts_of(&row, &cols, false).unwrap();
        let back = batch_object("Article", None, id, props, vectors, default);
        assert_eq!(
            back.compact(),
            concat!(
                r#"{"class":"Article","id":"00000000-0000-0000-0000-000000000001","properties":{"title":"uno","n":3,"price":7,"tags":["x"],"#,
                r#""geo":{"latitude":1.5,"longitude":2},"by":[{"beacon":"weaviate://localhost/Author/00000000-0000-0000-0000-0000000000a1"}],"#,
                r#""when":"2024-01-31T10:00:00Z"},"vectors":{"text":[0.5,1],"colbert":[[1.0,0.0]]}}"#
            )
        );
        // Other engines' cells: typed by the property; bytes as base64.
        let other = vec![
            Cell::Null,
            Cell::Text("x".into()),
            Cell::Text("42".into()),
            Cell::Decimal("1.5".into()),
        ];
        let (id, props, ..) = parts_of(&other, &cols[..4], false).unwrap();
        assert!(id.is_none());
        assert_eq!(
            J::Obj(props).compact(),
            r#"{"title":"x","n":42,"price":1.5}"#
        );
        assert_eq!(
            cell_value(&Cell::Bytes(b"hello".to_vec())),
            serde_json::json!("aGVsbG8=")
        );
        let e = parts_of(&[Cell::Text("x".into())], &cols[2..3], false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("entero"), "{e}");
    }

    #[test]
    fn a_failed_write_says_what_it_wrote_on_its_own_line() {
        let e = || Error::Query("el objeto 1 ya existe.".into());
        let mut out = WriteResult::default();
        assert_eq!(with_written(e(), &out).to_string(), e().to_string());
        out.inserted = 3;
        out.updated = 2;
        assert!(with_written(e(), &out).to_string().ends_with(
            "ya existe.\nWeaviate no tiene transacciones: ya se escribieron 5 objetos."
        ));
        out.deleted = 7;
        assert!(with_written(e(), &out).to_string().ends_with(
            "\nWeaviate no tiene transacciones: ya se escribieron 5 objetos y se borraron 7."
        ));
        out.inserted = 0;
        out.updated = 0;
        assert!(with_written(e(), &out)
            .to_string()
            .ends_with("\nWeaviate no tiene transacciones: ya se borraron 7 objetos."));
    }

    #[test]
    fn batches_say_what_they_couldnt_write() {
        let answer = j(
            r#"[{"id":"1","result":{}},{"id":"2","result":{"errors":{"error":[{"message":"bad"}]}}}]"#,
        );
        assert_eq!(batch_errors(&answer), ["2: bad"]);
        assert!(batch_errors(&j("[]")).is_empty());
    }
}
