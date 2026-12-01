//! An index's records as result rows: `id`, the score when a search ranks
//! them, the vector (marked with its `VectorMeta`), then the sidecar's
//! fields.

use crate::format::model::Index;
use crate::sidecar::Sidecar;
use dbine_driver::vector::{self, VectorElement, VectorMeta};
use dbine_driver::{QueryOutcome, ResultColumn};
use serde_json::Value;

/// Column names the rows use themselves: a field named so is shown as
/// `fields.<name>`.
const OWN: &[&str] = &["id", "vector", "distance", "score", "query"];

pub fn field_column(key: &str) -> String {
    if OWN.contains(&key) {
        format!("fields.{key}")
    } else {
        key.to_string()
    }
}

/// The field a column name stands for (the inverse of [`field_column`]).
pub fn field_key(column: &str) -> &str {
    match column.strip_prefix("fields.") {
        Some(k) if OWN.contains(&k) => k,
        _ => column,
    }
}

pub fn vector_type(idx: &Index) -> String {
    if idx.is_binary() {
        format!("bit({})", idx.d())
    } else {
        format!("vector({})", idx.d())
    }
}

pub fn vector_meta(idx: &Index) -> VectorMeta {
    let el = if idx.is_binary() {
        VectorElement::Bit
    } else {
        VectorElement::F32
    };
    VectorMeta::dense(Some(idx.d() as u32), el)
}

pub fn vector_column(idx: &Index) -> ResultColumn {
    ResultColumn::new("vector", vector_type(idx)).with_vector(vector_meta(idx))
}

/// A stored vector as its cell: a JSON array of numbers as text (bits as
/// 0 and 1, the most significant bit of each byte first).
pub fn float_cell(v: &[f32]) -> Value {
    vector::json(v.iter().copied())
}

pub fn bits_cell(b: &[u8], d: usize) -> Value {
    vector::json(vector::from_bits(b, Some(d)))
}

/// A score as Faiss gives it (a float), written the shortest way.
pub fn score_cell(s: f32) -> Value {
    if !s.is_finite() {
        return Value::Null;
    }
    let shortest: f64 = format!("{s}").parse().unwrap_or(s as f64);
    dbine_driver::json_f64(shortest)
}

pub fn id_cell(id: i64) -> Value {
    dbine_driver::json_i64(id)
}

/// A field's value as a cell: scalars as they are, objects and lists as
/// JSON text.
pub fn field_cell(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Null,
        Some(Value::Number(n)) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => dbine_driver::json_i64(i),
            (None, Some(u)) => dbine_driver::json_u64(u),
            _ => dbine_driver::json_f64(n.as_f64().unwrap_or(f64::NAN)),
        },
        Some(Value::String(s)) => Value::String(s.clone()),
        Some(Value::Bool(b)) => Value::Bool(*b),
        Some(other) => Value::String(other.to_string()),
    }
}

/// The type a field shows: what its values are.
pub fn field_type(values: &mut dyn Iterator<Item = &Value>) -> &'static str {
    let mut t: Option<&'static str> = None;
    for v in values {
        let this = match v {
            Value::Null => continue,
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_i64() || n.is_u64() => "bigint",
            Value::Number(_) => "double",
            Value::String(_) => "text",
            _ => "json",
        };
        t = Some(match (t, this) {
            (None, x) => x,
            (Some(a), b) if a == b => a,
            (Some("bigint"), "double") | (Some("double"), "bigint") => "double",
            _ => "json",
        });
    }
    t.unwrap_or("text")
}

/// The column of a search's value: `score` for a similarity (higher is
/// closer), `distance` for the rest (lower is closer).
pub fn score_column(similarity: bool) -> &'static str {
    if similarity {
        "score"
    } else {
        "distance"
    }
}

/// The columns of record rows.
pub struct Layout {
    pub query: bool,
    /// [`score_column`].
    pub score: Option<&'static str>,
    pub vector: bool,
    pub fields: Vec<String>,
}

impl Layout {
    pub fn new(idx: &Index, sidecar: Option<&Sidecar>) -> Layout {
        let _ = idx;
        Layout {
            query: false,
            score: None,
            vector: true,
            fields: sidecar.map(|s| s.keys.clone()).unwrap_or_default(),
        }
    }

    pub fn columns(&self, idx: &Index) -> Vec<ResultColumn> {
        let mut c = Vec::new();
        if self.query {
            c.push(ResultColumn::new("query", "bigint"));
        }
        c.push(ResultColumn::new("id", "bigint"));
        if let Some(s) = self.score {
            c.push(ResultColumn::new(s, "float"));
        }
        if self.vector {
            c.push(vector_column(idx));
        }
        for f in &self.fields {
            c.push(ResultColumn::new(field_column(f), ""));
        }
        c
    }
}

/// One record: its id, score, vector cell and fields.
pub struct Record<'a> {
    pub query: Option<usize>,
    pub id: i64,
    pub score: Option<f32>,
    pub vector: Value,
    pub sidecar: Option<&'a Sidecar>,
}

pub fn push(out: &mut QueryOutcome, layout: &Layout, r: Record<'_>, max_rows: usize) {
    let mut row = Vec::with_capacity(4 + layout.fields.len());
    if layout.query {
        row.push(Value::from(r.query.unwrap_or(0) as u64));
    }
    row.push(id_cell(r.id));
    if layout.score.is_some() {
        row.push(r.score.map(score_cell).unwrap_or(Value::Null));
    }
    if layout.vector {
        row.push(r.vector);
    }
    let fields = r.sidecar.and_then(|s| s.rows.get(&r.id));
    for f in &layout.fields {
        row.push(field_cell(fields.and_then(|m| m.get(f))));
    }
    out.push_row(row, max_rows);
}
