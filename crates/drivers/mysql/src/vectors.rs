//! Vectors (embeddings) in the engines of this crate: their types, how
//! their cells come over the wire, their literals and their vector indexes.
//!
//! - **MySQL 9+**: `VECTOR(n)` (float32), sent as binary
//!   (`MYSQL_TYPE_VECTOR`); `STRING_TO_VECTOR('[…]')` literals. No vector
//!   index in MySQL Community (HeatWave only).
//! - **MariaDB 11.7+**: `VECTOR(n)` (float32), sent as a binary string the
//!   wire doesn't tell from `VARBINARY` (the session looks the column up);
//!   `VEC_FromText('[…]')`; `VECTOR INDEX (c) M=… DISTANCE=euclidean|cosine`.
//! - **TiDB 8.4+**: `VECTOR[(n)]`, sent as JSON-array text; `'[…]'` casts;
//!   `VECTOR INDEX ((VEC_COSINE_DISTANCE(c))) USING HNSW` (needs TiFlash).
//! - **OceanBase 4.3.3+**: `VECTOR(n)`; `'[…]'`; `VECTOR INDEX (c) WITH
//!   (distance=…, type=hnsw…, lib=vsag|ob, m=…)`.
//! - **SingleStore 8.5+**: `VECTOR(n[, F32|F16|F64|I8|I16|I32|I64])`, sent
//!   as JSON text by default; `VECTOR INDEX (c) INDEX_OPTIONS '{…}'`.
//! - **Doris 4.0+**: `ARRAY<FLOAT>` with an `ANN` index (`index_type`,
//!   `metric_type`, `dim`…); `[…]` array literals.
//! - **StarRocks 3.4+**: `ARRAY<FLOAT>` with a `VECTOR` index.
//! - **GreptimeDB**: `VECTOR(n)`, binary over the wire.
//! - **Manticore**: `float_vector` attributes, searched through the column's
//!   own KNN settings (`knn_type='hnsw' knn_dims='n' hnsw_similarity=…`),
//!   kept here as a vector index named after the column.
//! - **Databend**: `VECTOR(n)` and `VECTOR INDEX … distance='…'`.

use crate::Variant;
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::vector::{self, metric, param};
use dbine_driver::{
    Error, IndexDef, Result, VectorElement, VectorIndex, VectorIndexSpec, VectorMeta,
    VectorParamSpec,
};
use std::collections::BTreeMap;

fn q(name: &str) -> String {
    quote_ident(Quote::Backtick, name)
}

/// The engine stores vectors and the driver handles them: every engine of
/// the crate (MySQL since 9.0), but not the managed MySQL services, which
/// run MySQL 8 (Aurora MySQL has no vector type; Cloud SQL's embeddings are
/// `VARBINARY` columns with its own functions and SCANN indexes).
pub(crate) fn supported(v: Variant) -> bool {
    !matches!(v, Variant::AuroraMySql | Variant::CloudSqlMySql)
}

/// The kind of a vector index as each engine reads it back.
pub(crate) fn kind(v: Variant) -> &'static str {
    match v.base() {
        Variant::Doris => "ANN",
        Variant::Manticore => "KNN",
        _ => "VECTOR",
    }
}

/// Types the designer offers, with an example dimension.
pub(crate) fn data_types(v: Variant) -> &'static [&'static str] {
    match v.base() {
        Variant::MySql | Variant::MariaDb | Variant::OceanBase => &["vector(1536)"],
        Variant::TiDb => &["vector(1536)", "vector"],
        Variant::SingleStore => &["vector(1536)", "vector(1536, F16)", "vector(1536, I8)"],
        Variant::StarRocks | Variant::Doris => &["ARRAY<FLOAT>"],
        Variant::GreptimeDb | Variant::Databend => &["VECTOR(1536)"],
        // `float_vector` is already in Manticore's list.
        _ => &[],
    }
}

fn element(s: &str) -> VectorElement {
    match s.trim().to_ascii_uppercase().as_str() {
        "F32" | "FLOAT" | "FLOAT32" => VectorElement::F32,
        "F64" | "DOUBLE" | "FLOAT64" => VectorElement::F64,
        "F16" | "FLOAT16" => VectorElement::F16,
        "I8" | "INT8" => VectorElement::I8,
        _ => VectorElement::Other,
    }
}

/// What a column type says about its vectors (`None`: not a vector type).
pub(crate) fn meta(v: Variant, data_type: &str) -> Option<VectorMeta> {
    let t = data_type.trim().to_ascii_lowercase();
    let base = v.base();
    if matches!(base, Variant::StarRocks | Variant::Doris) {
        let t: String = t.chars().filter(|c| !c.is_whitespace()).collect();
        return (t == "array<float>" || t.starts_with("array<float>not"))
            .then(|| VectorMeta::dense(None, VectorElement::F32));
    }
    if base == Variant::Manticore {
        return t
            .starts_with("float_vector")
            .then(|| VectorMeta::dense(None, VectorElement::F32));
    }
    let rest = t.strip_prefix("vector")?;
    // `vector<float>` (TiDB's long form) and `vector<float>(3)`.
    let (elem, rest) = match rest.strip_prefix('<') {
        Some(r) => {
            let (e, r) = r.split_once('>')?;
            (Some(element(e)), r)
        }
        None => (None, rest),
    };
    let rest = rest.trim_start();
    if !(rest.is_empty() || rest.starts_with('(') || rest.starts_with(' ')) {
        return None;
    }
    let args: Vec<&str> = match rest.strip_prefix('(') {
        Some(r) => r.split(')').next()?.split(',').map(str::trim).collect(),
        None => Vec::new(),
    };
    let dims = args.first().and_then(|d| d.parse().ok());
    let element = elem
        .or_else(|| args.get(1).map(|e| element(e)))
        .unwrap_or(VectorElement::F32);
    Some(VectorMeta::dense(dims, element))
}

/// The engine's full spelling of a vector column for a result header,
/// from its catalog type (`vector(3)`), kept as the catalog wrote it.
pub(crate) fn type_name(data_type: &str) -> String {
    data_type.trim().to_string()
}

/// A vector's numbers as the canonical text, written with the precision
/// of the column's elements (a float32 as its shortest float32 text).
pub(crate) fn text_of(meta: &VectorMeta, values: &[f64]) -> String {
    match meta.element {
        VectorElement::F32 | VectorElement::F16 | VectorElement::Bf16 => {
            vector::text(values.iter().map(|&x| x as f32))
        }
        _ => vector::text(values.iter().copied()),
    }
}

/// Numbers of a vector the engine wrote as text: a JSON array, Manticore's
/// `0.1,0.2` list or `(0.1,0.2)`.
fn parse_text(s: &str) -> Option<Vec<f64>> {
    let s = s.trim();
    if let Some(v) = vector::parse(s) {
        return Some(v);
    }
    let inner = s
        .strip_prefix('(')
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or(s);
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    vector::parse(&format!("[{inner}]"))
}

/// A vector cell as the canonical JSON-array text: `binary` when the wire
/// sent the stored bytes (MySQL 9, MariaDB, GreptimeDB, SingleStore in
/// binary projection), else the engine's text. `None` when the value
/// doesn't read as a vector (the caller shows it as it came).
pub(crate) fn cell(meta: &VectorMeta, b: &[u8], binary: bool) -> Option<String> {
    if !binary {
        let values = parse_text(std::str::from_utf8(b).ok()?)?;
        return Some(text_of(meta, &values));
    }
    Some(match meta.element {
        VectorElement::F32 => vector::text(vector::from_f32_le(b)?),
        VectorElement::F64 => vector::text(vector::from_f64_le(b)?),
        VectorElement::F16 => vector::text(vector::from_f16_le(b)?),
        VectorElement::Bf16 => vector::text(vector::from_bf16_le(b)?),
        VectorElement::I8 => vector::text(vector::from_i8(b)),
        VectorElement::U8 => vector::text(vector::from_u8(b)),
        _ => return None,
    })
}

/// A vector value of an edit or insert as the engine's literal.
pub(crate) fn literal(v: Variant, values: &[f64]) -> String {
    let text = vector::text(values.iter().copied());
    match v.base() {
        Variant::MySql => format!("STRING_TO_VECTOR('{text}')"),
        Variant::MariaDb => format!("VEC_FromText('{text}')"),
        Variant::StarRocks | Variant::Doris | Variant::Databend => text,
        Variant::Manticore => format!("({})", &text[1..text.len() - 1]),
        _ => format!("'{text}'"),
    }
}

/// On the products without vectors (Aurora MySQL, Cloud SQL), a JSON array
/// is a JSON value: its text, written as a string literal as always.
pub(crate) fn array_as_text(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Array(_) => serde_json::Value::String(v.to_string()),
        other => other.clone(),
    }
}

/// The value of an edit as a vector, when it's one (a JSON array of
/// numbers; see [`dbine_driver::vector`]).
pub(crate) fn edit_value(v: &serde_json::Value) -> Option<Vec<f64>> {
    match v {
        serde_json::Value::Array(_) => vector::parse_value(v),
        _ => None,
    }
}

/// What a target column's type says about a JSON array written into it,
/// for the typed scripts (`Driver::*_script_typed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    /// A vector column: an array of numbers, or text holding one (a
    /// result's cell, Manticore's `0.1,0.2`), as the engine's vector literal.
    Vector,
    /// The engine's own list type (Doris / StarRocks / Databend `ARRAY`,
    /// Manticore's multi-values): its array literal, as without types.
    List,
    /// JSON or text: an array is its JSON text, never a vector literal.
    Text,
    /// Nothing the type tells (no type, a binary or wire type that a
    /// vector may come as): as without types.
    Unknown,
}

/// The slots of a list of target columns (an insert's columns, an
/// update's types), each from its type as a result or a describe gives it
/// (`type_name`, `vector`). A Manticore `string` is a string attribute
/// when the list is a DESCRIBE's ([`manticore_described`]).
pub(crate) fn slots(v: Variant, types: &[dbine_driver::ResultColumn]) -> Vec<Slot> {
    let described = v.base() == Variant::Manticore && manticore_described(types);
    types.iter().map(|c| slot_in(v, c, described)).collect()
}

/// Spellings only Manticore's DESCRIBE uses (its wire sends `longlong`,
/// `long`, `float` and `string`): a list of types with one of them comes
/// from a describe, where `string` is a string attribute. Over the wire,
/// `string` is any text column (string, full-text field, JSON, multi-value
/// attribute), so it says nothing alone.
fn manticore_described(types: &[dbine_driver::ResultColumn]) -> bool {
    types.iter().any(|c| {
        let t = c.type_name.trim().to_ascii_lowercase();
        let base = t.split_whitespace().next().unwrap_or("");
        matches!(
            base,
            "bigint"
                | "uint"
                | "text"
                | "mva"
                | "mva64"
                | "multi"
                | "multi64"
                | "float_vector"
                | "bool"
        )
    })
}

/// The slot of one column (`described`: its list is a Manticore DESCRIBE's).
fn slot_in(v: Variant, c: &dbine_driver::ResultColumn, described: bool) -> Slot {
    if c.vector.as_ref().is_some_and(|m| !m.sparse) || meta(v, &c.type_name).is_some() {
        return Slot::Vector;
    }
    let t = c.type_name.trim().to_ascii_lowercase();
    let base = t
        .split(|ch: char| ch == '(' || ch == '<' || ch.is_whitespace())
        .next()
        .unwrap_or("");
    let olap = matches!(
        v.base(),
        Variant::Doris | Variant::StarRocks | Variant::Databend | Variant::GreptimeDb
    );
    match (v.base(), base) {
        (_, "json" | "jsonb") => Slot::Text,
        (Variant::Doris | Variant::StarRocks | Variant::Databend, "array") => Slot::List,
        (Variant::Manticore, "mva" | "mva64" | "multi" | "multi64") => Slot::List,
        // A full-text field (a DESCRIBE spelling only: the wire says
        // `string`), and a string attribute as a describe gives it.
        (Variant::Manticore, "text") => Slot::Text,
        (Variant::Manticore, "string") if described => Slot::Text,
        // Over the wire, its multi-values and strings come alike.
        (Variant::Manticore, _) => Slot::Unknown,
        (_, "variant" | "string") if olap => Slot::Text,
        // MySQL 9's vectors have a wire type of their own (`vector`, marked
        // as one), so no string or blob of its, from the wire or the
        // catalog, holds one.
        (
            Variant::MySql,
            "string" | "var_string" | "varchar" | "blob" | "tiny_blob" | "medium_blob"
            | "long_blob" | "binary" | "varbinary" | "tinyblob" | "mediumblob" | "longblob",
        ) => Slot::Text,
        // MariaDB sends its vectors as a VAR_STRING (binary), which a result
        // names `varbinary` with no size (`cells::result_column`): as
        // without types. A catalog's `varbinary(n)` has its size.
        (Variant::MariaDb, "var_string" | "varbinary") if !t.contains('(') => Slot::Unknown,
        // A BLOB (its JSON and TEXT columns too) or a fixed STRING isn't one,
        // nor is a catalog's binary type (its vectors say `vector(n)`).
        (
            Variant::MariaDb,
            "string" | "blob" | "tiny_blob" | "medium_blob" | "long_blob" | "binary" | "varbinary"
            | "tinyblob" | "mediumblob" | "longblob",
        ) => Slot::Text,
        // Catalog spellings only: the wire's `var_string` / `blob` also
        // carry MariaDB's and SingleStore's vectors.
        (
            _,
            "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set",
        ) => Slot::Text,
        _ => Slot::Unknown,
    }
}

/// A value for a column of `slot`: a vector's text as an array of numbers
/// (the engine's vector literal follows), an array for a JSON or text
/// column as its JSON text; anything else as it is.
pub(crate) fn typed_value(slot: Slot, x: &serde_json::Value) -> serde_json::Value {
    match (slot, x) {
        (Slot::Vector, serde_json::Value::String(s)) => match parse_text(s) {
            Some(values) => {
                serde_json::Value::Array(values.into_iter().map(dbine_driver::json_f64).collect())
            }
            None => x.clone(),
        },
        (Slot::Text, serde_json::Value::Array(_)) => serde_json::Value::String(x.to_string()),
        _ => x.clone(),
    }
}

/// The slots of `types` by column name (any case), for the update and
/// delete scripts, whose columns come by name.
pub(crate) fn slots_by_name(
    v: Variant,
    types: &[dbine_driver::ResultColumn],
) -> impl Fn(&str) -> Slot + '_ {
    let slots = slots(v, types);
    move |name: &str| {
        types
            .iter()
            .position(|c| c.name == name)
            .or_else(|| types.iter().position(|c| c.name.eq_ignore_ascii_case(name)))
            .map_or(Slot::Unknown, |i| slots[i])
    }
}

/// `(column, value)` pairs with each value made for its column's slot.
pub(crate) fn typed_pairs(
    pairs: &[(String, serde_json::Value)],
    slot_of: &dyn Fn(&str) -> Slot,
) -> Vec<(String, serde_json::Value)> {
    pairs
        .iter()
        .map(|(k, x)| (k.clone(), typed_value(slot_of(k), x)))
        .collect()
}

// ------------------------------------------------------------- metrics

/// (standard, native) metric names per engine.
fn metrics(v: Variant) -> &'static [(&'static str, &'static str)] {
    match v.base() {
        Variant::MariaDb => &[(metric::L2, "euclidean"), (metric::COSINE, "cosine")],
        Variant::TiDb => &[
            (metric::COSINE, "VEC_COSINE_DISTANCE"),
            (metric::L2, "VEC_L2_DISTANCE"),
        ],
        Variant::OceanBase => &[
            (metric::L2, "L2"),
            (metric::IP, "INNER_PRODUCT"),
            (metric::COSINE, "COSINE"),
        ],
        Variant::SingleStore => &[
            (metric::IP, "DOT_PRODUCT"),
            (metric::L2, "EUCLIDEAN_DISTANCE"),
        ],
        Variant::Doris => &[(metric::L2, "l2_distance"), (metric::IP, "inner_product")],
        Variant::StarRocks => &[
            (metric::L2, "l2_distance"),
            (metric::COSINE, "cosine_similarity"),
        ],
        Variant::Manticore => &[
            (metric::L2, "L2"),
            (metric::IP, "IP"),
            (metric::COSINE, "COSINE"),
        ],
        Variant::Databend => &[
            (metric::COSINE, "cosine"),
            (metric::L2, "l2"),
            (metric::L1, "l1"),
        ],
        // Squared L2 orders like L2.
        Variant::GreptimeDb => &[
            (metric::L2, "l2sq"),
            (metric::COSINE, "cosine"),
            (metric::IP, "ip"),
        ],
        _ => &[],
    }
}

/// A native metric name in standard terms (or as the engine spells it,
/// lower case, when no standard name fits).
fn standard_metric(v: Variant, native: &str) -> String {
    metrics(v)
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case(native.trim()))
        .map(|(s, _)| s.to_string())
        .unwrap_or_else(|| native.trim().to_ascii_lowercase())
}

/// A metric (standard or native) as the engine writes it, or why it can't.
fn native_metric(v: Variant, m: &str) -> Result<&'static str> {
    metrics(v)
        .iter()
        .find(|(s, n)| s.eq_ignore_ascii_case(m) || n.eq_ignore_ascii_case(m))
        .map(|(_, n)| *n)
        .ok_or_else(|| {
            let have: Vec<&str> = metrics(v).iter().map(|(s, _)| *s).collect();
            Error::Unsupported(format!(
                "{} no tiene la distancia «{m}» en sus índices vectoriales (tiene {})",
                engine(v),
                have.join(", ")
            ))
        })
}

fn engine(v: Variant) -> &'static str {
    match v.base() {
        Variant::MySql => "MySQL",
        Variant::MariaDb => "MariaDB",
        Variant::TiDb => "TiDB",
        Variant::OceanBase => "OceanBase",
        Variant::SingleStore => "SingleStore",
        Variant::StarRocks => "StarRocks",
        Variant::Doris => "Doris",
        Variant::Databend => "Databend",
        Variant::Manticore => "Manticore",
        Variant::GreptimeDb => "GreptimeDB",
        _ => "el motor",
    }
}

// ------------------------------------------------------------ parameters

/// (standard or own key, native, the algorithms it applies to)
/// build-parameter names per engine: `""` any, `"hnsw"` / `"ivf"` the
/// algorithms starting so, `"pq"` those with product quantization.
fn params(v: Variant) -> &'static [(&'static str, &'static str, &'static str)] {
    match v.base() {
        Variant::MariaDb => &[(param::M, "M", "")],
        Variant::OceanBase => &[
            (param::M, "m", "hnsw"),
            (param::EF_CONSTRUCTION, "ef_construction", "hnsw"),
            ("ef_search", "ef_search", "hnsw"),
            (param::LISTS, "nlist", "ivf"),
            ("sample_per_nlist", "sample_per_nlist", "ivf"),
            ("nbits", "nbits", "pq"),
        ],
        Variant::SingleStore => &[
            (param::M, "M", "hnsw"),
            (param::EF_CONSTRUCTION, "efConstruction", "hnsw"),
            ("ef", "ef", "hnsw"),
            (param::LISTS, "nlist", "ivf"),
            ("nprobe", "nprobe", "ivf"),
            ("nbits", "nbits", "pq"),
            ("m_pq", "m", "pq"),
        ],
        Variant::Doris => &[
            ("dim", "dim", ""),
            (param::M, "max_degree", "hnsw"),
            (param::EF_CONSTRUCTION, "ef_construction", "hnsw"),
            (param::LISTS, "nlist", "ivf"),
            (param::QUANTIZATION, "quantizer", ""),
            ("pq_m", "pq_m", ""),
            ("pq_nbits", "pq_nbits", ""),
        ],
        Variant::StarRocks => &[
            ("dim", "dim", ""),
            (param::M, "M", "hnsw"),
            (param::EF_CONSTRUCTION, "efconstruction", "hnsw"),
            (param::LISTS, "nlist", "ivf"),
            ("nbits", "nbits", "ivf"),
            ("m_ivfpq", "M_IVFPQ", "ivf"),
            ("is_vector_normed", "is_vector_normed", ""),
        ],
        Variant::Manticore => &[
            ("knn_dims", "knn_dims", ""),
            (param::M, "hnsw_m", ""),
            (param::EF_CONSTRUCTION, "hnsw_ef_construction", ""),
            (param::QUANTIZATION, "quantization", ""),
        ],
        Variant::Databend => &[
            (param::M, "m", ""),
            (param::EF_CONSTRUCTION, "ef_construct", ""),
        ],
        Variant::GreptimeDb => &[
            (param::M, "connectivity", ""),
            (param::EF_CONSTRUCTION, "expansion_add", ""),
            ("ef_search", "expansion_search", ""),
            ("engine", "engine", ""),
        ],
        _ => &[],
    }
}

/// Whether a parameter for `applies` (see [`params`]) goes with the index
/// algorithm `algorithm` (the engine's name, any case).
fn applies_to(applies: &str, algorithm: &str) -> bool {
    let a = algorithm.to_ascii_lowercase();
    match applies {
        "" => true,
        "pq" => a.contains("pq"),
        prefix => a.starts_with(prefix),
    }
}

fn standard_param(v: Variant, native: &str) -> String {
    params(v)
        .iter()
        .find(|(_, n, _)| *n == native)
        .or_else(|| {
            params(v)
                .iter()
                .find(|(_, n, _)| n.eq_ignore_ascii_case(native))
        })
        .map(|(s, _, _)| s.to_string())
        .unwrap_or_else(|| native.to_string())
}

fn native_param(v: Variant, key: &str) -> String {
    params(v)
        .iter()
        .find(|(s, _, _)| *s == key)
        .map(|(_, n, _)| n.to_string())
        .unwrap_or_else(|| key.to_string())
}

// ------------------------------------------------------------ algorithms

/// (other names it goes by, the engine's name) per engine, the first one
/// its default: the names of the same algorithm in other engines (pgvector's
/// `ivfflat` is OceanBase's `ivf_flat` and SingleStore's `IVF_FLAT`).
fn algorithms(v: Variant) -> &'static [(&'static [&'static str], &'static str)] {
    match v.base() {
        Variant::OceanBase => &[
            (&["hnsw", "hnsw_flat"], "hnsw"),
            (&["hnsw_sq"], "hnsw_sq"),
            (&["hnsw_bq"], "hnsw_bq"),
            (&["ivf_flat", "ivfflat", "ivf"], "ivf_flat"),
            (&["ivf_sq8"], "ivf_sq8"),
            (&["ivf_pq", "ivfpq"], "ivf_pq"),
        ],
        Variant::SingleStore => &[
            (&["auto"], "AUTO"),
            (&["hnsw_flat", "hnsw"], "HNSW_FLAT"),
            (&["hnsw_pq"], "HNSW_PQ"),
            (&["ivf_flat", "ivfflat", "ivf"], "IVF_FLAT"),
            (&["ivf_pq", "ivfpq"], "IVF_PQ"),
            (&["ivf_pqfs"], "IVF_PQFS"),
            (&["flat"], "FLAT"),
        ],
        Variant::Doris => &[
            (&["hnsw"], "hnsw"),
            (&["ivf", "ivfflat", "ivf_flat"], "ivf"),
        ],
        Variant::StarRocks => &[(&["hnsw"], "hnsw"), (&["ivfpq", "ivf_pq"], "ivfpq")],
        Variant::TiDb => &[(&["hnsw"], "HNSW")],
        // One kind of vector index each (MariaDB's MHNSW, GreptimeDB's
        // usearch HNSW…).
        Variant::MariaDb | Variant::Manticore | Variant::Databend | Variant::GreptimeDb => {
            &[(&["hnsw", "mhnsw"], "hnsw")]
        }
        _ => &[],
    }
}

/// The engine's algorithm for an index's `algorithm` (the engine's own
/// name or another engine's), and a note when the engine doesn't have it
/// and the closest one is used: an index from a conversion or a clone is
/// written with what the engine has instead of failing.
/// `None` (no algorithm given): the engine's default, or, on SingleStore,
/// the kind its build parameters belong to.
pub(crate) fn native_algorithm(
    v: Variant,
    vi: &VectorIndex,
) -> (Option<&'static str>, Option<String>) {
    let all = algorithms(v);
    let Some(given) = vi
        .algorithm
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    else {
        if v.base() == Variant::SingleStore {
            // AUTO takes no build parameters: those of HNSW or IVF say which.
            let has = |applies: &str| {
                vi.params.keys().any(|k| {
                    params(v)
                        .iter()
                        .any(|(s, n, a)| (s == k || n == k) && *a == applies)
                })
            };
            if has("hnsw") {
                return (Some("HNSW_FLAT"), None);
            }
            if has("ivf") {
                return (Some("IVF_FLAT"), None);
            }
            return (None, None);
        }
        return (all.first().map(|(_, n)| *n), None);
    };
    let g = given.to_ascii_lowercase();
    if let Some((_, n)) = all
        .iter()
        .find(|(names, n)| n.eq_ignore_ascii_case(&g) || names.contains(&g.as_str()))
    {
        return (Some(n), None);
    }
    // The closest: the same family (HNSW, IVF with or without product
    // quantization), else the engine's default.
    let pick = |pred: &dyn Fn(&str) -> bool| {
        all.iter()
            .map(|(_, n)| *n)
            .find(|n| pred(&n.to_ascii_lowercase()))
    };
    let close = if g.starts_with("ivf") && g.contains("pq") {
        pick(&|n| n.starts_with("ivf") && n.contains("pq"))
            .or_else(|| pick(&|n| n.starts_with("ivf")))
    } else if g.starts_with("ivf") {
        pick(&|n| n.starts_with("ivf"))
    } else if g.starts_with("hnsw") {
        pick(&|n| n.starts_with("hnsw"))
    } else {
        None
    };
    let fallback = if v.base() == Variant::SingleStore {
        Some("AUTO")
    } else {
        all.first().map(|(_, n)| *n)
    };
    let used = close.or(fallback);
    let note = used.map(|u| {
        format!(
            "{} no tiene índices vectoriales «{given}»: queda {}.",
            engine(v),
            u.to_ascii_uppercase()
        )
    });
    (used, note)
}

fn spec_param(
    key: &'static str,
    algorithms: &[&'static str],
    default: &'static str,
) -> VectorParamSpec {
    VectorParamSpec {
        key,
        algorithms: algorithms.to_vec(),
        default,
    }
}

/// What the designer offers for a vector index (`None`: the engine has
/// none; MySQL's are HeatWave's only).
pub(crate) fn designer(v: Variant) -> Option<VectorIndexSpec> {
    let metric_names = |v| metrics(v).iter().map(|(s, _)| *s).collect::<Vec<_>>();
    Some(match v.base() {
        Variant::MariaDb => VectorIndexSpec {
            algorithms: Vec::new(),
            metrics: metric_names(v),
            params: vec![spec_param(param::M, &[], "6")],
            filter_columns: false,
        },
        Variant::TiDb => VectorIndexSpec {
            algorithms: vec!["hnsw"],
            metrics: metric_names(v),
            params: Vec::new(),
            filter_columns: false,
        },
        Variant::OceanBase => {
            let hnsw = &["hnsw", "hnsw_sq", "hnsw_bq"];
            let ivf = &["ivf_flat", "ivf_sq8", "ivf_pq"];
            VectorIndexSpec {
                algorithms: vec![
                    "hnsw", "hnsw_sq", "hnsw_bq", "ivf_flat", "ivf_sq8", "ivf_pq",
                ],
                metrics: metric_names(v),
                params: vec![
                    spec_param(param::M, hnsw, "16"),
                    spec_param(param::EF_CONSTRUCTION, hnsw, "200"),
                    spec_param("ef_search", hnsw, "64"),
                    spec_param(param::LISTS, ivf, "128"),
                    spec_param("sample_per_nlist", ivf, "256"),
                ],
                filter_columns: false,
            }
        }
        Variant::SingleStore => {
            let hnsw = &["hnsw_flat", "hnsw_pq"];
            let ivf = &["ivf_flat", "ivf_pq", "ivf_pqfs"];
            VectorIndexSpec {
                algorithms: vec![
                    "auto",
                    "hnsw_flat",
                    "hnsw_pq",
                    "ivf_flat",
                    "ivf_pq",
                    "ivf_pqfs",
                    "flat",
                ],
                metrics: metric_names(v),
                params: vec![
                    spec_param(param::M, hnsw, "30"),
                    spec_param(param::EF_CONSTRUCTION, hnsw, "40"),
                    spec_param(param::LISTS, ivf, "128"),
                    spec_param("nprobe", ivf, "8"),
                ],
                filter_columns: false,
            }
        }
        Variant::Doris => VectorIndexSpec {
            algorithms: vec!["hnsw", "ivf"],
            metrics: metric_names(v),
            params: vec![
                spec_param("dim", &[], ""),
                spec_param(param::M, &["hnsw"], "32"),
                spec_param(param::EF_CONSTRUCTION, &["hnsw"], "40"),
                spec_param(param::LISTS, &["ivf"], "1024"),
                spec_param(param::QUANTIZATION, &[], "flat"),
            ],
            filter_columns: false,
        },
        Variant::StarRocks => VectorIndexSpec {
            algorithms: vec!["hnsw", "ivfpq"],
            metrics: metric_names(v),
            params: vec![
                spec_param("dim", &[], ""),
                spec_param(param::M, &["hnsw"], "16"),
                spec_param(param::EF_CONSTRUCTION, &["hnsw"], "40"),
                spec_param(param::LISTS, &["ivfpq"], "16"),
                spec_param("nbits", &["ivfpq"], "8"),
                spec_param("m_ivfpq", &["ivfpq"], ""),
                spec_param("is_vector_normed", &[], "false"),
            ],
            filter_columns: false,
        },
        Variant::Manticore => VectorIndexSpec {
            algorithms: vec!["hnsw"],
            metrics: metric_names(v),
            params: vec![
                spec_param("knn_dims", &[], ""),
                spec_param(param::M, &[], "16"),
                spec_param(param::EF_CONSTRUCTION, &[], "200"),
            ],
            filter_columns: false,
        },
        Variant::GreptimeDb => VectorIndexSpec {
            algorithms: Vec::new(),
            metrics: metric_names(v),
            params: vec![
                spec_param(param::M, &[], "16"),
                spec_param(param::EF_CONSTRUCTION, &[], "128"),
                spec_param("ef_search", &[], "64"),
            ],
            filter_columns: false,
        },
        Variant::Databend => VectorIndexSpec {
            algorithms: vec!["hnsw"],
            metrics: metric_names(v),
            params: vec![
                spec_param(param::M, &[], "16"),
                spec_param(param::EF_CONSTRUCTION, &[], "100"),
            ],
            filter_columns: false,
        },
        _ => return None,
    })
}

/// The index's vector settings, or the reason it can't be one: a vector
/// index has exactly one column (the vector) here.
fn vector_of(v: Variant, ix: &IndexDef) -> Result<(&VectorIndex, &str)> {
    let vi = ix
        .vector
        .as_ref()
        .ok_or_else(|| Error::Query(format!("«{}» no es un índice vectorial", ix.name)))?;
    match ix.columns.as_slice() {
        [c] => Ok((vi, c.as_str())),
        _ => Err(Error::Unsupported(format!(
            "{}: un índice vectorial lleva una sola columna, la del vector (índice «{}»)",
            engine(v),
            ix.name
        ))),
    }
}

/// The index's build parameters the engine has for its algorithm, in its
/// names (another engine's tuning, from a conversion, and the parameters
/// of another algorithm are left out).
fn params_text(
    v: Variant,
    vi: &VectorIndex,
    algorithm: Option<&str>,
    skip: &[&str],
) -> Vec<(String, String)> {
    vi.params
        .iter()
        .filter(|(k, _)| !skip.contains(&k.as_str()))
        .filter(|(k, _)| {
            params(v).iter().any(|(s, n, applies)| {
                (s == k || n == k) && algorithm.is_none_or(|a| applies_to(applies, a))
            })
        })
        .map(|(k, val)| (native_param(v, k), val.clone()))
        .collect()
}

/// A statement with the notes said before it, as `--` lines.
fn with_notes(notes: Vec<String>, statement: String) -> String {
    let mut out: Vec<String> = notes
        .into_iter()
        .map(|n| format!("-- {}", n.replace(['\n', '\r'], " ")))
        .collect();
    out.push(statement);
    out.join("\n")
}

/// A vector index as the statement that creates it on the MySQL servers
/// and the engines with their own CREATE (MariaDB, TiDB, OceanBase,
/// SingleStore, Databend). `table` is quoted. An algorithm the engine
/// lacks (another engine's index) becomes its closest one, said in a `--`
/// line before the statement.
pub(crate) fn create_index(
    v: Variant,
    table: &str,
    ix: &IndexDef,
    if_exists: bool,
) -> Result<String> {
    let (vi, col) = vector_of(v, ix)?;
    let name = q(&ix.name);
    let col_q = q(col);
    let metric = vi.metric.as_deref().filter(|m| !m.is_empty());
    let (algorithm, note) = native_algorithm(v, vi);
    let mut notes: Vec<String> = note.into_iter().collect();
    let statement = match v.base() {
        Variant::MariaDb => {
            let guard = if if_exists { "IF NOT EXISTS " } else { "" };
            let mut s = format!("CREATE VECTOR INDEX {guard}{name} ON {table} ({col_q})");
            for (_, val) in params_text(v, vi, algorithm, &[]) {
                s.push_str(&format!(" M={}", number(&val)?));
            }
            if let Some(m) = metric {
                s.push_str(&format!(" DISTANCE={}", native_metric(v, m)?));
            }
            format!("{s};")
        }
        Variant::TiDb => {
            let f = native_metric(v, metric.unwrap_or(metric::COSINE))?;
            notes.push(TIFLASH_NOTE.into());
            format!("CREATE VECTOR INDEX {name} ON {table} (({f}({col_q}))) USING HNSW;")
        }
        Variant::OceanBase => {
            let algorithm = algorithm.unwrap_or("hnsw");
            let lib = if algorithm.starts_with("ivf") {
                "ob"
            } else {
                "vsag"
            };
            let mut with = vec![
                format!(
                    "distance={}",
                    native_metric(v, metric.unwrap_or(metric::L2))?
                ),
                format!("type={algorithm}"),
                format!("lib={lib}"),
            ];
            for (k, val) in params_text(v, vi, Some(algorithm), &[]) {
                with.push(format!("{k}={}", word(&val)?));
            }
            format!(
                "CREATE VECTOR INDEX {name} ON {table} ({col_q}) WITH ({});",
                with.join(", ")
            )
        }
        Variant::SingleStore => {
            // The JSON written in this order: type, metric, parameters.
            let mut o: Vec<(String, serde_json::Value)> = Vec::new();
            if let Some(a) = algorithm {
                o.push(("index_type".into(), a.into()));
            }
            if let Some(m) = metric {
                o.push(("metric_type".into(), native_metric(v, m)?.into()));
            }
            // AUTO and FLAT take no build parameters.
            let tuned = algorithm.is_some_and(|a| a != "AUTO" && a != "FLAT");
            for (k, val) in params_text(v, vi, algorithm, &[])
                .into_iter()
                .filter(|_| tuned)
            {
                let j = val
                    .parse::<i64>()
                    .map(serde_json::Value::from)
                    .unwrap_or_else(|_| val.clone().into());
                o.push((k, j));
            }
            let opts = if o.is_empty() {
                String::new()
            } else {
                let json = o
                    .iter()
                    .map(|(k, j)| format!("{}:{j}", serde_json::Value::from(k.as_str())))
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    " INDEX_OPTIONS '{{{}}}'",
                    json.replace('\\', "\\\\").replace('\'', "''")
                )
            };
            format!("ALTER TABLE {table} ADD VECTOR INDEX {name} ({col_q}){opts};")
        }
        Variant::Databend => {
            let guard = if if_exists { "IF NOT EXISTS " } else { "" };
            let mut s = format!("CREATE VECTOR INDEX {guard}{name} ON {table}({col_q})");
            for (k, val) in params_text(v, vi, algorithm, &[]) {
                s.push_str(&format!(" {k}={}", number(&val)?));
            }
            s.push_str(&format!(
                " distance='{}'",
                databend_distances(vi)?.join(",")
            ));
            format!("{s};")
        }
        Variant::MySql => {
            return Err(Error::Unsupported(format!(
            "MySQL no tiene índices vectoriales (solo HeatWave): el índice «{}» no se puede crear",
            ix.name
        )))
        }
        _ => {
            return Err(Error::Unsupported(format!(
                "{} no tiene índices vectoriales (índice «{}»)",
                engine(v),
                ix.name
            )))
        }
    };
    Ok(with_notes(notes, statement))
}

/// The metric an engine's vector index takes when none is given.
fn default_metric(v: Variant) -> &'static str {
    match v.base() {
        Variant::TiDb | Variant::Databend => metric::COSINE,
        Variant::SingleStore => metric::IP,
        _ => metric::L2,
    }
}

/// What a vector index builds, as one comparable text: the engine's
/// algorithm, metric and build parameters (defaults filled in, another
/// engine's names mapped, what the engine ignores left out).
pub(crate) fn settings_key(v: Variant, vi: &VectorIndex) -> String {
    let (algorithm, _) = native_algorithm(v, vi);
    let m = vi
        .metric
        .as_deref()
        .filter(|m| !m.is_empty())
        .unwrap_or(default_metric(v));
    let m = native_metric(v, m).map_or_else(|_| m.to_ascii_lowercase(), str::to_string);
    let mut p = params_text(v, vi, algorithm, &[]);
    if v.base() == Variant::Databend {
        if let Ok(all) = databend_distances(vi) {
            p.push((DATABEND_DISTANCES.into(), all.join(",")));
        }
    }
    p.sort();
    let p: Vec<String> = p
        .iter()
        .map(|(k, val)| format!("{k}={}", val.trim()))
        .collect();
    format!(
        "{}|{m}|{}",
        algorithm.unwrap_or("").to_ascii_lowercase(),
        p.join(",")
    )
}

/// A vector index as the schema sync compares it: by what it builds (see
/// [`settings_key`]), not by the native options it was read with, which
/// the designer doesn't change when it changes the index's vector settings.
/// The comment stays.
pub(crate) fn for_sync(v: Variant, ix: &mut IndexDef) {
    let Some(vi) = &ix.vector else { return };
    let key = settings_key(v, vi);
    ix.options.retain(|k, _| k.eq_ignore_ascii_case("COMMENT"));
    ix.options.insert(SYNC_KEY.into(), key);
}

/// The option [`for_sync`] compares vector indexes by.
const SYNC_KEY: &str = "vector";

/// TiDB builds its vector indexes in TiFlash: without a replica there the
/// CREATE fails.
const TIFLASH_NOTE: &str = "TiDB guarda los índices vectoriales en TiFlash: la tabla necesita una réplica de TiFlash (ALTER TABLE … SET TIFLASH REPLICA 1).";

/// A vector column's type as an engine of the MySQL family writes it,
/// and a note when it changed: only SingleStore has element types
/// (`vector(3, F16)`) and only TiDB the long form (`vector<float>(3)`); the
/// others store float32 `vector(n)`. `None`: the type stays.
pub(crate) fn family_type(v: Variant, ty: &str) -> Option<(String, Option<String>)> {
    if !matches!(
        v.base(),
        Variant::MySql | Variant::MariaDb | Variant::TiDb | Variant::OceanBase
    ) {
        return None;
    }
    let t = ty.trim();
    let lower = t.to_ascii_lowercase();
    let rest = lower.strip_prefix("vector")?;
    let long = rest.starts_with('<');
    let args: Vec<&str> = rest
        .split_once('(')
        .and_then(|(_, r)| r.split_once(')'))
        .map(|(a, _)| a.split(',').map(str::trim).collect())
        .unwrap_or_default();
    if !(long && v.base() != Variant::TiDb) && args.len() < 2 {
        return None;
    }
    let m = meta(Variant::SingleStore, t).or_else(|| meta(Variant::TiDb, t))?;
    let plain = match m.dims {
        Some(n) => format!("vector({n})"),
        None => "vector".into(),
    };
    let note = (m.element != VectorElement::F32)
        .then(|| format!("{}: «{t}» se guarda como float32, {plain}.", engine(v)));
    Some((plain, note))
}

/// Databend's distances: the index's metric first, then the others it was
/// read with (`distance='cosine,l2'` keeps both).
fn databend_distances(vi: &VectorIndex) -> Result<Vec<&'static str>> {
    let v = Variant::Databend;
    let mut out = vec![native_metric(
        v,
        vi.metric.as_deref().unwrap_or(metric::COSINE),
    )?];
    for m in vi
        .params
        .get(DATABEND_DISTANCES)
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        let n = native_metric(v, m)?;
        if !out.contains(&n) {
            out.push(n);
        }
    }
    Ok(out)
}

/// Where a Databend vector index read with several distances keeps them
/// all (its native option's name): its metric is the first.
const DATABEND_DISTANCES: &str = "distance";

/// A number for an unquoted option, refused when it isn't one (it's
/// written into the statement as is).
fn number(s: &str) -> Result<String> {
    let s = s.trim();
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        Ok(s.to_string())
    } else {
        Err(Error::Query(format!(
            "«{s}» no es un número válido para un parámetro del índice vectorial"
        )))
    }
}

/// A bare word or number for an unquoted option.
fn word(s: &str) -> Result<String> {
    let s = s.trim();
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        Ok(s.to_string())
    } else {
        Err(Error::Query(format!(
            "«{s}» no es un valor válido para un parámetro del índice vectorial"
        )))
    }
}

/// A Doris / StarRocks vector index: its type (`ANN`, `VECTOR`), its
/// properties and a note on its algorithm.
pub(crate) type OlapIndex = (String, Vec<(String, String)>, Option<String>);

/// Doris / StarRocks: the index type and its properties (`USING ANN
/// PROPERTIES(…)`, `USING VECTOR (…)`), native names, in the order the
/// engine prints them, and a note when the algorithm became the engine's
/// closest one.
pub(crate) fn olap_index(v: Variant, ix: &IndexDef) -> Result<OlapIndex> {
    let (vi, _) = vector_of(v, ix)?;
    let mut props = Vec::new();
    let (algorithm, note) = native_algorithm(v, vi);
    let algorithm = algorithm.unwrap_or("hnsw");
    props.push(("index_type".to_string(), algorithm.to_string()));
    let m = vi.metric.as_deref().unwrap_or(metric::L2);
    props.push(("metric_type".to_string(), native_metric(v, m)?.to_string()));
    props.extend(params_text(v, vi, Some(algorithm), &[]));
    if !props.iter().any(|(k, _)| k == "dim") {
        return Err(Error::Unsupported(format!(
            "{}: el índice vectorial «{}» necesita la dimensión de los vectores (parámetro dim)",
            engine(v),
            ix.name
        )));
    }
    if v.base() == Variant::StarRocks && !props.iter().any(|(k, _)| k == "is_vector_normed") {
        props.push(("is_vector_normed".into(), "false".into()));
    }
    Ok((kind(v).to_string(), props, note))
}

/// Manticore: the column's KNN settings (`knn_type='hnsw' knn_dims='3'
/// hnsw_similarity='L2' …`), from its vector index; HNSW whatever
/// algorithm another engine's index had.
pub(crate) fn manticore_knn(ix: &IndexDef) -> Result<String> {
    let v = Variant::Manticore;
    let (vi, _) = vector_of(v, ix)?;
    let dims = vi.params.get("knn_dims").ok_or_else(|| {
        Error::Unsupported(format!(
            "Manticore: el índice KNN «{}» necesita la dimensión de los vectores (knn_dims)",
            ix.name
        ))
    })?;
    let mut s = format!(
        "knn_type='hnsw' knn_dims='{}' hnsw_similarity='{}'",
        number(dims)?,
        native_metric(v, vi.metric.as_deref().unwrap_or(metric::L2))?
    );
    for (k, val) in params_text(v, vi, Some("hnsw"), &["knn_dims"]) {
        s.push_str(&format!(" {k}='{}'", word(&val)?));
    }
    Ok(s)
}

// ------------------------------------------------------------- reading

fn unquote(s: &str) -> String {
    let s = s.trim();
    for q in ['\'', '"', '`'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return s[1..s.len() - 1].replace(&format!("{q}{q}"), &q.to_string());
        }
    }
    s.to_string()
}

/// A leading backtick-quoted identifier and what follows it.
fn ident(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if let Some(r) = s.strip_prefix('`') {
        let mut out = String::new();
        let mut chars = r.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '`' {
                if chars.peek().map(|(_, n)| *n) == Some('`') {
                    chars.next();
                    out.push('`');
                    continue;
                }
                return Some((out, &r[i + 1..]));
            }
            out.push(c);
        }
        return None;
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    (end > 0).then(|| (s[..end].to_string(), &s[end..]))
}

/// The vector indexes of a `SHOW CREATE TABLE`, as `(name, column, vector,
/// native options)`: MariaDB's `VECTOR KEY `v` (`v`) `M`='8'
/// `DISTANCE`='cosine'`, TiDB's `VECTOR INDEX `i`((VEC_COSINE_DISTANCE(`v`)))`,
/// OceanBase's `VECTOR KEY `i` (`v`) WITH (DISTANCE=L2, TYPE=HNSW, LIB=VSAG)`,
/// SingleStore's `VECTOR INDEX `i` (`v`) INDEX_OPTIONS='{…}'`.
pub(crate) fn from_create(v: Variant, create: &str) -> Vec<IndexDef> {
    let mut out = Vec::new();
    for l in create.lines() {
        let l = l.trim().trim_end_matches(',');
        let upper = l.to_ascii_uppercase();
        let Some(rest) = ["VECTOR KEY ", "VECTOR INDEX "]
            .iter()
            .find(|p| upper.starts_with(**p))
            .map(|p| &l[p.len()..])
        else {
            continue;
        };
        let Some((name, rest)) = ident(rest) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(body) = rest
            .starts_with('(')
            .then(|| crate::structure::inside(rest, 0))
            .flatten()
        else {
            continue;
        };
        let after = rest[body.len() + 2..].trim();
        let mut vi = VectorIndex::default();
        let mut options = BTreeMap::new();
        let column;
        if v.base() == Variant::TiDb {
            // ((VEC_COSINE_DISTANCE(`v`))): the function names the metric.
            let inner = body.trim().trim_start_matches('(').trim_end_matches(')');
            let Some((f, arg)) = inner.split_once('(') else {
                continue;
            };
            let Some((c, _)) = ident(arg) else { continue };
            column = c;
            vi.algorithm = Some("hnsw".into());
            vi.metric = Some(standard_metric(v, f));
            options.insert("DISTANCE".into(), f.trim().to_ascii_uppercase());
        } else {
            let Some((c, _)) = ident(body) else { continue };
            column = c;
            let after_u = after.to_ascii_uppercase();
            if let Some(at) = after_u.find("INDEX_OPTIONS") {
                // SingleStore: a JSON object, quoted.
                let json = after[at + "INDEX_OPTIONS".len()..]
                    .trim_start()
                    .trim_start_matches('=')
                    .trim();
                let json = unquote(json.split_once(" COMMENT ").map_or(json, |(j, _)| j));
                options.insert("INDEX_OPTIONS".into(), json.clone());
                // Quotes inside escaped the SQL way ('') or with backslashes.
                let parsed = serde_json::from_str(&json)
                    .or_else(|_| serde_json::from_str(&json.replace("\\'", "'")));
                if let Ok(serde_json::Value::Object(o)) = parsed {
                    for (k, val) in o {
                        let val = match val {
                            serde_json::Value::String(s) => s,
                            other => other.to_string(),
                        };
                        match k.as_str() {
                            "index_type" => vi.algorithm = Some(val.to_ascii_lowercase()),
                            "metric_type" => vi.metric = Some(standard_metric(v, &val)),
                            _ => {
                                vi.params.insert(standard_param(v, &k), val);
                            }
                        }
                    }
                }
            } else if let Some(at) = after_u.find("WITH") {
                // OceanBase: WITH (DISTANCE=L2, TYPE=HNSW, LIB=VSAG, …).
                let w = after[at + 4..].trim_start();
                let kv = if w.starts_with('(') {
                    crate::structure::inside(w, 0).unwrap_or("")
                } else {
                    w
                };
                for part in crate::structure::split_top(kv) {
                    let Some((k, val)) = part.split_once('=') else {
                        continue;
                    };
                    let (k, val) = (unquote(k).to_ascii_lowercase(), unquote(val));
                    options.insert(k.clone(), val.clone());
                    match k.as_str() {
                        "distance" => vi.metric = Some(standard_metric(v, &val)),
                        "type" => vi.algorithm = Some(val.to_ascii_lowercase()),
                        "lib" => {}
                        _ => {
                            vi.params
                                .insert(standard_param(v, &k), val.to_ascii_lowercase());
                        }
                    }
                }
            } else {
                // MariaDB: `M`='8' `DISTANCE`='cosine', space separated.
                let mut rest = after;
                while let Some((k, r)) = ident(rest) {
                    let r = r.trim_start();
                    let Some(r) = r.strip_prefix('=') else { break };
                    let r = r.trim_start();
                    let (val, r) = if let Some(q) = r.strip_prefix('\'') {
                        match q.find('\'') {
                            Some(e) => (q[..e].to_string(), &q[e + 1..]),
                            None => break,
                        }
                    } else {
                        let e = r.find(' ').unwrap_or(r.len());
                        (r[..e].to_string(), &r[e..])
                    };
                    let ku = k.to_ascii_uppercase();
                    options.insert(ku.clone(), val.clone());
                    match ku.as_str() {
                        "DISTANCE" => vi.metric = Some(standard_metric(v, &val)),
                        "M" => {
                            vi.params.insert(param::M.into(), val);
                        }
                        // COMMENT and the like aren't vector settings.
                        _ => {
                            options.remove(&ku);
                        }
                    }
                    rest = r;
                }
            }
        }
        out.push(IndexDef {
            name,
            columns: vec![column],
            kind: Some(kind(v).into()),
            options,
            vector: Some(vi),
            ..Default::default()
        });
    }
    out
}

/// A Doris / StarRocks index read from SHOW INDEX (kind and properties,
/// native names) as a vector index, when it is one: the properties stay
/// in `options` (they're what compare tells apart).
pub(crate) fn from_olap(v: Variant, ix: &mut IndexDef) {
    let is_vector = ix.kind.as_deref().is_some_and(|k| {
        let k = k.trim();
        (v.base() == Variant::Doris && k.eq_ignore_ascii_case("ANN"))
            || (v.base() == Variant::StarRocks && k.eq_ignore_ascii_case("VECTOR"))
    });
    if !is_vector {
        return;
    }
    let mut vi = VectorIndex::default();
    for (k, val) in &ix.options {
        match k.to_ascii_lowercase().as_str() {
            "index_type" => vi.algorithm = Some(val.to_ascii_lowercase()),
            "metric_type" => vi.metric = Some(standard_metric(v, val)),
            "comment" => {}
            _ => {
                vi.params.insert(standard_param(v, k), val.clone());
            }
        }
    }
    ix.kind = Some(kind(v).into());
    ix.vector = Some(vi);
}

/// A Databend index from `system.indexes` as a vector index, when its type
/// is `VECTOR` (`distance='cosine,l2' m='16' ef_construct='100'`): the first
/// distance is its metric, and all of them stay in its `distance` parameter
/// when there are several (written back the same); the options stay as read.
pub(crate) fn from_databend(ix: &mut IndexDef) {
    let v = Variant::Databend;
    if !ix
        .kind
        .as_deref()
        .is_some_and(|k| k.eq_ignore_ascii_case("VECTOR"))
    {
        return;
    }
    let mut vi = VectorIndex {
        algorithm: Some("hnsw".into()),
        ..Default::default()
    };
    for (k, val) in &ix.options {
        match k.to_ascii_lowercase().as_str() {
            "distance" => {
                let all: Vec<String> = val
                    .split(',')
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(|m| standard_metric(v, m))
                    .collect();
                vi.metric = all.first().cloned();
                if all.len() > 1 {
                    vi.params.insert(DATABEND_DISTANCES.into(), all.join(","));
                }
            }
            _ => {
                vi.params.insert(standard_param(v, k), val.clone());
            }
        }
    }
    ix.kind = Some(kind(v).into());
    ix.vector = Some(vi);
}

/// GreptimeDB: a column's `VECTOR INDEX WITH(metric = '…', connectivity =
/// '…', …)`, written in its CREATE TABLE line (ALTER doesn't add one).
pub(crate) fn greptime_column_index(ix: &IndexDef) -> Result<String> {
    let v = Variant::GreptimeDb;
    let (vi, _) = vector_of(v, ix)?;
    let mut with = Vec::new();
    if let Some(m) = vi.metric.as_deref() {
        with.push(format!("metric = '{}'", native_metric(v, m)?));
    }
    for (k, val) in params_text(v, vi, None, &[]) {
        with.push(format!("{k} = '{}'", word(&val)?));
    }
    Ok(if with.is_empty() {
        " VECTOR INDEX".into()
    } else {
        format!(" VECTOR INDEX WITH({})", with.join(", "))
    })
}

/// A GreptimeDB vector index read from its column's `WITH(…)` options.
pub(crate) fn greptime_index(column: &str, options: BTreeMap<String, String>) -> IndexDef {
    let v = Variant::GreptimeDb;
    let mut vi = VectorIndex::default();
    for (k, val) in &options {
        match k.as_str() {
            "metric" => vi.metric = Some(standard_metric(v, val)),
            // usearch's HNSW, the one engine: its defaults aren't settings.
            "engine" => {}
            _ => {
                vi.params.insert(standard_param(v, k), val.clone());
            }
        }
    }
    IndexDef {
        name: format!("VECTOR_INDEX_{column}"),
        columns: vec![column.to_string()],
        kind: Some(kind(v).into()),
        options,
        vector: Some(vi),
        ..Default::default()
    }
}

/// Manticore's KNN settings of each `float_vector` column in its `SHOW
/// CREATE TABLE` (`v float_vector knn_type='hnsw' knn_dims='3'
/// hnsw_similarity='L2'`), as vector indexes named after the column.
pub(crate) fn manticore_indexes(create: &str) -> Vec<IndexDef> {
    let v = Variant::Manticore;
    let mut out = Vec::new();
    let Some(open) = create.find('(') else {
        return out;
    };
    let Some(body) = crate::structure::inside(create, open) else {
        return out;
    };
    for col in crate::structure::split_top(body) {
        let Some((name, rest)) = ident(&col) else {
            continue;
        };
        let rest = rest.trim_start();
        if !rest.to_ascii_lowercase().starts_with("float_vector") {
            continue;
        }
        let settings =
            crate::structure::key_values(&rest["float_vector".len()..].replace("' ", "', "));
        if !settings.keys().any(|k| k.eq_ignore_ascii_case("knn_type")) {
            continue;
        }
        let mut vi = VectorIndex::default();
        let mut options = BTreeMap::new();
        for (k, val) in settings {
            let k = k.to_ascii_lowercase();
            options.insert(k.clone(), val.clone());
            match k.as_str() {
                "knn_type" => vi.algorithm = Some(val.to_ascii_lowercase()),
                "hnsw_similarity" => vi.metric = Some(standard_metric(v, &val)),
                _ => {
                    // The dimension under the standard key too, where a
                    // conversion to another family looks for it (the
                    // column's type, `float_vector`, doesn't say it).
                    if k == "knn_dims" {
                        options.insert(DIMS_OPTION.into(), val.clone());
                    }
                    vi.params.insert(standard_param(v, &k), val);
                }
            }
        }
        out.push(IndexDef {
            name: name.clone(),
            columns: vec![name],
            kind: Some(kind(v).into()),
            options,
            vector: Some(vi),
            ..Default::default()
        });
    }
    out
}

/// The index option that repeats a Manticore KNN index's `knn_dims` under
/// a name schema conversion reads as the vectors' dimension.
const DIMS_OPTION: &str = "dims";

/// `float_vector knn_type=…` as the bare type (the KNN settings are the
/// column's vector index).
pub(crate) fn manticore_base_type(ty: &str) -> &str {
    let t = ty.trim();
    match t.get(..12) {
        Some(head) if head.eq_ignore_ascii_case("float_vector") => head,
        _ => t,
    }
}

// ------------------------------------------------------------- results

/// How long a schema's vector columns are trusted before they're looked
/// up again (another session may have changed the table).
const SEEN_FOR: std::time::Duration = std::time::Duration::from_secs(60);

/// The vector columns of the schemas a session looked up, for the engines
/// whose wire doesn't tell a vector column apart (MariaDB sends a binary
/// string like `VARBINARY`'s, TiDB and SingleStore text, the OLAP engines
/// their arrays as text): (table, column in lower case) → catalog type.
/// And, for the engines whose result columns don't name their table
/// (GreptimeDB, Manticore), every column of the tables a query reads.
#[derive(Debug, Default)]
pub(crate) struct SeenColumns {
    schemas: std::collections::HashMap<String, (std::time::Instant, SchemaColumns)>,
    tables: std::collections::HashMap<(String, String), (std::time::Instant, TableColumns)>,
}

pub(crate) type SchemaColumns = std::collections::HashMap<(String, String), String>;

/// A table's columns (lower case) → their catalog type.
pub(crate) type TableColumns = std::collections::HashMap<String, String>;

/// What a result column is, as far as the session knows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Known {
    /// A vector column, with its catalog type.
    Vector(String),
    NotVector,
    /// Its schema hasn't been looked up (or not lately).
    Unknown,
}

fn table_key(schema: &str, table: &str) -> (String, String) {
    (schema.to_string(), table.to_ascii_lowercase())
}

impl SeenColumns {
    pub(crate) fn fresh(&self, schema: &str) -> bool {
        self.schemas
            .get(schema)
            .is_some_and(|(at, _)| at.elapsed() < SEEN_FOR)
    }

    pub(crate) fn known(&self, schema: &str, table: &str, column: &str) -> Known {
        match self.schemas.get(schema) {
            Some((at, cols)) if at.elapsed() < SEEN_FOR => {
                match cols.get(&(table.to_string(), column.to_ascii_lowercase())) {
                    Some(t) => Known::Vector(t.clone()),
                    None => Known::NotVector,
                }
            }
            _ => Known::Unknown,
        }
    }

    /// A result column the wire places (schema, table, column): by its
    /// schema's lookup, else by its table's (an export of a query over
    /// that table looked the table up, not the schema).
    pub(crate) fn known_at(&self, v: Variant, schema: &str, table: &str, column: &str) -> Known {
        match self.known(schema, table, column) {
            Known::Unknown if self.table_fresh(schema, table) => {
                self.known_in(v, &[(schema.to_string(), table.to_string())], column)
            }
            k => k,
        }
    }

    pub(crate) fn insert(&mut self, schema: &str, cols: SchemaColumns) {
        self.schemas
            .insert(schema.to_string(), (std::time::Instant::now(), cols));
    }

    pub(crate) fn table_fresh(&self, schema: &str, table: &str) -> bool {
        self.tables
            .get(&table_key(schema, table))
            .is_some_and(|(at, _)| at.elapsed() < SEEN_FOR)
    }

    pub(crate) fn insert_table(&mut self, schema: &str, table: &str, cols: TableColumns) {
        self.tables
            .insert(table_key(schema, table), (std::time::Instant::now(), cols));
    }

    /// A result column named `column` of a query over `tables`: a vector
    /// when the tables that have a column of that name all have it as the
    /// same vector type (a join's other table may have one of another type,
    /// which the name alone can't tell from it). Manticore names a join's
    /// columns `table.column`: that table's alone.
    pub(crate) fn known_in(&self, v: Variant, tables: &[(String, String)], column: &str) -> Known {
        if let Some((t, c)) = column.rsplit_once('.') {
            let own: Vec<(String, String)> = tables
                .iter()
                .filter(|(_, table)| table.eq_ignore_ascii_case(t))
                .cloned()
                .collect();
            if !own.is_empty() && !c.is_empty() {
                return self.known_in(v, &own, c);
            }
        }
        let column = column.to_ascii_lowercase();
        let mut found: Option<&String> = None;
        for (schema, table) in tables {
            match self.tables.get(&table_key(schema, table)) {
                Some((at, cols)) if at.elapsed() < SEEN_FOR => match (cols.get(&column), found) {
                    (None, _) => {}
                    (Some(t), None) => found = Some(t),
                    (Some(t), Some(f)) if t.eq_ignore_ascii_case(f) => {}
                    (Some(_), Some(_)) => return Known::NotVector,
                },
                _ => return Known::Unknown,
            }
        }
        match found {
            Some(t) if meta(v, t).is_some() => Known::Vector(t.clone()),
            _ => Known::NotVector,
        }
    }

    /// After a DDL: the tables may have changed.
    pub(crate) fn clear(&mut self) {
        self.schemas.clear();
        self.tables.clear();
    }
}

/// Engines whose result columns are found to be vectors through the
/// catalog: their wire type is a string or a blob (MySQL 9's has a type of
/// its own).
pub(crate) fn looked_up(v: Variant) -> bool {
    v.base() != Variant::MySql
}

/// Engines whose result columns may not say which table they come from
/// (GreptimeDB, Manticore, StarRocks, Databend; Doris depending on the
/// version): the tables a query reads are looked up whole
/// ([`from_tables`]) for the columns the wire doesn't place.
pub(crate) fn by_query_tables(v: Variant) -> bool {
    matches!(
        v.base(),
        Variant::GreptimeDb
            | Variant::Manticore
            | Variant::StarRocks
            | Variant::Doris
            | Variant::Databend
    )
}

/// A MariaDB result column made by an expression that returns a vector
/// (`VEC_FromText('[…]')`, as the column is named when not aliased): its
/// bytes are float32s, however many.
pub(crate) fn expression_vector(v: Variant, name: &str) -> Option<VectorMeta> {
    (v.base() == Variant::MariaDb
        && name
            .trim_start()
            .get(..13)
            .is_some_and(|f| f.eq_ignore_ascii_case("vec_fromtext(")))
    .then(|| VectorMeta::dense(None, VectorElement::F32))
}

/// A token of a statement, for [`from_tables`].
#[derive(Debug, PartialEq)]
enum Token {
    /// A name or keyword (quoted: `quoted`).
    Word {
        text: String,
        quoted: bool,
    },
    Dot,
    Comma,
    /// A parenthesized group, skipped whole (its text, for
    /// [`SelectNames`], which looks inside).
    Group(String),
    Other,
}

/// The statement's tokens outside string literals and comments; `None`
/// when it can't be read (an unclosed quote or parenthesis).
fn tokens(sql: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '-' && chars.get(i + 1) == Some(&'-') || c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if c == '\'' || c == '"' {
            i += 1;
            loop {
                match chars.get(i) {
                    None => return None,
                    Some('\\') => i += 2,
                    Some(&q) if q == c => {
                        if chars.get(i + 1) == Some(&c) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    }
                    Some(_) => i += 1,
                }
            }
            out.push(Token::Other);
        } else if c == '`' {
            let mut text = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    None => return None,
                    Some('`') if chars.get(i + 1) == Some(&'`') => {
                        text.push('`');
                        i += 2;
                    }
                    Some('`') => {
                        i += 1;
                        break;
                    }
                    Some(&x) => {
                        text.push(x);
                        i += 1;
                    }
                }
            }
            out.push(Token::Word { text, quoted: true });
        } else if c == '(' {
            let mut depth = 0usize;
            // Strings inside the group are skipped by the same rules: a
            // nested SELECT is still seen.
            let start = i;
            loop {
                match chars.get(i) {
                    None => return None,
                    Some('(') => depth += 1,
                    Some(')') => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            let inner: String = chars[start + 1..i - 1].iter().collect();
            if tokens(&inner)?
                .iter()
                .any(|t| matches!(t, Token::Word { text, quoted: false } if text.eq_ignore_ascii_case("select")))
            {
                // A subquery: its own words count too.
                out.push(Token::Word {
                    text: "select".into(),
                    quoted: false,
                });
            }
            out.push(Token::Group(inner));
        } else if c.is_alphanumeric() || c == '_' || c == '$' {
            let mut text = String::new();
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                text.push(chars[i]);
                i += 1;
            }
            out.push(Token::Word {
                text,
                quoted: false,
            });
        } else {
            out.push(match c {
                '.' => Token::Dot,
                ',' => Token::Comma,
                _ => Token::Other,
            });
            i += 1;
        }
    }
    Some(out)
}

/// The tables a `SELECT` reads (`[schema.]table`, in order), for the
/// engines whose result columns don't say which table they come from
/// (GreptimeDB, Manticore): its FROM list, joins included. `None` for
/// anything else: subqueries, derived tables, several statements, other
/// statements.
pub(crate) fn from_tables(sql: &str) -> Option<Vec<(Option<String>, String)>> {
    let t = tokens(sql)?;
    let word = |i: usize| match t.get(i) {
        Some(Token::Word {
            text,
            quoted: false,
        }) => Some(text.to_ascii_lowercase()),
        _ => None,
    };
    if word(0).as_deref() != Some("select") {
        return None;
    }
    // One statement, one SELECT.
    let selects = (0..t.len())
        .filter(|&i| word(i).as_deref() == Some("select"))
        .count();
    if selects != 1 || sql.trim().trim_end_matches(';').contains(';') {
        return None;
    }
    let from = (0..t.len()).find(|&i| word(i).as_deref() == Some("from"))?;
    const END: &[&str] = &[
        "where",
        "group",
        "order",
        "limit",
        "having",
        "option",
        "union",
        "window",
        "facet",
        "into",
        "for",
        "lock",
        "procedure",
    ];
    let mut out = Vec::new();
    let mut expect = true;
    let mut i = from + 1;
    while i < t.len() {
        if word(i).is_some_and(|w| END.contains(&w.as_str())) {
            break;
        }
        if expect {
            let name = match &t[i] {
                Token::Word { text, .. } => text.clone(),
                // A derived table or a parenthesized join.
                _ => return None,
            };
            if matches!(t.get(i + 1), Some(Token::Dot)) {
                let Some(Token::Word { text, .. }) = t.get(i + 2) else {
                    return None;
                };
                out.push((Some(name), text.clone()));
                i += 3;
            } else {
                out.push((None, name));
                i += 1;
            }
            expect = false;
            continue;
        }
        match (&t[i], word(i).as_deref()) {
            (Token::Comma, _) | (_, Some("join" | "straight_join")) => expect = true,
            _ => {}
        }
        i += 1;
    }
    (!out.is_empty() && !expect).then_some(out)
}

/// What a statement says about the result columns MariaDB's wire doesn't
/// place (probed on 11.8):
/// - an aliased expression has no table: `VEC_FromText('[…]') AS x` is a
///   vector only by its alias;
/// - a derived table or a CTE MariaDB doesn't merge (`FROM (SELECT v AS w
///   FROM t LIMIT 1) d`) sends its columns with the base table but no
///   schema, named by the alias (`w`); one it merges, with the schema but
///   the derived table's name as the table (`d`).
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct SelectNames {
    /// Names (lower case) given to a `VEC_FromText(…)`.
    vectors: std::collections::HashSet<String>,
    /// Alias → the column it renames (`v AS w`: `w` → `v`), lower case.
    aliases: std::collections::HashMap<String, String>,
    /// Names (lower case) of the derived tables and CTEs.
    derived: std::collections::HashSet<String>,
    /// The tables the statement names, at any depth (`[schema.]table`).
    tables: Vec<(Option<String>, String)>,
}

/// Words that end a select list.
const LIST_END: &[&str] = &[
    "from",
    "into",
    "union",
    "where",
    "group",
    "order",
    "limit",
    "having",
    "window",
    "for",
    "lock",
    "except",
    "intersect",
];

/// Words that may follow an expression or a table without being its alias.
const NOT_ALIAS: &[&str] = &[
    "from",
    "where",
    "group",
    "order",
    "limit",
    "having",
    "union",
    "into",
    "for",
    "window",
    "join",
    "straight_join",
    "inner",
    "left",
    "right",
    "cross",
    "natural",
    "outer",
    "full",
    "on",
    "using",
    "and",
    "or",
    "xor",
    "not",
    "is",
    "in",
    "like",
    "between",
    "regexp",
    "rlike",
    "div",
    "mod",
    "collate",
    "over",
    "then",
    "else",
    "end",
    "when",
    "asc",
    "desc",
    "lock",
    "offset",
    "except",
    "intersect",
    "returning",
    "select",
    "as",
    "with",
    "partition",
    "use",
    "force",
    "ignore",
    "escape",
    "values",
    "set",
    "procedure",
];

/// Select-list modifiers before the first item.
const MODIFIERS: &[&str] = &[
    "all",
    "distinct",
    "distinctrow",
    "high_priority",
    "straight_join",
    "sql_small_result",
    "sql_big_result",
    "sql_buffer_result",
    "sql_cache",
    "sql_no_cache",
    "sql_calc_found_rows",
];

fn bare_word(t: Option<&Token>) -> Option<String> {
    match t {
        Some(Token::Word {
            text,
            quoted: false,
        }) => Some(text.to_ascii_lowercase()),
        _ => None,
    }
}

/// A name that can be an alias: quoted, or a word that isn't a keyword
/// following an expression.
fn alias_word(t: Option<&Token>) -> Option<String> {
    match t {
        Some(Token::Word { text, quoted: true }) => Some(text.to_ascii_lowercase()),
        Some(Token::Word {
            text,
            quoted: false,
        }) if !NOT_ALIAS.contains(&text.to_ascii_lowercase().as_str()) => {
            Some(text.to_ascii_lowercase())
        }
        _ => None,
    }
}

fn is_subquery(inner: &str) -> bool {
    tokens(inner).is_some_and(|t| {
        t.iter()
            .any(|x| bare_word(Some(x)).is_some_and(|w| w == "select"))
    })
}

impl SelectNames {
    pub(crate) fn of(sql: &str) -> Self {
        let mut out = SelectNames::default();
        if let Some(t) = tokens(sql) {
            out.walk(&t, 0);
        }
        out
    }

    fn walk(&mut self, t: &[Token], depth: usize) {
        if depth > 32 {
            return;
        }
        for i in 0..t.len() {
            if let Token::Group(inner) = &t[i] {
                if let Some(sub) = tokens(inner) {
                    self.walk(&sub, depth + 1);
                }
                continue;
            }
            match bare_word(t.get(i)).as_deref() {
                Some("from" | "join" | "straight_join") => self.table_refs(t, i + 1),
                Some("with") => self.ctes(t, i + 1),
                // `tokens` puts a `select` before a subquery's group: the
                // group's own list is read inside it.
                Some("select") if !matches!(t.get(i + 1), Some(Token::Group(g)) if is_subquery(g)) =>
                {
                    let end = (i + 1..t.len())
                        .find(|&k| {
                            bare_word(t.get(k)).is_some_and(|w| LIST_END.contains(&w.as_str()))
                        })
                        .unwrap_or(t.len());
                    for item in t[i + 1..end].split(|x| matches!(x, Token::Comma)) {
                        self.item(item);
                    }
                }
                _ => {}
            }
        }
    }

    /// A FROM / JOIN list from `k`: tables, and derived tables' aliases.
    fn table_refs(&mut self, t: &[Token], mut k: usize) {
        loop {
            let derived = match t.get(k) {
                Some(Token::Word { text, .. }) if alias_word(t.get(k)).is_some() => {
                    if matches!(t.get(k + 1), Some(Token::Dot)) {
                        let Some(Token::Word { text: table, .. }) = t.get(k + 2) else {
                            return;
                        };
                        self.tables.push((Some(text.clone()), table.clone()));
                        k += 3;
                    } else {
                        self.tables.push((None, text.clone()));
                        k += 1;
                    }
                    false
                }
                // `tokens`' `select` before a subquery's group.
                Some(Token::Word { .. }) if matches!(t.get(k + 1), Some(Token::Group(_))) => {
                    k += 2;
                    true
                }
                Some(Token::Group(g)) => {
                    k += 1;
                    is_subquery(g)
                }
                _ => return,
            };
            if bare_word(t.get(k)).as_deref() == Some("as") {
                k += 1;
            }
            if let Some(alias) = alias_word(t.get(k)) {
                if derived {
                    self.derived.insert(alias);
                }
                k += 1;
            }
            if !matches!(t.get(k), Some(Token::Comma)) {
                return;
            }
            k += 1;
        }
    }

    /// `WITH [RECURSIVE] c [(cols)] AS (…), …` from `k`: the CTEs' names.
    fn ctes(&mut self, t: &[Token], mut k: usize) {
        if bare_word(t.get(k)).as_deref() == Some("recursive") {
            k += 1;
        }
        while let Some(name) = alias_word(t.get(k)) {
            self.derived.insert(name);
            k += 1;
            if matches!(t.get(k), Some(Token::Group(_))) {
                k += 1;
            }
            if bare_word(t.get(k)).as_deref() != Some("as") {
                return;
            }
            k += 1;
            // `tokens`' `select`, then the CTE's group.
            if bare_word(t.get(k)).as_deref() == Some("select") {
                k += 1;
            }
            if !matches!(t.get(k), Some(Token::Group(_))) {
                return;
            }
            k += 1;
            if !matches!(t.get(k), Some(Token::Comma)) {
                return;
            }
            k += 1;
        }
    }

    /// One select-list item: `VEC_FromText(…) [AS] x` or `[t.]v [AS] w`.
    fn item(&mut self, mut item: &[Token]) {
        while let Some(w) = bare_word(item.first()) {
            if !MODIFIERS.contains(&w.as_str()) {
                break;
            }
            item = &item[1..];
        }
        let n = item.len();
        let (expr, alias) = if n >= 3 && bare_word(item.get(n - 2)).as_deref() == Some("as") {
            match alias_word(item.last()).or_else(|| match item.last() {
                Some(Token::Word { text, .. }) => Some(text.to_ascii_lowercase()),
                _ => None,
            }) {
                Some(a) => (&item[..n - 2], a),
                None => return,
            }
        } else if n >= 2
            && matches!(item[n - 2], Token::Word { .. } | Token::Group(_))
            && alias_word(item.last()).is_some()
        {
            (&item[..n - 1], alias_word(item.last()).unwrap_or_default())
        } else {
            return;
        };
        match expr {
            [Token::Word {
                text,
                quoted: false,
            }, Token::Group(_)]
                if text.eq_ignore_ascii_case("vec_fromtext") =>
            {
                self.vectors.insert(alias);
            }
            [.., Token::Word { text, .. }]
                if expr.len() % 2 == 1
                    && expr.iter().enumerate().all(|(i, x)| {
                        matches!((i % 2, x), (0, Token::Word { .. }) | (1, Token::Dot))
                    })
                    && expr.len() <= 5 =>
            {
                let column = text.to_ascii_lowercase();
                if column != alias {
                    self.aliases.insert(alias, column);
                }
            }
            _ => {}
        }
    }

    /// A result column with no table named `name` (or `org_name`) holds
    /// vectors made by `VEC_FromText`.
    pub(crate) fn names_vector(&self, name: &str, org_name: &str) -> Option<VectorMeta> {
        [name, org_name]
            .iter()
            .any(|n| !n.is_empty() && self.vectors.contains(&n.to_ascii_lowercase()))
            .then(|| VectorMeta::dense(None, VectorElement::F32))
    }

    /// Where a result column the wire names by a derived table is looked
    /// up: `schema` empty, or `table` a derived table or CTE of the
    /// statement. The statement's tables (those named `table` when some
    /// are; the unqualified in `schema`, else in `current`), and the column
    /// the alias `column` renames. `None` for any other column.
    pub(crate) fn derived_place(
        &self,
        schema: &str,
        table: &str,
        column: &str,
        current: Option<&str>,
    ) -> Option<(Vec<(String, String)>, String)> {
        if table.is_empty()
            || (!schema.is_empty() && !self.derived.contains(&table.to_ascii_lowercase()))
        {
            return None;
        }
        let mut tables: Vec<(String, String)> = Vec::new();
        for (s, t) in &self.tables {
            if self.derived.contains(&t.to_ascii_lowercase()) && s.is_none() {
                continue;
            }
            let s = match s {
                Some(s) => s.clone(),
                None if !schema.is_empty() => schema.to_string(),
                None => match current {
                    Some(c) => c.to_string(),
                    None => continue,
                },
            };
            if !tables
                .iter()
                .any(|(a, b)| *a == s && b.eq_ignore_ascii_case(t))
            {
                tables.push((s, t.clone()));
            }
        }
        let own: Vec<(String, String)> = tables
            .iter()
            .filter(|(_, t)| t.eq_ignore_ascii_case(table))
            .cloned()
            .collect();
        let tables = if own.is_empty() { tables } else { own };
        if tables.is_empty() {
            return None;
        }
        let column = self
            .aliases
            .get(&column.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| column.to_string());
        Some((tables, column))
    }

    /// The statement has derived tables or CTEs.
    pub(crate) fn has_derived(&self) -> bool {
        !self.derived.is_empty()
    }

    /// The tables the statement names (any depth), the unqualified in
    /// `current`; derived tables and CTEs left out.
    pub(crate) fn tables_in(&self, current: Option<&str>) -> Vec<(String, String)> {
        self.tables
            .iter()
            .filter(|(s, t)| s.is_some() || !self.derived.contains(&t.to_ascii_lowercase()))
            .filter_map(|(s, t)| {
                Some((s.clone().or_else(|| current.map(String::from))?, t.clone()))
            })
            .collect()
    }
}

/// The catalog query for every column of some tables of a schema (table,
/// column, type).
pub(crate) fn table_columns_query(schema_literal: &str, table_literals: &[String]) -> String {
    format!(
        "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS \
         WHERE TABLE_SCHEMA = {schema_literal} AND LOWER(TABLE_NAME) IN ({})",
        table_literals.join(", ")
    )
}

/// The catalog query for a schema's vector columns (table, column, type):
/// filtered further with [`meta`].
pub(crate) fn columns_query(schema_literal: &str) -> String {
    format!(
        "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS \
         WHERE TABLE_SCHEMA = {schema_literal} AND (LOWER(COLUMN_TYPE) LIKE 'vector%' \
         OR LOWER(COLUMN_TYPE) LIKE 'array<float>%' OR LOWER(DATA_TYPE) LIKE 'vector%')"
    )
}

/// A statement that may change a table's columns: what the session saw
/// is looked up again.
pub(crate) fn may_change_columns(sql: &str) -> bool {
    sql.split(';').any(|st| {
        st.split_whitespace().next().is_some_and(|w| {
            ["create", "alter", "drop", "rename"]
                .iter()
                .any(|k| w.eq_ignore_ascii_case(k))
        })
    })
}

// --------------------------------------------------------- vector search

/// The metrics a vector search can ask for: those the engine has a
/// distance function for. The column's vector index serves the one it was
/// built with; the others scan. Manticore's is the column's KNN setting.
fn search_metrics(v: Variant) -> &'static [&'static str] {
    match v.base() {
        Variant::MySql | Variant::TiDb => &[metric::COSINE, metric::L2, metric::IP, metric::L1],
        Variant::MariaDb => &[metric::L2, metric::COSINE],
        Variant::OceanBase | Variant::GreptimeDb => &[metric::L2, metric::COSINE, metric::IP],
        Variant::SingleStore => &[metric::IP, metric::L2],
        Variant::Doris => &[metric::L2, metric::IP, metric::COSINE, metric::L1],
        Variant::StarRocks => &[metric::L2, metric::COSINE],
        Variant::Databend => &[metric::COSINE, metric::L2, metric::L1, metric::IP],
        _ => &[],
    }
}

/// The vector search of the engine: every one that stores vectors here
/// (not the managed MySQL 8 services). MySQL Community has no distance
/// function (`DISTANCE()` is HeatWave's), so its search computes the
/// distance in SQL over the vectors' text; Manticore searches with `knn()`,
/// text through the column's embedding model and keywords fused by rank.
pub(crate) fn search_spec(v: Variant) -> Option<dbine_driver::VectorSearchSpec> {
    if !supported(v) {
        return None;
    }
    let manticore = v.base() == Variant::Manticore;
    Some(dbine_driver::VectorSearchSpec {
        server_text: manticore,
        fusions: if manticore {
            vec![dbine_driver::Fusion::Rrf]
        } else {
            Vec::new()
        },
        metrics: search_metrics(v).iter().map(|m| m.to_string()).collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    })
}

/// Where rows without a vector (a NULL distance) are left out.
#[derive(Clone, Copy, PartialEq)]
enum Nulls {
    /// `IS NOT NULL` in the search's WHERE, which doesn't keep the index
    /// from serving it (or no index serves that metric).
    Inside,
    /// Around the search, where a WHERE may keep the engine's vector index
    /// from serving it (with the grid's filters, which already do, inside).
    /// Where NULLs sort before the distances (a scan without the index), a
    /// NULL row takes one of the `k` places.
    Around,
}

/// How an engine scores and orders the rows of one search.
struct Scoring {
    /// The score or distance the result shows.
    score: String,
    /// The ORDER BY the vector index serves, with its direction.
    order: String,
    /// The score is a similarity: higher is closer.
    similarity: bool,
    nulls: Nulls,
    /// The threshold as a range in the search's WHERE, which the index
    /// serves: the expression it bounds, and whether that is the squared
    /// distance. `None`: the threshold goes around the search.
    range: Option<(String, bool)>,
}

/// The search as SQL. `filtered` adds the grid's filters to a
/// `SELECT … FROM t` (the driver's `filtered_browse`).
pub(crate) fn search(
    v: Variant,
    target: &dbine_driver::ObjectRef,
    req: &dbine_driver::VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<dbine_driver::VectorSearchScript> {
    use dbine_driver::sql::qualified_name;
    let spec = search_spec(v)
        .ok_or_else(|| Error::Unsupported("este motor no ofrece búsqueda vectorial".into()))?;
    req.check(&spec)?;
    let table = qualified_name(Quote::Backtick, target.schema(), &target.name);
    // The grid's filters as the condition the driver writes for a browse:
    // what follows this query's own text, never a piece of it (a quoted
    // name can hold a line break), or the search is refused.
    let grid = if req.filters.is_empty() {
        None
    } else {
        let base = format!("SELECT * FROM {table}");
        let browse = filtered(&base)?;
        let cond = browse
            .strip_prefix(&base)
            .and_then(|r| r.strip_prefix("\nWHERE "))
            .map(str::to_string);
        Some(cond.ok_or_else(|| {
            Error::Unsupported("no se pudo agregar el filtro a la búsqueda vectorial".into())
        })?)
    };
    let base = v.base();
    if base == Variant::Manticore {
        // One namespace: the table alone.
        return manticore_search(&q(&target.name), req, grid);
    }
    let values = match &req.query {
        dbine_driver::VectorQuery::Dense { values } => values,
        _ => {
            return Err(Error::Unsupported(format!(
                "{} busca solo con vectores de números",
                engine(v)
            )))
        }
    };
    let m = req.metric.as_deref().unwrap_or(default_metric(v));
    let col = q(&req.column);
    if base == Variant::MySql {
        return Ok(mysql_search(&table, &col, values, m, req, grid));
    }
    if base == Variant::MariaDb {
        let s = mariadb_scoring(&col, values, req)?;
        // MariaDB's index filters the rows it found (a hard cap on them):
        // with the grid's filters the nearest are taken from every row
        // that matches, without the index (the filters' own indexes stay).
        let table = if grid.is_some() {
            format!("{table} USE INDEX FOR ORDER BY ()")
        } else {
            table
        };
        return Ok(scored_search(&table, &col, req, grid, s));
    }
    let s = scoring(base, &col, values, m)?;
    Ok(scored_search(&table, &col, req, grid, s))
}

/// Whether the MariaDB server (its version as the session reports it)
/// has `VEC_DISTANCE`, the distance of the column's index whichever it is
/// (11.8, MDEV-35450); an unreadable version doesn't say so. Vectors are
/// 11.7's (and Enterprise Server 11.4.5-3's, where they were backported):
/// an older server is refused with the release needed.
fn mariadb_generic_distance(version: Option<&str>) -> Result<bool> {
    use dbine_driver::functions::{version_at_least, version_numbers};
    let Some(v) = version.filter(|v| !version_numbers(v).is_empty()) else {
        return Ok(false);
    };
    let enterprise = v.to_ascii_lowercase().contains("enterprise");
    if !(version_at_least(v, "11.7") || enterprise && version_at_least(v, "11.4.5")) {
        return Err(Error::Unsupported(
            "hace falta MariaDB 11.7 o posterior para la búsqueda vectorial".into(),
        ));
    }
    Ok(version_at_least(v, "11.8"))
}

/// MariaDB's distance for a search. Its vector index (one per table, of
/// one metric) serves `ORDER BY <its distance> LIMIT k`: with the index the
/// request names, `VEC_DISTANCE` (11.8+), which measures as the index does
/// even when the describe couldn't read its metric (a default one isn't
/// written in `SHOW CREATE TABLE`), else the function of the index's
/// metric. Another metric asked for, or no index: that metric's function
/// (`VEC_DISTANCE` fails without an index, error 4206).
fn mariadb_scoring(col: &str, values: &[f64], req: &dbine_driver::VectorSearch) -> Result<Scoring> {
    let v = Variant::MariaDb;
    let generic = mariadb_generic_distance(req.server_version.as_deref())?;
    let index = req.index.as_ref();
    let index_metric = index
        .and_then(|i| i.metric.as_deref())
        .map(|m| standard_metric(v, m));
    let asked = req.metric.as_deref();
    let own = index.is_some() && asked.is_none_or(|m| index_metric.as_deref() == Some(m));
    if own && generic {
        let lit = literal(v, values);
        return Ok(Scoring {
            score: format!("VEC_DISTANCE({col}, {lit})"),
            order: format!("VEC_DISTANCE({col}, {lit})"),
            similarity: false,
            nulls: Nulls::Inside,
            range: None,
        });
    }
    let m = asked
        .or(index_metric.as_deref().filter(|_| own))
        .unwrap_or(default_metric(v));
    scoring(v, col, values, m)
}

/// The engine's distance (or similarity) for a metric, as the vector
/// index's documented search writes it.
fn scoring(v: Variant, col: &str, values: &[f64], m: &str) -> Result<Scoring> {
    let lit = literal(v, values);
    let dims = values.len();
    let plain = |f: &str, nulls: Nulls| Scoring {
        score: format!("{f}({col}, {lit})"),
        order: format!("{f}({col}, {lit})"),
        similarity: false,
        nulls,
        range: None,
    };
    let unsupported = || Error::Unsupported(format!("{} no busca con la métrica {m}", engine(v)));
    Ok(match v {
        Variant::MariaDb => match m {
            metric::L2 => plain("VEC_DISTANCE_EUCLIDEAN", Nulls::Inside),
            metric::COSINE => plain("VEC_DISTANCE_COSINE", Nulls::Inside),
            _ => return Err(unsupported()),
        },
        // TiDB's index serves cosine and L2, and only without a WHERE.
        Variant::TiDb => match m {
            metric::COSINE => plain("VEC_COSINE_DISTANCE", Nulls::Around),
            metric::L2 => plain("VEC_L2_DISTANCE", Nulls::Around),
            metric::L1 => plain("VEC_L1_DISTANCE", Nulls::Inside),
            metric::IP => Scoring {
                score: format!("-VEC_NEGATIVE_INNER_PRODUCT({col}, {lit})"),
                order: format!("VEC_NEGATIVE_INNER_PRODUCT({col}, {lit})"),
                similarity: true,
                nulls: Nulls::Inside,
                range: None,
            },
            _ => return Err(unsupported()),
        },
        // APPROXIMATE has the index serve the search (the WHERE filters
        // it); an inner-product index orders by the negative one.
        Variant::OceanBase => {
            let (score, order, similarity) = match m {
                metric::L2 => ("l2_distance", "l2_distance", false),
                metric::COSINE => ("cosine_distance", "cosine_distance", false),
                metric::IP => ("inner_product", "negative_inner_product", true),
                _ => return Err(unsupported()),
            };
            Scoring {
                score: format!("{score}({col}, {lit})"),
                order: format!("{order}({col}, {lit}) APPROXIMATE"),
                similarity,
                nulls: Nulls::Inside,
                range: None,
            }
        }
        Variant::SingleStore => {
            let lit = format!(
                "('{}' :> VECTOR({dims}))",
                vector::text(values.iter().copied())
            );
            match m {
                metric::IP => Scoring {
                    score: format!("DOT_PRODUCT({col}, {lit})"),
                    order: format!("DOT_PRODUCT({col}, {lit}) DESC"),
                    similarity: true,
                    nulls: Nulls::Around,
                    range: None,
                },
                metric::L2 => Scoring {
                    score: format!("EUCLIDEAN_DISTANCE({col}, {lit})"),
                    order: format!("EUCLIDEAN_DISTANCE({col}, {lit})"),
                    similarity: false,
                    nulls: Nulls::Around,
                    range: None,
                },
                _ => return Err(unsupported()),
            }
        }
        // The `_approximate` functions are the ANN index's (ordered by
        // their alias, as Doris documents them); a range in the WHERE is
        // its range search. Cosine and L1 have exact functions only. Every
        // one refuses a NULL vector, and the index (on a NOT NULL column)
        // still serves the search with `IS NOT NULL`.
        Variant::Doris => {
            let (f, similarity) = match m {
                metric::L2 => ("l2_distance_approximate", false),
                metric::IP => ("inner_product_approximate", true),
                metric::COSINE => ("cosine_distance", false),
                metric::L1 => ("l1_distance", false),
                _ => return Err(unsupported()),
            };
            let alias = if similarity { "score DESC" } else { "distance" };
            let score = format!("{f}({col}, {lit})");
            Scoring {
                range: Some((score.clone(), false)),
                score,
                order: alias.into(),
                similarity,
                nulls: Nulls::Inside,
            }
        }
        // StarRocks' index takes the query vector first, and no WHERE but
        // a range on the distance, which it serves (even `IS NOT NULL`
        // turns it off). Its L2 is squared: the result shows the distance
        // itself.
        Variant::StarRocks => match m {
            metric::L2 => {
                let f = format!("approx_l2_distance({lit}, {col})");
                Scoring {
                    score: format!("sqrt({f})"),
                    order: f.clone(),
                    similarity: false,
                    nulls: Nulls::Around,
                    range: Some((f, true)),
                }
            }
            metric::COSINE => {
                let f = format!("approx_cosine_similarity({lit}, {col})");
                Scoring {
                    score: f.clone(),
                    order: format!("{f} DESC"),
                    similarity: true,
                    nulls: Nulls::Around,
                    range: Some((f, false)),
                }
            }
            _ => return Err(unsupported()),
        },
        // Ordered by the alias, as Databend documents its vector index.
        Variant::Databend => {
            let lit = format!("{lit}::VECTOR({dims})");
            let (f, similarity, nulls) = match m {
                metric::COSINE => ("cosine_distance", false, Nulls::Around),
                metric::L2 => ("l2_distance", false, Nulls::Around),
                metric::L1 => ("l1_distance", false, Nulls::Around),
                metric::IP => ("inner_product", true, Nulls::Inside),
                _ => return Err(unsupported()),
            };
            Scoring {
                score: format!("{f}({col}, {lit})"),
                order: (if similarity { "score DESC" } else { "distance" }).into(),
                similarity,
                nulls,
                range: None,
            }
        }
        // GreptimeDB's L2 is squared: the index orders by it, the result
        // shows the distance itself.
        Variant::GreptimeDb => match m {
            metric::L2 => Scoring {
                score: format!("sqrt(vec_l2sq_distance({col}, {lit}))"),
                order: format!("vec_l2sq_distance({col}, {lit})"),
                similarity: false,
                nulls: Nulls::Around,
                range: None,
            },
            metric::COSINE => plain("vec_cos_distance", Nulls::Around),
            metric::IP => Scoring {
                score: format!("vec_dot_product({col}, {lit})"),
                order: format!("vec_dot_product({col}, {lit}) DESC"),
                similarity: true,
                nulls: Nulls::Around,
                range: None,
            },
            _ => return Err(unsupported()),
        },
        _ => return Err(unsupported()),
    })
}

/// `SELECT *, <score> … ORDER BY … LIMIT k`, with the grid's filters and
/// the threshold inside or around it.
fn scored_search(
    table: &str,
    col: &str,
    req: &dbine_driver::VectorSearch,
    grid: Option<String>,
    s: Scoring,
) -> dbine_driver::VectorSearchScript {
    let alias = if s.similarity { "score" } else { "distance" };
    let (dir, cmp) = if s.similarity {
        (" DESC", ">=")
    } else {
        ("", "<=")
    };
    let has_grid = grid.is_some();
    let threshold = req.threshold;
    let range = match (threshold, &s.range) {
        (Some(t), Some((expr, squared))) => {
            let bound = if *squared && t >= 0.0 { t * t } else { t };
            Some(format!("{expr} {cmp} {bound}"))
        }
        _ => None,
    };
    // A range on the distance leaves NULLs out by itself.
    let around = s.nulls == Nulls::Around && !has_grid && range.is_none();
    let mut parts = Vec::new();
    if s.nulls == Nulls::Inside || (s.nulls == Nulls::Around && has_grid) {
        parts.push(format!("{col} IS NOT NULL"));
    }
    let grid_at = parts.len();
    parts.extend(grid);
    parts.extend(range);
    if has_grid && parts.len() > 1 {
        parts[grid_at] = format!("({})", parts[grid_at]);
    }
    let filter = if parts.is_empty() {
        String::new()
    } else {
        format!("\nWHERE {}", parts.join("\n  AND "))
    };
    let inner = format!(
        "SELECT *, {} AS {alias} FROM {table}{filter}\nORDER BY {}\nLIMIT {}",
        s.score, s.order, req.k
    );
    // A distance at most the threshold is never NULL.
    let outer = match threshold.filter(|_| s.range.is_none()) {
        Some(t) => Some(format!("{alias} {cmp} {t}")),
        None => around.then(|| format!("{alias} IS NOT NULL")),
    };
    let text = match outer {
        Some(cond) => {
            format!("SELECT * FROM (\n{inner}\n) AS nearest\nWHERE {cond}\nORDER BY {alias}{dir}")
        }
        None => inner,
    };
    dbine_driver::VectorSearchScript {
        text,
        score_column: alias.into(),
        higher_is_closer: s.similarity,
    }
}

/// MySQL Community: the distance computed over each vector's text
/// (`VECTOR_TO_STRING`, six significant digits) element by element, a
/// full scan. Rows with another dimension (or no vector) are left out.
fn mysql_search(
    table: &str,
    col: &str,
    values: &[f64],
    m: &str,
    req: &dbine_driver::VectorSearch,
    grid: Option<String>,
) -> dbine_driver::VectorSearchScript {
    let elements = |src: &str, alias: &str| {
        format!(
            "JSON_TABLE({src}, '$[*]' COLUMNS (i FOR ORDINALITY, x DOUBLE PATH '$')) AS {alias}"
        )
    };
    let (f, similarity) = match m {
        metric::L2 => ("SQRT(SUM(POW(dbine_v.x - dbine_q.x, 2)))", false),
        metric::L1 => ("SUM(ABS(dbine_v.x - dbine_q.x))", false),
        metric::IP => ("SUM(dbine_v.x * dbine_q.x)", true),
        // Cosine; a zero vector's is NULL.
        _ => (
            "1 - SUM(dbine_v.x * dbine_q.x) / (SQRT(SUM(dbine_v.x * dbine_v.x)) * SQRT(SUM(dbine_q.x * dbine_q.x)))",
            false,
        ),
    };
    let alias = if similarity { "score" } else { "distance" };
    let (dir, cmp) = if similarity {
        (" DESC", ">=")
    } else {
        ("", "<=")
    };
    let query = format!("'{}'", vector::text(values.iter().copied()));
    let mut filter = format!("VECTOR_DIM({col}) = {}", values.len());
    if let Some(g) = grid {
        filter.push_str(&format!("\n  AND ({g})"));
    }
    let keep = match req.threshold {
        Some(t) => format!("{alias} {cmp} {t}"),
        None => format!("{alias} IS NOT NULL"),
    };
    let text = format!(
        "SELECT * FROM (\nSELECT *, (\n  SELECT {f}\n  FROM {}\n  JOIN {} ON dbine_v.i = dbine_q.i\n) AS {alias} FROM {table}\nWHERE {filter}\n) AS scored\nWHERE {keep}\nORDER BY {alias}{dir}\nLIMIT {}",
        elements(&format!("VECTOR_TO_STRING({table}.{col})"), "dbine_v"),
        elements(&query, "dbine_q"),
        req.k
    );
    dbine_driver::VectorSearchScript {
        text,
        score_column: alias.into(),
        higher_is_closer: similarity,
    }
}

/// Characters with a meaning in Manticore's full-text query syntax.
const MANTICORE_OPERATORS: &str = "\\!\"$'()-/<@^|~=";

/// Manticore: `knn()` over the column's HNSW, which fixes the metric, by a
/// vector or by text its embedding model turns into one; with keywords,
/// the full-text MATCH and the KNN fused by rank (`fusion_method='rrf'`).
fn manticore_search(
    table: &str,
    req: &dbine_driver::VectorSearch,
    grid: Option<String>,
) -> Result<dbine_driver::VectorSearchScript> {
    use crate::design::manticore_value;
    use serde_json::Value;
    let query = match &req.query {
        dbine_driver::VectorQuery::Dense { values } => literal(Variant::Manticore, values),
        dbine_driver::VectorQuery::Text { text } => manticore_value(&Value::String(text.clone())),
        dbine_driver::VectorQuery::Sparse { .. } => {
            return Err(Error::Unsupported(
                "este motor no busca con vectores dispersos".into(),
            ))
        }
    };
    let keywords = req.keywords();
    if keywords.is_some() && req.threshold.is_some() {
        return Err(Error::Unsupported(
            "Manticore no aplica un umbral a la búsqueda híbrida".into(),
        ));
    }
    let mut parts = Vec::new();
    if let Some(kw) = keywords {
        // The keywords as words, not as full-text operators.
        let mut words = String::with_capacity(kw.len());
        for ch in kw.chars() {
            if MANTICORE_OPERATORS.contains(ch) {
                words.push('\\');
            }
            words.push(ch);
        }
        parts.push(format!("MATCH({})", manticore_value(&Value::String(words))));
    }
    parts.push(format!("knn({}, {}, {query})", q(&req.column), req.k));
    parts.extend(grid.map(|g| format!("({g})")));
    if let Some(t) = req.threshold {
        parts.push(format!("knn_dist() <= {t}"));
    }
    let (score, alias, order) = if keywords.is_some() {
        ("hybrid_score()", "score", "hybrid_score() DESC")
    } else {
        ("knn_dist()", "distance", "knn_dist() ASC")
    };
    let mut text = format!(
        "SELECT *, {score} AS {alias} FROM {table}\nWHERE {}\nORDER BY {order}\nLIMIT {}",
        parts.join("\n  AND "),
        req.k
    );
    let mut options = Vec::new();
    if keywords.is_some() {
        options.push("fusion_method='rrf'".to_string());
    }
    // Manticore keeps 1,000 matches unless told more.
    if req.k > 1000 {
        options.push(format!("max_matches={}", req.k));
    }
    if !options.is_empty() {
        text.push_str(&format!("\nOPTION {}", options.join(", ")));
    }
    Ok(dbine_driver::VectorSearchScript {
        text,
        score_column: alias.into(),
        higher_is_closer: keywords.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vix(
        name: &str,
        col: &str,
        algorithm: Option<&str>,
        m: Option<&str>,
        p: &[(&str, &str)],
    ) -> IndexDef {
        IndexDef {
            name: name.into(),
            columns: vec![col.into()],
            vector: Some(VectorIndex {
                algorithm: algorithm.map(Into::into),
                metric: m.map(Into::into),
                params: p
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn types_tell_their_dimensions_and_elements() {
        let f32 = VectorElement::F32;
        assert_eq!(
            meta(Variant::MySql, "vector(3)"),
            Some(VectorMeta::dense(Some(3), f32))
        );
        assert_eq!(
            meta(Variant::MariaDb, "VECTOR(1536)"),
            Some(VectorMeta::dense(Some(1536), f32))
        );
        assert_eq!(
            meta(Variant::TiDb, "vector"),
            Some(VectorMeta::dense(None, f32))
        );
        assert_eq!(
            meta(Variant::TiDb, "vector<float>(4)"),
            Some(VectorMeta::dense(Some(4), f32))
        );
        assert_eq!(
            meta(Variant::SingleStore, "vector(8, F16)"),
            Some(VectorMeta::dense(Some(8), VectorElement::F16))
        );
        assert_eq!(
            meta(Variant::SingleStore, "vector(8,I8)"),
            Some(VectorMeta::dense(Some(8), VectorElement::I8))
        );
        assert_eq!(
            meta(Variant::SingleStore, "vector(8, I64)"),
            Some(VectorMeta::dense(Some(8), VectorElement::Other))
        );
        assert_eq!(
            meta(Variant::GreptimeDb, "Vector(3)"),
            Some(VectorMeta::dense(Some(3), f32))
        );
        assert_eq!(
            meta(Variant::Doris, "array<float>"),
            Some(VectorMeta::dense(None, f32))
        );
        assert_eq!(
            meta(Variant::StarRocks, "ARRAY<FLOAT>"),
            Some(VectorMeta::dense(None, f32))
        );
        assert_eq!(meta(Variant::Doris, "array<int>"), None);
        assert_eq!(meta(Variant::MySql, "array<float>"), None);
        assert_eq!(
            meta(Variant::Manticore, "float_vector"),
            Some(VectorMeta::dense(None, f32))
        );
        for not in ["varchar(10)", "vectors", "vectorx(3)", "blob"] {
            assert_eq!(meta(Variant::MySql, not), None, "{not}");
        }
        // Aurora / Cloud SQL go as MySQL.
        assert!(meta(Variant::CloudSqlMySql, "vector(2)").is_some());
    }

    #[test]
    fn cells_decode_binary_and_text_whole() {
        let m = VectorMeta::dense(Some(3), VectorElement::F32);
        let b = vector::to_f32_le(&[1.0, 2.5, -3.0]);
        assert_eq!(cell(&m, &b, true).as_deref(), Some("[1,2.5,-3]"));
        // float32 values written as their shortest float32 text.
        let b = vector::to_f32_le(&[0.1, 1e-7]);
        assert_eq!(cell(&m, &b, true).as_deref(), Some("[0.1,0.0000001]"));
        assert_eq!(cell(&m, &[0; 5], true), None);
        // A big one comes whole (never cut like binary).
        let big: Vec<f64> = (0..1536).map(|i| i as f64 / 8.0).collect();
        let t = cell(&m, &vector::to_f32_le(&big), true).unwrap();
        assert_eq!(vector::parse(&t).unwrap().len(), 1536);
        // Text from the engine, normalised.
        assert_eq!(
            cell(&m, b"[1, 2.50, -3]", false).as_deref(),
            Some("[1,2.5,-3]")
        );
        assert_eq!(cell(&m, b"[0.1,0.2]", false).as_deref(), Some("[0.1,0.2]"));
        assert_eq!(
            cell(&m, b"0.100000,0.200000", false).as_deref(),
            Some("[0.1,0.2]")
        );
        assert_eq!(cell(&m, b"(1,2)", false).as_deref(), Some("[1,2]"));
        assert_eq!(cell(&m, b"[]", false).as_deref(), Some("[]"));
        assert_eq!(cell(&m, b"hello", false), None);
        let h = VectorMeta::dense(Some(2), VectorElement::F16);
        assert_eq!(
            cell(&h, &vector::to_f16_le(&[1.0, -0.5]), true).as_deref(),
            Some("[1,-0.5]")
        );
        let i = VectorMeta::dense(Some(2), VectorElement::I8);
        assert_eq!(
            cell(&i, &vector::to_i8(&[-3.0, 7.0]), true).as_deref(),
            Some("[-3,7]")
        );
    }

    #[test]
    fn literals_per_engine() {
        let v = [1.0, 2.5, -3.0];
        assert_eq!(
            literal(Variant::MySql, &v),
            "STRING_TO_VECTOR('[1,2.5,-3]')"
        );
        assert_eq!(
            literal(Variant::AuroraMySql, &v),
            "STRING_TO_VECTOR('[1,2.5,-3]')"
        );
        assert_eq!(literal(Variant::MariaDb, &v), "VEC_FromText('[1,2.5,-3]')");
        assert_eq!(literal(Variant::TiDb, &v), "'[1,2.5,-3]'");
        assert_eq!(literal(Variant::OceanBase, &v), "'[1,2.5,-3]'");
        assert_eq!(literal(Variant::SingleStore, &v), "'[1,2.5,-3]'");
        assert_eq!(literal(Variant::GreptimeDb, &v), "'[1,2.5,-3]'");
        assert_eq!(literal(Variant::Doris, &v), "[1,2.5,-3]");
        assert_eq!(literal(Variant::StarRocks, &v), "[1,2.5,-3]");
        assert_eq!(literal(Variant::Databend, &v), "[1,2.5,-3]");
        assert_eq!(literal(Variant::Manticore, &v), "(1,2.5,-3)");
        assert_eq!(edit_value(&json!([1, 2.5])), Some(vec![1.0, 2.5]));
        assert_eq!(edit_value(&json!("[1,2]")), None);
        assert_eq!(edit_value(&json!(["a"])), None);
    }

    #[test]
    fn typed_values_follow_their_columns_slot() {
        use dbine_driver::ResultColumn;
        let slot = |v, c: &ResultColumn| slots(v, std::slice::from_ref(c))[0];
        let s = |v, ty: &str| slot(v, &ResultColumn::new("c", ty));
        assert_eq!(s(Variant::MySql, "vector(3)"), Slot::Vector);
        assert_eq!(s(Variant::MySql, "JSON"), Slot::Text);
        // MySQL 9's vectors come as their own wire type: a string or a
        // blob, from the wire or the catalog, isn't one.
        for ty in ["blob", "var_string", "string", "long_blob", "varbinary(8)"] {
            assert_eq!(s(Variant::MySql, ty), Slot::Text, "{ty}");
            assert_eq!(s(Variant::AuroraMySql, ty), Slot::Text, "{ty}");
        }
        assert_eq!(s(Variant::MariaDb, "longtext"), Slot::Text);
        // MariaDB's come as a VAR_STRING: its JSON's BLOB isn't one. A
        // result names that binary VAR_STRING `varbinary` (no size), its
        // JSON's BLOB `longtext`.
        assert_eq!(s(Variant::MariaDb, "var_string"), Slot::Unknown);
        assert_eq!(s(Variant::MariaDb, "varbinary"), Slot::Unknown);
        assert_eq!(s(Variant::MariaDb, "longtext"), Slot::Text);
        assert_eq!(s(Variant::MySql, "varbinary"), Slot::Text);
        for ty in ["blob", "long_blob", "string", "binary(4)", "varbinary(8)"] {
            assert_eq!(s(Variant::MariaDb, ty), Slot::Text, "{ty}");
        }
        assert_eq!(s(Variant::MariaDb, ""), Slot::Unknown);
        // Where the wire's blob may carry a vector, as before.
        assert_eq!(s(Variant::SingleStore, "blob"), Slot::Unknown);
        assert_eq!(s(Variant::TiDb, "vector"), Slot::Vector);
        assert_eq!(s(Variant::TiDb, "varchar(20)"), Slot::Text);
        assert_eq!(s(Variant::Doris, "ARRAY<FLOAT>"), Slot::Vector);
        assert_eq!(s(Variant::Doris, "ARRAY<INT>"), Slot::List);
        assert_eq!(s(Variant::Doris, "VARIANT"), Slot::Text);
        assert_eq!(s(Variant::Databend, "Array(Float32)"), Slot::List);
        assert_eq!(s(Variant::GreptimeDb, "String"), Slot::Text);
        assert_eq!(s(Variant::Manticore, "float_vector"), Slot::Vector);
        assert_eq!(s(Variant::Manticore, "mva64"), Slot::List);
        assert_eq!(s(Variant::Manticore, "json"), Slot::Text);
        assert_eq!(s(Variant::Manticore, "text"), Slot::Text);
        // Over the wire every text column is a `string`; in a DESCRIBE's
        // list (spellings only it uses), a string attribute.
        assert_eq!(s(Variant::Manticore, "string"), Slot::Unknown);
        let wire = [
            ResultColumn::new("id", "longlong"),
            ResultColumn::new("s", "string"),
        ];
        assert_eq!(slots(Variant::Manticore, &wire)[1], Slot::Unknown);
        let described = [
            ResultColumn::new("id", "bigint"),
            ResultColumn::new("s", "string"),
            ResultColumn::new("m", "mva"),
        ];
        assert_eq!(
            slots(Variant::Manticore, &described),
            [Slot::Unknown, Slot::Text, Slot::List]
        );
        // A sparse vector keeps its engine's text.
        let sparse =
            ResultColumn::new("c", "").with_vector(VectorMeta::sparse(Some(3), VectorElement::F32));
        assert_eq!(slot(Variant::MySql, &sparse), Slot::Unknown);

        assert_eq!(
            typed_value(Slot::Vector, &json!("[1, 2.50]")),
            json!([1.0, 2.5])
        );
        assert_eq!(
            typed_value(Slot::Vector, &json!("0.5,0.25")),
            json!([0.5, 0.25])
        );
        assert_eq!(typed_value(Slot::Vector, &json!("hello")), json!("hello"));
        assert_eq!(typed_value(Slot::Text, &json!([1, 2])), json!("[1,2]"));
        assert_eq!(typed_value(Slot::Text, &json!("[1,2]")), json!("[1,2]"));
        assert_eq!(typed_value(Slot::List, &json!([1, 2])), json!([1, 2]));
        assert_eq!(typed_value(Slot::Unknown, &json!("[1]")), json!("[1]"));
    }

    #[test]
    fn mariadb_indexes_round_trip() {
        let v = Variant::MariaDb;
        let ix = vix("iv", "v", None, Some("cosine"), &[("m", "8")]);
        assert_eq!(
            create_index(v, "`t`", &ix, false).unwrap(),
            "CREATE VECTOR INDEX `iv` ON `t` (`v`) M=8 DISTANCE=cosine;"
        );
        assert_eq!(
            create_index(v, "`t`", &vix("iv", "v", None, None, &[]), true).unwrap(),
            "CREATE VECTOR INDEX IF NOT EXISTS `iv` ON `t` (`v`);"
        );
        assert!(create_index(v, "`t`", &vix("iv", "v", None, Some("ip"), &[]), false).is_err());
        assert!(create_index(
            v,
            "`t`",
            &vix("iv", "v", None, None, &[("m", "8; DROP")]),
            false
        )
        .is_err());
        let create = "CREATE TABLE `t` (\n  `id` int(11) NOT NULL,\n  `v` vector(3) NOT NULL,\n  PRIMARY KEY (`id`),\n  VECTOR KEY `iv` (`v`) `M`='8' `DISTANCE`='cosine'\n) ENGINE=InnoDB";
        let read = from_create(v, create);
        assert_eq!(read.len(), 1);
        let r = &read[0];
        assert_eq!(
            (r.name.as_str(), r.columns.as_slice()),
            ("iv", &["v".to_string()][..])
        );
        assert_eq!(r.kind.as_deref(), Some("VECTOR"));
        assert_eq!(r.vector, ix.vector);
        assert_eq!(
            r.options.get("DISTANCE").map(String::as_str),
            Some("cosine")
        );
        let plain = from_create(v, "CREATE TABLE `t` (\n  VECTOR KEY `v` (`v`)\n)");
        assert_eq!(plain[0].vector, Some(VectorIndex::default()));
    }

    #[test]
    fn tidb_indexes_name_their_distance_function() {
        let v = Variant::TiDb;
        assert_eq!(
            create_index(
                v,
                "`t`",
                &vix("iv", "v", Some("hnsw"), Some("l2"), &[]),
                false
            )
            .unwrap(),
            format!("-- {TIFLASH_NOTE}\nCREATE VECTOR INDEX `iv` ON `t` ((VEC_L2_DISTANCE(`v`))) USING HNSW;")
        );
        assert!(
            create_index(v, "`t`", &vix("iv", "v", None, None, &[]), false)
                .unwrap()
                .ends_with(
                    "\nCREATE VECTOR INDEX `iv` ON `t` ((VEC_COSINE_DISTANCE(`v`))) USING HNSW;"
                )
        );
        // Another algorithm: HNSW, said (other_engines_algorithms_become_the_engines_own).
        assert!(
            create_index(v, "`t`", &vix("iv", "v", Some("ivfflat"), None, &[]), false)
                .unwrap()
                .starts_with("-- TiDB no tiene")
        );
        let create = "CREATE TABLE `t` (\n  `id` int NOT NULL,\n  `v` vector(3) DEFAULT NULL,\n  PRIMARY KEY (`id`) /*T![clustered_index] CLUSTERED */,\n  VECTOR INDEX `iv`((VEC_COSINE_DISTANCE(`v`)))\n) ENGINE=InnoDB";
        let r = &from_create(v, create)[0];
        assert_eq!(r.columns, ["v"]);
        let vi = r.vector.as_ref().unwrap();
        assert_eq!(vi.metric.as_deref(), Some("cosine"));
        assert_eq!(vi.algorithm.as_deref(), Some("hnsw"));
    }

    #[test]
    fn oceanbase_indexes_take_type_lib_and_params() {
        let v = Variant::OceanBase;
        let ix = vix(
            "iv",
            "v",
            Some("hnsw"),
            Some("l2"),
            &[("m", "16"), ("ef_construction", "200")],
        );
        assert_eq!(
            create_index(v, "`t`", &ix, false).unwrap(),
            "CREATE VECTOR INDEX `iv` ON `t` (`v`) WITH (distance=L2, type=hnsw, lib=vsag, ef_construction=200, m=16);"
        );
        assert_eq!(
            create_index(v, "`t`", &vix("iv", "v", Some("ivf_flat"), Some("ip"), &[("lists", "64")]), false).unwrap(),
            "CREATE VECTOR INDEX `iv` ON `t` (`v`) WITH (distance=INNER_PRODUCT, type=ivf_flat, lib=ob, nlist=64);"
        );
        let create = "CREATE TABLE `t` (\n  `v` VECTOR(3) DEFAULT NULL,\n  VECTOR KEY `iv` (`v`) WITH (DISTANCE=L2, TYPE=HNSW, LIB=VSAG, M=16, EF_CONSTRUCTION=200) BLOCK_SIZE 16384 LOCAL\n)";
        let r = &from_create(v, create)[0];
        let vi = r.vector.as_ref().unwrap();
        assert_eq!(vi.metric.as_deref(), Some("l2"));
        assert_eq!(vi.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(vi.params.get("m").map(String::as_str), Some("16"));
        assert_eq!(
            vi.params.get("ef_construction").map(String::as_str),
            Some("200")
        );
    }

    #[test]
    fn singlestore_indexes_carry_json_options() {
        let v = Variant::SingleStore;
        let ix = vix(
            "iv",
            "v",
            Some("hnsw_flat"),
            Some("l2"),
            &[("m", "30"), ("ef_construction", "40")],
        );
        assert_eq!(
            create_index(v, "`t`", &ix, false).unwrap(),
            r#"ALTER TABLE `t` ADD VECTOR INDEX `iv` (`v`) INDEX_OPTIONS '{"index_type":"HNSW_FLAT","metric_type":"EUCLIDEAN_DISTANCE","efConstruction":40,"M":30}';"#
        );
        assert_eq!(
            create_index(v, "`t`", &vix("iv", "v", None, None, &[]), false).unwrap(),
            "ALTER TABLE `t` ADD VECTOR INDEX `iv` (`v`);"
        );
        let create = "CREATE TABLE `t` (\n  `v` vector(4, F32) DEFAULT NULL,\n  VECTOR INDEX `iv` (`v`) INDEX_OPTIONS='{\"index_type\":\"HNSW_FLAT\",\"metric_type\":\"EUCLIDEAN_DISTANCE\",\"M\":30}'\n)";
        let r = &from_create(v, create)[0];
        let vi = r.vector.as_ref().unwrap();
        assert_eq!(vi.algorithm.as_deref(), Some("hnsw_flat"));
        assert_eq!(vi.metric.as_deref(), Some("l2"));
        assert_eq!(vi.params.get("m").map(String::as_str), Some("30"));
        // Unquoted or with backslash-escaped quotes, the same settings.
        for create in [
            "CREATE TABLE `t` (\n  VECTOR INDEX `iv` (`v`) INDEX_OPTIONS '{\"index_type\":\"IVF_FLAT\",\"nlist\":64}'\n)",
            "CREATE TABLE `t` (\n  VECTOR INDEX `iv` (`v`) INDEX_OPTIONS='{\"index_type\":\"IVF_FLAT\",\"nlist\":64,\"note\":\"it\\'s\"}'\n)",
        ] {
            let vi = from_create(v, create)[0].vector.clone().unwrap();
            assert_eq!(vi.algorithm.as_deref(), Some("ivf_flat"), "{create}");
            assert_eq!(vi.params.get("lists").map(String::as_str), Some("64"), "{create}");
        }
    }

    #[test]
    fn other_engines_algorithms_become_the_engines_own() {
        // pgvector's and TiDB's hnsw, pgvector's ivfflat: SingleStore's
        // HNSW_FLAT and IVF_FLAT, with their own parameters only.
        let ss = |a: &str, p: &[(&str, &str)]| {
            create_index(
                Variant::SingleStore,
                "`t`",
                &vix("iv", "v", Some(a), Some("ip"), p),
                false,
            )
            .unwrap()
        };
        assert_eq!(
            ss(
                "hnsw",
                &[("m", "16"), ("ef_construction", "64"), ("lists", "100")]
            ),
            r#"ALTER TABLE `t` ADD VECTOR INDEX `iv` (`v`) INDEX_OPTIONS '{"index_type":"HNSW_FLAT","metric_type":"DOT_PRODUCT","efConstruction":64,"M":16}';"#
        );
        assert_eq!(
            ss("ivfflat", &[("m", "16"), ("lists", "100")]),
            r#"ALTER TABLE `t` ADD VECTOR INDEX `iv` (`v`) INDEX_OPTIONS '{"index_type":"IVF_FLAT","metric_type":"DOT_PRODUCT","nlist":100}';"#
        );
        // One it has no counterpart for: AUTO (no parameters), said.
        let d = ss("diskann", &[("m", "16")]);
        assert!(
            d.starts_with(
                "-- SingleStore no tiene índices vectoriales «diskann»: queda AUTO.\nALTER TABLE"
            ),
            "{d}"
        );
        assert!(
            d.ends_with(r#"INDEX_OPTIONS '{"index_type":"AUTO","metric_type":"DOT_PRODUCT"}';"#),
            "{d}"
        );
        // OceanBase's quantized HNSW: SingleStore's HNSW, said.
        assert!(ss("hnsw_sq", &[]).contains(r#""index_type":"HNSW_FLAT""#));
        // No algorithm (MariaDB's index): its M says HNSW.
        assert!(create_index(
            Variant::SingleStore,
            "`t`",
            &vix("iv", "v", None, Some("l2"), &[("m", "8")]),
            false
        )
        .unwrap()
        .contains(r#""index_type":"HNSW_FLAT""#));

        // OceanBase: pgvector's ivfflat is its ivf_flat (lib ob, nlist).
        let ob = |a: &str, p: &[(&str, &str)]| {
            create_index(
                Variant::OceanBase,
                "`t`",
                &vix("iv", "v", Some(a), Some("l2"), p),
                false,
            )
            .unwrap()
        };
        assert_eq!(
            ob("ivfflat", &[("lists", "100"), ("m", "16")]),
            "CREATE VECTOR INDEX `iv` ON `t` (`v`) WITH (distance=L2, type=ivf_flat, lib=ob, nlist=100);"
        );
        assert_eq!(
            ob("HNSW_FLAT", &[("m", "16"), ("lists", "100")]),
            "CREATE VECTOR INDEX `iv` ON `t` (`v`) WITH (distance=L2, type=hnsw, lib=vsag, m=16);"
        );
        assert_eq!(
            ob("IVF_PQFS", &[]),
            "-- OceanBase no tiene índices vectoriales «IVF_PQFS»: queda IVF_PQ.\nCREATE VECTOR INDEX `iv` ON `t` (`v`) WITH (distance=L2, type=ivf_pq, lib=ob);"
        );
        assert!(ob("diskann", &[])
            .starts_with("-- OceanBase no tiene índices vectoriales «diskann»: queda HNSW."));

        // TiDB, MariaDB: HNSW only; another algorithm is said, not refused.
        let t = create_index(
            Variant::TiDb,
            "`t`",
            &vix("iv", "v", Some("ivfflat"), Some("l2"), &[]),
            false,
        )
        .unwrap();
        assert_eq!(t, format!("-- TiDB no tiene índices vectoriales «ivfflat»: queda HNSW.\n-- {TIFLASH_NOTE}\nCREATE VECTOR INDEX `iv` ON `t` ((VEC_L2_DISTANCE(`v`))) USING HNSW;"));
        let m = create_index(
            Variant::MariaDb,
            "`t`",
            &vix("iv", "v", Some("ivfflat"), Some("l2"), &[]),
            false,
        )
        .unwrap();
        assert!(
            m.starts_with("-- MariaDB no tiene índices vectoriales «ivfflat»: queda HNSW.\n"),
            "{m}"
        );
        assert!(!create_index(
            Variant::MariaDb,
            "`t`",
            &vix("iv", "v", Some("hnsw"), None, &[]),
            false
        )
        .unwrap()
        .contains("--"));

        // Doris and StarRocks.
        let (_, p, note) = olap_index(
            Variant::Doris,
            &vix(
                "iv",
                "v",
                Some("ivfflat"),
                Some("l2"),
                &[("dim", "3"), ("lists", "64"), ("m", "16")],
            ),
        )
        .unwrap();
        assert_eq!(note, None);
        assert!(
            p.contains(&("index_type".into(), "ivf".into()))
                && p.contains(&("nlist".into(), "64".into()))
        );
        assert!(!p.iter().any(|(k, _)| k == "max_degree"), "{p:?}");
        let (_, p, note) = olap_index(
            Variant::StarRocks,
            &vix("iv", "v", Some("ivfflat"), Some("l2"), &[("dim", "3")]),
        )
        .unwrap();
        assert!(p.contains(&("index_type".into(), "ivfpq".into())));
        assert_eq!(
            note.as_deref(),
            Some("StarRocks no tiene índices vectoriales «ivfflat»: queda IVFPQ.")
        );
    }

    #[test]
    fn databend_keeps_every_distance_of_an_index() {
        let mut read = IndexDef {
            name: "iv".into(),
            columns: vec!["v".into()],
            kind: Some("VECTOR".into()),
            options: [
                ("distance", "cosine,l2"),
                ("m", "16"),
                ("ef_construct", "100"),
            ]
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
            ..Default::default()
        };
        from_databend(&mut read);
        let vi = read.vector.clone().unwrap();
        assert_eq!(vi.metric.as_deref(), Some("cosine"));
        assert_eq!(
            create_index(Variant::Databend, "`t`", &read, false).unwrap(),
            "CREATE VECTOR INDEX `iv` ON `t`(`v`) ef_construct=100 m=16 distance='cosine,l2';"
        );
        // The designer's metric goes first, the others it had stay.
        read.vector.as_mut().unwrap().metric = Some("l1".into());
        assert!(create_index(Variant::Databend, "`t`", &read, false)
            .unwrap()
            .ends_with("distance='l1,cosine,l2';"));
    }

    #[test]
    fn olap_indexes_need_the_dimension() {
        let ix = vix(
            "iv",
            "v",
            Some("hnsw"),
            Some("l2"),
            &[("dim", "3"), ("m", "32")],
        );
        let (k, p, note) = olap_index(Variant::Doris, &ix).unwrap();
        assert_eq!(note, None);
        assert_eq!(k, "ANN");
        assert_eq!(
            p,
            [
                ("index_type", "hnsw"),
                ("metric_type", "l2_distance"),
                ("dim", "3"),
                ("max_degree", "32")
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        let (k, p, _) = olap_index(
            Variant::StarRocks,
            &vix(
                "iv",
                "v",
                None,
                Some("cosine"),
                &[("dim", "3"), ("m", "16")],
            ),
        )
        .unwrap();
        assert_eq!(k, "VECTOR");
        assert!(p.contains(&("metric_type".into(), "cosine_similarity".into())));
        assert!(p.contains(&("M".into(), "16".into())));
        assert!(p.contains(&("is_vector_normed".into(), "false".into())));
        assert!(olap_index(Variant::Doris, &vix("iv", "v", None, None, &[])).is_err());
        assert!(olap_index(
            Variant::Doris,
            &vix("iv", "v", None, Some("cosine"), &[("dim", "3")])
        )
        .is_err());
        // Read back from SHOW INDEX rows, through the session's parsing:
        // Doris shows the properties in their own column, StarRocks after
        // the index type (the engines' documented output; no live server
        // here to capture one).
        let show = |v: Variant, index_type: &str, properties: Option<&str>| {
            let (kind, options) = crate::structure::olap_show_index(index_type, properties);
            let mut ix = IndexDef {
                name: "iv".into(),
                columns: vec!["v".into()],
                kind,
                options,
                ..Default::default()
            };
            from_olap(v, &mut ix);
            ix
        };
        let read = show(
            Variant::Doris,
            "ANN",
            Some(
                r#"("dim" = "3", "index_type" = "hnsw", "max_degree" = "32", "metric_type" = "l2_distance")"#,
            ),
        );
        assert_eq!(read.kind.as_deref(), Some("ANN"));
        assert_eq!(read.vector, ix.vector);
        let read = show(
            Variant::StarRocks,
            r#"VECTOR("dim" = "3", "index_type" = "hnsw", "is_vector_normed" = "false", "M" = "16", "metric_type" = "cosine_similarity")"#,
            Some(""),
        );
        assert_eq!(read.kind.as_deref(), Some("VECTOR"));
        let vi = read.vector.unwrap();
        assert_eq!(vi.metric.as_deref(), Some("cosine"));
        assert_eq!(vi.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(vi.params.get("m").map(String::as_str), Some("16"));
        assert_eq!(vi.params.get("dim").map(String::as_str), Some("3"));
        // A bloom filter index isn't a vector one.
        assert!(
            show(Variant::StarRocks, r#"NGRAMBF("gram_num" = "4")"#, None)
                .vector
                .is_none()
        );
    }

    #[test]
    fn manticore_knn_lives_in_the_column() {
        let ix = vix(
            "v",
            "v",
            Some("hnsw"),
            Some("cosine"),
            &[("knn_dims", "4"), ("m", "16")],
        );
        assert_eq!(
            manticore_knn(&ix).unwrap(),
            "knn_type='hnsw' knn_dims='4' hnsw_similarity='COSINE' hnsw_m='16'"
        );
        assert!(manticore_knn(&vix("v", "v", None, None, &[])).is_err());
        let create = "CREATE TABLE t (\nv float_vector knn_type='hnsw' knn_dims='4' hnsw_similarity='COSINE' hnsw_m='16',\ntitle text\n)";
        let r = manticore_indexes(create);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].vector, ix.vector);
        // The dimension also under the key a conversion to another family
        // reads (`float_vector` doesn't say it).
        assert_eq!(r[0].options.get("dims").map(String::as_str), Some("4"));
        assert_eq!(r[0].options.get("knn_dims").map(String::as_str), Some("4"));
        assert_eq!(
            manticore_base_type("float_vector knn_type='hnsw'"),
            "float_vector"
        );
        // Free text whose 12th byte is inside a character: no panic.
        assert_eq!(manticore_base_type("vectorñoñoñoñ"), "vectorñoñoñoñ");
        assert_eq!(manticore_base_type("ñ"), "ñ");
    }

    #[test]
    fn mysql_has_no_vector_index_and_says_so() {
        let e = create_index(
            Variant::MySql,
            "`t`",
            &vix("iv", "v", None, None, &[]),
            false,
        )
        .unwrap_err();
        assert!(e.to_string().contains("HeatWave"), "{e}");
        assert!(designer(Variant::MySql).is_none());
        for v in [
            Variant::MariaDb,
            Variant::TiDb,
            Variant::OceanBase,
            Variant::SingleStore,
            Variant::Doris,
            Variant::StarRocks,
            Variant::Manticore,
            Variant::Databend,
        ] {
            let d = designer(v).unwrap();
            assert!(!d.metrics.is_empty(), "{v:?}");
            for m in &d.metrics {
                assert!(native_metric(v, m).is_ok(), "{v:?} {m}");
            }
        }
    }

    #[test]
    fn query_tables_are_found_in_selects() {
        let from = |s: &str| from_tables(s);
        let one = |t: &str| Some(vec![(None, t.to_string())]);
        assert_eq!(from("SELECT * FROM `t` LIMIT 10"), one("t"));
        assert_eq!(from("SELECT *\nFROM `t`\nLIMIT 100"), one("t"));
        assert_eq!(
            from("select id, v from db.items where id = 1;"),
            Some(vec![(Some("db".into()), "items".into())])
        );
        assert_eq!(
            from("SELECT v FROM t ORDER BY knn_dist() LIMIT 3"),
            one("t")
        );
        assert_eq!(from("SELECT a, b FROM t WHERE a IN (1, 2)"), one("t"));
        assert_eq!(from("SELECT 'from x, y' AS s FROM t"), one("t"));
        // Joins and lists: every table, aliases and ON conditions aside.
        let ab = Some(vec![(None, "a".to_string()), (None, "b".to_string())]);
        assert_eq!(from("SELECT * FROM a, b"), ab);
        assert_eq!(from("SELECT * FROM a JOIN b ON a.x = b.x"), ab);
        assert_eq!(
            from("SELECT a.v FROM a AS x LEFT OUTER JOIN `b` y ON (x.id = y.id) WHERE x.id > 1"),
            ab
        );
        assert_eq!(
            from("SELECT * FROM a INNER JOIN b USING (id) ORDER BY 1"),
            ab
        );
        assert_eq!(
            from("SELECT * FROM s.a CROSS JOIN s.b"),
            Some(vec![
                (Some("s".into()), "a".into()),
                (Some("s".into()), "b".into())
            ])
        );
        for none in [
            "SELECT * FROM (SELECT 1) x",
            "INSERT INTO t VALUES (1)",
            "SELECT 1; SELECT * FROM t",
            "SELECT * FROM t WHERE x IN (SELECT y FROM u)",
            "SELECT * FROM a JOIN (b JOIN c ON b.x = c.x) ON a.x = b.x",
            "SELECT 1",
            "SELECT * FROM t WHERE s = 'unclosed",
        ] {
            assert_eq!(from(none), None, "{none}");
        }
    }

    #[test]
    fn a_column_of_a_join_is_a_vector_when_its_tables_agree() {
        let v = Variant::GreptimeDb;
        let mut s = SeenColumns::default();
        let cols = |c: &[(&str, &str)]| -> TableColumns {
            c.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        let a = ("public".to_string(), "a".to_string());
        let b = ("public".to_string(), "b".to_string());
        let both = [a.clone(), b.clone()];
        assert_eq!(s.known_in(v, &both, "v"), Known::Unknown);
        s.insert_table("public", "A", cols(&[("id", "int"), ("v", "vector(3)")]));
        assert_eq!(s.known_in(v, &both, "v"), Known::Unknown);
        s.insert_table("public", "b", cols(&[("id", "int"), ("title", "string")]));
        assert!(s.table_fresh("public", "a") && s.table_fresh("public", "B"));
        assert_eq!(s.known_in(v, &both, "V"), Known::Vector("vector(3)".into()));
        assert_eq!(s.known_in(v, &both, "id"), Known::NotVector);
        assert_eq!(s.known_in(v, &both, "nope"), Known::NotVector);
        // Another table has a column of that name, not a vector: unknown
        // which one came, so not marked.
        s.insert_table("public", "b", cols(&[("v", "binary")]));
        assert_eq!(s.known_in(v, &both, "v"), Known::NotVector);
        // Manticore names a join's columns after their table.
        let m = Variant::Manticore;
        s.insert_table("public", "a", cols(&[("v", "float_vector")]));
        assert_eq!(
            s.known_in(m, &both, "a.v"),
            Known::Vector("float_vector".into())
        );
        assert_eq!(s.known_in(m, &both, "b.v"), Known::NotVector);
        assert_eq!(s.known_in(m, &both, "c.v"), Known::NotVector);
        // A column the wire places, its table looked up (not its schema).
        assert_eq!(
            s.known_at(m, "public", "a", "v"),
            Known::Vector("float_vector".into())
        );
        assert_eq!(s.known_at(m, "public", "zz", "v"), Known::Unknown);
        s.clear();
        assert_eq!(s.known_in(v, &[a], "v"), Known::Unknown);
        // MariaDB's VEC_FromText(…) column.
        assert!(expression_vector(Variant::MariaDb, "VEC_FromText('[1,2]')").is_some());
        assert!(expression_vector(Variant::MariaDb, "vec_fromtext(@x)").is_some());
        assert!(expression_vector(Variant::MariaDb, "VEC_ToText(v)").is_none());
        assert!(expression_vector(Variant::MySql, "VEC_FromText('[1]')").is_none());
        assert!(by_query_tables(Variant::Manticore) && by_query_tables(Variant::GreptimeDb));
        assert!(by_query_tables(Variant::StarRocks) && by_query_tables(Variant::VeloDb));
        assert!(by_query_tables(Variant::Databend));
        assert!(!by_query_tables(Variant::MariaDb));
    }

    /// MariaDB's wire leaves an aliased expression with no table and names
    /// a derived table's columns by their alias (no schema, or the derived
    /// table as the table): the statement says where they come from.
    #[test]
    fn select_names_place_what_mariadbs_wire_doesnt() {
        let db = Some("db");
        let tv = |s: &str| vec![(s.to_string(), "t".to_string())];
        // Aliased expressions, with and without AS.
        let n = SelectNames::of(
            "SELECT VEC_FromText('[1,2]') AS x, vec_fromtext(@a) `Y`, VEC_ToText(v) AS txt, \
             v AS w, t.v z, 'from' AS s FROM vprobe.t",
        );
        assert!(n.names_vector("x", "").is_some());
        assert!(n.names_vector("y", "").is_some());
        assert!(n.names_vector("q", "x").is_some());
        assert!(n.names_vector("txt", "").is_none());
        assert!(n.names_vector("w", "").is_none());
        assert_eq!(n.tables, [(Some("vprobe".into()), "t".into())]);
        // The wire places these (schema and a real table): nothing to do.
        assert_eq!(n.derived_place("vprobe", "t", "w", db), None);
        // No schema: a derived table's; the alias names `v`.
        assert_eq!(
            n.derived_place("", "t", "w", None),
            Some((tv("vprobe"), "v".into()))
        );
        assert_eq!(
            n.derived_place("", "t", "z", None),
            Some((tv("vprobe"), "v".into()))
        );
        // A derived table MariaDB doesn't merge: base table, no schema.
        let n = SelectNames::of("SELECT w, d.id FROM (SELECT t.v AS w, id FROM t LIMIT 1) d");
        assert_eq!(
            n.derived_place("", "t", "w", db),
            Some((tv("db"), "v".into()))
        );
        assert_eq!(
            n.derived_place("", "t", "id", db),
            Some((tv("db"), "id".into()))
        );
        assert_eq!(n.derived_place("", "t", "w", None), None);
        // One it merges: the schema, and the derived table as the table.
        let n = SelectNames::of("SELECT v FROM (SELECT v FROM t) AS d");
        assert_eq!(
            n.derived_place("vprobe", "d", "v", db),
            Some((tv("vprobe"), "v".into()))
        );
        // A CTE: its own name isn't a table.
        let n = SelectNames::of("WITH c AS (SELECT v FROM t LIMIT 1) SELECT v FROM c");
        assert!(n.has_derived());
        assert_eq!(
            n.derived_place("", "t", "v", db),
            Some((tv("db"), "v".into()))
        );
        assert_eq!(n.tables_in(db), tv("db"));
        // A derived table of an aliased expression: no table at all.
        let n = SelectNames::of("SELECT x FROM (SELECT VEC_FromText('[1,2]') AS x LIMIT 1) d");
        assert!(n.names_vector("x", "x").is_some());
        // Joins with a derived table: every named table, the derived one's
        // own when the wire says it.
        let n = SelectNames::of(
            "SELECT a.v, b.w FROM s1.t1 a JOIN (SELECT v AS w FROM t2 GROUP BY v) b ON a.id = b.id",
        );
        assert_eq!(
            n.tables,
            [(Some("s1".into()), "t1".into()), (None, "t2".into())]
        );
        assert_eq!(
            n.derived_place("", "t2", "w", db),
            Some((vec![("db".into(), "t2".into())], "v".into()))
        );
        assert_eq!(
            n.derived_place("db", "b", "w", db).map(|(t, _)| t.len()),
            Some(2)
        );
        // Keywords and modifiers aren't aliases.
        let n =
            SelectNames::of("SELECT DISTINCT v FROM t WHERE v IS NOT NULL ORDER BY v DESC LIMIT 1");
        assert!(n.aliases.is_empty() && n.vectors.is_empty() && !n.has_derived());
        let n = SelectNames::of("SELECT CASE WHEN a THEN b END x, (SELECT 1) AS y FROM t");
        assert!(n.aliases.is_empty() && n.vectors.is_empty());
        // Unreadable text: nothing.
        assert_eq!(SelectNames::of("SELECT 'x"), SelectNames::default());
    }

    #[test]
    fn seen_columns_expire_and_clear() {
        let mut s = SeenColumns::default();
        assert_eq!(s.known("db", "t", "v"), Known::Unknown);
        let mut cols = SchemaColumns::new();
        cols.insert(("t".into(), "v".into()), "vector(3)".into());
        s.insert("db", cols);
        assert!(s.fresh("db"));
        assert_eq!(s.known("db", "t", "V"), Known::Vector("vector(3)".into()));
        assert_eq!(s.known("db", "t", "id"), Known::NotVector);
        assert_eq!(s.known("db", "T", "v"), Known::NotVector);
        s.clear();
        assert_eq!(s.known("db", "t", "v"), Known::Unknown);
        assert!(may_change_columns("ALTER TABLE t ADD v vector(3)"));
        assert!(!may_change_columns("SELECT * FROM t"));
        assert!(!may_change_columns("SELECT created_at, dropped FROM t"));
        assert!(may_change_columns("SELECT 1; drop table t"));
        assert!(
            looked_up(Variant::MariaDb)
                && looked_up(Variant::TiDb)
                && looked_up(Variant::Manticore)
        );
        assert!(!looked_up(Variant::MySql) && !looked_up(Variant::AuroraMySql));
    }

    #[test]
    fn greptime_indexes_go_in_the_column() {
        let ix = vix(
            "iv",
            "v",
            None,
            Some("cosine"),
            &[("m", "16"), ("ef_construction", "128")],
        );
        assert_eq!(
            greptime_column_index(&ix).unwrap(),
            " VECTOR INDEX WITH(metric = 'cosine', expansion_add = '128', connectivity = '16')"
        );
        let opts: BTreeMap<String, String> = [
            ("connectivity", "16"),
            ("engine", "usearch"),
            ("expansion_add", "128"),
            ("metric", "cosine"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let back = greptime_index("v", opts);
        assert_eq!(back.name, "VECTOR_INDEX_v");
        assert_eq!(back.vector, ix.vector);
        assert_eq!(standard_metric(Variant::GreptimeDb, "l2sq"), "l2");
    }

    #[test]
    fn other_engines_tuning_is_left_out() {
        // pgvector's ef_search or Oracle's neighbors mean nothing to MariaDB.
        let ix = vix(
            "iv",
            "v",
            None,
            Some("l2"),
            &[("m", "8"), ("ef_search", "40"), ("neighbors", "32")],
        );
        assert_eq!(
            create_index(Variant::MariaDb, "`t`", &ix, false).unwrap(),
            "CREATE VECTOR INDEX `iv` ON `t` (`v`) M=8 DISTANCE=euclidean;"
        );
    }

    #[test]
    fn databend_indexes() {
        assert_eq!(
            create_index(
                Variant::Databend,
                "`t`",
                &vix(
                    "iv",
                    "v",
                    None,
                    Some("l2"),
                    &[("m", "16"), ("ef_construction", "100")]
                ),
                false
            )
            .unwrap(),
            "CREATE VECTOR INDEX `iv` ON `t`(`v`) ef_construct=100 m=16 distance='l2';"
        );
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp, ObjectRef, VectorQuery, VectorSearch};

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: Some("db".into()),
            name: "items".into(),
        }
    }

    fn req(values: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "v".into(),
            query: VectorQuery::Dense {
                values: values.to_vec(),
            },
            k: 5,
            metric: None,
            threshold: None,
            filters: vec![],
            keywords: None,
            fusion: None,
            alpha: None,
            column_type: None,
            index: None,
            columns: vec![],
            column_types: vec![],
            keywords_column: None,
            server_version: None,
        }
    }

    fn cat_is_null() -> Vec<ColumnFilter> {
        vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }]
    }

    fn where_is_null(base: &str) -> Result<String> {
        Ok(format!("{base}\nWHERE `cat` IS NULL"))
    }

    fn text(v: Variant, r: &VectorSearch) -> String {
        search(v, &target(), r, &where_is_null).unwrap().text
    }

    #[test]
    fn mysql_computes_the_distance_over_the_vectors_text() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        let s = search(Variant::MySql, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, (\n  SELECT SQRT(SUM(POW(dbine_v.x - dbine_q.x, 2)))\n  FROM JSON_TABLE(VECTOR_TO_STRING(`db`.`items`.`v`), '$[*]' COLUMNS (i FOR ORDINALITY, x DOUBLE PATH '$')) AS dbine_v\n  JOIN JSON_TABLE('[1,2.5,-3]', '$[*]' COLUMNS (i FOR ORDINALITY, x DOUBLE PATH '$')) AS dbine_q ON dbine_v.i = dbine_q.i\n) AS distance FROM `db`.`items`\nWHERE VECTOR_DIM(`v`) = 3\n) AS scored\nWHERE distance IS NOT NULL\nORDER BY distance\nLIMIT 5"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        r.metric = Some("ip".into());
        r.filters = cat_is_null();
        r.threshold = Some(0.5);
        let s = search(Variant::MySql, &target(), &r, &where_is_null).unwrap();
        assert!(
            s.text.contains("  SELECT SUM(dbine_v.x * dbine_q.x)\n"),
            "{}",
            s.text
        );
        assert!(
            s.text.ends_with(") AS score FROM `db`.`items`\nWHERE VECTOR_DIM(`v`) = 3\n  AND (`cat` IS NULL)\n) AS scored\nWHERE score >= 0.5\nORDER BY score DESC\nLIMIT 5"),
            "{}",
            s.text
        );
        assert!(s.higher_is_closer);
        r.metric = Some("cosine".into());
        assert!(text(Variant::MySql, &r).contains("  SELECT 1 - SUM(dbine_v.x * dbine_q.x) / (SQRT(SUM(dbine_v.x * dbine_v.x)) * SQRT(SUM(dbine_q.x * dbine_q.x)))\n"));
        r.metric = Some("l1".into());
        assert!(text(Variant::MySql, &r).contains("  SELECT SUM(ABS(dbine_v.x - dbine_q.x))\n"));
    }

    #[test]
    fn managed_mysql_has_no_search() {
        for v in [Variant::AuroraMySql, Variant::CloudSqlMySql] {
            assert!(search_spec(v).is_none());
            assert!(search(v, &target(), &req(&[1.0]), &where_is_null).is_err());
        }
    }

    #[test]
    fn mariadb_orders_by_its_distance_function() {
        let mut r = req(&[1.0, 0.5]);
        assert_eq!(
            text(Variant::MariaDb, &r),
            "SELECT *, VEC_DISTANCE_EUCLIDEAN(`v`, VEC_FromText('[1,0.5]')) AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\nORDER BY VEC_DISTANCE_EUCLIDEAN(`v`, VEC_FromText('[1,0.5]'))\nLIMIT 5"
        );
        r.metric = Some("cosine".into());
        r.filters = cat_is_null();
        r.threshold = Some(0.25);
        assert_eq!(
            text(Variant::MariaDb, &r),
            "SELECT * FROM (\nSELECT *, VEC_DISTANCE_COSINE(`v`, VEC_FromText('[1,0.5]')) AS distance FROM `db`.`items` USE INDEX FOR ORDER BY ()\nWHERE `v` IS NOT NULL\n  AND (`cat` IS NULL)\nORDER BY VEC_DISTANCE_COSINE(`v`, VEC_FromText('[1,0.5]'))\nLIMIT 5\n) AS nearest\nWHERE distance <= 0.25\nORDER BY distance"
        );
        r.metric = Some("ip".into());
        assert!(search(Variant::MariaDb, &target(), &r, &where_is_null).is_err());
    }

    fn with_index(r: &mut VectorSearch, metric: Option<&str>, version: &str) {
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("iv".into()),
            metric: metric.map(Into::into),
            algorithm: None,
        });
        r.server_version = Some(version.into());
    }

    /// With the column's index named, MariaDB 11.8 measures with the
    /// index's own distance (`VEC_DISTANCE`), whose metric the describe
    /// may not know; another metric asked for gets its own function.
    #[test]
    fn mariadb_searches_with_its_indexs_distance() {
        let mut r = req(&[1.0, 0.5]);
        with_index(&mut r, None, "11.8.9-MariaDB-ubu2404");
        let s = search(Variant::MariaDb, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, VEC_DISTANCE(`v`, VEC_FromText('[1,0.5]')) AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\nORDER BY VEC_DISTANCE(`v`, VEC_FromText('[1,0.5]'))\nLIMIT 5"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        // The index's metric asked for: the same.
        with_index(&mut r, Some("cosine"), "12.1.2-MariaDB");
        r.metric = Some("cosine".into());
        assert!(text(Variant::MariaDb, &r).contains("ORDER BY VEC_DISTANCE(`v`"));
        // Another one: its function (the index doesn't serve it).
        r.metric = Some("l2".into());
        assert!(text(Variant::MariaDb, &r).contains("ORDER BY VEC_DISTANCE_EUCLIDEAN(`v`"));
        // An index of unknown metric and a metric asked for: that one's.
        with_index(&mut r, None, "11.8.9-MariaDB");
        r.metric = Some("cosine".into());
        assert!(text(Variant::MariaDb, &r).contains("ORDER BY VEC_DISTANCE_COSINE(`v`"));
        // No index: VEC_DISTANCE would fail.
        let mut r = req(&[1.0]);
        r.server_version = Some("11.8.9-MariaDB".into());
        assert!(text(Variant::MariaDb, &r).contains("ORDER BY VEC_DISTANCE_EUCLIDEAN(`v`"));
    }

    /// 11.7 has no `VEC_DISTANCE`: the index's metric's own function, which
    /// it serves too; an unknown version too.
    #[test]
    fn mariadb_11_7_and_unknown_versions_name_the_indexs_function() {
        let mut r = req(&[1.0]);
        for version in ["11.7.2-MariaDB", "11.4.5-3-MariaDB-enterprise", "MariaDB"] {
            with_index(&mut r, Some("cosine"), version);
            assert!(
                text(Variant::MariaDb, &r).contains("ORDER BY VEC_DISTANCE_COSINE(`v`"),
                "{version}"
            );
            with_index(&mut r, None, version);
            assert!(
                text(Variant::MariaDb, &r).contains("ORDER BY VEC_DISTANCE_EUCLIDEAN(`v`"),
                "{version}"
            );
        }
        r.server_version = None;
        assert!(text(Variant::MariaDb, &r).contains("ORDER BY VEC_DISTANCE_EUCLIDEAN(`v`"));
    }

    /// The grid's filters would filter the rows MariaDB's index found (a
    /// hard cap): the search then takes the nearest of every matching row,
    /// without the index for the order.
    /// The grid's filters go into the search as the driver writes them,
    /// never with a piece of the table's name: a name with a line break
    /// (a quoted identifier can hold one) stays inside its quotes, and the
    /// search is one statement.
    #[test]
    fn a_table_name_stays_in_its_quotes_with_a_filter() {
        let odd = ObjectRef {
            kind: "table".into(),
            schema: Some("db".into()),
            name: "t\n)) AS scored; SELECT 2; -- ".into(),
        };
        let mut r = req(&[1.0, 2.0]);
        r.filters = cat_is_null();
        let mut searched = Vec::new();
        for v in [
            Variant::MySql,
            Variant::MariaDb,
            Variant::TiDb,
            Variant::OceanBase,
            Variant::SingleStore,
            Variant::StarRocks,
            Variant::Doris,
            Variant::Databend,
            Variant::Manticore,
            Variant::GreptimeDb,
        ] {
            let filtered = |q: &str| crate::design::filtered_browse(v, q, &r.filters);
            let Ok(s) = search(v, &odd, &r, &filtered) else {
                continue;
            };
            let units: Vec<_> = dbine_driver::sql::split_script(&s.text, &crate::script_dialect(v))
                .into_iter()
                .filter(|u| u.kind != dbine_driver::StatementKind::ClientCommand)
                .collect();
            assert_eq!(units.len(), 1, "{v:?}: {}", s.text);
            searched.push(v);
        }
        assert!(
            searched.contains(&Variant::MySql) && searched.contains(&Variant::MariaDb),
            "{searched:?}"
        );
        // A browse that doesn't start with the search's own query is
        // refused, not taken apart.
        let elsewhere = |_: &str| Ok("SELECT * FROM `x`\nWHERE `cat` IS NULL".to_string());
        assert!(search(Variant::MySql, &target(), &r, &elsewhere).is_err());
    }

    #[test]
    fn mariadb_filtered_searches_skip_the_index_for_the_order() {
        let mut r = req(&[1.0]);
        with_index(&mut r, Some("l2"), "11.8.9-MariaDB");
        r.filters = cat_is_null();
        assert_eq!(
            text(Variant::MariaDb, &r),
            "SELECT *, VEC_DISTANCE(`v`, VEC_FromText('[1]')) AS distance FROM `db`.`items` USE INDEX FOR ORDER BY ()\nWHERE `v` IS NOT NULL\n  AND (`cat` IS NULL)\nORDER BY VEC_DISTANCE(`v`, VEC_FromText('[1]'))\nLIMIT 5"
        );
        assert_eq!(
            dbine_driver::read_only::first_write(&text(Variant::MariaDb, &r)),
            None
        );
    }

    /// Vectors are MariaDB 11.7's (11.4.5-3 Enterprise's): an older server
    /// is refused with the release needed.
    #[test]
    fn older_mariadb_is_refused_with_the_release_needed() {
        let mut r = req(&[1.0]);
        for old in [
            "10.11.9-MariaDB",
            "11.4.5-MariaDB-log",
            "11.6.2-MariaDB",
            "11.4.4-2-MariaDB-enterprise",
        ] {
            r.server_version = Some(old.into());
            let e = search(Variant::MariaDb, &target(), &r, &where_is_null)
                .unwrap_err()
                .to_string();
            assert!(
                e.contains("hace falta MariaDB 11.7 o posterior"),
                "{old}: {e}"
            );
        }
        for ok in [
            "11.7.1-MariaDB",
            "11.8.9-MariaDB-ubu2404",
            "11.4.5-3-MariaDB-enterprise",
            "12.0.2-MariaDB",
            "",
        ] {
            r.server_version = Some(ok.into());
            search(Variant::MariaDb, &target(), &r, &where_is_null).unwrap();
        }
    }

    #[test]
    fn tidb_keeps_the_index_form_unless_filtered() {
        let mut r = req(&[1.0, 0.5]);
        // No WHERE, so TiFlash's index serves it; rows without a vector
        // are left out around it.
        assert_eq!(
            text(Variant::TiDb, &r),
            "SELECT * FROM (\nSELECT *, VEC_COSINE_DISTANCE(`v`, '[1,0.5]') AS distance FROM `db`.`items`\nORDER BY VEC_COSINE_DISTANCE(`v`, '[1,0.5]')\nLIMIT 5\n) AS nearest\nWHERE distance IS NOT NULL\nORDER BY distance"
        );
        r.metric = Some("l2".into());
        r.filters = cat_is_null();
        assert_eq!(
            text(Variant::TiDb, &r),
            "SELECT *, VEC_L2_DISTANCE(`v`, '[1,0.5]') AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\n  AND (`cat` IS NULL)\nORDER BY VEC_L2_DISTANCE(`v`, '[1,0.5]')\nLIMIT 5"
        );
        r.filters.clear();
        r.metric = Some("ip".into());
        let s = search(Variant::TiDb, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, -VEC_NEGATIVE_INNER_PRODUCT(`v`, '[1,0.5]') AS score FROM `db`.`items`\nWHERE `v` IS NOT NULL\nORDER BY VEC_NEGATIVE_INNER_PRODUCT(`v`, '[1,0.5]')\nLIMIT 5"
        );
        assert!(s.higher_is_closer);
        r.metric = Some("l1".into());
        assert!(text(Variant::TiDb, &r).contains("ORDER BY VEC_L1_DISTANCE(`v`, '[1,0.5]')"));
    }

    #[test]
    fn oceanbase_searches_approximately() {
        let mut r = req(&[1.0, 0.5]);
        assert_eq!(
            text(Variant::OceanBase, &r),
            "SELECT *, l2_distance(`v`, '[1,0.5]') AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\nORDER BY l2_distance(`v`, '[1,0.5]') APPROXIMATE\nLIMIT 5"
        );
        r.metric = Some("ip".into());
        r.threshold = Some(0.5);
        let s = search(Variant::OceanBase, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, inner_product(`v`, '[1,0.5]') AS score FROM `db`.`items`\nWHERE `v` IS NOT NULL\nORDER BY negative_inner_product(`v`, '[1,0.5]') APPROXIMATE\nLIMIT 5\n) AS nearest\nWHERE score >= 0.5\nORDER BY score DESC"
        );
        assert!(s.higher_is_closer);
        r.metric = Some("cosine".into());
        assert!(text(Variant::OceanBase, &r)
            .contains("ORDER BY cosine_distance(`v`, '[1,0.5]') APPROXIMATE"));
    }

    #[test]
    fn singlestore_casts_the_query_vector() {
        let mut r = req(&[1.0, 0.5]);
        let s = search(Variant::SingleStore, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, DOT_PRODUCT(`v`, ('[1,0.5]' :> VECTOR(2))) AS score FROM `db`.`items`\nORDER BY DOT_PRODUCT(`v`, ('[1,0.5]' :> VECTOR(2))) DESC\nLIMIT 5\n) AS nearest\nWHERE score IS NOT NULL\nORDER BY score DESC"
        );
        assert!(s.higher_is_closer);
        r.metric = Some("l2".into());
        assert_eq!(
            text(Variant::SingleStore, &r),
            "SELECT * FROM (\nSELECT *, EUCLIDEAN_DISTANCE(`v`, ('[1,0.5]' :> VECTOR(2))) AS distance FROM `db`.`items`\nORDER BY EUCLIDEAN_DISTANCE(`v`, ('[1,0.5]' :> VECTOR(2)))\nLIMIT 5\n) AS nearest\nWHERE distance IS NOT NULL\nORDER BY distance"
        );
        r.metric = Some("cosine".into());
        assert!(search(Variant::SingleStore, &target(), &r, &where_is_null).is_err());
    }

    #[test]
    fn doris_uses_its_approximate_functions_and_range_search() {
        let mut r = req(&[1.0, 0.5]);
        assert_eq!(
            text(Variant::Doris, &r),
            "SELECT *, l2_distance_approximate(`v`, [1,0.5]) AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\nORDER BY distance\nLIMIT 5"
        );
        r.metric = Some("ip".into());
        r.threshold = Some(0.5);
        let s = search(Variant::Doris, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, inner_product_approximate(`v`, [1,0.5]) AS score FROM `db`.`items`\nWHERE `v` IS NOT NULL\n  AND inner_product_approximate(`v`, [1,0.5]) >= 0.5\nORDER BY score DESC\nLIMIT 5"
        );
        assert!(s.higher_is_closer);
        r.metric = Some("cosine".into());
        r.threshold = None;
        r.filters = cat_is_null();
        assert_eq!(
            text(Variant::Doris, &r),
            "SELECT *, cosine_distance(`v`, [1,0.5]) AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\n  AND (`cat` IS NULL)\nORDER BY distance\nLIMIT 5"
        );
        // VeloDB is Doris.
        assert_eq!(search_spec(Variant::VeloDb), search_spec(Variant::Doris));
        assert_eq!(text(Variant::VeloDb, &r), text(Variant::Doris, &r));
    }

    #[test]
    fn starrocks_puts_the_query_vector_first() {
        let mut r = req(&[1.0, 0.5]);
        assert_eq!(
            text(Variant::StarRocks, &r),
            "SELECT * FROM (\nSELECT *, sqrt(approx_l2_distance([1,0.5], `v`)) AS distance FROM `db`.`items`\nORDER BY approx_l2_distance([1,0.5], `v`)\nLIMIT 5\n) AS nearest\nWHERE distance IS NOT NULL\nORDER BY distance"
        );
        r.metric = Some("cosine".into());
        r.threshold = Some(0.9);
        let s = search(Variant::StarRocks, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, approx_cosine_similarity([1,0.5], `v`) AS score FROM `db`.`items`\nWHERE approx_cosine_similarity([1,0.5], `v`) >= 0.9\nORDER BY approx_cosine_similarity([1,0.5], `v`) DESC\nLIMIT 5"
        );
        assert!(s.higher_is_closer);
        // The L2 range bounds the squared distance the index computes.
        r.metric = Some("l2".into());
        r.threshold = Some(0.5);
        assert_eq!(
            text(Variant::StarRocks, &r),
            "SELECT *, sqrt(approx_l2_distance([1,0.5], `v`)) AS distance FROM `db`.`items`\nWHERE approx_l2_distance([1,0.5], `v`) <= 0.25\nORDER BY approx_l2_distance([1,0.5], `v`)\nLIMIT 5"
        );
        // With the grid's filters (the index is off anyway), NULLs inside.
        r.threshold = None;
        r.filters = cat_is_null();
        assert_eq!(
            text(Variant::StarRocks, &r),
            "SELECT *, sqrt(approx_l2_distance([1,0.5], `v`)) AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\n  AND (`cat` IS NULL)\nORDER BY approx_l2_distance([1,0.5], `v`)\nLIMIT 5"
        );
        r.metric = Some("ip".into());
        assert!(search(Variant::StarRocks, &target(), &r, &where_is_null).is_err());
    }

    #[test]
    fn databend_casts_to_its_vector_type() {
        let mut r = req(&[1.0, 0.5]);
        assert_eq!(
            text(Variant::Databend, &r),
            "SELECT * FROM (\nSELECT *, cosine_distance(`v`, [1,0.5]::VECTOR(2)) AS distance FROM `db`.`items`\nORDER BY distance\nLIMIT 5\n) AS nearest\nWHERE distance IS NOT NULL\nORDER BY distance"
        );
        r.metric = Some("ip".into());
        let s = search(Variant::Databend, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, inner_product(`v`, [1,0.5]::VECTOR(2)) AS score FROM `db`.`items`\nWHERE `v` IS NOT NULL\nORDER BY score DESC\nLIMIT 5"
        );
        for (m, f) in [("l2", "l2_distance"), ("l1", "l1_distance")] {
            r.metric = Some(m.into());
            assert!(
                text(Variant::Databend, &r)
                    .contains(&format!("{f}(`v`, [1,0.5]::VECTOR(2)) AS distance")),
                "{m}"
            );
        }
    }

    #[test]
    fn greptimedb_orders_by_squared_l2_and_shows_the_distance() {
        let mut r = req(&[1.0, 0.5]);
        assert_eq!(
            text(Variant::GreptimeDb, &r),
            "SELECT * FROM (\nSELECT *, sqrt(vec_l2sq_distance(`v`, '[1,0.5]')) AS distance FROM `db`.`items`\nORDER BY vec_l2sq_distance(`v`, '[1,0.5]')\nLIMIT 5\n) AS nearest\nWHERE distance IS NOT NULL\nORDER BY distance"
        );
        r.filters = cat_is_null();
        r.threshold = Some(0.25);
        assert_eq!(
            text(Variant::GreptimeDb, &r),
            "SELECT * FROM (\nSELECT *, sqrt(vec_l2sq_distance(`v`, '[1,0.5]')) AS distance FROM `db`.`items`\nWHERE `v` IS NOT NULL\n  AND (`cat` IS NULL)\nORDER BY vec_l2sq_distance(`v`, '[1,0.5]')\nLIMIT 5\n) AS nearest\nWHERE distance <= 0.25\nORDER BY distance"
        );
        r.filters.clear();
        r.threshold = None;
        r.metric = Some("ip".into());
        let s = search(Variant::GreptimeDb, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, vec_dot_product(`v`, '[1,0.5]') AS score FROM `db`.`items`\nORDER BY vec_dot_product(`v`, '[1,0.5]') DESC\nLIMIT 5\n) AS nearest\nWHERE score IS NOT NULL\nORDER BY score DESC"
        );
    }

    #[test]
    fn manticore_searches_with_knn_text_and_keywords() {
        let mut r = req(&[1.0, 0.5]);
        r.filters = cat_is_null();
        r.threshold = Some(0.25);
        let s = search(Variant::Manticore, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, knn_dist() AS distance FROM `items`\nWHERE knn(`v`, 5, (1,0.5))\n  AND (`cat` IS NULL)\n  AND knn_dist() <= 0.25\nORDER BY knn_dist() ASC\nLIMIT 5"
        );
        assert!(!s.higher_is_closer);
        // The column's KNN settings fix the metric.
        r.metric = Some("l2".into());
        assert!(search(Variant::Manticore, &target(), &r, &where_is_null).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "it's red".into(),
        };
        r.k = 1500;
        assert_eq!(
            text(Variant::Manticore, &r),
            "SELECT *, knn_dist() AS distance FROM `items`\nWHERE knn(`v`, 1500, 'it\\'s red')\nORDER BY knn_dist() ASC\nLIMIT 1500\nOPTION max_matches=1500"
        );
        let mut r = req(&[1.0, 0.5]);
        r.keywords = Some(" red (hat) ".into());
        let s = search(Variant::Manticore, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, hybrid_score() AS score FROM `items`\nWHERE MATCH('red \\\\(hat\\\\)')\n  AND knn(`v`, 5, (1,0.5))\nORDER BY hybrid_score() DESC\nLIMIT 5\nOPTION fusion_method='rrf'"
        );
        assert!(s.higher_is_closer);
        assert_eq!(s.score_column, "score");
        r.threshold = Some(0.5);
        assert!(search(Variant::Manticore, &target(), &r, &where_is_null).is_err());
        r.threshold = None;
        r.fusion = Some(dbine_driver::Fusion::Weighted);
        assert!(search(Variant::Manticore, &target(), &r, &where_is_null).is_err());
    }

    #[test]
    fn only_manticore_takes_text_or_keywords_and_none_takes_sparse() {
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(search(Variant::MariaDb, &target(), &r, &where_is_null).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("shoes".into());
        assert!(search(Variant::TiDb, &target(), &r, &where_is_null).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: None,
        };
        for v in Variant::ALL {
            assert!(search(v, &target(), &r, &where_is_null).is_err(), "{v:?}");
            if let Some(spec) = search_spec(v) {
                assert!(!spec.sparse, "{v:?}");
            }
        }
    }
}
