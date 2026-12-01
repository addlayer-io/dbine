//! Vector (embedding) columns as the app's paths see them (`dbine_driver::vector`):
//! which columns of a result or a table hold vectors, their cells as the
//! JSON arrays `insert_script` and `update_script` take, and their text as
//! compared.
//!
//! A result says it itself ([`dbine_driver::ResultColumn::vector`], set by
//! the driver). A table's describe says it through the column's native type
//! (`vector(3)`, `VECTOR(3, FLOAT32)`, `F32_BLOB(3)`…), classified by the
//! engine's `dbine-schema` dialect.

use dbine_driver::vector::{self, VectorElement};
use dbine_driver::{ResultColumn, VectorMeta};
use dbine_schema::dialect::Dialect;
use dbine_schema::LogicalType;
use serde_json::Value;

/// The vector a native type is on `driver_id`'s engine; `None` for any
/// other type, or an engine `dbine-schema` doesn't know. Redis, Valkey and
/// Dragonfly have no dialect there: their search indexes' vector fields
/// are read here ([`redis_vector_of_type`]).
pub(crate) fn of_type(driver_id: &str, native: &str) -> Option<VectorMeta> {
    if matches!(driver_id, "redis" | "valkey" | "dragonfly") {
        return redis_vector_of_type(native);
    }
    of_type_in(dbine_schema::dialect::for_driver(driver_id)?, native)
}

/// A search index's vector field as the Redis driver spells its type:
/// `VECTOR(3, FLOAT32)`, with `FLOAT32`, `FLOAT64`, `FLOAT16`, `BFLOAT16`,
/// `INT8` or `UINT8` numbers (case and blanks don't matter). `None` for any
/// other type, a bare `VECTOR` (a field whose settings the server doesn't
/// report: neither its dimension nor its numbers are known) among them.
fn redis_vector_of_type(native: &str) -> Option<VectorMeta> {
    let t = native.trim();
    let head = t.get(..6).filter(|h| h.eq_ignore_ascii_case("vector"))?;
    let inner = t[head.len()..]
        .trim_start()
        .strip_prefix('(')?
        .strip_suffix(')')?;
    let (dims, element) = inner.split_once(',')?;
    let dims: u32 = dims.trim().parse().ok().filter(|d| *d > 0)?;
    let element = match element.trim().to_ascii_uppercase().as_str() {
        "FLOAT32" => VectorElement::F32,
        "FLOAT64" => VectorElement::F64,
        "FLOAT16" => VectorElement::F16,
        "BFLOAT16" => VectorElement::Bf16,
        "INT8" => VectorElement::I8,
        "UINT8" => VectorElement::U8,
        _ => return None,
    };
    Some(VectorMeta::dense(Some(dims), element))
}

/// [`of_type`] with the dialect given.
pub(crate) fn of_type_in(d: &dyn Dialect, native: &str) -> Option<VectorMeta> {
    if native.trim().is_empty() {
        return None;
    }
    let spec = dbine_schema::parse::parse(native);
    match dbine_schema::convert::logical_of(d, &spec) {
        LogicalType::Vector {
            dims,
            element,
            sparse,
        } => Some(VectorMeta {
            dims,
            element,
            sparse,
        }),
        _ => None,
    }
}

/// A result column's vector: the driver's mark, else what its type says on
/// `driver_id`'s engine.
pub(crate) fn of_column(driver_id: &str, c: &ResultColumn) -> Option<VectorMeta> {
    c.vector
        .clone()
        .or_else(|| of_type(driver_id, &c.type_name))
}

/// A vector value as `insert_script` and `update_script` take it: a JSON
/// array of numbers. Anything that isn't one (NULL, text that doesn't read
/// as a vector) stays as it is.
pub(crate) fn script_value(v: Value) -> Value {
    if matches!(v, Value::Array(_)) && vector::parse_value(&v).is_some() {
        return v;
    }
    match vector::parse_value(&v) {
        Some(nums) => Value::Array(
            nums.into_iter()
                .map(dbine_driver::model::json_f64)
                .collect(),
        ),
        None => v,
    }
}

/// `rows` with the cells of the dense vector columns (`vectors`, by
/// position) as [`script_value`]s.
pub(crate) fn script_rows(vectors: &[bool], rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    if !vectors.iter().any(|v| *v) {
        return rows;
    }
    rows.into_iter()
        .map(|r| {
            r.into_iter()
                .enumerate()
                .map(|(i, v)| {
                    if vectors.get(i).copied().unwrap_or(false) {
                        script_value(v)
                    } else {
                        v
                    }
                })
                .collect()
        })
        .collect()
}

/// How a compared column's vectors compare: as float32 numbers, or (both
/// sides keep wider numbers) as float64 ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Precision {
    F32,
    F64,
}

/// Whether `e`'s numbers are wider than a float32 holds: 64-bit floats,
/// 32-bit integers and the elements this build doesn't know, which compare
/// as float64 so none of their digits is lost.
fn wide(e: VectorElement) -> bool {
    matches!(
        e,
        VectorElement::F64 | VectorElement::I32 | VectorElement::Other
    )
}

/// How a compared column pair's values compare when either side holds
/// dense vectors (`l` and `r`: each side's element type, `None` where that
/// side's column isn't a vector column); `None`: neither is. At the lower
/// precision of the two: float32 unless both keep wider numbers, so a
/// float64 vector equals the float32 one a sync writes from it. A side
/// that isn't a vector column (text, JSON, a schemaless engine's arrays)
/// compares at the other's.
pub(crate) fn pair_precision(
    l: Option<VectorElement>,
    r: Option<VectorElement>,
) -> Option<Precision> {
    let p = |wide: bool| {
        if wide {
            Precision::F64
        } else {
            Precision::F32
        }
    };
    match (l, r) {
        (None, None) => None,
        (Some(a), Some(b)) => Some(p(wide(a) && wide(b))),
        (Some(a), None) | (None, Some(a)) => Some(p(wide(a))),
    }
}

/// A vector cell's text as compared: its numbers as the shortest text that
/// reads back as the same number at `precision`, so `[1e-07, 2]` and
/// `[0.0000001,2.0]` are the same vector, and so are a float64's
/// `0.10000000149011612` and a float32's `0.1`. `None` when the value
/// isn't a vector.
pub(crate) fn compared_text(v: &Value, precision: Precision) -> Option<String> {
    let nums = vector::parse_value(v)?;
    Some(match precision {
        Precision::F64 => vector::text(nums),
        Precision::F32 => vector::text(nums.into_iter().map(|x| x as f32)),
    })
}

/// A cell of a compared column that holds vectors on either side, as
/// compared ([`compared_text`]), as text: a value that reads as a dense
/// vector (text or a JSON array of numbers); anything else as it came.
pub(crate) fn compared(v: Value, precision: Option<Precision>) -> Value {
    match precision {
        Some(p) if matches!(v, Value::String(_) | Value::Array(_)) => {
            compared_text(&v, p).map_or(v, Value::String)
        }
        _ => v,
    }
}

/// The numbers of a float type's name (`FLOAT32`, `double`, `Float16`…);
/// `None` for any other name.
fn float_element(name: &str) -> Option<VectorElement> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "float" | "float32" | "float4" | "real" => VectorElement::F32,
        "float64" | "float8" | "double" => VectorElement::F64,
        "float16" => VectorElement::F16,
        "bfloat16" => VectorElement::Bf16,
        _ => return None,
    })
}

/// Arrays of floats that are how some engines keep vectors, though the
/// type alone doesn't say it holds one: DuckDB's `FLOAT[3]` and
/// `DOUBLE[768]`, ClickHouse's `Array(Float32)`, BigQuery's
/// `ARRAY<FLOAT64>`, Doris' and StarRocks' `ARRAY<FLOAT>` (Doris adds a
/// `/* dim=3 */` comment), Spanner's `ARRAY<FLOAT32>` and Neo4j's
/// `LIST<FLOAT>`. Their drivers mark these columns as vectors in results,
/// and the results grid shows them as vectors by this same reading of the
/// type (`vectorArrayOfType` in `web/src/composables/vector.ts`). Only to
/// show them: nothing compares or writes a column as a vector by this.
/// `None` for any other type (`real[]`, `Array(Array(Float32))`,
/// `ARRAY<INT64>`…).
pub(crate) fn float_array_of_type(native: &str) -> Option<VectorMeta> {
    let t = native.trim();
    let lower = t.to_ascii_lowercase();
    // `FLOAT[3]`: a fixed size, the dims.
    if let Some((head, rest)) = t.split_once('[') {
        let dims = rest.strip_suffix(']')?.trim();
        if dims.is_empty() || !dims.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let element = match head.trim().to_ascii_lowercase().as_str() {
            h @ ("float" | "float32" | "float64" | "double" | "real" | "float4" | "float8") => {
                float_element(h)?
            }
            _ => return None,
        };
        return Some(VectorMeta::dense(dims.parse().ok(), element));
    }
    // `Array(Float32)`.
    if let Some(inner) = lower
        .strip_prefix("array")
        .map(str::trim_start)
        .and_then(|r| r.strip_prefix('('))
        .and_then(|r| r.strip_suffix(')'))
    {
        let inner = inner.trim();
        return matches!(inner, "float32" | "float64" | "bfloat16" | "float16")
            .then(|| float_element(inner))
            .flatten()
            .map(|e| VectorMeta::dense(None, e));
    }
    // `ARRAY<FLOAT64>`, `LIST<FLOAT>`, `ARRAY<FLOAT> /* dim=3 */`.
    let rest = lower
        .strip_prefix("array")
        .or_else(|| lower.strip_prefix("list"))?
        .trim_start()
        .strip_prefix('<')?;
    let (inner, after) = rest.split_once('>')?;
    let inner = inner.trim();
    if !matches!(
        inner,
        "float" | "float32" | "float64" | "double" | "real" | "float4" | "float8"
    ) {
        return None;
    }
    let element = float_element(inner)?;
    let after = after.trim();
    if after.is_empty() {
        return Some(VectorMeta::dense(None, element));
    }
    let comment = after.strip_prefix("/*")?.strip_suffix("*/")?.trim();
    let n = comment
        .strip_prefix("dim")?
        .trim_start()
        .strip_prefix('=')?
        .trim();
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(VectorMeta::dense(n.parse().ok(), element))
}

/// Whether a native type reads as a vector type on some engine by its
/// spelling alone, for code with no engine at hand (a notebook's warnings,
/// a subset's masks): `vector(3)`, `VECTOR(768, FLOAT32)`,
/// `VECTOR<FLOAT>(3)`, `vector<float, 3>`, `halfvec(3)`, `sparsevec(5)`,
/// `float_vector(3)`, `F32_BLOB(3)`, `REAL_VECTOR(3)`, `dense_vector`,
/// `knn_vector`, `vecf32(3)`, DuckDB's `FLOAT[3]`.
pub(crate) fn looks_like_vector_type(native: &str) -> bool {
    let t = native.trim().to_ascii_lowercase();
    let base: String = t
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let rest = t[base.len()..].trim_start();
    if matches!(
        base.as_str(),
        "vector"
            | "halfvec"
            | "sparsevec"
            | "float_vector"
            | "real_vector"
            | "half_vector"
            | "dense_vector"
            | "sparse_vector"
            | "knn_vector"
            | "vecf32"
            | "vecf64"
            | "f32_blob"
            | "f64_blob"
            | "f16_blob"
            | "fb16_blob"
            | "f8_blob"
            | "f1bit_blob"
    ) {
        return true;
    }
    // A fixed-size array of floats (DuckDB's ARRAY): `FLOAT[3]`.
    matches!(
        base.as_str(),
        "float" | "real" | "double" | "float4" | "float8"
    ) && rest
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// The text a sparse vector column takes, by its type and its engine
/// ([`SparseText::of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SparseText {
    /// pgvector's `sparsevec`: `{1:0.5,3:2}/5`, positions from 1.
    Pg,
    /// Oracle's `VECTOR(n, FLOAT32, SPARSE)`: `[5,[1,3],[0.5,2]]`.
    Oracle,
    /// Qdrant's, Pinecone's and Chroma's `sparse_vector`:
    /// `{"indices":[0,2],"values":[0.5,2]}`, positions from 0, no dimension.
    Indices,
    /// Milvus's `SparseFloatVector`, and OpenSearch's `sparse_vector`, whose
    /// keys are token ids: `{"0":0.5,"2":2}`, positions from 0 as keys, no
    /// dimension.
    Keys,
    /// Elasticsearch's `sparse_vector`: words with their weights,
    /// `{"lorem":0.5}`, no positions ([`TokenWeights`]).
    Tokens,
}

impl SparseText {
    /// The sparse text of a column of type `native` on `driver_id`'s
    /// engine; `None` for a type that isn't one of these. pgvector's and
    /// Oracle's are told by the type alone; `sparse_vector`, the name of
    /// Qdrant's, Pinecone's, Chroma's, Elasticsearch's and OpenSearch's
    /// alike, by the engine.
    pub(crate) fn of(driver_id: &str, native: &str) -> Option<SparseText> {
        let t = native.trim().to_ascii_lowercase();
        if t.starts_with("sparsevec") {
            return Some(SparseText::Pg);
        }
        if t.starts_with("vector") && t.contains("sparse") {
            return Some(SparseText::Oracle);
        }
        match (driver_id, t.as_str()) {
            ("qdrant" | "pinecone" | "chroma", "sparse_vector") => Some(SparseText::Indices),
            ("milvus", "sparsefloatvector") => Some(SparseText::Keys),
            ("elasticsearch", "sparse_vector") => Some(SparseText::Tokens),
            ("opensearch" | "opendistro", "sparse_vector") => Some(SparseText::Keys),
            _ => None,
        }
    }

    /// Whether its vectors carry their dimension (pgvector's, Oracle's).
    /// The others' is the fewest that hold them ([`Sparse::dims`]).
    pub(crate) fn has_dims(self) -> bool {
        matches!(self, SparseText::Pg | SparseText::Oracle)
    }

    /// Whether its values are term weights (BM25, SPLADE, ELSER), kept
    /// positive: those of the engines that keep no dimension. Milvus,
    /// Elasticsearch and OpenSearch take no negative one.
    pub(crate) fn positive(self) -> bool {
        !self.has_dims()
    }
}

/// The vectors a column of type `native` holds on `driver_id`'s engine, as
/// test data and masks fill them: [`of_type`]'s, and also Elasticsearch's
/// and OpenSearch's `sparse_vector`, which `dbine-schema` keeps as JSON (no
/// other engine's sparse vector has its tokens) but whose values are still
/// a sparse vector's ([`SparseText::of`]).
pub(crate) fn of_type_with_tokens(driver_id: &str, native: &str) -> Option<VectorMeta> {
    of_type(driver_id, native).or_else(|| {
        let search =
            dbine_schema::dialect::for_driver(driver_id).is_some_and(|d| d.id() == "elasticsearch");
        (search && SparseText::of(driver_id, native).is_some())
            .then(|| VectorMeta::sparse(None, VectorElement::F32))
    })
}

/// Elasticsearch's sparse vector: its tokens with their weights, by token.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TokenWeights(pub Vec<(String, f64)>);

impl TokenWeights {
    /// `text` as a token map (`{"lorem": 0.5}`); `None` when it isn't one.
    pub(crate) fn parse(text: &str) -> Option<TokenWeights> {
        let v: Value = serde_json::from_str(text.trim()).ok()?;
        let mut weights = v
            .as_object()?
            .iter()
            .map(|(token, x)| Some((token.clone(), finite(x)?)))
            .collect::<Option<Vec<_>>>()?;
        weights.sort_by(|a, b| a.0.cmp(&b.0));
        Some(TokenWeights(weights))
    }

    /// Its text: a JSON object of the tokens and their weights.
    pub(crate) fn text(&self) -> String {
        let entries: Vec<String> = self
            .0
            .iter()
            .map(|(token, x)| format!("{}:{}", Value::String(token.clone()), number(*x)))
            .collect();
        format!("{{{}}}", entries.join(","))
    }
}

/// A sparse vector: its dimensions and its non-zero positions (as the
/// engine's text numbers them) with their values. Where the text carries
/// no dimension (Qdrant's, Milvus's), `dims` is the fewest that hold it:
/// its highest position plus one (0 for an empty one).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sparse {
    pub dims: u64,
    pub entries: Vec<(u64, f64)>,
}

/// One number as a vector's text writes it (shortest, `null` if not finite).
fn number(x: f64) -> String {
    vector::text([x]).trim_matches(['[', ']']).to_string()
}

/// A JSON number that is a finite one.
fn finite(x: &Value) -> Option<f64> {
    x.as_f64().filter(|x| x.is_finite())
}

/// A sparse vector without a dimension of its own: the fewest that hold
/// its positions; `None` past `u64`.
fn dimensionless(entries: Vec<(u64, f64)>) -> Option<Sparse> {
    let dims = entries
        .iter()
        .try_fold(0u64, |most, (i, _)| Some(most.max(i.checked_add(1)?)))?;
    Some(Sparse { dims, entries })
}

impl Sparse {
    /// `text` in the form `f`; `None` when it isn't one.
    pub(crate) fn parse(text: &str, f: SparseText) -> Option<Sparse> {
        let t = text.trim();
        match f {
            SparseText::Pg => {
                let (body, dims) = t.rsplit_once('/')?;
                let dims = dims.trim().parse().ok()?;
                let inner = body.trim().strip_prefix('{')?.strip_suffix('}')?.trim();
                let entries = if inner.is_empty() {
                    Vec::new()
                } else {
                    inner
                        .split(',')
                        .map(|e| {
                            let (i, x) = e.split_once(':')?;
                            let x: f64 = x.trim().parse().ok()?;
                            x.is_finite().then_some(())?;
                            Some((i.trim().parse().ok()?, x))
                        })
                        .collect::<Option<Vec<_>>>()?
                };
                Some(Sparse { dims, entries })
            }
            SparseText::Oracle => {
                let v: Value = serde_json::from_str(t).ok()?;
                let [dims, at, values] = v.as_array()?.as_slice() else {
                    return None;
                };
                let at = at.as_array()?;
                let values = values.as_array()?;
                if at.len() != values.len() {
                    return None;
                }
                let entries = at
                    .iter()
                    .zip(values)
                    .map(|(i, x)| Some((i.as_u64()?, finite(x)?)))
                    .collect::<Option<Vec<_>>>()?;
                Some(Sparse {
                    dims: dims.as_u64()?,
                    entries,
                })
            }
            // Only an object can be one (a dense array isn't parsed whole).
            SparseText::Indices | SparseText::Keys if !t.starts_with('{') => None,
            SparseText::Indices => {
                let v: Value = serde_json::from_str(t).ok()?;
                let at = v.get("indices")?.as_array()?;
                let values = v.get("values")?.as_array()?;
                if at.len() != values.len() {
                    return None;
                }
                dimensionless(
                    at.iter()
                        .zip(values)
                        .map(|(i, x)| Some((i.as_u64()?, finite(x)?)))
                        .collect::<Option<Vec<_>>>()?,
                )
            }
            SparseText::Keys => {
                let v: Value = serde_json::from_str(t).ok()?;
                let mut entries = v
                    .as_object()?
                    .iter()
                    .map(|(k, x)| Some((k.trim().parse().ok()?, finite(x)?)))
                    .collect::<Option<Vec<_>>>()?;
                entries.sort_by_key(|e| e.0);
                dimensionless(entries)
            }
            // Tokens, not positions: [`TokenWeights`].
            SparseText::Tokens => None,
        }
    }

    /// Its text in the form `f` (as a token map, each position names its
    /// token).
    pub(crate) fn text(&self, f: SparseText) -> String {
        match f {
            SparseText::Pg => {
                let entries: Vec<String> = self
                    .entries
                    .iter()
                    .map(|(i, x)| format!("{i}:{}", number(*x)))
                    .collect();
                format!("{{{}}}/{}", entries.join(","), self.dims)
            }
            SparseText::Oracle => {
                let at: Vec<String> = self.entries.iter().map(|(i, _)| i.to_string()).collect();
                let values: Vec<String> = self.entries.iter().map(|(_, x)| number(*x)).collect();
                format!("[{},[{}],[{}]]", self.dims, at.join(","), values.join(","))
            }
            SparseText::Indices => {
                let at: Vec<String> = self.entries.iter().map(|(i, _)| i.to_string()).collect();
                let values: Vec<String> = self.entries.iter().map(|(_, x)| number(*x)).collect();
                format!(
                    "{{\"indices\":[{}],\"values\":[{}]}}",
                    at.join(","),
                    values.join(",")
                )
            }
            SparseText::Keys => {
                let entries: Vec<String> = self
                    .entries
                    .iter()
                    .map(|(i, x)| format!("\"{i}\":{}", number(*x)))
                    .collect();
                format!("{{{}}}", entries.join(","))
            }
            SparseText::Tokens => TokenWeights(
                self.entries
                    .iter()
                    .map(|(i, x)| (i.to_string(), *x))
                    .collect(),
            )
            .text(),
        }
    }
}

/// What a sparse vector column's values say about the dimension it can declare
/// ([`SparseDims`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DataDims {
    /// No vector in the data.
    Empty,
    /// The dimension that holds every vector.
    Dims(u64),
    /// Vectors that carry dimensions of their own, not all the same (or fewer than another
    /// vector's highest index): no one dimension holds them all.
    Mixed,
}

/// A sparse vector column's values, read one by one, for the dimension a column that declares
/// one takes ([`DataDims`]). Qdrant's vectors (`{"indices":[0,9],"values":[…]}`) and Milvus's
/// (`{"0": 0.5, "9": 1}`) carry no dimension: they need their highest index (from 0) plus one. pgvector's text
/// (`{1:0.5}/10`), Oracle's (`[10,[0],[0.5]]`) and a dense array carry theirs. NULLs and what
/// isn't a vector are left out.
#[derive(Clone, Debug, Default)]
pub(crate) struct SparseDims {
    vectors: u64,
    /// The fewest dimensions the vectors without their own need.
    needed: u64,
    /// The dimension the vectors that carry one say (the first one's).
    carried: Option<u64>,
    mixed: bool,
}

impl SparseDims {
    pub(crate) fn add(&mut self, cell: &dbine_driver::transfer::Cell) {
        use dbine_driver::transfer::Cell;
        let (Cell::Text(t) | Cell::Json(t)) = cell else {
            return;
        };
        let dimensionless =
            Sparse::parse(t, SparseText::Indices).or_else(|| Sparse::parse(t, SparseText::Keys));
        if let Some(s) = dimensionless {
            self.vectors += 1;
            self.needed = self.needed.max(s.dims);
            return;
        }
        let carried = Sparse::parse(t, SparseText::Pg)
            .or_else(|| Sparse::parse(t, SparseText::Oracle))
            .map(|s| s.dims)
            .or_else(|| vector::parse(t).map(|v| v.len() as u64));
        let Some(n) = carried else {
            return;
        };
        self.vectors += 1;
        match self.carried {
            None => self.carried = Some(n),
            Some(c) if c != n => self.mixed = true,
            Some(_) => {}
        }
    }

    pub(crate) fn result(&self) -> DataDims {
        if self.vectors == 0 {
            return DataDims::Empty;
        }
        match self.carried {
            _ if self.mixed => DataDims::Mixed,
            Some(n) if self.needed <= n => DataDims::Dims(n),
            Some(_) => DataDims::Mixed,
            None => DataDims::Dims(self.needed.max(1)),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dbine_schema::dialect::{Caps, Rendered};
    use dbine_schema::parse::TypeSpec;
    use serde_json::json;

    /// PostgreSQL's dialect, with pgvector's `vector(n)` and `halfvec(n)`
    /// classified (what the PostgreSQL family's dialect does once it knows
    /// vectors): the app's paths tested without depending on it.
    pub(crate) struct WithVectors;

    fn pg() -> &'static dyn Dialect {
        dbine_schema::dialect::for_driver("postgres").expect("postgres dialect")
    }

    impl Dialect for WithVectors {
        fn id(&self) -> &'static str {
            "postgres"
        }
        fn parse_type(&self, t: &TypeSpec) -> LogicalType {
            let element = match t.name.as_str() {
                "vector" => VectorElement::F32,
                "halfvec" => VectorElement::F16,
                _ => return pg().parse_type(t),
            };
            LogicalType::Vector {
                dims: t.arg_u32(0),
                element,
                sparse: false,
            }
        }
        fn render_type(&self, t: &LogicalType) -> Rendered {
            pg().render_type(t)
        }
        fn render_default(
            &self,
            d: &dbine_schema::default::DefaultValue,
            ty: &LogicalType,
        ) -> Option<String> {
            pg().render_default(d, ty)
        }
        fn caps(&self) -> Caps {
            pg().caps()
        }
    }

    #[test]
    fn vector_types_are_classified_by_the_dialect() {
        assert_eq!(
            of_type_in(&WithVectors, "vector(3)"),
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(
            of_type_in(&WithVectors, "halfvec"),
            Some(VectorMeta::dense(None, VectorElement::F16))
        );
        for t in ["", "text", "integer[]", "jsonb", "real[]"] {
            assert_eq!(of_type_in(&WithVectors, t), None, "{t}");
        }
        // The driver's mark comes first.
        let c = ResultColumn::new("v", "text")
            .with_vector(VectorMeta::dense(Some(2), VectorElement::F32));
        assert_eq!(of_column("postgres", &c).unwrap().dims, Some(2));
        assert_eq!(of_column("postgres", &ResultColumn::new("t", "text")), None);
        assert_eq!(of_type("no-such-driver", "vector(3)"), None);
    }

    /// Redis, Valkey and Dragonfly have no `dbine-schema` dialect: their
    /// search indexes' vector fields (`VECTOR(3, INT8)`, as the driver
    /// spells them) are read here, with their dimension and numbers.
    #[test]
    fn redis_vector_fields_are_classified() {
        use VectorElement::*;
        for driver in ["redis", "valkey", "dragonfly"] {
            for (ty, dims, element) in [
                ("VECTOR(3, FLOAT32)", 3, F32),
                ("VECTOR(768, FLOAT64)", 768, F64),
                ("VECTOR(4, FLOAT16)", 4, F16),
                ("VECTOR(4, BFLOAT16)", 4, Bf16),
                ("VECTOR(8, INT8)", 8, I8),
                ("VECTOR(8, UINT8)", 8, U8),
                (" vector (2,float32) ", 2, F32),
            ] {
                assert_eq!(
                    of_type(driver, ty),
                    Some(VectorMeta::dense(Some(dims), element)),
                    "{driver} {ty}"
                );
            }
            // Not a vector field it knows: the document's key, other fields,
            // a vector whose settings the server doesn't report, another
            // engine's spellings.
            for ty in [
                "key",
                "TAG",
                "TEXT",
                "NUMERIC",
                "VECTOR",
                "VECTOR(3)",
                "VECTOR(0, FLOAT32)",
                "VECTOR(3, FLOAT8)",
                "VECTOR(x, FLOAT32)",
                "vector(3)",
                "VECTOR<FLOAT>(3)",
                "",
            ] {
                assert_eq!(of_type(driver, ty), None, "{driver} {ty}");
            }
        }
        // Other engines still go by their dialect.
        assert_eq!(of_type("etcd", "VECTOR(3, FLOAT32)"), None);
    }

    #[test]
    fn script_values_are_json_arrays_of_numbers() {
        assert_eq!(
            script_value(json!("[1, 2.5,-3e-2]")),
            json!([1.0, 2.5, -0.03])
        );
        assert_eq!(script_value(json!([1, 2])), json!([1, 2]));
        // Not a vector: as it came.
        for v in [
            json!(null),
            json!(""),
            json!("{1:2}/3"),
            json!("[1,a]"),
            json!(4),
        ] {
            assert_eq!(script_value(v.clone()), v);
        }
        let rows = vec![vec![json!(1), json!("[1,2]"), json!("[3]")]];
        assert_eq!(
            script_rows(&[false, true], rows.clone()),
            vec![vec![json!(1), json!([1.0, 2.0]), json!("[3]")]]
        );
        assert_eq!(script_rows(&[], rows.clone()), rows);
    }

    #[test]
    fn vectors_compare_by_value() {
        let f32 = |s: &str| compared_text(&json!(s), Precision::F32);
        assert_eq!(f32("[1e-07, 2]"), f32("[0.0000001,2.0]"));
        assert_eq!(f32("[1e-07, 2]").as_deref(), Some("[0.0000001,2]"));
        // The digits a float32 can't tell apart.
        assert_eq!(f32("[0.1]"), f32("[0.100000001]"));
        assert_ne!(f32("[0.1]"), f32("[0.1001]"));
        assert_ne!(f32("[1,2]"), f32("[1,2,0]"));
        assert_eq!(
            compared_text(&json!([0.5, 1]), Precision::F32).as_deref(),
            Some("[0.5,1]")
        );
        // Two 64-bit columns keep their precision.
        let f64 = |s: &str| compared_text(&json!(s), Precision::F64);
        assert_ne!(f64("[0.1]"), f64("[0.100000001]"));
        assert_eq!(f64("[1e-07]"), f64("[0.0000001]"));
        // Not a vector, or not a vector column: as it came.
        let p = Some(Precision::F32);
        assert_eq!(compared(json!("x"), p), json!("x"));
        assert_eq!(compared(json!("[1.0]"), None), json!("[1.0]"));
        assert_eq!(compared(json!(null), p), json!(null));
        assert_eq!(compared(json!(7), p), json!(7));
        assert_eq!(compared(json!("[1.0, 2]"), p), json!("[1,2]"));
        // A schemaless engine's array of numbers, as the vector's text.
        assert_eq!(compared(json!([1.0, 2.0]), p), json!("[1,2]"));
        assert_eq!(compared(json!(["a"]), p), json!(["a"]));
    }

    /// A pair compares at the lower precision of its sides: a float64
    /// vector (DuckDB `DOUBLE[n]`, ClickHouse `Array(Float64)`, Oracle
    /// `FLOAT64`) equals the float32 one a sync writes from it.
    #[test]
    fn a_pair_compares_at_the_lower_precision() {
        use VectorElement as E;
        assert_eq!(pair_precision(None, None), None);
        assert_eq!(
            pair_precision(Some(E::F32), Some(E::F32)),
            Some(Precision::F32)
        );
        assert_eq!(
            pair_precision(Some(E::F64), Some(E::F32)),
            Some(Precision::F32)
        );
        assert_eq!(
            pair_precision(Some(E::F16), Some(E::F64)),
            Some(Precision::F32)
        );
        assert_eq!(
            pair_precision(Some(E::F64), Some(E::F64)),
            Some(Precision::F64)
        );
        assert_eq!(
            pair_precision(Some(E::Other), Some(E::F64)),
            Some(Precision::F64)
        );
        // Against a side that isn't a vector column: the vector's own.
        assert_eq!(pair_precision(None, Some(E::F32)), Some(Precision::F32));
        assert_eq!(pair_precision(Some(E::F64), None), Some(Precision::F64));
        // pgvector's float32 against a float64's widened value or more
        // digits: the same vector at float32.
        let p = pair_precision(Some(E::F32), Some(E::F64)).unwrap();
        let widened = 0.1f32 as f64;
        assert_eq!(
            compared_text(&json!("[0.1, 0.12345679]"), p),
            compared_text(&json!([widened, 0.123456789]), p)
        );
    }

    #[test]
    fn vector_types_are_told_by_their_spelling() {
        for t in [
            "vector(3)",
            "VECTOR(768, FLOAT32)",
            "VECTOR(5, FLOAT32, SPARSE)",
            "VECTOR<FLOAT>(3)",
            "vector<float, 3>",
            "halfvec(4)",
            "sparsevec(5)",
            "float_vector(3)",
            "F32_BLOB(3)",
            "REAL_VECTOR(3)",
            "dense_vector",
            "FLOAT[3]",
            "DOUBLE[1536]",
            " vector ",
        ] {
            assert!(looks_like_vector_type(t), "{t}");
        }
        for t in [
            "",
            "varchar(3)",
            "real[]",
            "FLOAT[]",
            "float",
            "double precision",
            "INTEGER[3]",
            "vectors",
            "Array(Float32)",
            "json",
        ] {
            assert!(!looks_like_vector_type(t), "{t}");
        }
    }

    /// The same arrays of floats the results grid shows as vectors
    /// (`vectorArrayOfType`, `web/src/composables/vector.test.mjs`).
    #[test]
    fn arrays_of_floats_show_as_vectors() {
        use VectorElement as E;
        let dense = VectorMeta::dense;
        for (t, want) in [
            ("FLOAT[3]", dense(Some(3), E::F32)),
            ("DOUBLE[768]", dense(Some(768), E::F64)),
            ("float4 [ 2 ]", dense(Some(2), E::F32)),
            ("Array(Float32)", dense(None, E::F32)),
            ("Array(BFloat16)", dense(None, E::Bf16)),
            ("ARRAY<FLOAT64>", dense(None, E::F64)),
            ("ARRAY<FLOAT>", dense(None, E::F32)),
            ("ARRAY<FLOAT> /* dim=3 */", dense(Some(3), E::F32)),
            ("ARRAY<FLOAT32>", dense(None, E::F32)),
            ("ARRAY<DOUBLE>", dense(None, E::F64)),
            ("LIST<FLOAT>", dense(None, E::F32)),
        ] {
            assert_eq!(float_array_of_type(t), Some(want), "{t}");
        }
        for t in [
            "FLOAT[]",
            "FLOAT[3][2]",
            "real[]",
            "Array(Array(Float32))",
            "Array(Int8)",
            "ARRAY<INT64>",
            "ARRAY<STRING>",
            "ARRAY<FLOAT> /* x=3 */",
            "LIST<FLOAT>x",
            "int[3]",
            "vector(3)",
            "text",
            "",
        ] {
            assert_eq!(float_array_of_type(t), None, "{t}");
        }
    }

    /// Each engine's sparse text, by the column's type and its engine: pgvector's and Oracle's
    /// by the type alone; `sparse_vector`, which Qdrant, Pinecone, Chroma, Elasticsearch and
    /// OpenSearch all call theirs, by the engine (OpenSearch's keys are token ids, written as
    /// Milvus's positions); Milvus's `SparseFloatVector`.
    #[test]
    fn each_engine_has_its_sparse_text() {
        use SparseText::*;
        for (driver, ty, want) in [
            ("postgres", "sparsevec(5)", Some(Pg)),
            ("", "sparsevec", Some(Pg)),
            ("oracle", "VECTOR(5, FLOAT32, SPARSE)", Some(Oracle)),
            ("", "VECTOR(*, INT8, SPARSE)", Some(Oracle)),
            ("qdrant", "sparse_vector", Some(Indices)),
            ("pinecone", "sparse_vector", Some(Indices)),
            ("chroma", "sparse_vector", Some(Indices)),
            ("milvus", "SparseFloatVector", Some(Keys)),
            ("elasticsearch", "sparse_vector", Some(Tokens)),
            ("opensearch", "sparse_vector", Some(Keys)),
            ("opendistro", "sparse_vector", Some(Keys)),
            // `sparse_vector` without its engine says nothing; nor does a dense type.
            ("", "sparse_vector", None),
            ("weaviate", "sparse_vector", None),
            ("qdrant", "vector(4)", None),
            ("milvus", "FloatVector(4)", None),
            ("elasticsearch", "dense_vector(3)", None),
            ("postgres", "vector(5)", None),
        ] {
            assert_eq!(SparseText::of(driver, ty), want, "{driver} {ty}");
        }
        // Only pgvector's and Oracle's carry their dimension; the others hold term weights,
        // which stay positive.
        assert!(Pg.has_dims() && Oracle.has_dims());
        assert!(!Indices.has_dims() && !Keys.has_dims() && !Tokens.has_dims());
        assert!(!Pg.positive() && !Oracle.positive());
        assert!(Indices.positive() && Keys.positive() && Tokens.positive());
        // Elasticsearch's `sparse_vector` is a vector for test data and masks, though
        // `dbine-schema` keeps it as JSON; nothing else changes.
        assert_eq!(of_type("elasticsearch", "sparse_vector"), None);
        for driver in ["elasticsearch", "opensearch"] {
            assert_eq!(
                of_type_with_tokens(driver, "sparse_vector"),
                Some(VectorMeta::sparse(None, VectorElement::F32))
            );
        }
        assert_eq!(
            of_type_with_tokens("qdrant", "sparse_vector"),
            of_type("qdrant", "sparse_vector")
        );
        assert_eq!(of_type_with_tokens("elasticsearch", "flattened"), None);
    }

    /// Qdrant's (Pinecone's, Chroma's) and Milvus's sparse text: positions from 0 and no
    /// dimension, so a vector's is the fewest that hold it, its highest position plus one.
    #[test]
    fn dimensionless_sparse_vectors_read_and_write_their_engines_text() {
        use SparseText::*;
        let s = Sparse {
            dims: 8,
            entries: vec![(0, 0.5), (7, -2.0)],
        };
        assert_eq!(s.text(Indices), r#"{"indices":[0,7],"values":[0.5,-2]}"#);
        assert_eq!(s.text(Keys), r#"{"0":0.5,"7":-2}"#);
        for f in [Indices, Keys] {
            assert_eq!(Sparse::parse(&s.text(f), f), Some(s.clone()), "{f:?}");
        }
        assert_eq!(
            Sparse::parse(r#" {"indices": [9, 2], "values": [1, 0.25]} "#, Indices),
            Some(Sparse {
                dims: 10,
                entries: vec![(9, 1.0), (2, 0.25)],
            })
        );
        // Milvus's keys by position, whatever order the text has them in.
        assert_eq!(
            Sparse::parse(r#"{"10": 1, "2": 0.5}"#, Keys),
            Some(Sparse {
                dims: 11,
                entries: vec![(2, 0.5), (10, 1.0)],
            })
        );
        let empty = Some(Sparse {
            dims: 0,
            entries: Vec::new(),
        });
        assert_eq!(
            Sparse::parse(r#"{"indices":[],"values":[]}"#, Indices),
            empty
        );
        assert_eq!(Sparse::parse("{}", Keys), empty);
        for bad in [
            r#"{"indices":[1]}"#,
            r#"{"indices":[1],"values":[1,2]}"#,
            r#"{"indices":[-1],"values":[1]}"#,
            r#"{"indices":[1],"values":["x"]}"#,
            "{1:0.5}/5",
            "[5,[1],[1]]",
            "hola",
        ] {
            assert_eq!(Sparse::parse(bad, Indices), None, "{bad}");
        }
        for bad in [
            r#"{"a":1}"#,
            r#"{"-1":1}"#,
            r#"{"1":"x"}"#,
            r#"{"indices":[1],"values":[1]}"#,
            "[1]",
            "{1:0.5}/5",
        ] {
            assert_eq!(Sparse::parse(bad, Keys), None, "{bad}");
        }
        // A token map has no positions to read.
        assert_eq!(Sparse::parse(r#"{"lorem":0.5}"#, Tokens), None);
    }

    /// Elasticsearch's (OpenSearch's) sparse vector: each token with its weight, as a JSON
    /// object, the tokens in order.
    #[test]
    fn token_maps_read_and_write_as_json_objects() {
        let t = TokenWeights(vec![("dolor \"x\"".into(), 2.0), ("lorem".into(), 0.5)]);
        assert_eq!(t.text(), r#"{"dolor \"x\"":2,"lorem":0.5}"#);
        assert_eq!(TokenWeights::parse(&t.text()), Some(t.clone()));
        assert_eq!(
            TokenWeights::parse(r#" {"lorem": 0.5, "dolor \"x\"": 2e0} "#),
            Some(t)
        );
        assert_eq!(TokenWeights::parse("{}"), Some(TokenWeights(Vec::new())));
        for bad in [
            r#"{"a":"x"}"#,
            r#"{"a":null}"#,
            "[1,2]",
            "hola",
            "{1:0.5}/5",
            "",
        ] {
            assert_eq!(TokenWeights::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn sparse_vectors_read_and_write_their_engines_text() {
        assert_eq!(SparseText::of("", "vector(5)"), None);
        let s = Sparse {
            dims: 5,
            entries: vec![(1, 0.5), (3, -2.0)],
        };
        assert_eq!(s.text(SparseText::Pg), "{1:0.5,3:-2}/5");
        assert_eq!(s.text(SparseText::Oracle), "[5,[1,3],[0.5,-2]]");
        for f in [SparseText::Pg, SparseText::Oracle] {
            assert_eq!(Sparse::parse(&s.text(f), f), Some(s.clone()));
        }
        assert_eq!(
            Sparse::parse(" {1: 0.5 , 3:-2e0} / 5", SparseText::Pg),
            Some(s.clone())
        );
        assert_eq!(
            Sparse::parse("{}/3", SparseText::Pg).map(|s| s.entries.len()),
            Some(0)
        );
        for bad in ["[1,2]", "{1:a}/3", "{1:2}", "5"] {
            assert_eq!(Sparse::parse(bad, SparseText::Pg), None, "{bad}");
        }
        for bad in ["[5,[1],[1,2]]", "[1,2]", "{1:2}/3"] {
            assert_eq!(Sparse::parse(bad, SparseText::Oracle), None, "{bad}");
        }
    }

    /// A sparse vector column's dimension, from its values: Qdrant's carry none, so it's the
    /// highest index (from 0) plus one; those that carry one (pgvector's, Oracle's text, a
    /// dense array) give theirs, when they all say the same and it holds the others.
    #[test]
    fn a_sparse_columns_dimension_is_its_highest_index_in_the_data() {
        use dbine_driver::transfer::Cell;
        let of = |cells: &[Cell]| {
            let mut d = SparseDims::default();
            for c in cells {
                d.add(c);
            }
            d.result()
        };
        let qd = |s: &str| Cell::Json(s.into());
        let text = |s: &str| Cell::Text(s.into());
        // The live migration's collection: indices 0 and 2, 9, none, 6 and 1.
        assert_eq!(
            of(&[
                qd(r#"{"indices":[0,2],"values":[0.5,0.25]}"#),
                qd(r#"{"indices":[9],"values":[1]}"#),
                Cell::Null,
                qd(r#"{"indices":[6,1],"values":[0.75,-1.5]}"#),
            ]),
            DataDims::Dims(10)
        );
        assert_eq!(
            of(&[text(r#"{"indices":[4],"values":[1]}"#)]),
            DataDims::Dims(5)
        );
        // Past u32: the size is still told.
        assert_eq!(
            of(&[qd(r#"{"indices":[4294967295],"values":[1]}"#)]),
            DataDims::Dims(4_294_967_296)
        );
        // No vector to take it from.
        assert_eq!(of(&[]), DataDims::Empty);
        assert_eq!(of(&[Cell::Null, Cell::Null]), DataDims::Empty);
        // Only empty vectors: one dimension, the fewest a vector has.
        assert_eq!(
            of(&[qd(r#"{"indices":[],"values":[]}"#)]),
            DataDims::Dims(1)
        );
        // Vectors that carry their dimension.
        assert_eq!(
            of(&[
                text("{1:0.5}/10"),
                text("[10,[3],[1]]"),
                qd(r#"{"indices":[9],"values":[1]}"#),
            ]),
            DataDims::Dims(10)
        );
        assert_eq!(of(&[text("[0,1.5,0]")]), DataDims::Dims(3));
        // Not all the same, or fewer than another's highest index: no one dimension holds
        // them all.
        assert_eq!(
            of(&[text("{1:0.5}/5"), text("{1:0.5}/10")]),
            DataDims::Mixed
        );
        assert_eq!(
            of(&[text("{1:0.5}/5"), qd(r#"{"indices":[5],"values":[1]}"#)]),
            DataDims::Mixed
        );
        // What isn't a sparse vector is left out.
        assert_eq!(
            of(&[
                text("hola"),
                Cell::Int(3),
                qd(r#"{"indices":[0,1],"values":[1]}"#),
                qd(r#"{"indices":[-1],"values":[1]}"#),
                qd(r#"{"indices":[2],"values":[1]}"#),
            ]),
            DataDims::Dims(3)
        );
    }

    /// Milvus's sparse vectors (`{"3": 0.5}`, positions from 0) carry no dimension either:
    /// their highest key plus one, with Qdrant's and against the ones that carry theirs.
    #[test]
    fn milvus_sparse_vectors_need_their_highest_key_plus_one() {
        use dbine_driver::transfer::Cell;
        let of = |cells: &[Cell]| {
            let mut d = SparseDims::default();
            for c in cells {
                d.add(c);
            }
            d.result()
        };
        let mv = |s: &str| Cell::Json(s.into());
        assert_eq!(
            of(&[
                mv(r#"{"1":0.5,"7":0.25}"#),
                Cell::Text(r#"{"3": 1.5}"#.into()),
                Cell::Null,
                mv(r#"{"0":1}"#),
            ]),
            DataDims::Dims(8)
        );
        // Mixed with Qdrant's.
        assert_eq!(
            of(&[mv(r#"{"2":1}"#), mv(r#"{"indices":[9],"values":[1]}"#)]),
            DataDims::Dims(10)
        );
        // An empty one: one dimension, the fewest a vector has.
        assert_eq!(of(&[mv("{}")]), DataDims::Dims(1));
        // Past a carried dimension: no one dimension holds them all.
        assert_eq!(
            of(&[Cell::Text("{1:0.5}/5".into()), mv(r#"{"5":1}"#)]),
            DataDims::Mixed
        );
        // Keys that aren't positions, or values that aren't numbers: not a vector.
        assert_eq!(
            of(&[
                mv(r#"{"a":1}"#),
                mv(r#"{"-1":1}"#),
                mv(r#"{"1":"x"}"#),
                mv(r#"{"4":1}"#)
            ]),
            DataDims::Dims(5)
        );
    }
}
