//! Bulk transfer (see `dbine_driver::transfer`) and the notebook's write
//! cell (`dbine_driver::write`) for Qdrant.
//!
//! - **Reading** scrolls the collection by `next_page_offset` ([`PAGE`]
//!   points per request), payload and vectors. Without asked-for columns,
//!   a first pass (payload only, [`KEY_PAGE`] per request) gathers every
//!   payload key, the indexed ones first and then in order of appearance,
//!   so the read hands over every field (a key that shows up only during
//!   the copy fails the read: the collection changed meanwhile). Columns:
//!   `id`, the payload keys (one named like `id` or a vector is
//!   `payload.<key>`, as the browse shows it) and one per vector. Cells:
//!   the id is an unsigned integer or a UUID; payload values keep their
//!   JSON type (nested ones as JSON text); a key that's missing is a null
//!   cell and an explicit `null` the JSON `null`, so the two stay apart on
//!   the way back; a dense vector is its JSON array text
//!   (`dbine_driver::vector`), sparse vectors and multivectors their JSON.
//!   `ReadSpec::filter` is a Qdrant filter (JSON), as the scroll takes it.
//! - **Loading** upserts with `wait=true`, [`LOAD_POINTS`] points or
//!   [`LOAD_BYTES`] per request: the same columns, read back (`id` as the
//!   point id, the collection's vectors by their columns, the rest as
//!   payload). A row without an id gets a new UUID. A sparse vector may
//!   come as another engine's text, pgvector's or Oracle's, and goes as
//!   Qdrant's (`crate::edit::sparse_vector`). Qdrant has no transactions:
//!   what was loaded before a failure stays.
//! - **Writing by mode** goes by `id`, the only key Qdrant has: Insert
//!   upserts after checking none of the batch's ids exists (an upsert would
//!   replace it), Update sets the given payload keys and vectors of the
//!   points that exist (`set_payload`, `update_vectors`; a null payload
//!   value removes the key, as Qdrant does, and a null vector is dropped) in one `points/batch` request per batch, Upsert does that and
//!   inserts the rest, Replace deletes every point and loads.

use crate::collection::seg;
use crate::edit::{multi_floats, point_id, sparse_vector};
use crate::rows::{vector_specs, VectorSpec};
use crate::schema::dense_type;
use crate::QdrantSession;
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, Cell, LoadSpec, Progress, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{vector, Error, Result, WriteMode, WriteResult, WriteSpec};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Points per read page (with their vectors).
pub const PAGE: usize = 256;
/// Points per page of the payload keys' pass (no vectors).
pub const KEY_PAGE: usize = 1_000;
/// Points per upsert…
pub const LOAD_POINTS: usize = 256;
/// …and bytes of request body (Qdrant takes 32 MB by default).
pub const LOAD_BYTES: usize = 8 * 1024 * 1024;

/// What a column of the transfer is.
#[derive(Debug, Clone, PartialEq)]
pub enum Col {
    Id,
    Payload(String),
    Vector(VectorSpec),
}

/// The column name of each payload key, as the browse names them.
fn payload_column(key: &str, specs: &[VectorSpec]) -> String {
    if key == "id" || specs.iter().any(|s| s.column() == key) {
        format!("payload.{key}")
    } else {
        key.to_string()
    }
}

/// What column `name` is: `id`, a vector of the collection, or payload.
pub fn col_of(name: &str, specs: &[VectorSpec]) -> Col {
    if name == "id" {
        return Col::Id;
    }
    if let Some(s) = specs.iter().find(|s| s.column() == name) {
        return Col::Vector(s.clone());
    }
    Col::Payload(name.strip_prefix("payload.").unwrap_or(name).to_string())
}

/// The read's columns: the asked ones, or `id`, `keys` and the vectors.
pub fn layout(
    specs: &[VectorSpec],
    keys: &[String],
    asked: Option<&[String]>,
) -> Vec<(String, Col)> {
    match asked {
        Some(names) => names
            .iter()
            .map(|n| (n.clone(), col_of(n, specs)))
            .collect(),
        None => std::iter::once(("id".to_string(), Col::Id))
            .chain(
                keys.iter()
                    .map(|k| (payload_column(k, specs), Col::Payload(k.clone()))),
            )
            .chain(specs.iter().map(|s| (s.column(), Col::Vector(s.clone()))))
            .collect(),
    }
}

/// A payload value as a cell: a missing key is a null cell, an explicit
/// `null` the JSON `null`.
pub fn payload_cell(v: Option<&J>) -> Cell {
    match v {
        None => Cell::Null,
        Some(J::Null) => Cell::Json("null".into()),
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

pub fn id_cell(v: Option<&J>) -> Cell {
    match v {
        Some(J::Num(n)) => n.as_u64().map_or(Cell::Null, Cell::UInt),
        Some(J::Str(s)) => Cell::Uuid(s.clone()),
        _ => Cell::Null,
    }
}

/// Point `p`'s vector of `spec`.
fn vector_of<'a>(p: &'a J, spec: &VectorSpec) -> Option<&'a J> {
    match p.get("vector")? {
        v @ J::Arr(_) if spec.name.is_empty() => Some(v),
        J::Obj(_) => p.at(&["vector", &spec.name]),
        _ => None,
    }
}

pub fn vector_cell(v: Option<&J>, spec: &VectorSpec) -> Cell {
    let Some(v) = v.filter(|v| !matches!(v, J::Null)) else {
        return Cell::Null;
    };
    if spec.sparse || spec.multi {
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

/// A point as a row of `layout`'s columns.
pub fn row_of(p: &J, layout: &[(String, Col)]) -> Vec<Cell> {
    layout
        .iter()
        .map(|(_, c)| match c {
            Col::Id => id_cell(p.get("id")),
            Col::Payload(k) => payload_cell(p.at(&["payload", k])),
            Col::Vector(s) => vector_cell(vector_of(p, s), s),
        })
        .collect()
}

/// A payload value's type, for its column.
fn observed(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "float",
        J::Num(_) => "integer",
        J::Str(_) => "string",
        J::Arr(_) => "array",
        J::Obj(_) => "object",
    }
}

/// The read's columns with their types: the payload index's type, else
/// the first value's; the vectors' with their size and element.
pub fn transfer_columns(
    layout: &[(String, Col)],
    info: &J,
    types: &[(String, &'static str)],
    numeric_ids: bool,
) -> Vec<TransferColumn> {
    layout
        .iter()
        .map(|(name, c)| {
            let type_name = match c {
                Col::Id => if numeric_ids { "integer" } else { "uuid" }.to_string(),
                Col::Payload(k) => info
                    .at(&["payload_schema", k, "data_type"])
                    .map(J::text)
                    .or_else(|| {
                        types
                            .iter()
                            .find(|(n, _)| n == k)
                            .map(|(_, t)| t.to_string())
                    })
                    .unwrap_or_default(),
                Col::Vector(s) if s.sparse => "sparse_vector".into(),
                Col::Vector(s) => dense_type(s.multi, s.dims, s.elem),
            };
            TransferColumn {
                name: name.clone(),
                type_name,
                nullable: !matches!(c, Col::Id),
            }
        })
        .collect()
}

/// The read's filter: a Qdrant filter, as JSON.
pub fn read_filter(filter: Option<&str>) -> Result<Option<J>> {
    match filter.map(str::trim).filter(|f| !f.is_empty()) {
        None => Ok(None),
        Some(f) => match J::parse(f) {
            Ok(j @ J::Obj(_)) => Ok(Some(j)),
            _ => Err(Error::Query(
                "el filtro de la lectura tiene que ser un filtro de Qdrant en JSON, por ejemplo {\"must\": [{\"key\": \"color\", \"match\": {\"value\": \"rojo\"}}]}".into(),
            )),
        },
    }
}

/// A cell as a payload value (`None`: left out).
pub fn payload_json(c: &Cell) -> Option<J> {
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
        Cell::Text(s)
        | Cell::Date(s)
        | Cell::Time(s)
        | Cell::DateTime(s)
        | Cell::DateTimeTz(s)
        | Cell::Uuid(s) => J::Str(s.clone()),
        Cell::Bytes(_) => match c.to_json() {
            serde_json::Value::String(s) => J::Str(s),
            other => J::from_cell(&other),
        },
    })
}

/// A cell as a point id (`None`: the row has none).
pub fn id_json(c: &Cell) -> Result<Option<J>> {
    Ok(match c {
        Cell::Null => None,
        Cell::UInt(u) => Some(J::Num((*u).into())),
        other => Some(point_id(&other.to_json())?),
    })
}

/// A cell as the vector `spec` takes (`None`: no vector).
pub fn vector_json(c: &Cell, spec: &VectorSpec, column: &str) -> Result<Option<J>> {
    let text = match c {
        Cell::Null => return Ok(None),
        Cell::Text(s) | Cell::Json(s) => s,
        _ => {
            return Err(Error::Query(format!(
                "«{column}»: un vector llega como texto JSON, por ejemplo [0.1, 0.2]."
            )))
        }
    };
    // Another engine's sparse vector comes as its text (pgvector's isn't
    // JSON): Qdrant's own form from it.
    if spec.sparse {
        let j = J::parse(text).unwrap_or_else(|_| J::Str(text.clone()));
        return sparse_vector(&j).map(Some).ok_or_else(|| {
            Error::Query(format!(
                "«{column}»: un vector disperso es {{\"indices\": […], \"values\": […]}}."
            ))
        });
    }
    let j = J::parse(text).map_err(|_| {
        Error::Query(format!(
            "«{column}»: «{}» no es un vector en JSON.",
            dbine_driver_elasticsearch::http::clip(text, 60)
        ))
    })?;
    if spec.multi {
        return multi_floats(&j).map(Some).ok_or_else(|| {
            Error::Query(format!(
                "«{column}»: varios vectores por punto son una lista de listas."
            ))
        });
    }
    match vector::parse(text) {
        Some(_) => Ok(Some(j)),
        None => Err(Error::Query(format!(
            "«{column}»: un vector es una lista de números, por ejemplo [0.1, 0.2]."
        ))),
    }
}

/// A row as a point: id (`None` when the row has none), payload, vectors.
pub fn point_of(row: &[Cell], cols: &[(String, Col)]) -> Result<(Option<J>, Obj, Obj)> {
    let (mut id, mut payload, mut vectors) = (None, Obj::new(), Obj::new());
    for (c, (name, col)) in row.iter().zip(cols) {
        match col {
            Col::Id => id = id_json(c)?,
            Col::Payload(k) => {
                if let Some(v) = payload_json(c) {
                    payload.push((k.clone(), v));
                }
            }
            Col::Vector(s) => {
                if let Some(v) = vector_json(c, s, name)? {
                    vectors.push((s.name.clone(), v));
                }
            }
        }
    }
    Ok((id, payload, vectors))
}

/// The point as an upsert takes it, a new UUID when it has no id.
pub fn upsert_point(id: Option<J>, payload: Obj, vectors: Obj) -> J {
    let id = id.unwrap_or_else(|| J::Str(uuid::Uuid::new_v4().to_string()));
    let mut p: Obj = vec![("id".into(), id)];
    if !payload.is_empty() {
        p.push(("payload".into(), J::Obj(payload)));
    }
    // Qdrant wants the field, empty when the point has no vector.
    p.push(("vector".into(), J::Obj(vectors)));
    J::Obj(p)
}

fn points_body(points: Vec<J>) -> String {
    J::Obj(vec![("points".into(), J::Arr(points))]).compact()
}

impl QdrantSession {
    fn refuse_writes(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir puntos.".into(),
            ));
        }
        Ok(())
    }

    /// One scroll page: its points and the next page's offset.
    pub(crate) async fn scroll(&self, collection: &str, body: Obj) -> Result<(Vec<J>, Option<J>)> {
        let answer = self
            .call(
                "POST",
                &format!("/collections/{}/points/scroll", seg(collection)),
                Some(&J::Obj(body).compact()),
            )
            .await?;
        let points = answer
            .at(&["result", "points"])
            .and_then(J::as_arr)
            .map(<[J]>::to_vec)
            .unwrap_or_default();
        let next = answer
            .at(&["result", "next_page_offset"])
            .filter(|n| !matches!(n, J::Null))
            .cloned();
        Ok((points, next))
    }

    /// Every page of the collection's points, handed to `each`.
    pub(crate) async fn scroll_all(
        &self,
        collection: &str,
        filter: Option<&J>,
        limit: usize,
        with_payload: J,
        with_vector: J,
        mut each: impl FnMut(Vec<J>) -> Result<()>,
    ) -> Result<()> {
        let mut offset: Option<J> = None;
        loop {
            let mut body: Obj = vec![
                ("limit".into(), J::Num(limit.into())),
                ("with_payload".into(), with_payload.clone()),
                ("with_vector".into(), with_vector.clone()),
            ];
            if let Some(f) = filter {
                body.push(("filter".into(), f.clone()));
            }
            if let Some(o) = offset.take() {
                body.push(("offset".into(), o));
            }
            let (points, next) = self.scroll(collection, body).await?;
            each(points)?;
            match next {
                Some(n) => offset = Some(n),
                None => return Ok(()),
            }
        }
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let name = spec.table.name.as_str();
        let info = self.collection_info(name).await?;
        let specs = vector_specs(&info);
        let filter = crate::delta::read_filter(spec.filter.as_deref())?;
        let (qfilter, buckets) = (filter.qdrant.as_ref(), filter.buckets.as_ref());
        let asked = spec.columns.as_deref();
        // Without asked-for columns: every payload key, indexed ones first.
        let mut keys: Vec<String> = Vec::new();
        let mut types: Vec<(String, &'static str)> = Vec::new();
        let mut numeric_ids = true;
        if asked.is_none() {
            if let Some(J::Obj(schema)) = info.get("payload_schema") {
                let mut indexed: Vec<String> = schema.iter().map(|(k, _)| k.clone()).collect();
                indexed.sort();
                keys.extend(indexed);
            }
            self.scroll_all(
                name,
                qfilter,
                KEY_PAGE,
                J::Bool(true),
                J::Bool(false),
                |points| {
                    for p in points.iter().filter(|p| buckets.is_none_or(|b| b.holds(p))) {
                        numeric_ids &= matches!(p.get("id"), Some(J::Num(_)));
                        if let Some(J::Obj(payload)) = p.get("payload") {
                            for (k, v) in payload {
                                if !keys.contains(k) {
                                    keys.push(k.clone());
                                }
                                if !types.iter().any(|(n, _)| n == k) && !matches!(v, J::Null) {
                                    types.push((k.clone(), observed(v)));
                                }
                            }
                        }
                    }
                    Ok(())
                },
            )
            .await?;
        }
        let cols = layout(&specs, &keys, asked);
        let tcols = transfer_columns(&cols, &info, &types, numeric_ids);
        sink.lock()
            .map_err(|_| Error::State("destino de lotes".into()))?
            .begin(&tcols)?;
        // Only what the columns need.
        let (with_payload, with_vector) = match asked {
            None => (J::Bool(true), J::Bool(true)),
            Some(_) => {
                let p: Vec<J> = cols
                    .iter()
                    .filter_map(|(_, c)| match c {
                        Col::Payload(k) => Some(J::Str(k.clone())),
                        _ => None,
                    })
                    .collect();
                let v: Vec<J> = cols
                    .iter()
                    .filter_map(|(_, c)| match c {
                        Col::Vector(s) => Some(J::Str(s.name.clone())),
                        _ => None,
                    })
                    .collect();
                (
                    if p.is_empty() {
                        J::Bool(false)
                    } else {
                        J::Arr(p)
                    },
                    if v.is_empty() {
                        J::Bool(false)
                    } else {
                        J::Arr(v)
                    },
                )
            }
        };
        let mut builder = BatchBuilder::new();
        self.scroll_all(name, qfilter, PAGE, with_payload, with_vector, |points| {
            let mut s = sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?;
            for p in points.iter().filter(|p| buckets.is_none_or(|b| b.holds(p))) {
                if asked.is_none() {
                    if let Some(k) = p
                        .get("payload")
                        .and_then(J::as_obj)
                        .and_then(|o| o.iter().map(|(k, _)| k).find(|k| !keys.contains(k)))
                    {
                        return Err(Error::Query(format!(
                            "el punto {} tiene el campo «{k}», que apareció mientras se copiaba (la colección cambió durante la copia); volvé a copiarla",
                            p.get("id").map(J::text).unwrap_or_default()
                        )));
                    }
                }
                builder.push(row_of(p, &cols), &mut *s)?;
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

    /// The columns of a load into `collection`, by name.
    async fn load_columns(&self, collection: &str, names: &[String]) -> Result<Vec<(String, Col)>> {
        let info = self.collection_info(collection).await?;
        let specs = vector_specs(&info);
        Ok(names
            .iter()
            .map(|n| (n.clone(), col_of(n, &specs)))
            .collect())
    }

    /// Upserts `points` (waiting for them).
    async fn upsert(&self, collection: &str, points: Vec<J>) -> Result<()> {
        if points.is_empty() {
            return Ok(());
        }
        self.call(
            "PUT",
            &format!("/collections/{}/points?wait=true", seg(collection)),
            Some(&points_body(points)),
        )
        .await?;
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
        let collection = spec.table.name.as_str();
        let cols = self.load_columns(collection, &names).await?;
        let mut loaded = 0u64;
        while let Some(batch) = source.next().await {
            loaded = self
                .load_batch(collection, &cols, batch, loaded, progress)
                .await?;
        }
        Ok(loaded)
    }

    /// Upserts one batch in requests of [`LOAD_POINTS`] / [`LOAD_BYTES`];
    /// the rows loaded so far.
    async fn load_batch(
        &self,
        collection: &str,
        cols: &[(String, Col)],
        batch: RowBatch,
        mut loaded: u64,
        progress: Progress<'_>,
    ) -> Result<u64> {
        let (mut points, mut bytes) = (Vec::new(), 0usize);
        for row in batch.rows {
            let (id, payload, vectors) = point_of(&row, cols).map_err(|e| {
                Error::Query(format!("Fila {}: {e}", loaded + points.len() as u64 + 1))
            })?;
            let p = upsert_point(id, payload, vectors);
            bytes += p.compact().len();
            points.push(p);
            if points.len() >= LOAD_POINTS || bytes >= LOAD_BYTES {
                let n = points.len() as u64;
                self.upsert(collection, std::mem::take(&mut points)).await?;
                bytes = 0;
                loaded += n;
                progress(loaded);
            }
        }
        if !points.is_empty() {
            let n = points.len() as u64;
            self.upsert(collection, points).await?;
            loaded += n;
            progress(loaded);
        }
        Ok(loaded)
    }

    /// Which of `ids` the collection has.
    pub(crate) async fn existing(&self, collection: &str, ids: &[J]) -> Result<Vec<J>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let body = J::Obj(vec![
            ("ids".into(), J::Arr(ids.to_vec())),
            ("with_payload".into(), J::Bool(false)),
            ("with_vector".into(), J::Bool(false)),
        ]);
        let answer = self
            .call(
                "POST",
                &format!("/collections/{}/points", seg(collection)),
                Some(&body.compact()),
            )
            .await?;
        Ok(answer
            .get("result")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|p| p.get("id").cloned())
            .collect())
    }

    async fn count(&self, collection: &str) -> Result<u64> {
        let answer = self
            .call(
                "POST",
                &format!("/collections/{}/points/count", seg(collection)),
                Some(r#"{"exact":true}"#),
            )
            .await?;
        Ok(answer
            .at(&["result", "count"])
            .and_then(J::as_u64)
            .unwrap_or(0))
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
        let collection = spec.table.name.as_str();
        if spec.mode.needs_key() && !(spec.key.len() == 1 && spec.key[0].eq_ignore_ascii_case("id"))
        {
            return Err(Error::Unsupported(
                "Qdrant actualiza puntos por su id: la clave tiene que ser la columna «id»".into(),
            ));
        }
        let _ = columns;
        let cols = self.load_columns(collection, &spec.columns).await?;
        let mut out = WriteResult::default();
        if spec.mode == WriteMode::Replace {
            out.deleted = self.count(collection).await?;
            self.call(
                "POST",
                &format!("/collections/{}/points/delete?wait=true", seg(collection)),
                Some(r#"{"filter":{}}"#),
            )
            .await?;
        }
        let mut done = 0u64;
        while let Some(batch) = source.next().await {
            let mut rows = Vec::with_capacity(batch.rows.len());
            for (i, row) in batch.rows.iter().enumerate() {
                let p = point_of(row, &cols)
                    .map_err(|e| Error::Query(format!("Fila {}: {e}", done + i as u64 + 1)))?;
                rows.push(p);
            }
            let ids: Vec<J> = rows.iter().filter_map(|(id, _, _)| id.clone()).collect();
            let found = match spec.mode {
                WriteMode::Replace => Vec::new(),
                _ => self.existing(collection, &ids).await?,
            };
            match spec.mode {
                // The import's "insert only the new rows" isn't one of this
                // engine's modes: the app looks the keys up itself.
                WriteMode::InsertNew => {
                    return Err(Error::Unsupported(
                        "Qdrant no escribe en modo «insertar solo las filas nuevas»".into(),
                    ));
                }
                WriteMode::Insert | WriteMode::Replace => {
                    if let Some(id) = found.first() {
                        return Err(Error::Query(format!(
                            "el punto {} ya existe: «Insertar» no cambia puntos que ya están (usá «Actualizar o insertar»){}",
                            id.text(),
                            written(&out)
                        )));
                    }
                    let n = rows.len() as u64;
                    let points = rows
                        .into_iter()
                        .map(|(id, p, v)| upsert_point(id, p, v))
                        .collect();
                    self.upsert(collection, points)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    out.inserted += n;
                }
                WriteMode::Update | WriteMode::Upsert => {
                    let mut ops = Vec::new();
                    let mut inserts = Vec::new();
                    for (id, payload, vectors) in rows {
                        let Some(id) = id else {
                            return Err(Error::Query(format!(
                                "una fila no tiene id: «Actualizar» va por el id de cada punto{}",
                                written(&out)
                            )));
                        };
                        if found.contains(&id) {
                            ops.extend(update_ops(&id, payload, vectors, &cols));
                            out.updated += 1;
                        } else if spec.mode == WriteMode::Upsert {
                            inserts.push(upsert_point(Some(id), payload, vectors));
                            out.inserted += 1;
                        }
                    }
                    if !ops.is_empty() {
                        let body = J::Obj(vec![("operations".into(), J::Arr(ops))]);
                        self.call(
                            "POST",
                            &format!("/collections/{}/points/batch?wait=true", seg(collection)),
                            Some(&body.compact()),
                        )
                        .await
                        .map_err(|e| with_written(e, &out))?;
                    }
                    self.upsert(collection, inserts)
                        .await
                        .map_err(|e| with_written(e, &out))?;
                }
            }
            done += batch.rows.len() as u64;
            progress(done);
        }
        Ok(out)
    }
}

/// The batch operations that set a point's payload keys and vectors (the
/// write's vector columns left null are dropped from the point).
fn update_ops(id: &J, payload: Obj, vectors: Obj, cols: &[(String, Col)]) -> Vec<J> {
    let mut ops = Vec::new();
    let op = |k: &str, v: J| J::Obj(vec![(k.to_string(), v)]);
    // Payload keys given as null are set to null.
    let mut payload = payload;
    for (_, c) in cols {
        if let Col::Payload(k) = c {
            if !payload.iter().any(|(n, _)| n == k) {
                payload.push((k.clone(), J::Null));
            }
        }
    }
    if !payload.is_empty() {
        ops.push(op(
            "set_payload",
            J::Obj(vec![
                ("payload".into(), J::Obj(payload)),
                ("points".into(), J::Arr(vec![id.clone()])),
            ]),
        ));
    }
    let dropped: Vec<J> = cols
        .iter()
        .filter_map(|(_, c)| match c {
            Col::Vector(s) if !vectors.iter().any(|(n, _)| *n == s.name) => {
                Some(J::Str(s.name.clone()))
            }
            _ => None,
        })
        .collect();
    if !vectors.is_empty() {
        let p = J::Obj(vec![
            ("id".into(), id.clone()),
            ("vector".into(), J::Obj(vectors)),
        ]);
        ops.push(op(
            "update_vectors",
            J::Obj(vec![("points".into(), J::Arr(vec![p]))]),
        ));
    }
    if !dropped.is_empty() {
        ops.push(op(
            "delete_vectors",
            J::Obj(vec![
                ("points".into(), J::Arr(vec![id.clone()])),
                ("vector".into(), J::Arr(dropped)),
            ]),
        ));
    }
    ops
}

/// What a failing write already wrote, for its message.
fn written(out: &WriteResult) -> String {
    let n = out.inserted + out.updated;
    if n == 0 && out.deleted == 0 {
        String::new()
    } else {
        format!(
            " (Qdrant no tiene transacciones: ya se escribieron {n} puntos{})",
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
    use dbine_driver::VectorElement;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn spec(name: &str, sparse: bool, multi: bool) -> VectorSpec {
        VectorSpec {
            name: name.into(),
            dims: Some(3),
            elem: VectorElement::F32,
            sparse,
            multi,
            distance: Some("Cosine".into()),
        }
    }

    fn specs() -> Vec<VectorSpec> {
        vec![
            spec("text", false, false),
            spec("colbert", false, true),
            spec("bm25", true, false),
        ]
    }

    #[test]
    fn points_become_typed_rows() {
        let keys = vec![
            "title".to_string(),
            "n".to_string(),
            "text".to_string(),
            "gone".to_string(),
        ];
        let cols = layout(&specs(), &keys, None);
        let names: Vec<&str> = cols.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "id",
                "title",
                "n",
                "payload.text",
                "gone",
                "text",
                "colbert",
                "bm25"
            ]
        );
        let p = j(
            r#"{"id":7,"payload":{"title":"a","n":null,"text":{"x":[1]}},
                     "vector":{"text":[0.5,1.0,2.0],"colbert":[[1.0,0.0]],"bm25":{"indices":[1],"values":[0.5]}}}"#,
        );
        assert_eq!(
            row_of(&p, &cols),
            vec![
                Cell::UInt(7),
                Cell::Text("a".into()),
                Cell::Json("null".into()),
                Cell::Json(r#"{"x":[1]}"#.into()),
                Cell::Null,
                Cell::Text("[0.5,1,2]".into()),
                Cell::Json("[[1.0,0.0]]".into()),
                Cell::Json(r#"{"indices":[1],"values":[0.5]}"#.into()),
            ]
        );
        // A UUID id; a point without vectors.
        let p = j(r#"{"id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","payload":{}}"#);
        let row = row_of(&p, &cols);
        assert_eq!(
            row[0],
            Cell::Uuid("5c56c793-69f3-4fbf-87e6-c4bf54c28c26".into())
        );
        assert!(row[5..].iter().all(|c| *c == Cell::Null));
        // The unnamed vector comes as a plain list.
        let unnamed = vec![spec("", false, false)];
        let cols = layout(&unnamed, &[], None);
        assert_eq!(cols[1].0, "vector");
        assert_eq!(
            row_of(&j(r#"{"id":1,"vector":[1.0,2.0,3.0]}"#), &cols)[1],
            Cell::Text("[1,2,3]".into())
        );
        // Asked-for columns, in their order.
        let asked = vec![
            "text".to_string(),
            "id".to_string(),
            "payload.id".to_string(),
        ];
        let cols = layout(&specs(), &[], Some(&asked));
        assert_eq!(cols[0].1, Col::Vector(spec("text", false, false)));
        assert_eq!(cols[1].1, Col::Id);
        assert_eq!(cols[2].1, Col::Payload("id".into()));
    }

    #[test]
    fn columns_carry_their_types() {
        let info = j(r#"{"payload_schema":{"title":{"data_type":"keyword"}}}"#);
        let cols = layout(&specs(), &["title".into(), "n".into()], None);
        let t = transfer_columns(&cols, &info, &[("n".into(), "integer")], false);
        let got: Vec<(&str, &str, bool)> = t
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "uuid", false),
                ("title", "keyword", true),
                ("n", "integer", true),
                ("text", "vector(3)", true),
                ("colbert", "multivector(3)", true),
                ("bm25", "sparse_vector", true),
            ]
        );
    }

    #[test]
    fn rows_become_points_again() {
        let cols = vec![
            ("id".to_string(), Col::Id),
            ("title".to_string(), Col::Payload("title".into())),
            ("n".to_string(), Col::Payload("n".into())),
            ("meta".to_string(), Col::Payload("meta".into())),
            ("text".to_string(), Col::Vector(spec("text", false, false))),
            (
                "colbert".to_string(),
                Col::Vector(spec("colbert", false, true)),
            ),
            ("bm25".to_string(), Col::Vector(spec("bm25", true, false))),
        ];
        let (id, payload, vectors) = point_of(
            &[
                Cell::Text("42".into()),
                Cell::Text("a".into()),
                Cell::Json("null".into()),
                Cell::Json(r#"{"x":1}"#.into()),
                Cell::Text("[0.5,1,2]".into()),
                Cell::Json("[[1,0,0]]".into()),
                Cell::Json(r#"{"indices":[1],"values":[0.5]}"#.into()),
            ],
            &cols,
        )
        .unwrap();
        assert_eq!(id, Some(J::Num(42u64.into())));
        assert_eq!(
            J::Obj(payload).compact(),
            r#"{"title":"a","n":null,"meta":{"x":1}}"#
        );
        assert_eq!(
            J::Obj(vectors).compact(),
            r#"{"text":[0.5,1,2],"colbert":[[1.0,0.0,0.0]],"bm25":{"indices":[1],"values":[0.5]}}"#
        );
        // A missing key and a missing vector are left out; no id is a new UUID.
        let (id, payload, vectors) = point_of(
            &[
                Cell::Null,
                Cell::Null,
                Cell::Int(3),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
            ],
            &cols,
        )
        .unwrap();
        assert!(id.is_none());
        assert_eq!(J::Obj(payload.clone()).compact(), r#"{"n":3}"#);
        assert!(vectors.is_empty());
        // Another engine's sparse vector, as Qdrant's (indices from 0):
        // pgvector's text (positions from 1) and Oracle's (from 0).
        for other in ["{1:0.5,3:0.25}/10", "[10,[0,2],[0.5,0.25]]"] {
            let mut row = vec![Cell::UInt(1)];
            row.extend(vec![Cell::Null; 5]);
            row.push(Cell::Text(other.into()));
            let (_, _, v) = point_of(&row, &cols).unwrap();
            assert_eq!(
                J::Obj(v).compact(),
                r#"{"bm25":{"indices":[0,2],"values":[0.5,0.25]}}"#,
                "{other}"
            );
        }
        let p = upsert_point(id, payload, vectors);
        assert!(uuid::Uuid::try_parse(p.get("id").and_then(J::as_str).unwrap()).is_ok());
        // Without vectors, the field is still there: Qdrant wants it.
        assert_eq!(p.get("vector").map(J::compact).as_deref(), Some("{}"));
        // Bad values say which column.
        let bad = |row: Vec<Cell>| point_of(&row, &cols).unwrap_err().to_string();
        let mut row = vec![Cell::Int(-1); 1];
        row.extend(vec![Cell::Null; 6]);
        assert!(bad(row).contains("entero sin signo"));
        let mut row = vec![Cell::UInt(1), Cell::Null, Cell::Null, Cell::Null];
        row.extend([Cell::Text("hola".into()), Cell::Null, Cell::Null]);
        assert!(bad(row).contains("«text»"));
        let mut row = vec![
            Cell::UInt(1),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
        ];
        row.push(Cell::Text("[1,2]".into()));
        assert!(bad(row).contains("«bm25»"));
    }

    #[test]
    fn payload_cells_keep_their_type() {
        assert_eq!(
            payload_json(&Cell::Decimal("12.50".into())),
            Some(J::Num(serde_json::from_str("12.50").unwrap()))
        );
        assert_eq!(
            payload_json(&Cell::DateTime("2024-01-31 10:00:00".into())),
            Some(J::Str("2024-01-31 10:00:00".into()))
        );
        assert_eq!(
            payload_json(&Cell::Bytes(vec![0xAB])),
            Some(J::Str("0xAB".into()))
        );
        assert_eq!(
            payload_json(&Cell::Json("not json".into())),
            Some(J::Str("not json".into()))
        );
        assert_eq!(payload_json(&Cell::Null), None);
    }

    #[test]
    fn updates_set_what_is_given_and_drop_null_vectors() {
        let cols = vec![
            ("id".to_string(), Col::Id),
            ("title".to_string(), Col::Payload("title".into())),
            ("n".to_string(), Col::Payload("n".into())),
            ("text".to_string(), Col::Vector(spec("text", false, false))),
            ("bm25".to_string(), Col::Vector(spec("bm25", true, false))),
        ];
        let ops = update_ops(
            &J::Num(1u64.into()),
            vec![("title".into(), J::Str("b".into()))],
            vec![("text".into(), j("[1,2,3]"))],
            &cols,
        );
        let got: Vec<String> = ops.iter().map(J::compact).collect();
        assert_eq!(
            got,
            [
                r#"{"set_payload":{"payload":{"title":"b","n":null},"points":[1]}}"#,
                r#"{"update_vectors":{"points":[{"id":1,"vector":{"text":[1,2,3]}}]}}"#,
                r#"{"delete_vectors":{"points":[1],"vector":["bm25"]}}"#,
            ]
        );
    }

    #[test]
    fn the_read_filter_is_qdrant_s() {
        assert!(read_filter(None).unwrap().is_none());
        assert!(read_filter(Some(" ")).unwrap().is_none());
        let f = read_filter(Some(r#"{"must":[{"key":"a","match":{"value":1}}]}"#)).unwrap();
        assert!(f.unwrap().get("must").is_some());
        assert!(read_filter(Some("a = 1")).is_err());
    }
}
