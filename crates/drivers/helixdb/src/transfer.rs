//! Bulk transfer (see `dbine_driver::transfer`) and the notebook's write
//! cell (`dbine_driver::write`) for HelixDB.
//!
//! - **Reading** pages a label by `$id` (keyset: `$id >` the last one,
//!   ordered by `$id`, [`PAGE`] elements per request), every property of
//!   each. Without asked-for columns, a first pass gathers every property of
//!   the label, so the read hands over all of them (one that shows up only
//!   during the copy fails the read: the label changed meanwhile). Columns:
//!   `$id` (and `$from`, `$to` for edges), the properties in order of
//!   appearance, the vectors last. Cells: ids are unsigned integers, a
//!   vector property with an index is its JSON array text (`f32`), lists
//!   and objects are JSON, and a property whose values are all HelixDB
//!   date-times (`2024-01-31T13:45:00.000Z`) is a date-time.
//!   `ReadSpec::filter` is a native predicate (JSON), joined to the label's.
//! - **Loading** adds the rows ([`LOAD_ROWS`] or [`LOAD_BYTES`] per write
//!   request, each one transaction): `$id` is left out (HelixDB numbers new
//!   elements) and so is `$label`; an edge needs `$from` and `$to`, the ids
//!   of nodes that exist. Dates become HelixDB date-times, vectors `f32`
//!   arrays, lists and objects HelixDB's own.
//! - **Writing by mode** matches rows by the key: `$id`, or properties
//!   (every key property equal). Update sets the other columns of the
//!   matching elements (a null removes the property), Upsert does that and
//!   adds a row nothing matched (a conditional entry of the same request),
//!   Replace drops every element of the label first. Each request is one
//!   transaction; what was written before a failure stays.

use crate::catalog::VectorSpec;
use crate::native::{self, obj, s, Entity};
use crate::value::{self, As};
use crate::HelixSession;
use dbine_driver::transfer::{
    BatchBuilder, BatchSinkRef, BatchSource, Cell, LoadSpec, Progress, ReadSpec, TransferColumn,
};
use dbine_driver::{Error, Result, WriteMode, WriteResult, WriteSpec};
use dbine_driver_elasticsearch::json::J;

/// Elements per read page.
pub const PAGE: u64 = 500;
/// Rows per write request…
pub const LOAD_ROWS: usize = 500;
/// …and bytes of request body (a Helix Cloud gateway takes 2 MiB).
pub const LOAD_BYTES: usize = 1_500_000;

/// What a column of the transfer is.
#[derive(Debug, Clone, PartialEq)]
pub enum Col {
    Id,
    From,
    To,
    Label,
    /// A property; `Some(dims)` for a vector.
    Prop(Option<u32>),
}

/// A column by its name: the system names, or a property (a vector when
/// the label has a vector index on it).
pub fn col_of(name: &str, specs: &[VectorSpec]) -> Col {
    match name {
        "$id" => Col::Id,
        "$from" => Col::From,
        "$to" => Col::To,
        "$label" => Col::Label,
        _ => Col::Prop(specs.iter().find(|s| s.property == name).map(|s| s.dims)),
    }
}

/// Whether a text is a HelixDB date-time as its answers write it
/// (`2024-01-31T13:45:00.000Z`).
pub fn is_helix_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 24
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'.'
        && b[23] == b'Z'
        && chrono::DateTime::parse_from_rfc3339(s).is_ok()
}

/// A read cell from a property's value. `date`: the column holds
/// date-times.
pub fn cell_of(v: Option<&J>, col: &Col, date: bool) -> Cell {
    let Some(v) = v else {
        return Cell::Null;
    };
    match (col, v) {
        (_, J::Null) => Cell::Null,
        (Col::Id | Col::From | Col::To, J::Num(n)) => n
            .as_u64()
            .map(Cell::UInt)
            .unwrap_or_else(|| Cell::Text(n.to_string())),
        (Col::Prop(Some(_)), J::Arr(_)) => match crate::rows::vector_cell(v) {
            serde_json::Value::String(text) => Cell::Text(text),
            other => Cell::Json(other.to_string()),
        },
        (_, J::Bool(b)) => Cell::Bool(*b),
        (_, J::Num(n)) => n
            .as_i64()
            .map(Cell::Int)
            .or_else(|| n.as_u64().map(Cell::UInt))
            .unwrap_or_else(|| Cell::Float(n.as_f64().unwrap_or(f64::NAN))),
        (_, J::Str(text)) if date && is_helix_date(text) => {
            // `2024-01-31T13:45:00.000Z` → `2024-01-31 13:45:00.000+00:00`.
            Cell::DateTimeTz(format!("{} {}+00:00", &text[..10], &text[11..23]))
        }
        (_, J::Str(text)) => Cell::Text(text.clone()),
        (_, other) => Cell::Json(other.compact()),
    }
}

fn tag(name: &str, v: J) -> J {
    obj([(name, v)])
}

fn date_tag(text: &str) -> Option<J> {
    value::date_millis(text).map(|ms| tag("date_time", J::Num(ms.into())))
}

/// A loaded cell as HelixDB's tagged value (`None`: null, left out).
/// `type_name` is the source column's type.
pub fn tagged_of(c: &Cell, col: &Col, type_name: &str) -> Result<Option<J>> {
    let vector_col =
        matches!(col, Col::Prop(Some(_))) || crate::ddl::vector_dims(type_name).is_some();
    let date_col = crate::edit::is_date_type(type_name);
    Ok(Some(match c {
        Cell::Null => return Ok(None),
        Cell::Bool(b) => tag("bool", J::Bool(*b)),
        Cell::Int(i) => tag("i64", J::Num((*i).into())),
        Cell::UInt(u) => match i64::try_from(*u) {
            Ok(i) => tag("i64", J::Num(i.into())),
            Err(_) => {
                return Err(Error::Query(format!(
                    "HelixDB guarda enteros de 64 bits con signo: {u} no entra."
                )))
            }
        },
        Cell::Float(f) => match serde_json::Number::from_f64(*f) {
            Some(n) => tag("f64", J::Num(n)),
            None => {
                return Err(Error::Query(
                    "HelixDB no guarda NaN ni infinitos en un número.".into(),
                ))
            }
        },
        Cell::Decimal(d) => match d.parse::<f64>().ok().and_then(serde_json::Number::from_f64) {
            Some(n) => tag("f64", J::Num(n)),
            None => tag("string", s(d)),
        },
        Cell::Text(t) | Cell::Json(t) if vector_col => {
            return value::tagged(&serde_json::Value::String(t.clone()), As::Vector).map(Some)
        }
        Cell::Text(t) if date_col => date_tag(t).unwrap_or_else(|| tag("string", s(t))),
        Cell::Text(t) | Cell::Uuid(t) | Cell::Time(t) => tag("string", s(t)),
        Cell::Json(t) => match J::parse(t) {
            Ok(j) => value::tagged(&j.cell_json(), As::Plain)?,
            Err(_) => tag("string", s(t)),
        },
        Cell::Bytes(b) => tag(
            "bytes",
            J::Arr(b.iter().map(|x| J::Num((*x).into())).collect()),
        ),
        Cell::Date(d) | Cell::DateTime(d) | Cell::DateTimeTz(d) => {
            date_tag(d).unwrap_or_else(|| tag("string", s(d)))
        }
    }))
}

/// `J` back to a `serde_json::Value` (for the tagging, which reads grid
/// values).
trait CellJson {
    fn cell_json(&self) -> serde_json::Value;
}

impl CellJson for J {
    fn cell_json(&self) -> serde_json::Value {
        serde_json::from_str(&self.compact()).unwrap_or(serde_json::Value::Null)
    }
}

/// The type of a transfer column from what was seen.
fn type_name(col: &Col, seen: Option<&'static str>, date: bool) -> String {
    match col {
        Col::Id | Col::From | Col::To => "id".into(),
        Col::Label => "string".into(),
        Col::Prop(Some(d)) => format!("vector({d})"),
        Col::Prop(None) if date => "date_time".into(),
        Col::Prop(None) => seen.unwrap_or("").to_string(),
    }
}

/// What a read learns of each property: its type, and whether every value
/// is a date-time.
#[derive(Default, Clone)]
struct Seen {
    name: String,
    data_type: Option<&'static str>,
    dates: bool,
    any: bool,
}

fn type_of(v: &J) -> Option<&'static str> {
    Some(match v {
        J::Null => return None,
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "float",
        J::Num(_) => "integer",
        J::Str(_) => "string",
        J::Arr(_) => "array",
        J::Obj(_) => "object",
    })
}

fn observe(seen: &mut Vec<Seen>, row: &J) {
    for (k, v) in row.as_obj().map(Vec::as_slice).unwrap_or_default() {
        if k.starts_with('$') {
            continue;
        }
        let i = match seen.iter().position(|s| &s.name == k) {
            Some(i) => i,
            None => {
                seen.push(Seen {
                    name: k.clone(),
                    dates: true,
                    ..Seen::default()
                });
                seen.len() - 1
            }
        };
        let s = &mut seen[i];
        if matches!(v, J::Null) {
            continue;
        }
        s.data_type = s.data_type.or(type_of(v));
        s.dates &= matches!(v, J::Str(t) if is_helix_date(t));
        s.any = true;
    }
}

/// The ids every page is read after.
fn page_request(entity: Entity, label: &str, after: Option<u64>, filter: Option<&J>, n: u64) -> J {
    let mut predicates = vec![native::label_is(label)];
    if let Some(a) = after {
        predicates.push(native::compare(
            "gt",
            native::property("$id"),
            native::constant(tag("i64", J::Num(a.into()))),
        ));
    }
    if let Some(f) = filter {
        predicates.push(f.clone());
    }
    let scan = native::where_(entity, native::and(predicates));
    let ordered = native::step(
        "order_by",
        scan,
        vec![("property", s("$id")), ("order", s("asc"))],
    );
    native::request(
        false,
        "dbine_read",
        vec![(
            "rows",
            native::all_properties(entity, native::limit(ordered, n)),
        )],
    )
}

/// A read's filter: a native predicate (JSON), or a sync's buckets.
pub fn read_filter(text: Option<&str>) -> Result<Option<J>> {
    match text.map(str::trim).filter(|t| !t.is_empty()) {
        None => Ok(None),
        Some(t) => J::parse(t).map(Some).map_err(|e| {
            Error::Query(format!(
                "El filtro de una lectura de HelixDB es un predicado nativo en JSON, por ejemplo {{\"eq\": {{\"left\": {{\"property\": \"año\"}}, \"right\": {{\"constant\": {{\"i64\": 2024}}}}}}}}: {e}"
            ))
        }),
    }
}

/// A row of cells as the add of a new element.
pub fn add_of(
    entity: Entity,
    label: &str,
    cols: &[(String, Col)],
    types: &[String],
    row: &[Cell],
    n: u64,
) -> Result<J> {
    let mut props = Vec::new();
    let (mut from, mut to) = (None, None);
    for (((name, col), ty), c) in cols.iter().zip(types).zip(row) {
        match col {
            Col::Id | Col::Label => {}
            Col::From => from = id_cell(c),
            Col::To => to = id_cell(c),
            Col::Prop(_) => {
                if let Some(v) = tagged_of(c, col, ty)? {
                    props.push(J::Arr(vec![s(name), tag("value", v)]));
                }
            }
        }
    }
    let props = J::Arr(props);
    Ok(match entity {
        Entity::Node => obj([("add_n", obj([("label", s(label)), ("properties", props)]))]),
        Entity::Edge => {
            let (Some(from), Some(to)) = (from, to) else {
                return Err(Error::Query(format!(
                    "Fila {n}: una arista necesita $from y $to, los ids de los nodos que une."
                )));
            };
            obj([(
                "add_e",
                obj([
                    ("input", native::by_ids(Entity::Node, &[from])),
                    ("label", s(label)),
                    ("to", obj([("ids", J::Arr(vec![native::n(to)]))])),
                    ("properties", props),
                ]),
            )])
        }
    })
}

fn id_cell(c: &Cell) -> Option<u64> {
    match c {
        Cell::UInt(u) => Some(*u),
        Cell::Int(i) => u64::try_from(*i).ok(),
        Cell::Text(t) | Cell::Decimal(t) => t.trim().parse().ok(),
        _ => None,
    }
}

/// A write request of `entries`, each `(name, root, condition)`.
fn write_request(name: &str, entries: Vec<(String, J, Option<J>)>) -> J {
    let returns = J::Arr(entries.iter().map(|(n, _, _)| s(n)).collect());
    let list = J::Arr(
        entries
            .into_iter()
            .map(|(n, root, condition)| {
                let mut q = vec![("name".to_string(), s(&n)), ("root".to_string(), root)];
                if let Some(c) = condition {
                    q.push(("condition".to_string(), c));
                }
                obj([("query", J::Obj(q))])
            })
            .collect(),
    );
    obj([
        ("request_type", s("write")),
        ("query_name", s(name)),
        (
            "query",
            obj([("write", obj([("entries", list), ("returns", returns)]))]),
        ),
    ])
}

/// What a write answered for its `a…` (add) and `u…` (update) entries.
fn counted(answer: &J, prefix: char) -> u64 {
    answer
        .as_obj()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|(k, _)| k.starts_with(prefix))
        .map(|(_, v)| v.as_arr().map_or(0, |a| a.len() as u64))
        .sum()
}

impl HelixSession {
    fn refuse_writes(&self) -> Result<()> {
        if self.read_only() {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir nodos ni aristas.".into(),
            ));
        }
        Ok(())
    }

    /// Every element of a label, page by page, in `$id` order.
    pub(crate) async fn scan(
        &self,
        entity: Entity,
        label: &str,
        filter: Option<&J>,
        mut each: impl FnMut(&[J]) -> Result<()>,
    ) -> Result<()> {
        let mut after = None;
        loop {
            let answer = self
                .api
                .query(&page_request(entity, label, after, filter, PAGE))
                .await?;
            let rows = answer.get("rows").and_then(J::as_arr).unwrap_or_default();
            if rows.is_empty() {
                return Ok(());
            }
            each(rows)?;
            let last = rows.last().and_then(|r| r.get("$id")).and_then(J::as_u64);
            match last {
                Some(l) if (rows.len() as u64) == PAGE => after = Some(l),
                _ => return Ok(()),
            }
        }
    }

    /// The label's vector properties.
    pub(crate) async fn vector_specs_of(
        &self,
        entity: Entity,
        label: &str,
    ) -> Result<Vec<VectorSpec>> {
        let (_, indexes) = self.shape(entity, label).await?;
        Ok(crate::catalog::vector_specs(&indexes))
    }

    pub(crate) async fn transfer_read(&self, spec: &ReadSpec, sink: BatchSinkRef) -> Result<u64> {
        let entity = Entity::of_kind(&spec.table.kind);
        let label = spec.table.name.as_str();
        let specs = self.vector_specs_of(entity, label).await?;
        let filter = crate::delta::read_filter(spec.filter.as_deref())?;
        let (predicate, buckets) = (filter.predicate.as_ref(), filter.buckets.as_ref());
        let mut seen: Vec<Seen> = Vec::new();
        let names: Vec<String> = match &spec.columns {
            Some(asked) => {
                // Types from a sample.
                for row in
                    crate::schema::sample(&self.api, entity, label, crate::schema::SAMPLE).await?
                {
                    observe(&mut seen, &row);
                }
                asked.clone()
            }
            None => {
                self.scan(entity, label, predicate, |rows| {
                    for r in rows {
                        observe(&mut seen, r);
                    }
                    Ok(())
                })
                .await?;
                let mut names: Vec<String> = match entity {
                    Entity::Node => vec!["$id".into()],
                    Entity::Edge => vec!["$id".into(), "$from".into(), "$to".into()],
                };
                let (vectors, props): (Vec<&Seen>, Vec<&Seen>) = seen
                    .iter()
                    .partition(|p| specs.iter().any(|s| s.property == p.name));
                names.extend(props.iter().map(|p| p.name.clone()));
                names.extend(vectors.iter().map(|p| p.name.clone()));
                names.extend(
                    specs
                        .iter()
                        .filter(|s| !names.contains(&s.property))
                        .map(|s| s.property.clone())
                        .collect::<Vec<_>>(),
                );
                names
            }
        };
        let cols: Vec<(String, Col, bool)> = names
            .iter()
            .map(|n| {
                let seen = seen.iter().find(|p| &p.name == n);
                let date = seen.is_some_and(|p| p.any && p.dates);
                (n.clone(), col_of(n, &specs), date)
            })
            .collect();
        let tcols: Vec<TransferColumn> = cols
            .iter()
            .map(|(n, c, date)| TransferColumn {
                name: n.clone(),
                type_name: type_name(
                    c,
                    seen.iter().find(|p| &p.name == n).and_then(|p| p.data_type),
                    *date,
                ),
                nullable: !matches!(c, Col::Id | Col::From | Col::To),
            })
            .collect();
        sink.lock()
            .map_err(|_| Error::State("destino de lotes".into()))?
            .begin(&tcols)?;
        let mut builder = BatchBuilder::new();
        let asked = spec.columns.is_some();
        self.scan(entity, label, predicate, |rows| {
            let mut sink = sink
                .lock()
                .map_err(|_| Error::State("destino de lotes".into()))?;
            for r in rows {
                if buckets.is_some_and(|b| !b.holds(r)) {
                    continue;
                }
                if !asked {
                    if let Some(k) = r
                        .as_obj()
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                        .iter()
                        .map(|(k, _)| k)
                        .find(|k| !k.starts_with('$') && !names.contains(k))
                    {
                        return Err(Error::Query(format!(
                            "El elemento {} tiene la propiedad {k}, que apareció mientras se copiaba: la etiqueta cambió durante la copia. Volvé a copiarla.",
                            r.get("$id").map(J::text).unwrap_or_default()
                        )));
                    }
                }
                let row: Vec<Cell> = cols
                    .iter()
                    .map(|(n, c, date)| cell_of(r.get(n), c, *date))
                    .collect();
                builder.push(row, &mut *sink)?;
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

    /// A load's columns: by name, vectors by the label's indexes or by
    /// their type.
    async fn load_columns(
        &self,
        entity: Entity,
        label: &str,
        columns: &[TransferColumn],
        names: &[String],
    ) -> Result<(Vec<(String, Col)>, Vec<String>)> {
        let specs = self
            .vector_specs_of(entity, label)
            .await
            .unwrap_or_default();
        let cols = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let ty = columns.get(i).map(|c| c.type_name.as_str()).unwrap_or("");
                let col = match col_of(n, &specs) {
                    Col::Prop(None) => Col::Prop(crate::ddl::vector_dims(ty)),
                    other => other,
                };
                (n.clone(), col)
            })
            .collect();
        let types = names
            .iter()
            .enumerate()
            .map(|(i, _)| {
                columns
                    .get(i)
                    .map(|c| c.type_name.clone())
                    .unwrap_or_default()
            })
            .collect();
        Ok((cols, types))
    }

    /// Sends one write; an edge that wasn't made (a node missing) fails it.
    async fn send_write(&self, request: &J, edges: bool, rows: u64) -> Result<J> {
        let answer = self.api.query(request).await?;
        if edges {
            let made = counted(&answer, 'a');
            if made < rows {
                return Err(Error::Query(format!(
                    "HelixDB no creó {} de las aristas: sus $from o $to no son ids de nodos que existan.",
                    rows - made
                )));
            }
        }
        Ok(answer)
    }

    pub(crate) async fn transfer_load(
        &self,
        spec: &LoadSpec,
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<u64> {
        self.refuse_writes()?;
        let entity = Entity::of_kind(&spec.table.kind);
        let label = spec.table.name.clone();
        let (cols, types) = self
            .load_columns(entity, &label, columns, &spec.columns)
            .await?;
        let mut done = 0u64;
        let mut pending: Vec<(String, J, Option<J>)> = Vec::new();
        let mut bytes = 0usize;
        while let Some(batch) = source.next().await {
            for row in &batch.rows {
                let n = done + pending.len() as u64 + 1;
                let add = add_of(entity, &label, &cols, &types, row, n)?;
                bytes += add.compact().len();
                pending.push((format!("a{}", pending.len() + 1), add, None));
                if pending.len() >= LOAD_ROWS || bytes >= LOAD_BYTES {
                    let rows = pending.len() as u64;
                    let req = write_request("dbine_load", std::mem::take(&mut pending));
                    self.send_write(&req, entity == Entity::Edge, rows).await?;
                    done += rows;
                    bytes = 0;
                    progress(done);
                }
            }
        }
        if !pending.is_empty() {
            let rows = pending.len() as u64;
            let req = write_request("dbine_load", pending);
            self.send_write(&req, entity == Entity::Edge, rows).await?;
            done += rows;
            progress(done);
        }
        self.forget();
        Ok(done)
    }

    pub(crate) async fn transfer_write(
        &self,
        spec: &WriteSpec,
        columns: &[TransferColumn],
        source: &mut dyn BatchSource,
        progress: Progress<'_>,
    ) -> Result<WriteResult> {
        spec.check()?;
        self.refuse_writes()?;
        let entity = Entity::of_kind(&spec.table.kind);
        let label = spec.table.name.clone();
        let mut out = WriteResult {
            notes: vec![
                "HelixDB escribe cada lote en una transacción: si la escritura se corta, quedan los lotes ya escritos."
                    .into(),
            ],
            ..Default::default()
        };
        if spec.mode == WriteMode::Replace {
            let gone = crate::schema::count(&self.api, entity, &label).await?;
            let drop = native::request(
                true,
                "dbine_replace",
                vec![(
                    "d",
                    obj([("drop", obj([("input", native::of_label(entity, &label))]))]),
                )],
            );
            self.api.query(&drop).await?;
            out.deleted = gone;
        }
        let (cols, types) = self
            .load_columns(entity, &label, columns, &spec.columns)
            .await?;
        let key_at: Vec<usize> = spec
            .key
            .iter()
            .filter_map(|k| spec.columns.iter().position(|c| c.eq_ignore_ascii_case(k)))
            .collect();
        let by_id = spec.key.len() == 1 && spec.key[0] == "$id";
        let mut reviewed = 0u64;
        let mut pending: Vec<(String, J, Option<J>)> = Vec::new();
        let mut adds = 0u64;
        while let Some(batch) = source.next().await {
            for row in &batch.rows {
                reviewed += 1;
                let i = pending.len() + 1;
                match spec.mode {
                    // The import's "insert only the new rows" isn't one of this
                    // engine's modes: the app looks the keys up itself.
                    WriteMode::InsertNew => {
                        return Err(Error::Unsupported(
                            "HelixDB no escribe en modo «insertar solo las filas nuevas»".into(),
                        ));
                    }
                    WriteMode::Insert | WriteMode::Replace => {
                        pending.push((
                            format!("a{i}"),
                            add_of(entity, &label, &cols, &types, row, reviewed)?,
                            None,
                        ));
                        adds += 1;
                    }
                    WriteMode::Update | WriteMode::Upsert => {
                        let target = if by_id {
                            let id = row.get(key_at[0]).and_then(id_cell).ok_or_else(|| {
                                Error::Query(format!(
                                    "Fila {reviewed}: $id tiene que ser el id de un elemento."
                                ))
                            })?;
                            native::by_ids(entity, &[id])
                        } else {
                            let mut preds = vec![native::label_is(&label)];
                            for &k in &key_at {
                                let (name, col) = &cols[k];
                                let v = tagged_of(&row[k], col, &types[k])?.ok_or_else(|| {
                                    Error::Query(format!(
                                        "Fila {reviewed}: la clave {name} es nula."
                                    ))
                                })?;
                                preds.push(native::compare(
                                    "eq",
                                    native::property(name),
                                    native::constant(v),
                                ));
                            }
                            native::where_(entity, native::and(preds))
                        };
                        let mut node = target;
                        for (k, ((name, col), c)) in cols.iter().zip(row).enumerate() {
                            if key_at.contains(&k) || !matches!(col, Col::Prop(_)) {
                                continue;
                            }
                            node = match tagged_of(c, col, &types[k])? {
                                None => {
                                    native::step("remove_property", node, vec![("name", s(name))])
                                }
                                Some(v) => native::step(
                                    "set_property",
                                    node,
                                    vec![("name", s(name)), ("value", tag("value", v))],
                                ),
                            };
                        }
                        pending.push((format!("u{i}"), node, None));
                        if spec.mode == WriteMode::Upsert {
                            pending.push((
                                format!("a{i}"),
                                add_of(entity, &label, &cols, &types, row, reviewed)?,
                                Some(obj([("var_empty", s(&format!("u{i}")))])),
                            ));
                        }
                    }
                }
                if pending.len() >= LOAD_ROWS {
                    let answer = self
                        .api
                        .query(&write_request("dbine_write", std::mem::take(&mut pending)))
                        .await?;
                    out.inserted += counted(&answer, 'a');
                    out.updated += counted(&answer, 'u');
                    progress(reviewed);
                }
            }
        }
        if !pending.is_empty() {
            let answer = self
                .api
                .query(&write_request("dbine_write", pending))
                .await?;
            out.inserted += counted(&answer, 'a');
            out.updated += counted(&answer, 'u');
            progress(reviewed);
        }
        if entity == Entity::Edge
            && matches!(spec.mode, WriteMode::Insert | WriteMode::Replace)
            && out.inserted < adds
        {
            out.notes.push(format!(
                "HelixDB no creó {} de las aristas: sus $from o $to no son ids de nodos que existan.",
                adds - out.inserted
            ));
        }
        self.forget();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> Vec<VectorSpec> {
        vec![VectorSpec {
            property: "emb".into(),
            dims: 2,
            metric: None,
        }]
    }

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn columns_by_name() {
        assert_eq!(col_of("$id", &spec()), Col::Id);
        assert_eq!(col_of("$from", &spec()), Col::From);
        assert_eq!(col_of("$to", &spec()), Col::To);
        assert_eq!(col_of("$label", &spec()), Col::Label);
        assert_eq!(col_of("emb", &spec()), Col::Prop(Some(2)));
        assert_eq!(col_of("title", &spec()), Col::Prop(None));
        assert_eq!(col_of("vec", &[]), Col::Prop(None));
    }

    #[test]
    fn helix_dates() {
        assert!(is_helix_date("2023-11-14T22:13:20.000Z"));
        assert!(!is_helix_date("2023-11-14 22:13:20"));
        assert!(!is_helix_date("hola"));
    }

    #[test]
    fn read_cells() {
        assert_eq!(cell_of(Some(&j("7")), &Col::Id, false), Cell::UInt(7));
        assert_eq!(
            cell_of(Some(&j("18446744073709551615")), &Col::From, false),
            Cell::UInt(u64::MAX)
        );
        assert_eq!(
            cell_of(Some(&j(r#""Doc""#)), &Col::Label, false),
            Cell::Text("Doc".into())
        );
        assert_eq!(
            cell_of(
                Some(&j("[0.10000000149011612,2]")),
                &Col::Prop(Some(2)),
                false
            ),
            Cell::Text("[0.1,2]".into())
        );
        assert_eq!(cell_of(None, &Col::Prop(Some(2)), false), Cell::Null);
        assert_eq!(
            cell_of(Some(&j("-3")), &Col::Prop(None), false),
            Cell::Int(-3)
        );
        assert_eq!(
            cell_of(Some(&j("2.5")), &Col::Prop(None), false),
            Cell::Float(2.5)
        );
        assert_eq!(
            cell_of(Some(&j("true")), &Col::Prop(None), false),
            Cell::Bool(true)
        );
        assert_eq!(
            cell_of(Some(&j(r#"{"b":1,"a":[2]}"#)), &Col::Prop(None), false),
            Cell::Json(r#"{"b":1,"a":[2]}"#.into())
        );
        assert_eq!(
            cell_of(Some(&j("null")), &Col::Prop(None), false),
            Cell::Null
        );
        assert_eq!(
            cell_of(
                Some(&j(r#""2023-11-14T22:13:20.000Z""#)),
                &Col::Prop(None),
                true
            ),
            Cell::DateTimeTz("2023-11-14 22:13:20.000+00:00".into())
        );
        assert_eq!(
            cell_of(
                Some(&j(r#""2023-11-14T22:13:20.000Z""#)),
                &Col::Prop(None),
                false
            ),
            Cell::Text("2023-11-14T22:13:20.000Z".into())
        );
    }

    #[test]
    fn loaded_cells() {
        let t = |c: Cell, col: Col, ty: &str| tagged_of(&c, &col, ty).unwrap().map(|j| j.compact());
        assert_eq!(t(Cell::Null, Col::Prop(None), ""), None);
        assert_eq!(
            t(Cell::Int(3), Col::Prop(None), ""),
            Some(r#"{"i64":3}"#.into())
        );
        assert!(tagged_of(&Cell::UInt(u64::MAX), &Col::Prop(None), "").is_err());
        assert_eq!(
            t(Cell::Float(0.5), Col::Prop(None), ""),
            Some(r#"{"f64":0.5}"#.into())
        );
        assert!(tagged_of(&Cell::Float(f64::NAN), &Col::Prop(None), "").is_err());
        assert_eq!(
            t(Cell::Decimal("12.50".into()), Col::Prop(None), "numeric"),
            Some(r#"{"f64":12.5}"#.into())
        );
        assert_eq!(
            t(Cell::Text("hola".into()), Col::Prop(None), "text"),
            Some(r#"{"string":"hola"}"#.into())
        );
        assert_eq!(
            t(Cell::Text("[1,2]".into()), Col::Prop(Some(2)), "vector(2)"),
            Some(r#"{"f32_array":[1.0,2.0]}"#.into())
        );
        assert_eq!(
            t(Cell::Json("[0.5,1]".into()), Col::Prop(Some(2)), ""),
            Some(r#"{"f32_array":[0.5,1.0]}"#.into())
        );
        assert_eq!(
            t(
                Cell::Json(r#"{"a":[1,"x"]}"#.into()),
                Col::Prop(None),
                "jsonb"
            ),
            Some(r#"{"object":{"a":{"array":[{"i64":1},{"string":"x"}]}}}"#.into())
        );
        assert_eq!(
            t(Cell::Bytes(vec![1, 255]), Col::Prop(None), "bytea"),
            Some(r#"{"bytes":[1,255]}"#.into())
        );
        assert_eq!(
            t(Cell::Date("2024-01-31".into()), Col::Prop(None), "date"),
            Some(r#"{"date_time":1706659200000}"#.into())
        );
        assert_eq!(
            t(
                Cell::DateTimeTz("2023-11-14 22:13:20+00:00".into()),
                Col::Prop(None),
                ""
            ),
            Some(r#"{"date_time":1700000000000}"#.into())
        );
        assert_eq!(
            t(
                Cell::DateTime("2023-11-14 22:13:20".into()),
                Col::Prop(None),
                ""
            ),
            Some(r#"{"date_time":1700000000000}"#.into())
        );
        // A text column of dates from HelixDB's own read.
        assert_eq!(
            t(
                Cell::Text("2023-11-14T22:13:20.000Z".into()),
                Col::Prop(None),
                "date_time"
            ),
            Some(r#"{"date_time":1700000000000}"#.into())
        );
        assert_eq!(
            t(
                Cell::Uuid("5c56c793-69f3-4fbf-87e6-c4bf54c28c26".into()),
                Col::Prop(None),
                "uuid"
            ),
            Some(r#"{"string":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26"}"#.into())
        );
        assert_eq!(
            t(Cell::Time("10:00:00".into()), Col::Prop(None), "time"),
            Some(r#"{"string":"10:00:00"}"#.into())
        );
        assert_eq!(
            t(Cell::Bool(false), Col::Prop(None), ""),
            Some(r#"{"bool":false}"#.into())
        );
        let _ = json!(null);
    }
}
