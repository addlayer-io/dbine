//! Vectors (embeddings) per variant (see `dbine_driver::vector`).
//!
//! - **pgvector** and the engines that load it or a compatible extension
//!   (PostgreSQL and its managed services, TimescaleDB with pgvectorscale,
//!   YugabyteDB, Greenplum 7 and its forks, openGauss' DataVec, EDB,
//!   Fujitsu, KingbaseES): `vector(n)`, `halfvec(n)` and `sparsevec(n)`,
//!   whose text is already a JSON array (`sparsevec` keeps its own
//!   `{1:1.5,3:2}/5`). Indexes `USING hnsw | ivfflat | diskann | scann |
//!   ybhnsw` with an operator class per distance (`vector_cosine_ops`,
//!   `halfvec_l2_ops`, `bit_hamming_ops`; AlloyDB's ScaNN: `cosine`, `l2`,
//!   `dot_product`) and their build parameters as storage parameters.
//!   `bit(n)` (binary quantization) stays PostgreSQL's bit string: only
//!   its index is a vector index (`bit_hamming_ops`, `bit_jaccard_ops`).
//! - **CockroachDB** (25.2+): `VECTOR(n)` and `CREATE VECTOR INDEX` (C-SPANN,
//!   reported as `USING cspann`), whose prefix columns come before the
//!   vector column.
//! - **CrateDB**: `FLOAT_VECTOR(n)`, indexed (HNSW) by being declared; its
//!   values travel as `real[]` (`{"1.0","2.5"}`) and are written as array
//!   literals (`[1.0, 2.5]`), never as text.
//! - **RisingWave**: `vector(n)` as pgvector writes it.
//!
//! A vector index is [`VectorIndex`] in [`IndexDef::vector`]: the access
//! method as the algorithm, the operator class as a standard metric and
//! the storage parameters as its parameters. Its [`VECTOR_OPTION`] option is
//! the index's DDL body, so comparing two indexes (which looks at the
//! options) sees a changed metric or parameter.

use crate::Variant;
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    ColumnDef, IndexDef, ResultColumn, TableSchema, VectorElement, VectorIndex, VectorIndexSpec,
    VectorMeta, VectorParamSpec,
};
use std::collections::BTreeMap;

/// [`IndexDef::options`] key of a vector index: its DDL body (`USING hnsw
/// ("v" vector_cosine_ops) WITH (m=16)`), what compare and sync look at.
pub(crate) const VECTOR_OPTION: &str = "vector";

/// Variants that take pgvector (or a compatible extension) where it is
/// installed.
pub(crate) fn pgvector(v: Variant) -> bool {
    matches!(
        v,
        Variant::Postgres
            | Variant::Timescale
            | Variant::Yugabyte
            | Variant::AlloyDb
            | Variant::CloudSql
            | Variant::Aurora
            | Variant::Edb
            | Variant::Fujitsu
            | Variant::Kingbase
            | Variant::OpenGauss
            | Variant::Greenplum
            | Variant::Cloudberry
            | Variant::Greengage
    )
}

/// Variants whose engine stores vectors and that this driver handles.
pub(crate) fn supported(v: Variant) -> bool {
    pgvector(v)
        || matches!(
            v,
            Variant::Cockroach | Variant::CrateDb | Variant::RisingWave
        )
}

/// A vector type's name (lower case, without its dimension) for this
/// variant: its element and whether it is sparse.
fn kind_of(v: Variant, name: &str) -> Option<(VectorElement, bool)> {
    if !supported(v) {
        return None;
    }
    match name {
        "vector" if v != Variant::CrateDb => Some((VectorElement::F32, false)),
        "halfvec" if pgvector(v) => Some((VectorElement::F16, false)),
        "sparsevec" if pgvector(v) => Some((VectorElement::F32, true)),
        "float_vector" if v == Variant::CrateDb => Some((VectorElement::F32, false)),
        _ => None,
    }
}

/// A declared type (`vector(3)`, `halfvec(1536)`, `sparsevec(5)`,
/// `VECTOR(3)`, `FLOAT_VECTOR(3)`, `public.vector(3)`) as a vector of this
/// variant, `None` for any other type.
pub(crate) fn meta_of_type(v: Variant, data_type: &str) -> Option<VectorMeta> {
    let t = data_type.trim().to_ascii_lowercase();
    let (name, dims) = match t.split_once('(') {
        Some((n, rest)) => (n.trim(), rest.split_once(')').map(|(d, _)| d.trim())),
        None => (t.as_str(), None),
    };
    // A schema-qualified type (`extensions.vector` on Supabase).
    let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
    let (element, sparse) = kind_of(v, name)?;
    let dims = dims.and_then(|d| d.parse::<u32>().ok());
    Some(VectorMeta {
        dims,
        element,
        sparse,
    })
}

/// A sibling's vector type in this variant's spelling, for a table that
/// came from another engine of the family (same dialect, so the type
/// arrives as the source wrote it): CockroachDB's `VECTOR(n)`, CrateDB's
/// `FLOAT_VECTOR(n)`, pgvector's `vector(n)`. `None` when it stays as it is.
pub(crate) fn sibling_type(v: Variant, data_type: &str) -> Option<String> {
    if meta_of_type(v, data_type).is_some() || !supported(v) {
        return None;
    }
    let t = data_type.trim().to_ascii_lowercase();
    let (name, dims) = match t.split_once('(') {
        Some((n, rest)) => (
            n.trim(),
            rest.split_once(')').map(|(d, _)| d.trim().to_string()),
        ),
        None => (t.as_str(), None),
    };
    let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
    if !matches!(name, "vector" | "halfvec" | "float_vector") {
        return None;
    }
    let dims = dims.filter(|d| d.parse::<u32>().is_ok());
    Some(match (v, dims) {
        (Variant::Cockroach, Some(d)) => format!("VECTOR({d})"),
        (Variant::Cockroach, None) => "VECTOR".into(),
        (Variant::CrateDb, Some(d)) => format!("FLOAT_VECTOR({d})"),
        // CrateDB's vectors need their dimension.
        (Variant::CrateDb, None) => return None,
        (_, Some(d)) => format!("vector({d})"),
        (_, None) => "vector".into(),
    })
}

/// `t` with its siblings' vector types in this variant's spelling
/// ([`sibling_type`]).
pub(crate) fn sibling_types(v: Variant, t: &TableSchema) -> std::borrow::Cow<'_, TableSchema> {
    if !t
        .columns
        .iter()
        .any(|c| sibling_type(v, &c.data_type).is_some())
    {
        return std::borrow::Cow::Borrowed(t);
    }
    let mut out = t.clone();
    for c in &mut out.columns {
        if let Some(ty) = sibling_type(v, &c.data_type) {
            c.data_type = ty;
        }
    }
    std::borrow::Cow::Owned(out)
}

/// [`sibling_types`] in place.
pub(crate) fn to_variant(v: Variant, t: &mut TableSchema) {
    let mapped = match sibling_types(v, t) {
        std::borrow::Cow::Owned(o) => Some(o),
        std::borrow::Cow::Borrowed(_) => None,
    };
    if let Some(o) = mapped {
        *t = o;
    }
}

/// A result column whose type the prepared statement described
/// (`typname`, `typmod`): a vector column gets its metadata and its type
/// with the dimension (`vector(3)`), as `format_type` writes it.
pub(crate) fn mark_column(v: Variant, c: &mut ResultColumn, typname: &str, typmod: i32) {
    let Some((element, sparse)) = kind_of(v, &typname.to_ascii_lowercase()) else {
        return;
    };
    let dims = u32::try_from(typmod).ok().filter(|d| *d > 0);
    if let Some(d) = dims {
        c.type_name = format!("{typname}({d})");
    }
    c.vector = Some(VectorMeta {
        dims,
        element,
        sparse,
    });
}

/// CrateDB's text of a `FLOAT_VECTOR` (`{"1.0","2.5"}`, also without
/// quotes) as the canonical JSON array (`[1,2.5]`); `None` if it isn't one.
pub(crate) fn crate_text(s: &str) -> Option<String> {
    let inner = s.trim().strip_prefix('{')?.strip_suffix('}')?.trim();
    if inner.is_empty() {
        return Some("[]".into());
    }
    let nums: Option<Vec<f32>> = inner
        .split(',')
        .map(|n| n.trim().trim_matches('"').parse::<f32>().ok())
        .collect();
    Some(dbine_driver::vector::text(nums?))
}

/// A vector of an edit or a load as this variant's literal: `'[1,2.5]'`
/// (the server casts the string), CrateDB's array `[1,2.5]`. `None` when
/// `value` isn't an array of numbers or the variant has no vectors.
///
/// The array's own JSON text, as it came: the same value may be a `json`
/// or `jsonb` array (or a CrateDB `ARRAY(BIGINT)`), whose integers past
/// 2^53 and whose `1.0` must stay as they are, and every vector type reads
/// that text whole.
pub(crate) fn literal(v: Variant, value: &serde_json::Value) -> Option<String> {
    let serde_json::Value::Array(items) = value else {
        return None;
    };
    if !supported(v) || items.is_empty() || !items.iter().all(serde_json::Value::is_number) {
        return None;
    }
    let text = value.to_string();
    Some(if v == Variant::CrateDb {
        text
    } else {
        format!("'{text}'")
    })
}

/// A dense vector, Oracle's sparse text (`[5,[0,3],[1.5,-2]]`: the
/// dimensions, then the positions from 0 and their values) or Qdrant's
/// sparse vector (`{"indices":[0,3],"values":[1.5,-2]}`, positions from 0
/// too) or Milvus's (`{"0": 1.5, "3": -2}`, the same), as pgvector's `sparsevec` text (`{1:1.5,4:-2}/5`, positions from
/// 1), for a column of `dims` dimensions (`None`: it declares none).
/// Qdrant's and Milvus's carry no dimensions: they take the column's, or the fewest
/// that hold it (1 for an empty one); the others keep their own. `text`
/// already in pgvector's notation, or not a vector, comes back as it is.
pub(crate) fn sparse_text(text: &str, dims: Option<u32>) -> std::borrow::Cow<'_, str> {
    let pairs = |dims: usize, nz: &mut dyn Iterator<Item = (usize, f64)>| {
        let nz: Vec<String> = nz
            .filter(|(_, x)| *x != 0.0)
            .map(|(i, x)| {
                format!(
                    "{}:{}",
                    i + 1,
                    dbine_driver::vector::text([x]).trim_matches(['[', ']'])
                )
            })
            .collect();
        std::borrow::Cow::Owned(format!("{{{}}}/{dims}", nz.join(",")))
    };
    if let Some(values) = dbine_driver::vector::parse(text) {
        return pairs(values.len(), &mut values.iter().copied().enumerate());
    }
    if let Some((dims, nz)) = oracle_sparse(text) {
        return pairs(dims, &mut nz.into_iter());
    }
    match qdrant_sparse(text).or_else(|| milvus_sparse(text)) {
        Some(nz) => {
            let needed = nz.last().map_or(1, |(i, _)| i + 1);
            pairs(dims.map_or(needed, |d| d as usize), &mut nz.into_iter())
        }
        None => std::borrow::Cow::Borrowed(text),
    }
}

/// Qdrant's sparse vector (`{"indices":[0,3],"values":[1.5,-2]}`) as its
/// `(position from 0, value)` pairs, by position; `None` when it isn't one
/// (lists of different lengths, a position that isn't a whole number or
/// comes twice, a value that isn't a finite number).
fn qdrant_sparse(text: &str) -> Option<Vec<(usize, f64)>> {
    use serde_json::Value as V;
    let text = text.trim();
    if !text.starts_with('{') {
        return None;
    }
    let V::Object(o) = serde_json::from_str::<V>(text).ok()? else {
        return None;
    };
    let (V::Array(at), V::Array(values)) = (o.get("indices")?, o.get("values")?) else {
        return None;
    };
    if at.len() != values.len() {
        return None;
    }
    let mut nz = at
        .iter()
        .zip(values)
        .map(|(i, x)| {
            let i = usize::try_from(i.as_u64()?).ok()?;
            Some((i, x.as_f64().filter(|x| x.is_finite())?))
        })
        .collect::<Option<Vec<_>>>()?;
    nz.sort_by_key(|(i, _)| *i);
    if nz.windows(2).any(|w| w[0].0 == w[1].0) {
        return None;
    }
    Some(nz)
}

/// Milvus's sparse vector (`{"0": 1.5, "3": 2}`, positions from 0 as its
/// keys) as its `(position, value)` pairs, by position; `None` when it
/// isn't one (a key that isn't a whole number, a value that isn't a finite
/// number).
fn milvus_sparse(text: &str) -> Option<Vec<(usize, f64)>> {
    use serde_json::Value as V;
    let text = text.trim();
    if !text.starts_with('{') {
        return None;
    }
    let V::Object(o) = serde_json::from_str::<V>(text).ok()? else {
        return None;
    };
    let mut nz = o
        .iter()
        .map(|(k, x)| {
            Some((
                k.trim().parse::<usize>().ok()?,
                x.as_f64().filter(|x| x.is_finite())?,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    nz.sort_by_key(|(i, _)| *i);
    Some(nz)
}

/// Oracle's text of a SPARSE vector (`[5,[0,3],[1.5,-2]]`) as its
/// dimensions and its `(position from 0, value)` pairs; `None` when it
/// isn't one (positions past the dimensions, lists of different lengths,
/// a value that isn't a finite number).
fn oracle_sparse(text: &str) -> Option<(usize, Vec<(usize, f64)>)> {
    use serde_json::Value as V;
    let text = text.trim();
    if !text.starts_with('[') {
        return None;
    }
    let V::Array(parts) = serde_json::from_str::<V>(text).ok()? else {
        return None;
    };
    let [dims, V::Array(positions), V::Array(values)] = parts.as_slice() else {
        return None;
    };
    let dims = usize::try_from(dims.as_u64()?).ok()?;
    if positions.len() != values.len() {
        return None;
    }
    positions
        .iter()
        .zip(values)
        .map(|(i, x)| {
            let i = usize::try_from(i.as_u64()?).ok().filter(|i| *i < dims)?;
            Some((i, x.as_f64().filter(|x| x.is_finite())?))
        })
        .collect::<Option<Vec<_>>>()
        .map(|nz| (dims, nz))
}

/// A binary vector (a JSON array of zeros and ones) as a `bit(n)` string
/// (`1011`); any other text comes back as it is.
pub(crate) fn bit_text(text: &str) -> std::borrow::Cow<'_, str> {
    match dbine_driver::vector::parse(text) {
        Some(values) if !values.is_empty() && values.iter().all(|x| *x == 0.0 || *x == 1.0) => {
            std::borrow::Cow::Owned(
                values
                    .iter()
                    .map(|x| if *x == 1.0 { '1' } else { '0' })
                    .collect(),
            )
        }
        _ => std::borrow::Cow::Borrowed(text),
    }
}

// ------------------------------------------------------------ typed scripts

/// What a column of a known type takes, for the values whose literal
/// depends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// pgvector's `sparsevec`: `{i:v}/n`, from a dense vector too.
    Sparse,
    /// A bit string (`bit(n)`, pgvector's binary vectors): `1011`, from a
    /// vector of zeros and ones too.
    Bits,
    /// CrateDB's `FLOAT_VECTOR` or array: an array literal, never text
    /// (CrateDB doesn't cast text to either).
    CrateArray,
    /// CrateDB text: a JSON array is its text, quoted.
    CrateText,
    /// A PostgreSQL array (`real[]`, `_float4`): `'{1,2.5}'`.
    PgArray,
    /// The value's own literal (a vector type, `json`, a number…).
    AsIs,
}

/// How a value goes into `col` on this variant, by its type (`type_name`
/// as a result or a describe spells it: `sparsevec(5)`, `bit(4)`, `bit`,
/// `_float4`, `real[]`, `FLOAT_VECTOR(3)`), else by its vector mark.
fn slot(v: Variant, col: &ResultColumn) -> Slot {
    let t = col.type_name.trim().to_ascii_lowercase();
    let base = t.split('(').next().unwrap_or("").trim();
    let base = base.rsplit('.').next().unwrap_or(base).trim_matches('"');
    let array = t.ends_with("[]") || (base.starts_with('_') && base.len() > 1);
    if v == Variant::CrateDb {
        return match base {
            "float_vector" | "array" => Slot::CrateArray,
            _ if array || base.ends_with("_array") => Slot::CrateArray,
            "text" | "varchar" | "character varying" | "string" | "char" | "character" => {
                Slot::CrateText
            }
            // A vector typed by another engine (a result or a describe
            // there): CrateDB's is a FLOAT_VECTOR.
            _ if col.vector.is_some() => Slot::CrateArray,
            _ => Slot::AsIs,
        };
    }
    if let Some(meta) = meta_of_type(v, &t) {
        return if meta.sparse {
            Slot::Sparse
        } else {
            Slot::AsIs
        };
    }
    match base {
        // H2's BIT is a boolean.
        "bit" | "bit varying" | "varbit" if v != Variant::H2 => Slot::Bits,
        _ if array && !matches!(v, Variant::Redshift | Variant::H2 | Variant::Denodo) => {
            Slot::PgArray
        }
        _ => Slot::AsIs,
    }
}

/// A JSON array as a PostgreSQL array literal's text (`{1,2.5,NULL}`,
/// `{"a","b \"c\""}`, `{{1,2},{3,4}}`), each number as it came.
pub(crate) fn pg_array_text(items: &[serde_json::Value]) -> String {
    use serde_json::Value as V;
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let parts: Vec<String> = items
        .iter()
        .map(|x| match x {
            V::Null => "NULL".to_string(),
            V::Bool(b) => b.to_string(),
            V::Number(n) => n.to_string(),
            V::String(s) => quoted(s),
            V::Array(inner) => pg_array_text(inner),
            V::Object(_) => quoted(&x.to_string()),
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

/// A string holding a JSON array (`"[1,2.5]"`, a vector sent as text) as
/// that array, its numbers as written.
pub(crate) fn json_array(s: &str) -> Option<Vec<serde_json::Value>> {
    let s = s.trim();
    if !s.starts_with('[') {
        return None;
    }
    match serde_json::from_str(s).ok()? {
        serde_json::Value::Array(items) => Some(items),
        _ => None,
    }
}

/// `value` as `col` takes it on this variant, when that differs from its
/// own literal: a dense vector (or Oracle's or Qdrant's sparse vector) into
/// a `sparsevec` column as `{i:v}/n`, a vector of zeros and ones into a
/// `bit(n)` column as `1011`, a vector (or any JSON array) sent as text
/// into a CrateDB `FLOAT_VECTOR` or array as the array, a JSON array into a
/// PostgreSQL array as `{…}`, and a JSON array into CrateDB text as its
/// text. `None`: as it is.
pub(crate) fn typed_value(
    v: Variant,
    col: &ResultColumn,
    value: &serde_json::Value,
) -> Option<serde_json::Value> {
    use serde_json::Value as V;
    let text = |value: &V| match value {
        V::Array(_) | V::Object(_) => Some(value.to_string()),
        V::String(s) => Some(s.clone()),
        _ => None,
    };
    match slot(v, col) {
        Slot::Sparse => {
            let t = text(value)?;
            let dims = col
                .vector
                .as_ref()
                .and_then(|m| m.dims)
                .or_else(|| meta_of_type(v, &col.type_name).and_then(|m| m.dims));
            match sparse_text(&t, dims) {
                std::borrow::Cow::Owned(sparse) => Some(V::String(sparse)),
                std::borrow::Cow::Borrowed(_) => None,
            }
        }
        Slot::Bits => {
            let t = text(value)?;
            match bit_text(&t) {
                std::borrow::Cow::Owned(bits) => Some(V::String(bits)),
                std::borrow::Cow::Borrowed(_) => None,
            }
        }
        Slot::CrateArray => match value {
            V::String(s) => match json_array(s) {
                Some(items) => Some(V::Array(items)),
                // CrateDB's own text of a vector (`{"1.0","2.5"}`).
                None => crate_text(s).and_then(|t| json_array(&t)).map(V::Array),
            },
            _ => None,
        },
        Slot::CrateText => match value {
            V::Array(_) => Some(V::String(value.to_string())),
            _ => None,
        },
        Slot::PgArray => match value {
            V::Array(items) => Some(V::String(pg_array_text(items))),
            V::String(s) => json_array(s).map(|items| V::String(pg_array_text(&items))),
            _ => None,
        },
        Slot::AsIs => None,
    }
}

/// `rows` (cells in `columns`' order) with [`typed_value`] applied; `rows`
/// itself when nothing changes.
pub(crate) fn typed_rows<'a>(
    v: Variant,
    columns: &[ResultColumn],
    rows: &'a [Vec<serde_json::Value>],
) -> std::borrow::Cow<'a, [Vec<serde_json::Value>]> {
    let mut out: Option<Vec<Vec<serde_json::Value>>> = None;
    for (r, row) in rows.iter().enumerate() {
        for (i, cell) in row.iter().enumerate() {
            let Some(col) = columns.get(i) else {
                continue;
            };
            if let Some(new) = typed_value(v, col, cell) {
                out.get_or_insert_with(|| rows.to_vec())[r][i] = new;
            }
        }
    }
    match out {
        Some(o) => std::borrow::Cow::Owned(o),
        None => std::borrow::Cow::Borrowed(rows),
    }
}

/// `(column, value)` pairs (an update's `SET` or a key) with
/// [`typed_value`] applied by the column's name; a column `types` doesn't
/// list stays as it is.
pub(crate) fn typed_pairs(
    v: Variant,
    types: &[ResultColumn],
    pairs: &mut [(String, serde_json::Value)],
) {
    for (name, value) in pairs.iter_mut() {
        if let Some(col) = types.iter().find(|c| &c.name == name) {
            if let Some(new) = typed_value(v, col, value) {
                *value = new;
            }
        }
    }
}

/// The tables a top-level `SELECT` (or `WITH … SELECT`) reads, as written
/// (their schema, if named, and name): each one named right after `FROM`,
/// `JOIN` or a comma of a `FROM` list, aliased or not. A subquery or a
/// function in `FROM` adds none; any other statement reads none.
/// RisingWave's results carry no column types DBine can read, so its
/// vector columns are found by the tables read.
pub(crate) fn read_tables(sql: &str) -> Vec<(Option<String>, String)> {
    let sql = sql.trim().trim_end_matches(';').trim();
    let first = sql
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("");
    if !first.eq_ignore_ascii_case("select") && !first.eq_ignore_ascii_case("with") {
        return Vec::new();
    }
    let tokens = top_level_tokens(sql);
    let mut out = Vec::new();
    // In a `FROM` list (its commas name tables), and whether the next name
    // is a table.
    let (mut in_from, mut expect) = (false, false);
    for (i, tok) in tokens.iter().enumerate() {
        match tok {
            // A keyword: an unquoted word where no name is due (`ONLY` and
            // `LATERAL` come before one).
            Token::Name {
                parts,
                quoted: false,
            } if parts.len() == 1
                && (!expect || matches!(parts[0].as_str(), "only" | "lateral")) =>
            {
                match parts[0].as_str() {
                    "from" => (in_from, expect) = (true, true),
                    "join" => expect = true,
                    // `FROM ONLY t`, `FROM LATERAL …`: the name still comes.
                    "only" | "lateral" => {}
                    "where" | "group" | "having" | "order" | "limit" | "offset" | "fetch"
                    | "window" | "union" | "intersect" | "except" | "for" | "returning" => {
                        (in_from, expect) = (false, false)
                    }
                    _ => {}
                }
            }
            Token::Name { parts, .. } => {
                // A function in FROM (`generate_series(1, 3)`) is no table.
                if expect && !matches!(tokens.get(i + 1), Some(Token::Group)) {
                    let mut parts = parts.clone();
                    let name = parts.pop().unwrap_or_default();
                    out.push((parts.pop(), name));
                }
                expect = false;
            }
            Token::Comma => expect = in_from,
            Token::Group | Token::Other => expect = false,
        }
    }
    out
}

/// A token of SQL outside parentheses and quotes ([`read_tables`]).
enum Token {
    /// A name, maybe quoted, maybe qualified (`"public".items`); unquoted
    /// parts in lower case.
    Name {
        parts: Vec<String>,
        quoted: bool,
    },
    Comma,
    /// A parenthesized group, whole.
    Group,
    /// Anything else: a literal, an operator.
    Other,
}

/// `sql`'s tokens at depth 0 ([`Token`]).
fn top_level_tokens(sql: &str) -> Vec<Token> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == ',' {
            out.push(Token::Comma);
            i += 1;
        } else if c == '(' {
            // The whole group, with its quotes.
            let (mut depth, mut quote) = (0i32, None::<char>);
            while i < chars.len() {
                match (quote, chars[i]) {
                    (Some(q), x) if x == q => quote = None,
                    (Some(_), _) => {}
                    (None, '\'' | '"') => quote = Some(chars[i]),
                    (None, '(') => depth += 1,
                    (None, ')') => {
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
            out.push(Token::Group);
        } else if c == '\'' {
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                i += 1;
            }
            i += 1;
            out.push(Token::Other);
        } else if c == '"' || word(c) {
            // A name: parts joined by dots.
            let (mut parts, mut quoted) = (Vec::new(), false);
            loop {
                if chars.get(i) == Some(&'"') {
                    let start = i + 1;
                    let mut end = start;
                    while end < chars.len() && chars[end] != '"' {
                        end += 1;
                    }
                    parts.push(chars[start..end.min(chars.len())].iter().collect());
                    quoted = true;
                    i = end + 1;
                } else {
                    let start = i;
                    while i < chars.len() && word(chars[i]) {
                        i += 1;
                    }
                    let part: String = chars[start..i].iter().collect();
                    parts.push(part.to_lowercase());
                }
                if chars.get(i) == Some(&'.')
                    && chars.get(i + 1).is_some_and(|&n| n == '"' || word(n))
                {
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Token::Name { parts, quoted });
        } else {
            out.push(Token::Other);
            i += 1;
        }
    }
    out
}

// ------------------------------------------------------------------ indexes

/// Access methods of vector indexes: pgvector's, pgvectorscale's (and
/// Azure's pg_diskann), AlloyDB's, YugabyteDB's and CockroachDB's.
const VECTOR_AMS: &[&str] = &[
    "hnsw", "ivfflat", "diskann", "scann", "ivf", "ybhnsw", "cspann",
];

pub(crate) fn is_vector_am(am: &str) -> bool {
    VECTOR_AMS.contains(&am.to_ascii_lowercase().as_str())
}

/// The algorithms this variant creates, the default first.
fn algorithms(v: Variant) -> &'static [&'static str] {
    match v {
        Variant::Cockroach => &["cspann"],
        Variant::Yugabyte => &["ybhnsw"],
        Variant::Timescale => &["hnsw", "diskann", "ivfflat"],
        // AlloyDB's own ScaNN and IVF (pgvector's IVFFlat with a quantizer).
        Variant::AlloyDb => &["hnsw", "scann", "ivfflat", "ivf"],
        // DiskANN where pgvectorscale (any PostgreSQL) or Azure's
        // pg_diskann is installed.
        Variant::Postgres => &["hnsw", "ivfflat", "diskann"],
        // DataVec, built in since 7.0.
        Variant::OpenGauss => &["hnsw", "ivfflat", "diskann"],
        Variant::RisingWave => &["hnsw", "flat"],
        _ if pgvector(v) => &["hnsw", "ivfflat"],
        _ => &[],
    }
}

/// A distance as an operator class's own word: pgvector's `l2`, `ip`,
/// `cosine`, `l1`, `hamming`, `jaccard`; ScaNN's `dot_product` for `ip`.
fn metric_word(alg: &str, m: &str) -> String {
    match (alg, m) {
        ("scann", metric::IP) => "dot_product".into(),
        _ => m.to_string(),
    }
}

/// An operator class (`vector_cosine_ops`, `bit_hamming_ops`, ScaNN's
/// `cosine`) as a standard metric, or `None` when it isn't a known one.
pub(crate) fn metric_of_opclass(op: &str) -> Option<&'static str> {
    let op = op.trim().to_ascii_lowercase();
    let word = op
        .strip_suffix("_ops")
        .map_or(op.as_str(), |w| w.rsplit_once('_').map_or(w, |(_, m)| m));
    Some(match word {
        "l2" => metric::L2,
        "ip" | "product" | "dot_product" => metric::IP,
        "cosine" => metric::COSINE,
        "l1" => metric::L1,
        "hamming" => metric::HAMMING,
        "jaccard" => metric::JACCARD,
        _ => return None,
    })
}

/// The distance an index of `alg` uses when its key names no operator
/// class: the type's default (ivfflat: `vector_l2_ops`, diskann:
/// `vector_cosine_ops`).
fn default_metric(alg: &str, prefix: &str) -> &'static str {
    match (alg, prefix) {
        (_, "bit") => metric::HAMMING,
        ("diskann", _) => metric::COSINE,
        _ => metric::L2,
    }
}

/// The type an index key's operator class is for (`vector`, `halfvec`,
/// `sparsevec`, `bit`): the cast of an expression key (`(v::halfvec(3))`,
/// `(binary_quantize(v)::bit(3))`), else the column's type.
fn key_type(key: &str, columns: &[ColumnDef]) -> &'static str {
    let k = key.to_ascii_lowercase();
    if k.starts_with('(') {
        for (cast, prefix) in [
            ("::halfvec", "halfvec"),
            ("::sparsevec", "sparsevec"),
            ("::bit", "bit"),
            ("binary_quantize(", "bit"),
            ("::vector", "vector"),
        ] {
            if k.contains(cast) {
                return prefix;
            }
        }
    }
    let col = columns.iter().find(|c| c.name == key).or_else(|| {
        // An expression over one column: that column's type.
        columns
            .iter()
            .find(|c| k.contains(&c.name.to_ascii_lowercase()))
    });
    let t = col
        .map(|c| c.data_type.to_ascii_lowercase())
        .unwrap_or_default();
    let base = t.split('(').next().unwrap_or("").trim();
    let base = base.rsplit('.').next().unwrap_or(base);
    match base {
        "halfvec" => "halfvec",
        "sparsevec" => "sparsevec",
        "bit" | "bit varying" | "varbit" => "bit",
        _ => "vector",
    }
}

/// The dimension of an index key: its cast's (`(v::halfvec(3072))`), else
/// its column's type's (`vector(3072)`); `None` when neither says it.
fn key_dims(key: &str, columns: &[ColumnDef]) -> Option<u32> {
    let dims_after = |s: &str, at: usize| -> Option<u32> {
        let rest = &s[at..];
        let open = rest.find('(')?;
        let close = rest[open..].find(')')?;
        rest[open + 1..open + close].trim().parse().ok()
    };
    let k = key.to_ascii_lowercase();
    if k.starts_with('(') {
        return ["::halfvec", "::vector", "::bit", "::sparsevec"]
            .iter()
            .find_map(|cast| k.find(cast).and_then(|at| dims_after(&k, at)));
    }
    let col = columns.iter().find(|c| c.name == key)?;
    let t = col.data_type.to_ascii_lowercase();
    dims_after(&t, 0)
}

/// The operator class for a key of type `prefix` in an `alg` index
/// (AlloyDB's ScaNN names the distance alone; its IVF takes pgvector's).
fn opclass(alg: &str, prefix: &str, m: &str) -> String {
    match alg {
        "scann" => metric_word(alg, m),
        _ if metric::ALL.contains(&m) => format!("{prefix}_{}_ops", metric_word(alg, m)),
        // An engine's own operator class, as it was read.
        _ => m.to_string(),
    }
}

/// Build parameters each algorithm takes, in the engine's names.
fn params_of(alg: &str) -> &'static [&'static str] {
    match alg {
        "hnsw" | "ybhnsw" => &[param::M, param::EF_CONSTRUCTION],
        "ivfflat" => &[param::LISTS],
        "diskann" => &[
            "num_neighbors",
            "search_list_size",
            "max_alpha",
            "storage_layout",
            "num_dimensions",
            "num_bits_per_dimension",
            // Azure's pg_diskann.
            "max_neighbors",
            "l_value_ib",
            "product_quantized",
            "pq_param_num_chunks",
            "pq_param_training_samples",
        ],
        "scann" => &[
            "num_leaves",
            "quantizer",
            "max_num_levels",
            "mode",
            "optimization",
            "auto_maintenance",
        ],
        "ivf" => &[param::LISTS, "quantizer"],
        "cspann" => &[
            "min_partition_size",
            "max_partition_size",
            "build_beam_size",
        ],
        _ => &[],
    }
}

/// Build parameters whose value is a number.
const NUMERIC_PARAMS: &[&str] = &[
    param::M,
    param::EF_CONSTRUCTION,
    param::LISTS,
    "num_neighbors",
    "search_list_size",
    "max_alpha",
    "num_dimensions",
    "num_bits_per_dimension",
    "max_neighbors",
    "l_value_ib",
    "pq_param_num_chunks",
    "pq_param_training_samples",
    "num_leaves",
    "max_num_levels",
    "min_partition_size",
    "max_partition_size",
    "build_beam_size",
];

/// What an algorithm indexes for a key of one type.
enum Takes {
    /// These distances.
    Metrics(&'static [&'static str]),
    /// Not that type at all.
    NotType,
    /// An algorithm this build doesn't know: whatever the server says.
    Unknown,
}

/// The distances `alg` has for a key of type `prefix` (`vector`, `halfvec`,
/// `sparsevec`, `bit`), as each engine's operator classes say: pgvector's
/// HNSW (L2, inner product, cosine, L1; Hamming and Jaccard for `bit`) and
/// IVFFlat (no L1 nor `sparsevec`; Hamming for `bit`), pgvectorscale's and
/// openGauss' DiskANN (`vector` only), AlloyDB's ScaNN and IVF, YugabyteDB's
/// ybhnsw, CockroachDB's C-SPANN, RisingWave's HNSW and FLAT.
fn takes(alg: &str, prefix: &str) -> Takes {
    use metric::{COSINE, HAMMING, IP, JACCARD, L1, L2};
    const FOUR: &[&str] = &[L2, IP, COSINE, L1];
    const THREE: &[&str] = &[L2, IP, COSINE];
    match (alg, prefix) {
        ("hnsw", "bit") => Takes::Metrics(&[HAMMING, JACCARD]),
        ("hnsw" | "flat", _) => Takes::Metrics(FOUR),
        ("ivfflat", "bit") => Takes::Metrics(&[HAMMING]),
        ("ivfflat", "sparsevec") => Takes::NotType,
        ("ivfflat", _) => Takes::Metrics(THREE),
        ("diskann" | "ybhnsw", "vector") => Takes::Metrics(THREE),
        ("diskann" | "ybhnsw", _) => Takes::NotType,
        ("scann" | "ivf", "sparsevec" | "bit") => Takes::NotType,
        ("scann" | "ivf" | "cspann", _) => Takes::Metrics(THREE),
        _ => Takes::Unknown,
    }
}

/// An algorithm's name as its engine writes it in prose.
fn algorithm_label(alg: &str) -> String {
    match alg {
        "hnsw" | "flat" => alg.to_ascii_uppercase(),
        "ivfflat" => "IVFFlat".into(),
        "diskann" => "DiskANN".into(),
        "scann" => "ScaNN".into(),
        "ivf" => "IVF".into(),
        "cspann" => "C-SPANN".into(),
        other => other.into(),
    }
}

/// Why this variant can't make the vector index `ix` of `t` as asked (an
/// algorithm without that distance for the key's type, a parameter that
/// must be a number), in Spanish; `None` when it can. The server would
/// refuse it anyway, with a less clear message.
pub(crate) fn refusal(
    v: Variant,
    t: &TableSchema,
    ix: &IndexDef,
    vi: &VectorIndex,
) -> Option<String> {
    if !supported(v) {
        return Some(format!(
            "{} no tiene índices vectoriales: el índice «{}» no se puede crear.",
            v.info().name,
            ix.name
        ));
    }
    // A FLOAT_VECTOR column is indexed by being declared.
    if v == Variant::CrateDb {
        return None;
    }
    let first = ix.columns.first()?;
    let (alg, _) = algorithm_for(v, vi, ix.kind.as_deref());
    let prefix = key_type(first, &t.columns);
    let m = vi
        .metric
        .as_deref()
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| default_metric(&alg, prefix).to_string());
    let label = algorithm_label(&alg);
    // CockroachDB's and RisingWave's indexes take only their own VECTOR (a
    // sibling's `halfvec` becomes one): never a bit string, which a binary
    // vector converted into the family is, nor a sparse vector.
    let kind = match (v, prefix) {
        (Variant::Cockroach | Variant::RisingWave, "bit" | "sparsevec") => Takes::NotType,
        _ => takes(&alg, prefix),
    };
    match kind {
        Takes::NotType => {
            return Some(format!(
                "El índice «{}»: {label} no indexa columnas {prefix}.",
                ix.name
            ))
        }
        // A standard distance it doesn't have; an engine's own operator
        // class goes as it was read.
        Takes::Metrics(ok) if metric::ALL.contains(&m.as_str()) && !ok.contains(&m.as_str()) => {
            return Some(format!(
                "El índice «{}»: {label} no tiene la distancia {m} para {prefix} (tiene {}).",
                ix.name,
                ok.join(", ")
            ))
        }
        _ => {}
    }
    // pgvector's HNSW and IVFFlat index up to 2000 dimensions of `vector`,
    // 4000 of `halfvec` and 64000 of `bit`; openGauss' DataVec has the same
    // limits (7.0). YugabyteDB's ybhnsw (also for `USING hnsw`) builds
    // more, and KingbaseES' own build is left to its server.
    let limit = match prefix {
        "vector" => Some(2_000),
        "halfvec" => Some(4_000),
        "bit" => Some(64_000),
        _ => None,
    };
    if let (true, Some(max), Some(n)) = (
        matches!(alg.as_str(), "hnsw" | "ivfflat")
            && pgvector(v)
            && !matches!(v, Variant::Kingbase | Variant::Yugabyte),
        limit,
        key_dims(first, &t.columns),
    ) {
        if n > max {
            return Some(format!(
                "El índice «{}»: {label} indexa hasta {max} dimensiones de {prefix} y la columna tiene {n}{}.",
                ix.name,
                if prefix == "vector" && n <= 4_000 {
                    " (un índice sobre la columna convertida a halfvec llega a 4000)"
                } else {
                    ""
                }
            ));
        }
    }
    vi.params
        .iter()
        .filter(|(k, val)| NUMERIC_PARAMS.contains(&k.as_str()) && !val.trim().is_empty())
        .find(|(_, val)| val.trim().parse::<f64>().is_err())
        .map(|(k, val)| {
            format!(
                "El índice «{}»: el parámetro {k} tiene que ser un número, no «{}».",
                ix.name,
                val.trim()
            )
        })
}

/// The first vector column (`columns`) or vector index (`indexes`) of `t`
/// this variant can't make, as its reason: a vector type it doesn't have
/// (any, on a variant without vectors: a table that came from pgvector
/// within the family; `sparsevec` on CockroachDB), or [`refusal`].
pub(crate) fn table_refusal(
    v: Variant,
    t: &TableSchema,
    columns: bool,
    indexes: bool,
) -> Option<String> {
    let name = v.info().name;
    if columns {
        for c in t.columns.iter().filter(|c| is_vector_type(&c.data_type)) {
            if !supported(v) {
                return Some(format!(
                    "{name} no tiene vectores: la columna «{}» es {}. Cambiá su tipo (por ejemplo, a una lista de números) antes de crearla.",
                    c.name, c.data_type
                ));
            }
            if meta_of_type(v, &c.data_type).is_none() && sibling_type(v, &c.data_type).is_none() {
                return Some(format!(
                    "{name} no tiene el tipo de vector {} (o le falta la dimensión): la columna «{}» no se puede crear así.",
                    c.data_type, c.name
                ));
            }
        }
    }
    if !indexes {
        return None;
    }
    t.indexes
        .iter()
        .find_map(|ix| refusal(v, t, ix, ix.vector.as_ref()?))
}

/// A vector type of any engine of the family (`vector(3)`, `halfvec`,
/// `sparsevec(5)`, `VECTOR(3)`, `FLOAT_VECTOR(3)`, schema-qualified too).
fn is_vector_type(data_type: &str) -> bool {
    let t = data_type.trim().to_ascii_lowercase();
    let name = t.split('(').next().unwrap_or("").trim();
    let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
    matches!(name, "vector" | "halfvec" | "sparsevec" | "float_vector")
}

/// The algorithm this variant writes for `vi`'s: its own when it has it,
/// else its default (a sibling's index: CockroachDB's C-SPANN on
/// PostgreSQL, pgvector's HNSW on YugabyteDB). The flag says it changed.
fn algorithm_for(v: Variant, vi: &VectorIndex, kind: Option<&str>) -> (String, bool) {
    let offered = algorithms(v);
    let asked = vi
        .algorithm
        .as_deref()
        .or(kind)
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| !a.is_empty());
    let default = offered.first().copied().unwrap_or("hnsw");
    match asked {
        None => (default.to_string(), false),
        Some(a) if offered.contains(&a.as_str()) => (a, false),
        // pgvector's other access methods (or one this build doesn't know)
        // on a variant with pgvector: as they are.
        Some(a)
            if pgvector(v)
                && v != Variant::Yugabyte
                && !matches!(a.as_str(), "cspann" | "ybhnsw") =>
        {
            (a, false)
        }
        // YugabyteDB takes `ybhnsw` for pgvector's HNSW.
        Some(_) => (default.to_string(), true),
    }
}

/// A vector index read from the catalog: `am` (its access method), `def`
/// (`pg_get_indexdef`) and `reloptions` (`name=value`; CockroachDB keeps
/// them in the definition's `WITH (…)`). `None` when it isn't one.
pub(crate) fn from_catalog(
    am: &str,
    def: &str,
    reloptions: &[(String, String)],
) -> Option<VectorIndex> {
    let am = using_of(def)
        .filter(|u| is_vector_am(u))
        .unwrap_or_else(|| am.to_ascii_lowercase());
    if !is_vector_am(&am) {
        return None;
    }
    let keys = crate::compare::key_list(def)
        .map(|l| crate::compare::split_top(&l))
        .unwrap_or_default();
    // The vector key: the one with an operator class (CockroachDB's prefix
    // columns have none), else the first.
    let mut opclass_word = None;
    for k in &keys {
        if let Some(word) = trailing_word(k) {
            opclass_word = Some(word);
            break;
        }
    }
    let prefix = keys
        .iter()
        .find(|k| trailing_word(k).is_some())
        .or(keys.first())
        .map(|k| {
            let k = k.to_ascii_lowercase();
            ["halfvec", "sparsevec", "bit"]
                .into_iter()
                .find(|p| {
                    trailing_word(&k).is_some_and(|w| w.starts_with(&format!("{p}_")))
                        || k.contains(&format!("::{p}"))
                })
                .unwrap_or("vector")
        })
        .unwrap_or("vector");
    let metric = match opclass_word {
        Some(w) => metric_of_opclass(&w).map(str::to_string).unwrap_or(w),
        None => default_metric(&am, prefix).to_string(),
    };
    let mut params: BTreeMap<String, String> = reloptions.iter().cloned().collect();
    if params.is_empty() {
        params = with_options(def);
    }
    Some(VectorIndex {
        algorithm: Some(am),
        metric: Some(metric),
        params,
    })
}

/// The access method after ` USING ` in a definition.
fn using_of(def: &str) -> Option<String> {
    let at = def.find(" USING ")?;
    def[at + 7..]
        .split(|c: char| c.is_whitespace() || c == '(')
        .find(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
}

/// The operator class ending a key (`v vector_cosine_ops` → the class;
/// ScaNN's `embedding cosine`), `None` for a bare column or expression.
fn trailing_word(key: &str) -> Option<String> {
    let k = key.trim();
    if k.ends_with(')') || k.ends_with('"') {
        return None;
    }
    let (head, last) = k.rsplit_once(char::is_whitespace)?;
    if head.trim().is_empty()
        || matches!(
            last.to_ascii_uppercase().as_str(),
            "ASC" | "DESC" | "FIRST" | "LAST"
        )
    {
        return None;
    }
    Some(last.to_string())
}

/// `name=value` pairs of a definition's trailing `WITH (…)`, quotes off.
fn with_options(def: &str) -> BTreeMap<String, String> {
    let Some(at) = def.rfind(" WITH (") else {
        return BTreeMap::new();
    };
    let body = &def[at + 7..];
    let Some(end) = body.find(')') else {
        return BTreeMap::new();
    };
    crate::compare::split_top(&body[..end])
        .iter()
        .filter_map(|p| p.split_once('='))
        .map(|(k, val)| {
            (
                k.trim().to_string(),
                val.trim().trim_matches('\'').to_string(),
            )
        })
        .collect()
}

/// The vector column first, then the others (CockroachDB lists its prefix
/// columns before the vector column).
pub(crate) fn vector_first(ix: &mut IndexDef, columns: &[ColumnDef], v: Variant) {
    if ix.columns.len() < 2 {
        return;
    }
    let is_vector = |c: &String| {
        columns
            .iter()
            .find(|x| &x.name == c)
            .is_some_and(|x| meta_of_type(v, &x.data_type).is_some())
    };
    if let Some(at) = ix.columns.iter().position(is_vector).filter(|at| *at > 0) {
        let col = ix.columns.remove(at);
        ix.columns.insert(0, col);
    }
}

/// The body of a vector index's DDL after its table: `USING hnsw ("v"
/// vector_cosine_ops) WITH (m=16)`; CockroachDB's: `("uid", "v"
/// vector_cosine_ops) WITH (…)`.
pub(crate) fn body(v: Variant, t: &TableSchema, ix: &IndexDef, vi: &VectorIndex) -> String {
    let (alg, translated) = algorithm_for(v, vi, ix.kind.as_deref());
    let Some(first) = ix.columns.first() else {
        return String::new();
    };
    if v == Variant::RisingWave {
        return rw_body(&alg, translated, first, ix, vi);
    }
    let prefix = key_type(first, &t.columns);
    let m = vi
        .metric
        .as_deref()
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| default_metric(&alg, prefix).to_string());
    // A sibling's metric this algorithm can't take as a word stays standard.
    let vec_key = format!(
        "{} {}",
        crate::compare::index_column(first),
        opclass(&alg, prefix, &m)
    );
    let others: Vec<String> = ix.columns[1..]
        .iter()
        .map(|c| crate::compare::index_column(c))
        .collect();
    let keys = if v == Variant::Cockroach {
        // Prefix columns go before the vector column.
        let mut k = others;
        k.push(vec_key);
        k.join(", ")
    } else {
        std::iter::once(vec_key)
            .chain(others)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let known = params_of(&alg);
    let with: Vec<String> = vi
        .params
        .iter()
        .filter(|(k, _)| !translated || known.contains(&k.as_str()))
        .filter(|(_, val)| !val.trim().is_empty())
        .map(|(k, val)| {
            let val = val.trim();
            if val.parse::<f64>().is_ok() {
                format!("{k}={val}")
            } else {
                format!("{k}='{}'", val.replace('\'', "''"))
            }
        })
        .collect();
    let mut s = if v == Variant::Cockroach {
        format!("({keys})")
    } else {
        format!("USING {alg} ({keys})")
    };
    if !with.is_empty() {
        s.push_str(&format!(" WITH ({})", with.join(", ")));
    }
    s
}

/// RisingWave's: `USING HNSW ("v") INCLUDE ("id") WITH (distance_type =
/// 'cosine', m = 16)`, the distance being one more parameter.
fn rw_body(alg: &str, translated: bool, first: &str, ix: &IndexDef, vi: &VectorIndex) -> String {
    let m = vi
        .metric
        .as_deref()
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| metric::L2.to_string());
    let distance = match m.as_str() {
        metric::IP => "inner_product".to_string(),
        other => other.to_string(),
    };
    let known = params_of(alg);
    let mut with = vec![format!(
        "distance_type = '{}'",
        distance.replace('\'', "''")
    )];
    with.extend(
        vi.params
            .iter()
            .filter(|(k, _)| k.as_str() != RW_DISTANCE)
            .filter(|(k, _)| !translated || known.contains(&k.as_str()))
            .filter(|(_, val)| !val.trim().is_empty())
            .map(|(k, val)| {
                let val = val.trim();
                if val.parse::<f64>().is_ok() {
                    format!("{k} = {val}")
                } else {
                    format!("{k} = '{}'", val.replace('\'', "''"))
                }
            }),
    );
    let include = if ix.include.is_empty() {
        String::new()
    } else {
        format!(
            " INCLUDE ({})",
            ix.include
                .iter()
                .map(|c| crate::compare::index_column(c))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "USING {} ({}){include} WITH ({})",
        alg.to_ascii_uppercase(),
        crate::compare::index_column(first),
        with.join(", ")
    )
}

/// RisingWave's storage parameter that holds the distance.
const RW_DISTANCE: &str = "distance_type";

/// A RisingWave index read from its `CREATE INDEX` (`pg_indexes.indexdef`):
/// `USING HNSW | FLAT (v) … WITH (distance_type = 'l2', m = 16)`. `None`
/// for any other index.
pub(crate) fn from_rw_def(def: &str) -> Option<VectorIndex> {
    let alg = using_of(def).filter(|a| matches!(a.as_str(), "hnsw" | "flat"))?;
    let mut params = with_options(def);
    let metric = params
        .remove(RW_DISTANCE)
        .map(|d| match d.trim().to_ascii_lowercase().as_str() {
            "inner_product" => metric::IP.to_string(),
            other => other.to_string(),
        });
    Some(VectorIndex {
        algorithm: Some(alg),
        metric,
        params,
    })
}

/// `CREATE [VECTOR] INDEX` for a vector index of `t` (`table`: qualified
/// and quoted).
pub(crate) fn index_ddl(
    v: Variant,
    table: &str,
    t: &TableSchema,
    ix: &IndexDef,
    vi: &VectorIndex,
    if_exists: bool,
) -> String {
    let q = |s: &str| dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, s);
    let what = if v == Variant::Cockroach {
        "VECTOR INDEX"
    } else {
        "INDEX"
    };
    let mut s = format!(
        "CREATE {}{what} {}{} ON {table} {}",
        if ix.unique && v != Variant::Cockroach {
            "UNIQUE "
        } else {
            ""
        },
        if if_exists { "IF NOT EXISTS " } else { "" },
        q(&ix.name),
        body(v, t, ix, vi),
    );
    if let Some(w) = ix.filter.as_deref().filter(|w| !w.trim().is_empty()) {
        s.push_str(&format!(" WHERE {w}"));
    }
    s.push(';');
    s
}

/// A table's vector indexes as read: the vector column first and the
/// [`VECTOR_OPTION`] ([`canonical_options`]).
pub(crate) fn finish_read(v: Variant, t: &mut TableSchema) {
    if t.indexes.iter().all(|ix| ix.vector.is_none()) {
        return;
    }
    let columns = t.columns.clone();
    for ix in t.indexes.iter_mut().filter(|ix| ix.vector.is_some()) {
        vector_first(ix, &columns, v);
    }
    canonical_options(v, t);
}

/// Every vector index of `t` with its [`VECTOR_OPTION`] for comparing: the
/// DDL body, in place of the key list and the storage parameters it
/// already says; its kind, the algorithm this variant writes (a sibling's
/// `hnsw` is CockroachDB's `cspann`).
pub(crate) fn canonical_options(v: Variant, t: &mut TableSchema) {
    let snapshot = t.clone();
    for ix in t.indexes.iter_mut() {
        let Some(vi) = ix.vector.clone() else {
            continue;
        };
        ix.options.remove(crate::compare::KEYS);
        for k in vi.params.keys() {
            ix.options.remove(k);
        }
        ix.options
            .insert(VECTOR_OPTION.into(), body(v, &snapshot, ix, &vi));
        if supported(v) {
            ix.vector = Some(as_written(v, &snapshot, ix, &vi));
            ix.kind = ix.vector.as_ref().and_then(|w| w.algorithm.clone());
        }
    }
}

/// `vi` as this variant writes it ([`body`]): its algorithm (a sibling's
/// `hnsw` is CockroachDB's `cspann`), the distance it gets when none is
/// named, and only the parameters a translated algorithm knows. Two
/// indexes the variant would make the same compare the same.
fn as_written(v: Variant, t: &TableSchema, ix: &IndexDef, vi: &VectorIndex) -> VectorIndex {
    let (alg, translated) = algorithm_for(v, vi, ix.kind.as_deref());
    let metric = vi
        .metric
        .as_deref()
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| match (v, ix.columns.first()) {
            (Variant::RisingWave, _) => metric::L2.to_string(),
            (_, Some(first)) => default_metric(&alg, key_type(first, &t.columns)).to_string(),
            (_, None) => default_metric(&alg, "vector").to_string(),
        });
    let known = params_of(&alg);
    let params = vi
        .params
        .iter()
        .filter(|(k, _)| !translated || known.contains(&k.as_str()))
        .filter(|(_, val)| !val.trim().is_empty())
        .map(|(k, val)| (k.clone(), val.trim().to_string()))
        .collect();
    VectorIndex {
        algorithm: Some(alg),
        metric: Some(metric),
        params,
    }
}

// ------------------------------------------------------------------ designer

/// The vector types the designer offers, with an example dimension.
pub(crate) fn data_types(v: Variant) -> &'static [&'static str] {
    match v {
        Variant::Cockroach => &["VECTOR(1536)"],
        Variant::CrateDb => &[],
        Variant::RisingWave => &["vector(1536)"],
        _ if pgvector(v) => &[
            "vector(1536)",
            "halfvec(1536)",
            "sparsevec(1536)",
            "bit(1536)",
        ],
        _ => &[],
    }
}

/// The vector indexes the designer makes on this variant. CrateDB has none
/// to make: a `FLOAT_VECTOR` column is indexed (HNSW) by being declared.
pub(crate) fn designer_spec(v: Variant) -> Option<VectorIndexSpec> {
    let algs = algorithms(v);
    if algs.is_empty() {
        return None;
    }
    let p =
        |key: &'static str, algorithms: Vec<&'static str>, default: &'static str| VectorParamSpec {
            key,
            algorithms,
            default,
        };
    let mut params = Vec::new();
    let metrics: Vec<&'static str> = match v {
        Variant::Cockroach => {
            params.push(p("min_partition_size", vec![], "16"));
            params.push(p("max_partition_size", vec![], "128"));
            params.push(p("build_beam_size", vec![], "8"));
            vec![metric::L2, metric::COSINE, metric::IP]
        }
        Variant::Yugabyte => {
            params.push(p(param::M, vec![], "16"));
            params.push(p(param::EF_CONSTRUCTION, vec![], "64"));
            vec![metric::L2, metric::COSINE, metric::IP]
        }
        // On append-only tables only.
        Variant::RisingWave => {
            params.push(p(param::M, vec!["hnsw"], "16"));
            params.push(p(param::EF_CONSTRUCTION, vec!["hnsw"], ""));
            vec![metric::COSINE, metric::L2, metric::IP, metric::L1]
        }
        _ => {
            params.push(p(param::M, vec!["hnsw"], "16"));
            params.push(p(param::EF_CONSTRUCTION, vec!["hnsw"], "64"));
            params.push(p(
                param::LISTS,
                if algs.contains(&"ivf") {
                    vec!["ivfflat", "ivf"]
                } else {
                    vec!["ivfflat"]
                },
                "100",
            ));
            // pgvectorscale's (openGauss' DiskANN takes its defaults).
            if v == Variant::Timescale {
                params.push(p("num_neighbors", vec!["diskann"], "50"));
                params.push(p("search_list_size", vec!["diskann"], "100"));
                params.push(p("max_alpha", vec!["diskann"], "1.2"));
                params.push(p("storage_layout", vec!["diskann"], "memory_optimized"));
            }
            // pgvectorscale's or Azure's pg_diskann's, whichever the server
            // has: none set by default.
            if v == Variant::Postgres {
                for key in [
                    "num_neighbors",
                    "search_list_size",
                    "max_alpha",
                    "storage_layout",
                    "max_neighbors",
                    "l_value_ib",
                    "product_quantized",
                ] {
                    params.push(p(key, vec!["diskann"], ""));
                }
            }
            if algs.contains(&"scann") {
                params.push(p("num_leaves", vec!["scann"], ""));
                params.push(p("max_num_levels", vec!["scann"], ""));
                params.push(p("mode", vec!["scann"], ""));
                params.push(p("quantizer", vec!["scann", "ivf"], "SQ8"));
            }
            vec![
                metric::COSINE,
                metric::L2,
                metric::IP,
                metric::L1,
                metric::HAMMING,
                metric::JACCARD,
            ]
        }
    };
    Some(VectorIndexSpec {
        algorithms: algs.to_vec(),
        metrics,
        params,
        filter_columns: v == Variant::Cockroach,
    })
}

// -- vector search ------------------------------------------------------------------

/// The vector search of the variant: pgvector's distance operators (also
/// CockroachDB's and RisingWave's, which are the same ones), CrateDB's
/// `KNN_MATCH`.
pub(crate) fn search_spec(v: Variant) -> Option<dbine_driver::VectorSearchSpec> {
    let metrics: &[&str] = if pgvector(v) {
        &[
            metric::COSINE,
            metric::L2,
            metric::IP,
            metric::L1,
            metric::HAMMING,
            metric::JACCARD,
        ]
    } else {
        match v {
            Variant::Cockroach => &[metric::COSINE, metric::L2, metric::IP],
            Variant::RisingWave => &[metric::COSINE, metric::L2, metric::IP, metric::L1],
            // The column's HNSW decides (Euclidean).
            Variant::CrateDb => &[],
            _ => return None,
        }
    };
    Some(dbine_driver::VectorSearchSpec {
        sparse: pgvector(v),
        metrics: metrics.iter().map(|m| m.to_string()).collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    })
}

/// pgvector's distance operator for a metric (lower is closer; `<#>` is
/// the negative inner product).
fn operator(m: &str) -> Option<&'static str> {
    Some(match m {
        metric::COSINE => "<=>",
        metric::L2 => "<->",
        metric::IP => "<#>",
        metric::L1 => "<+>",
        metric::HAMMING => "<~>",
        metric::JACCARD => "<%>",
        _ => return None,
    })
}

/// The query vector as the text pgvector reads: `[1,2]`, a sparse
/// `{1:0.5,3:2}/5` (one-based), or a bit string for the bit distances.
fn pg_literal(req: &dbine_driver::VectorSearch, m: &str) -> dbine_driver::Result<String> {
    use dbine_driver::VectorQuery;
    let text = match &req.query {
        VectorQuery::Dense { values } if matches!(m, metric::HAMMING | metric::JACCARD) => values
            .iter()
            .map(|v| if *v != 0.0 { '1' } else { '0' })
            .collect(),
        VectorQuery::Dense { .. } => req.dense_literal().unwrap_or_default(),
        VectorQuery::Sparse {
            indices,
            values,
            dims,
        } => {
            let dims = dims
                .or_else(|| indices.iter().max().map(|i| i + 1))
                .unwrap_or(0);
            let pairs: Vec<String> = indices
                .iter()
                .zip(values)
                .map(|(i, v)| format!("{}:{v}", i + 1))
                .collect();
            format!("{{{}}}/{dims}", pairs.join(","))
        }
        VectorQuery::Text { .. } => {
            return Err(dbine_driver::Error::Unsupported(
                "este motor no convierte texto en vector: generalo con un modelo de IA".into(),
            ))
        }
    };
    Ok(format!("'{}'", text.replace('\'', "''")))
}

/// The search as SQL. `filtered` adds the grid's filters to a
/// `SELECT … FROM t` (the driver's `filtered_browse`).
pub(crate) fn search(
    v: Variant,
    target: &dbine_driver::ObjectRef,
    req: &dbine_driver::VectorSearch,
    filtered: &dyn Fn(&str) -> dbine_driver::Result<String>,
) -> dbine_driver::Result<dbine_driver::VectorSearchScript> {
    use dbine_driver::sql::{qualified_name, quote_ident, Quote};
    let spec = search_spec(v).ok_or_else(|| {
        dbine_driver::Error::Unsupported("este motor no ofrece búsqueda vectorial".into())
    })?;
    req.check(&spec)?;
    let table = qualified_name(Quote::Double, target.schema(), &target.name);
    let col = quote_ident(Quote::Double, &req.column);
    // The filters' WHERE, with the search's own condition (CrateDB) first:
    // the filters are what follows `base` in the filtered browse, never a
    // piece of it (a quoted name can hold a line break), or it's refused.
    let with_filters = |base: &str, own: Option<&str>| -> dbine_driver::Result<String> {
        let q = if req.filters.is_empty() {
            base.to_string()
        } else {
            filtered(base)?
        };
        let Some(own) = own else {
            return Ok(q);
        };
        match q.strip_prefix(base) {
            Some("") => Ok(format!("{base}\nWHERE {own}")),
            Some(rest) => match rest.strip_prefix("\nWHERE ") {
                Some(cond) => Ok(format!("{base}\nWHERE {own}\n  AND ({cond})")),
                None => Err(dbine_driver::Error::Unsupported(
                    "no se pudo agregar el filtro a la búsqueda vectorial".into(),
                )),
            },
            None => Err(dbine_driver::Error::Unsupported(
                "no se pudo agregar el filtro a la búsqueda vectorial".into(),
            )),
        }
    };
    if v == Variant::CrateDb {
        let values = match &req.query {
            dbine_driver::VectorQuery::Dense { values } => values,
            _ => {
                return Err(dbine_driver::Error::Unsupported(
                    "CrateDB busca solo con vectores de números".into(),
                ))
            }
        };
        let array = dbine_driver::vector::text(values.iter().copied());
        let knn = format!("KNN_MATCH({col}, {array}, {})", req.k);
        // Aliased: an outer `SELECT *` leaves CrateDB's system column out.
        let inner = with_filters(
            &format!("SELECT *, _score AS score FROM {table}"),
            Some(&knn),
        )?;
        let inner = format!("{inner}\nORDER BY _score DESC\nLIMIT {}", req.k);
        let text = match req.threshold {
            Some(t) => format!(
                "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE score >= {t}\nORDER BY score DESC"
            ),
            None => inner,
        };
        return Ok(dbine_driver::VectorSearchScript {
            text,
            score_column: "score".into(),
            higher_is_closer: true,
        });
    }
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let op = operator(m).ok_or_else(|| {
        dbine_driver::Error::Unsupported(format!("este motor no busca con la métrica {m}"))
    })?;
    let distance = format!("{col} {op} {}", pg_literal(req, m)?);
    let inner = with_filters(
        &format!("SELECT *, ({distance}) AS distance FROM {table}"),
        None,
    )?;
    // Ordered by the expression itself, so the vector index serves it.
    let inner = format!("{inner}\nORDER BY {distance}\nLIMIT {}", req.k);
    let text = match req.threshold {
        Some(t) => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE distance <= {t}\nORDER BY distance"
        ),
        None => inner,
    };
    Ok(dbine_driver::VectorSearchScript {
        text,
        score_column: "distance".into(),
        higher_is_closer: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            ..Default::default()
        }
    }

    fn table() -> TableSchema {
        TableSchema {
            schema: Some("public".into()),
            name: "items".into(),
            columns: vec![
                col("id", "integer"),
                col("uid", "bigint"),
                col("v", "vector(3)"),
                col("h", "halfvec(3)"),
                col("s", "sparsevec(5)"),
                col("b", "bit(4)"),
            ],
            ..Default::default()
        }
    }

    fn vix(alg: Option<&str>, m: Option<&str>, params: &[(&str, &str)]) -> VectorIndex {
        VectorIndex {
            algorithm: alg.map(Into::into),
            metric: m.map(Into::into),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn ix(name: &str, cols: &[&str], vi: VectorIndex) -> IndexDef {
        IndexDef {
            name: name.into(),
            columns: cols.iter().map(|c| c.to_string()).collect(),
            vector: Some(vi),
            ..Default::default()
        }
    }

    #[test]
    fn types_by_variant() {
        let m = |v, t| meta_of_type(v, t);
        assert_eq!(
            m(Variant::Postgres, "vector(3)"),
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(
            m(Variant::Postgres, "halfvec(1536)"),
            Some(VectorMeta::dense(Some(1536), VectorElement::F16))
        );
        assert_eq!(
            m(Variant::Timescale, "sparsevec(5)"),
            Some(VectorMeta::sparse(Some(5), VectorElement::F32))
        );
        assert_eq!(
            m(Variant::Postgres, "extensions.vector"),
            Some(VectorMeta::dense(None, VectorElement::F32))
        );
        assert_eq!(
            m(Variant::Cockroach, "VECTOR(3)"),
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(m(Variant::Cockroach, "halfvec(3)"), None);
        assert_eq!(
            m(Variant::CrateDb, "FLOAT_VECTOR(3)"),
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(m(Variant::CrateDb, "vector(3)"), None);
        assert_eq!(m(Variant::Postgres, "bit(4)"), None);
        assert_eq!(m(Variant::Postgres, "integer[]"), None);
        assert_eq!(m(Variant::Redshift, "vector(3)"), None);
        assert_eq!(m(Variant::Materialize, "vector(3)"), None);
    }

    #[test]
    fn siblings_vector_types() {
        assert_eq!(
            sibling_type(Variant::Cockroach, "halfvec(3)").as_deref(),
            Some("VECTOR(3)")
        );
        assert_eq!(
            sibling_type(Variant::Cockroach, "FLOAT_VECTOR(3)").as_deref(),
            Some("VECTOR(3)")
        );
        assert_eq!(sibling_type(Variant::Cockroach, "vector(3)"), None);
        assert_eq!(sibling_type(Variant::Cockroach, "sparsevec(3)"), None);
        assert_eq!(
            sibling_type(Variant::CrateDb, "vector(3)").as_deref(),
            Some("FLOAT_VECTOR(3)")
        );
        assert_eq!(sibling_type(Variant::CrateDb, "VECTOR"), None);
        assert_eq!(
            sibling_type(Variant::Postgres, "FLOAT_VECTOR(3)").as_deref(),
            Some("vector(3)")
        );
        assert_eq!(sibling_type(Variant::Postgres, "halfvec(3)"), None);
        assert_eq!(
            sibling_type(Variant::RisingWave, "halfvec(3)").as_deref(),
            Some("vector(3)")
        );
        assert_eq!(sibling_type(Variant::Redshift, "vector(3)"), None);
        assert_eq!(sibling_type(Variant::Postgres, "integer"), None);
    }

    #[test]
    fn result_columns_get_dims_from_the_type_modifier() {
        let mut c = ResultColumn::new("v", "vector");
        mark_column(Variant::Postgres, &mut c, "vector", 3);
        assert_eq!(c.type_name, "vector(3)");
        assert_eq!(
            c.vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        let mut c = ResultColumn::new("v", "vector");
        mark_column(Variant::Postgres, &mut c, "vector", -1);
        assert_eq!(c.type_name, "vector");
        assert_eq!(c.vector, Some(VectorMeta::dense(None, VectorElement::F32)));
        let mut c = ResultColumn::new("s", "sparsevec");
        mark_column(Variant::Postgres, &mut c, "sparsevec", 5);
        assert!(c.vector.as_ref().unwrap().sparse);
        let mut c = ResultColumn::new("t", "text");
        mark_column(Variant::Postgres, &mut c, "text", -1);
        assert_eq!(c.vector, None);
    }

    #[test]
    fn crate_text_becomes_a_json_array() {
        assert_eq!(
            crate_text(r#"{"1.0","2.5","-3.0"}"#).as_deref(),
            Some("[1,2.5,-3]")
        );
        assert_eq!(crate_text("{1.5,2}").as_deref(), Some("[1.5,2]"));
        assert_eq!(crate_text("{}").as_deref(), Some("[]"));
        // Float32: the shortest text that reads back as the same float.
        assert_eq!(
            crate_text(r#"{"0.1","0.30000001"}"#).as_deref(),
            Some("[0.1,0.3]")
        );
        assert_eq!(crate_text("[1,2]"), None);
        assert_eq!(crate_text(r#"{"a"}"#), None);
    }

    #[test]
    fn literals() {
        assert_eq!(
            literal(Variant::Postgres, &json!([1.0, 2.5, -3])).as_deref(),
            Some("'[1.0,2.5,-3]'")
        );
        assert_eq!(
            literal(Variant::Cockroach, &json!([1, 2])).as_deref(),
            Some("'[1,2]'")
        );
        assert_eq!(
            literal(Variant::CrateDb, &json!([1.5, 2])).as_deref(),
            Some("[1.5,2]")
        );
        assert_eq!(literal(Variant::Postgres, &json!(["a"])), None);
        assert_eq!(literal(Variant::Postgres, &json!([])), None);
        assert_eq!(literal(Variant::Postgres, &json!("[1,2]")), None);
        // Variants without vectors keep their own array literal.
        for v in [
            Variant::Redshift,
            Variant::Materialize,
            Variant::H2,
            Variant::Yellowbrick,
            Variant::Denodo,
        ] {
            assert_eq!(literal(v, &json!([1, 2])), None, "{v:?}");
        }
    }

    /// The array's text is kept as it came: a `json` / `jsonb` (or CrateDB
    /// `ARRAY(BIGINT)`) value of big integers or `1.0` is not a vector to
    /// round through floats.
    #[test]
    fn literals_keep_the_exact_numbers() {
        let big = json!([9007199254740993u64, 1, 1.0, -0.000001]);
        for v in Variant::ALL.into_iter().filter(|v| supported(*v)) {
            let lit = literal(v, &big).unwrap();
            assert!(
                lit.contains("[9007199254740993,1,1.0,-1e-6]"),
                "{v:?}: {lit}"
            );
        }
    }

    #[test]
    fn dense_text_into_sparsevec_and_bits() {
        assert_eq!(sparse_text("[0,1.5,0,2,0]", None), "{2:1.5,4:2}/5");
        assert_eq!(sparse_text("[0,0]", None), "{}/2");
        assert_eq!(sparse_text("{1:1}/3", None), "{1:1}/3");
        // Oracle's sparse text: positions from 0, pgvector's from 1.
        assert_eq!(sparse_text("[5,[0,3],[1.5,-2]]", None), "{1:1.5,4:-2}/5");
        assert_eq!(sparse_text(" [5, [], []] ", None), "{}/5");
        assert_eq!(sparse_text("[3,[2],[1e-7]]", None), "{3:0.0000001}/3");
        assert_eq!(sparse_text("[3,[1],[0]]", None), "{}/3");
        // Qdrant's: positions from 0 and no dimensions, so the column's
        // when it declares them, else the fewest that hold the vector.
        let qd = r#"{"indices":[0,2],"values":[0.5,0.25]}"#;
        assert_eq!(sparse_text(qd, None), "{1:0.5,3:0.25}/3");
        assert_eq!(sparse_text(qd, Some(10)), "{1:0.5,3:0.25}/10");
        assert_eq!(
            sparse_text(r#" {"values": [0.25, 0.5], "indices": [2, 0]} "#, None),
            "{1:0.5,3:0.25}/3"
        );
        assert_eq!(sparse_text(r#"{"indices":[],"values":[]}"#, None), "{}/1");
        assert_eq!(
            sparse_text(r#"{"indices":[],"values":[]}"#, Some(10)),
            "{}/10"
        );
        // A declared dimension doesn't change the others' own.
        assert_eq!(
            sparse_text("[5,[0,3],[1.5,-2]]", Some(10)),
            "{1:1.5,4:-2}/5"
        );
        assert_eq!(sparse_text("[0,1.5]", Some(10)), "{2:1.5}/2");
        // Milvus's: `{"position": value}`, positions from 0 and no
        // dimensions, as Qdrant's.
        let mv = r#"{"2": 0.25, "0": 0.5}"#;
        assert_eq!(sparse_text(mv, None), "{1:0.5,3:0.25}/3");
        assert_eq!(sparse_text(mv, Some(10)), "{1:0.5,3:0.25}/10");
        assert_eq!(sparse_text("{}", Some(10)), "{}/10");
        for bad in [r#"{"a":1}"#, r#"{"-1":1}"#, r#"{"1":"x"}"#] {
            assert_eq!(sparse_text(bad, None), bad);
        }
        // Not Qdrant's: as it is.
        for bad in [
            r#"{"indices":[0,1],"values":[1]}"#,
            r#"{"indices":[-1],"values":[1]}"#,
            r#"{"indices":[1,1],"values":[1,2]}"#,
            r#"{"indices":[0],"values":["a"]}"#,
            r#"{"indices":[0]}"#,
        ] {
            assert_eq!(sparse_text(bad, None), bad);
        }
        // Not Oracle's: as it is.
        for bad in [
            "[5,[5],[1]]",
            "[5,[0,1],[1]]",
            "[5,[-1],[1]]",
            "[5,[0],[\"a\"]]",
            "[5,[0]]",
            "[[0],[1],5]",
        ] {
            assert_eq!(sparse_text(bad, None), bad);
        }
        assert_eq!(bit_text("[1,0,1,1]"), "1011");
        assert_eq!(bit_text("1011"), "1011");
        assert_eq!(bit_text("[1,2]"), "[1,2]");
    }

    #[test]
    fn opclasses_map_to_standard_metrics() {
        for (op, m) in [
            ("vector_cosine_ops", metric::COSINE),
            ("halfvec_l2_ops", metric::L2),
            ("sparsevec_ip_ops", metric::IP),
            ("vector_l1_ops", metric::L1),
            ("bit_hamming_ops", metric::HAMMING),
            ("bit_jaccard_ops", metric::JACCARD),
            ("cosine", metric::COSINE),
            ("dot_product", metric::IP),
            ("l2", metric::L2),
        ] {
            assert_eq!(metric_of_opclass(op), Some(m), "{op}");
        }
        assert_eq!(metric_of_opclass("text_pattern_ops"), None);
        // And back, per key type and algorithm.
        assert_eq!(opclass("hnsw", "vector", "cosine"), "vector_cosine_ops");
        assert_eq!(opclass("hnsw", "halfvec", "l1"), "halfvec_l1_ops");
        assert_eq!(opclass("hnsw", "bit", "jaccard"), "bit_jaccard_ops");
        assert_eq!(opclass("scann", "vector", "ip"), "dot_product");
        assert_eq!(opclass("scann", "vector", "cosine"), "cosine");
        // AlloyDB's IVF takes pgvector's operator classes.
        assert_eq!(opclass("ivf", "vector", "ip"), "vector_ip_ops");
        assert_eq!(opclass("hnsw", "vector", "my_ops"), "my_ops");
    }

    #[test]
    fn indexes_read_from_the_catalog() {
        let r = |k: &str, v: &str| (k.to_string(), v.to_string());
        let hnsw = from_catalog(
            "hnsw",
            "CREATE INDEX t_hnsw ON public.t USING hnsw (v vector_cosine_ops) WITH (m='16', ef_construction='64')",
            &[r("m", "16"), r("ef_construction", "64")],
        )
        .unwrap();
        assert_eq!(
            hnsw,
            vix(
                Some("hnsw"),
                Some("cosine"),
                &[("m", "16"), ("ef_construction", "64")]
            )
        );
        let ivf = from_catalog(
            "ivfflat",
            "CREATE INDEX t_ivf ON public.t USING ivfflat (h halfvec_l2_ops) WITH (lists=10)",
            &[r("lists", "10")],
        )
        .unwrap();
        assert_eq!(ivf, vix(Some("ivfflat"), Some("l2"), &[("lists", "10")]));
        // The type's default operator class isn't written.
        let plain = from_catalog(
            "ivfflat",
            "CREATE INDEX i ON public.t USING ivfflat (v)",
            &[],
        );
        assert_eq!(plain.unwrap().metric.as_deref(), Some("l2"));
        let disk = from_catalog(
            "diskann",
            "CREATE INDEX i ON public.t USING diskann (v)",
            &[],
        );
        assert_eq!(disk.unwrap().metric.as_deref(), Some("cosine"));
        let bits = from_catalog(
            "hnsw",
            "CREATE INDEX i ON public.t USING hnsw (b bit_hamming_ops)",
            &[],
        );
        assert_eq!(bits.unwrap().metric.as_deref(), Some("hamming"));
        let expr = from_catalog(
            "hnsw",
            "CREATE INDEX i ON public.t USING hnsw (((v)::halfvec(3)) halfvec_cosine_ops)",
            &[],
        );
        assert_eq!(expr.unwrap().metric.as_deref(), Some("cosine"));
        let scann = from_catalog(
            "scann",
            "CREATE INDEX i ON public.t USING scann (v dot_product) WITH (num_leaves='5', quantizer='SQ8')",
            &[r("num_leaves", "5"), r("quantizer", "SQ8")],
        )
        .unwrap();
        assert_eq!(scann.metric.as_deref(), Some("ip"));
        // CockroachDB: pg_am says `prefix`; the definition says cspann, and
        // its storage parameters are only in it.
        let crdb = from_catalog(
            "prefix",
            "CREATE INDEX t_v2 ON public.t USING cspann (uid, v vector_l2_ops) WITH (build_beam_size=8, min_partition_size=16, max_partition_size=128)",
            &[],
        )
        .unwrap();
        assert_eq!(
            crdb,
            vix(
                Some("cspann"),
                Some("l2"),
                &[
                    ("build_beam_size", "8"),
                    ("min_partition_size", "16"),
                    ("max_partition_size", "128")
                ]
            )
        );
        assert_eq!(
            from_catalog(
                "btree",
                "CREATE INDEX i ON public.t USING btree (a DESC)",
                &[]
            ),
            None
        );
        assert_eq!(
            from_catalog(
                "prefix",
                "CREATE INDEX i ON public.t USING btree (a ASC)",
                &[]
            ),
            None
        );
    }

    #[test]
    fn ddl_per_variant() {
        let t = table();
        let tq = "\"public\".\"items\"";
        let i = ix(
            "ix_v",
            &["v"],
            vix(
                Some("hnsw"),
                Some("cosine"),
                &[("m", "16"), ("ef_construction", "64")],
            ),
        );
        assert_eq!(
            index_ddl(Variant::Postgres, tq, &t, &i, i.vector.as_ref().unwrap(), false),
            "CREATE INDEX \"ix_v\" ON \"public\".\"items\" USING hnsw (\"v\" vector_cosine_ops) WITH (ef_construction=64, m=16);"
        );
        // halfvec, sparsevec and bit columns get their own classes.
        for (c, m, op) in [
            ("h", "l2", "halfvec_l2_ops"),
            ("s", "ip", "sparsevec_ip_ops"),
            ("b", "hamming", "bit_hamming_ops"),
        ] {
            let i = ix("i", &[c], vix(None, Some(m), &[]));
            let s = index_ddl(
                Variant::Postgres,
                tq,
                &t,
                &i,
                i.vector.as_ref().unwrap(),
                true,
            );
            assert_eq!(
                s,
                format!("CREATE INDEX IF NOT EXISTS \"i\" ON {tq} USING hnsw (\"{c}\" {op});")
            );
        }
        // Defaults: the first algorithm, L2 (Hamming on bits).
        let i = ix("i", &["v"], vix(None, None, &[]));
        assert!(index_ddl(
            Variant::Postgres,
            tq,
            &t,
            &i,
            i.vector.as_ref().unwrap(),
            false
        )
        .contains("USING hnsw (\"v\" vector_l2_ops)"));
        let i = ix("i", &["b"], vix(Some("ivfflat"), None, &[("lists", "10")]));
        assert!(index_ddl(
            Variant::Postgres,
            tq,
            &t,
            &i,
            i.vector.as_ref().unwrap(),
            false
        )
        .contains("USING ivfflat (\"b\" bit_hamming_ops) WITH (lists=10)"));
        // An expression key keeps its cast's class.
        let i = ix(
            "i",
            &["((v)::halfvec(3))"],
            vix(Some("hnsw"), Some("cosine"), &[]),
        );
        assert!(index_ddl(
            Variant::Postgres,
            tq,
            &t,
            &i,
            i.vector.as_ref().unwrap(),
            false
        )
        .contains("USING hnsw (((v)::halfvec(3)) halfvec_cosine_ops)"));
        // A partial index keeps its WHERE.
        let mut i = ix("i", &["v"], vix(Some("hnsw"), Some("l2"), &[]));
        i.filter = Some("(uid = 1)".into());
        assert!(index_ddl(
            Variant::Postgres,
            tq,
            &t,
            &i,
            i.vector.as_ref().unwrap(),
            false
        )
        .ends_with("vector_l2_ops) WHERE (uid = 1);"));
        // pgvectorscale and AlloyDB.
        let i = ix(
            "i",
            &["v"],
            vix(Some("diskann"), Some("cosine"), &[("num_neighbors", "50")]),
        );
        assert!(index_ddl(
            Variant::Timescale,
            tq,
            &t,
            &i,
            i.vector.as_ref().unwrap(),
            false
        )
        .contains("USING diskann (\"v\" vector_cosine_ops) WITH (num_neighbors=50)"));
        let i = ix(
            "i",
            &["v"],
            vix(Some("scann"), Some("ip"), &[("num_leaves", "5")]),
        );
        assert!(index_ddl(
            Variant::AlloyDb,
            tq,
            &t,
            &i,
            i.vector.as_ref().unwrap(),
            false
        )
        .contains("USING scann (\"v\" dot_product) WITH (num_leaves=5)"));
        // YugabyteDB: ybhnsw, also for pgvector's hnsw.
        let i = ix(
            "i",
            &["v"],
            vix(Some("hnsw"), Some("cosine"), &[("m", "16")]),
        );
        assert!(index_ddl(
            Variant::Yugabyte,
            tq,
            &t,
            &i,
            i.vector.as_ref().unwrap(),
            false
        )
        .contains("USING ybhnsw (\"v\" vector_cosine_ops) WITH (m=16)"));
        // CockroachDB: CREATE VECTOR INDEX, prefix columns first, its own
        // parameters only.
        let i = ix(
            "i",
            &["v", "uid"],
            vix(Some("hnsw"), Some("cosine"), &[("m", "16")]),
        );
        assert_eq!(
            index_ddl(
                Variant::Cockroach,
                tq,
                &t,
                &i,
                i.vector.as_ref().unwrap(),
                false
            ),
            "CREATE VECTOR INDEX \"i\" ON \"public\".\"items\" (\"uid\", \"v\" vector_cosine_ops);"
        );
        let i = ix(
            "i",
            &["v"],
            vix(Some("cspann"), None, &[("min_partition_size", "16")]),
        );
        assert_eq!(
            index_ddl(Variant::Cockroach, tq, &t, &i, i.vector.as_ref().unwrap(), true),
            "CREATE VECTOR INDEX IF NOT EXISTS \"i\" ON \"public\".\"items\" (\"v\" vector_l2_ops) WITH (min_partition_size=16);"
        );
        // CockroachDB's C-SPANN on PostgreSQL: pgvector's HNSW, without
        // C-SPANN's parameters.
        assert_eq!(
            index_ddl(
                Variant::Postgres,
                tq,
                &t,
                &i,
                i.vector.as_ref().unwrap(),
                false
            ),
            "CREATE INDEX \"i\" ON \"public\".\"items\" USING hnsw (\"v\" vector_l2_ops);"
        );
    }

    #[test]
    fn the_tables_a_select_reads() {
        let t = |s: &str| read_tables(s);
        let named = |n: &str| (None, n.to_string());
        let qualified = |s: &str, n: &str| (Some(s.to_string()), n.to_string());
        assert_eq!(
            t("SELECT * FROM \"public\".\"items\" LIMIT 100"),
            [qualified("public", "items")]
        );
        assert_eq!(
            t("select id, v from items where id = 1 order by id;"),
            [named("items")]
        );
        assert_eq!(t("SELECT v FROM s.Items"), [qualified("s", "items")]);
        assert_eq!(
            t("SELECT v FROM s.\"Items\" AS x"),
            [qualified("s", "Items")]
        );
        assert_eq!(
            t("SELECT a.id, b.v FROM s.a x JOIN b ON x.id = b.id LEFT OUTER JOIN c USING (id)"),
            [qualified("s", "a"), named("b"), named("c")]
        );
        assert_eq!(
            t("SELECT * FROM a, b c, s.d"),
            [named("a"), named("b"), qualified("s", "d")]
        );
        assert_eq!(t("SELECT (SELECT 1 FROM x) FROM y"), [named("y")]);
        assert_eq!(
            t("SELECT * FROM (SELECT 1 FROM z) x JOIN y ON true"),
            [named("y")]
        );
        assert_eq!(
            t("WITH c AS (SELECT v FROM t) SELECT c.v FROM c ORDER BY c.v <-> '[1,2]' LIMIT 3"),
            [named("c")]
        );
        assert_eq!(
            t("SELECT id, v <-> '[1, 2]' AS d FROM items, generate_series(1, 2) g WHERE v IS NOT NULL GROUP BY id, v"),
            [named("items")]
        );
        assert_eq!(
            t("SELECT 'from x' FROM \"from\" UNION SELECT v FROM u"),
            [named("from"), named("u")]
        );
        assert!(t("SELECT 1").is_empty());
        assert!(t("INSERT INTO t SELECT * FROM u").is_empty());
        assert!(t("selectx FROM u").is_empty());
    }

    #[test]
    fn risingwave_indexes() {
        let def = "CREATE INDEX ix ON t USING HNSW (v) INCLUDE(id) WITH (distance_type = 'inner_product', m = 32, ef_construction = 100)";
        let vi = from_rw_def(def).unwrap();
        assert_eq!(
            vi,
            vix(
                Some("hnsw"),
                Some("ip"),
                &[("m", "32"), ("ef_construction", "100")]
            )
        );
        let flat =
            from_rw_def("CREATE INDEX f ON t USING FLAT (v) WITH (distance_type = 'cosine')");
        assert_eq!(flat, Some(vix(Some("flat"), Some("cosine"), &[])));
        assert_eq!(from_rw_def("CREATE INDEX i ON t(name)"), None);
        let t = table();
        let mut i = ix("ix", &["v"], vi);
        i.include = vec!["id".into()];
        assert_eq!(
            index_ddl(Variant::RisingWave, "\"t\"", &t, &i, i.vector.as_ref().unwrap(), false),
            "CREATE INDEX \"ix\" ON \"t\" USING HNSW (\"v\") INCLUDE (\"id\") WITH (distance_type = 'inner_product', ef_construction = 100, m = 32);"
        );
        // pgvector's IVFFlat: RisingWave's HNSW, without `lists`.
        let i = ix("ix", &["v"], vix(Some("ivfflat"), None, &[("lists", "10")]));
        assert_eq!(
            index_ddl(
                Variant::RisingWave,
                "\"t\"",
                &t,
                &i,
                i.vector.as_ref().unwrap(),
                false
            ),
            "CREATE INDEX \"ix\" ON \"t\" USING HNSW (\"v\") WITH (distance_type = 'l2');"
        );
        let spec = designer_spec(Variant::RisingWave).unwrap();
        assert_eq!(spec.algorithms, ["hnsw", "flat"]);
    }

    #[test]
    fn the_vector_option_says_what_differs() {
        let mut a = table();
        a.indexes.push(ix(
            "i",
            &["v"],
            vix(Some("hnsw"), Some("cosine"), &[("m", "16")]),
        ));
        // As read: the key list and the storage parameters are in it.
        a.indexes[0]
            .options
            .insert(crate::compare::KEYS.into(), "v vector_cosine_ops".into());
        a.indexes[0].options.insert("m".into(), "16".into());
        let mut b = a.clone();
        b.indexes[0].vector.as_mut().unwrap().metric = Some("l2".into());
        canonical_options(Variant::Postgres, &mut a);
        canonical_options(Variant::Postgres, &mut b);
        assert_eq!(a.indexes[0].options.len(), 1);
        assert_eq!(
            a.indexes[0].options[VECTOR_OPTION],
            "USING hnsw (\"v\" vector_cosine_ops) WITH (m=16)"
        );
        assert_ne!(a.indexes[0].options, b.indexes[0].options);
    }

    #[test]
    fn cockroach_lists_the_vector_column_first() {
        let t = table();
        let mut i = ix("i", &["uid", "v"], vix(Some("cspann"), None, &[]));
        vector_first(&mut i, &t.columns, Variant::Cockroach);
        assert_eq!(i.columns, ["v", "uid"]);
    }

    #[test]
    fn designer_choices() {
        let pg = designer_spec(Variant::Postgres).unwrap();
        // DiskANN: pgvectorscale's or Azure's pg_diskann, nothing preset.
        assert_eq!(pg.algorithms, ["hnsw", "ivfflat", "diskann"]);
        assert_eq!(pg.metrics[0], metric::COSINE);
        assert!(pg.params.iter().any(|p| p.key == "m" && p.default == "16"));
        assert!(pg
            .params
            .iter()
            .filter(|p| p.algorithms == ["diskann"])
            .all(|p| p.default.is_empty()));
        assert!(pg.params.iter().any(|p| p.key == "max_neighbors"));
        assert!(!pg.filter_columns);
        assert_eq!(
            designer_spec(Variant::CloudSql).unwrap().algorithms,
            ["hnsw", "ivfflat"]
        );
        let alloy = designer_spec(Variant::AlloyDb).unwrap();
        assert_eq!(alloy.algorithms, ["hnsw", "scann", "ivfflat", "ivf"]);
        assert!(alloy
            .params
            .iter()
            .any(|p| p.key == "lists" && p.algorithms.contains(&"ivf")));
        assert!(alloy
            .params
            .iter()
            .any(|p| p.key == "quantizer" && p.algorithms == ["scann", "ivf"]));
        assert!(designer_spec(Variant::Timescale)
            .unwrap()
            .algorithms
            .contains(&"diskann"));
        let og = designer_spec(Variant::OpenGauss).unwrap();
        assert!(og.algorithms.contains(&"diskann"));
        assert!(!og.params.iter().any(|p| p.key == "num_neighbors"));
        assert!(designer_spec(Variant::AlloyDb)
            .unwrap()
            .algorithms
            .contains(&"scann"));
        assert_eq!(
            designer_spec(Variant::Yugabyte).unwrap().algorithms,
            ["ybhnsw"]
        );
        let crdb = designer_spec(Variant::Cockroach).unwrap();
        assert_eq!(crdb.algorithms, ["cspann"]);
        assert!(crdb.filter_columns);
        assert!(designer_spec(Variant::CrateDb).is_none());
        assert!(designer_spec(Variant::Redshift).is_none());
        assert!(data_types(Variant::Postgres).contains(&"halfvec(1536)"));
        assert!(data_types(Variant::H2).is_empty());
    }

    /// What the designer can ask that no server makes: a distance the
    /// algorithm lacks for the key's type, a type it doesn't index, a
    /// parameter that isn't a number. Everything the engines have passes.
    #[test]
    fn impossible_vector_indexes_are_refused() {
        let t = table();
        let refused = |v, cols: &[&str], alg, m, params: &[(&str, &str)]| {
            refusal(
                v,
                &t,
                &ix("i", cols, vix(alg, m, params)),
                &vix(alg, m, params),
            )
        };
        let pg = Variant::Postgres;
        for (cols, alg, m) in [
            (&["v"][..], Some("hnsw"), Some("hamming")),
            (&["v"], Some("ivfflat"), Some("l1")),
            (&["s"], Some("ivfflat"), Some("l2")),
            (&["b"], Some("ivfflat"), Some("jaccard")),
            (&["h"], Some("diskann"), Some("cosine")),
            (&["v"], Some("diskann"), Some("l1")),
            (&["b"], Some("hnsw"), Some("l2")),
        ] {
            assert!(
                refused(pg, cols, alg, m, &[]).is_some(),
                "{cols:?} {alg:?} {m:?}"
            );
        }
        let why = refused(pg, &["v"], Some("hnsw"), Some("hamming"), &[]).unwrap();
        assert!(why.contains("«i»") && why.contains("hamming"), "{why}");
        let why = refused(pg, &["v"], Some("hnsw"), Some("cosine"), &[("m", "abc")]).unwrap();
        assert!(why.contains("m") && why.contains("«abc»"), "{why}");
        assert!(refused(Variant::AlloyDb, &["v"], Some("scann"), Some("l1"), &[]).is_some());
        assert!(refused(Variant::AlloyDb, &["s"], Some("ivf"), Some("l2"), &[]).is_some());
        assert!(refused(Variant::Yugabyte, &["h"], Some("hnsw"), Some("l2"), &[]).is_some());
        assert!(refused(Variant::Yugabyte, &["v"], None, Some("l1"), &[]).is_some());
        assert!(refused(Variant::Cockroach, &["v"], None, Some("l1"), &[]).is_some());
        // C-SPANN and RisingWave's indexes take no bit string (a binary
        // vector converted into the family, with Hamming) nor sparse vector.
        for (v, cols, alg, m) in [
            (Variant::Cockroach, &["b"][..], None, Some("hamming")),
            (Variant::Cockroach, &["b"], Some("hnsw"), Some("l2")),
            (Variant::Cockroach, &["s"], None, Some("l2")),
            (Variant::RisingWave, &["b"], Some("hnsw"), Some("hamming")),
            (Variant::RisingWave, &["s"], Some("flat"), Some("ip")),
        ] {
            let why = refused(v, cols, alg, m, &[]).unwrap_or_else(|| panic!("{v:?} {cols:?}"));
            assert!(why.contains("no indexa columnas"), "{why}");
        }
        assert!(refused(Variant::OpenGauss, &["s"], Some("diskann"), Some("l2"), &[]).is_some());

        for (v, cols, alg, m, params) in [
            (pg, &["v"][..], Some("hnsw"), Some("l1"), &[("m", "16")][..]),
            (pg, &["h"], Some("ivfflat"), Some("ip"), &[("lists", "100")]),
            (pg, &["s"], Some("hnsw"), Some("cosine"), &[]),
            (pg, &["b"], Some("hnsw"), Some("jaccard"), &[]),
            (pg, &["b"], Some("ivfflat"), Some("hamming"), &[]),
            (
                pg,
                &["v"],
                Some("diskann"),
                Some("cosine"),
                &[("max_alpha", "1.2")],
            ),
            (
                pg,
                &["v"],
                Some("diskann"),
                None,
                &[("storage_layout", "plain")],
            ),
            (Variant::Timescale, &["v"], Some("diskann"), Some("ip"), &[]),
            (
                Variant::AlloyDb,
                &["v"],
                Some("scann"),
                Some("ip"),
                &[("quantizer", "SQ8")],
            ),
            (
                Variant::AlloyDb,
                &["v"],
                Some("ivf"),
                Some("cosine"),
                &[("lists", "10")],
            ),
            (Variant::Yugabyte, &["v"], None, Some("ip"), &[("m", "16")]),
            (Variant::Cockroach, &["v", "uid"], None, Some("cosine"), &[]),
            // A sibling's halfvec is a VECTOR there.
            (Variant::Cockroach, &["h"], Some("hnsw"), Some("ip"), &[]),
            (Variant::RisingWave, &["v"], Some("flat"), Some("l1"), &[]),
            (Variant::OpenGauss, &["v"], Some("diskann"), Some("l2"), &[]),
            // An engine's own operator class, as it was read.
            (pg, &["v"], Some("hnsw"), Some("vector_custom_ops"), &[]),
            (Variant::CrateDb, &["v"], Some("hnsw"), Some("hamming"), &[]),
        ] {
            assert_eq!(
                refused(v, cols, alg, m, params),
                None,
                "{v:?} {cols:?} {alg:?} {m:?}"
            );
        }
    }

    /// pgvector's HNSW and IVFFlat index up to 2000 dimensions of `vector`
    /// (4000 of `halfvec`, also as an expression's cast), and so does
    /// openGauss' DataVec (live, 7.0); DiskANN, YugabyteDB's ybhnsw (also
    /// asked as `hnsw`) and CockroachDB's C-SPANN build more (live).
    #[test]
    fn dimensions_past_the_index_limit_are_refused() {
        let mut t = table();
        t.columns.push(col("big", "vector(3072)"));
        t.columns.push(col("huge", "halfvec(5000)"));
        let refused = |v, key: &str, alg: Option<&str>| {
            let vi = vix(alg, Some("cosine"), &[]);
            refusal(v, &t, &ix("i", &[key], vi.clone()), &vi)
        };
        let why = refused(Variant::Postgres, "big", Some("hnsw")).unwrap();
        assert!(
            why.contains("«i»")
                && why.contains("2000")
                && why.contains("3072")
                && why.contains("halfvec"),
            "{why}"
        );
        assert!(refused(Variant::Timescale, "big", Some("ivfflat")).is_some());
        assert!(refused(Variant::Postgres, "huge", Some("hnsw")).is_some());
        assert!(refused(Variant::Postgres, "(big::halfvec(3072))", Some("hnsw")).is_none());
        assert!(refused(Variant::Postgres, "(big::halfvec(4001))", Some("hnsw")).is_some());
        assert!(refused(Variant::Timescale, "big", Some("diskann")).is_none());
        let why = refused(Variant::OpenGauss, "big", Some("hnsw")).unwrap();
        assert!(why.contains("2000") && why.contains("3072"), "{why}");
        assert!(refused(Variant::OpenGauss, "big", Some("ivfflat")).is_some());
        assert!(refused(Variant::OpenGauss, "huge", Some("hnsw")).is_some());
        assert!(refused(Variant::OpenGauss, "big", Some("diskann")).is_none());
        assert!(refused(Variant::Yugabyte, "big", Some("hnsw")).is_none());
        assert!(refused(Variant::Yugabyte, "big", None).is_none());
        assert!(refused(Variant::Cockroach, "big", None).is_none());
        assert!(refused(Variant::Cockroach, "big", Some("hnsw")).is_none());
        assert!(refused(Variant::Postgres, "v", Some("hnsw")).is_none());
    }

    fn typed(name: &str, ty: &str) -> ResultColumn {
        ResultColumn::new(name, ty)
    }

    /// Typed scripts: the literal follows the target column's type.
    #[test]
    fn values_follow_their_column_type() {
        let pg = Variant::Postgres;
        let some = |v, c: &ResultColumn, x: serde_json::Value| typed_value(v, c, &x);
        // A dense vector (array or text) into sparsevec: its notation.
        let s = typed("s", "sparsevec(5)");
        assert_eq!(
            some(pg, &s, json!([0, 1.5, 0, 2, 0])),
            Some(json!("{2:1.5,4:2}/5"))
        );
        assert_eq!(
            some(pg, &s, json!("[0,1.5,0,2,0]")),
            Some(json!("{2:1.5,4:2}/5"))
        );
        assert_eq!(some(pg, &s, json!("{2:1.5}/5")), None);
        // Oracle's sparse text (and that JSON as an array).
        assert_eq!(
            some(pg, &s, json!("[5,[1,3],[1.5,2]]")),
            Some(json!("{2:1.5,4:2}/5"))
        );
        assert_eq!(
            some(pg, &s, json!([5, [1, 3], [1.5, 2]])),
            Some(json!("{2:1.5,4:2}/5"))
        );
        assert_eq!(
            some(pg, &typed("s", "sparsevec"), json!([1, 0])),
            Some(json!("{1:1}/2"))
        );
        // Qdrant's sparse vector (as JSON or as its text), with the
        // column's dimensions.
        let qd = json!({"indices": [1, 3], "values": [1.5, 2]});
        assert_eq!(some(pg, &s, qd.clone()), Some(json!("{2:1.5,4:2}/5")));
        assert_eq!(
            some(pg, &s, json!(qd.to_string())),
            Some(json!("{2:1.5,4:2}/5"))
        );
        assert_eq!(
            some(pg, &typed("s", "sparsevec"), qd),
            Some(json!("{2:1.5,4:2}/4"))
        );
        // Zeros and ones into bit(n), as a result (`bit`) or a describe
        // (`bit(4)`) names it; CockroachDB's BIT too.
        for ty in ["bit(4)", "bit", "bit varying(8)", "varbit"] {
            assert_eq!(
                some(pg, &typed("b", ty), json!([1, 0, 1, 1])),
                Some(json!("1011")),
                "{ty}"
            );
        }
        assert_eq!(
            some(pg, &typed("b", "bit(4)"), json!("[0,1,1,0]")),
            Some(json!("0110"))
        );
        assert_eq!(some(pg, &typed("b", "bit(4)"), json!("1011")), None);
        assert_eq!(some(pg, &typed("b", "bit(2)"), json!([1, 2])), None);
        assert_eq!(
            some(Variant::Cockroach, &typed("b", "BIT(2)"), json!([1, 0])),
            Some(json!("10"))
        );
        // H2's BIT is a boolean.
        assert_eq!(some(Variant::H2, &typed("b", "BIT"), json!([1, 0])), None);
        // Dense vector types and json take the value's own literal.
        for ty in [
            "vector(3)",
            "halfvec(3)",
            "extensions.vector(3)",
            "jsonb",
            "json",
            "text",
            "",
        ] {
            assert_eq!(some(pg, &typed("v", ty), json!([1, 2.5, 3])), None, "{ty}");
        }
        assert_eq!(
            some(Variant::Cockroach, &typed("v", "VECTOR(3)"), json!([1, 2])),
            None
        );
        assert_eq!(
            some(
                Variant::RisingWave,
                &typed("v", "vector(3)"),
                json!("[1,2]")
            ),
            None
        );
        // A JSON array into a PostgreSQL array: `{…}`, numbers as they came.
        let a = typed("a", "real[]");
        assert_eq!(some(pg, &a, json!([1, 2.5, -3])), Some(json!("{1,2.5,-3}")));
        assert_eq!(some(pg, &a, json!("[1,2.5]")), Some(json!("{1,2.5}")));
        assert_eq!(some(pg, &a, json!("{1,2.5}")), None);
        assert_eq!(
            some(pg, &typed("a", "_int8"), json!([9007199254740993u64, null])),
            Some(json!("{9007199254740993,NULL}"))
        );
        assert_eq!(
            some(pg, &typed("a", "text[]"), json!(["a", "b \"c\" \\", true])),
            Some(json!(r#"{"a","b \"c\" \\",true}"#))
        );
        assert_eq!(
            some(pg, &typed("a", "integer[]"), json!([[1, 2], [3, 4]])),
            Some(json!("{{1,2},{3,4}}"))
        );
        assert_eq!(some(Variant::Redshift, &a, json!([1, 2])), None);
        // CrateDB: a vector sent as text into FLOAT_VECTOR is the array
        // (its numbers as written); a result's `float_vector(2)`, a
        // describe's `FLOAT_VECTOR(2)`, another engine's vector column.
        let cr = Variant::CrateDb;
        for c in [
            typed("v", "FLOAT_VECTOR(2)"),
            typed("v", "float_vector(2)"),
            typed("v", "VECTOR(2, FLOAT32)")
                .with_vector(VectorMeta::dense(Some(2), VectorElement::F32)),
        ] {
            assert_eq!(
                some(cr, &c, json!("[1.0,2.5]")),
                Some(json!([1.0, 2.5])),
                "{c:?}"
            );
            assert_eq!(
                some(cr, &c, json!("{\"1.0\",\"2.5\"}")),
                Some(json!([1, 2.5]))
            );
            assert_eq!(some(cr, &c, json!([1, 2])), None);
            assert_eq!(some(cr, &c, json!("text")), None);
        }
        assert_eq!(
            some(
                cr,
                &typed("a", "ARRAY(BIGINT)"),
                json!("[9007199254740993]")
            ),
            Some(json!([9007199254740993u64]))
        );
        assert_eq!(
            some(cr, &typed("a", "_int8"), json!("[1,2]")),
            Some(json!([1, 2]))
        );
        // A JSON array into CrateDB text: its text, quoted.
        assert_eq!(
            some(cr, &typed("t", "TEXT"), json!([1, 2])),
            Some(json!("[1,2]"))
        );
        assert_eq!(some(cr, &typed("o", "OBJECT"), json!([1, 2])), None);
        // Untyped (no type, no mark): as it is.
        assert_eq!(some(cr, &typed("v", ""), json!("[1,2]")), None);
    }

    #[test]
    fn typed_rows_and_pairs_change_only_what_their_type_says() {
        let cols = [
            typed("id", "int4"),
            typed("s", "sparsevec(3)"),
            typed("b", "bit"),
        ];
        let rows = vec![vec![json!(1), json!([0, 2, 0]), json!([1, 1, 0])]];
        let out = typed_rows(Variant::Postgres, &cols, &rows);
        assert_eq!(out[0], vec![json!(1), json!("{2:2}/3"), json!("110")]);
        // Nothing to change: the same rows.
        let plain = vec![vec![json!(1), json!("{2:2}/3"), json!("110")]];
        assert!(matches!(
            typed_rows(Variant::Postgres, &cols, &plain),
            std::borrow::Cow::Borrowed(_)
        ));
        // More cells than types: the rest as they are.
        let wide = vec![vec![json!(1), json!([0, 2, 0]), json!([1]), json!([1, 0])]];
        assert_eq!(
            typed_rows(Variant::Postgres, &cols, &wide)[0][3],
            json!([1, 0])
        );
        let mut pairs = vec![
            ("b".to_string(), json!([0, 1])),
            ("x".to_string(), json!([0, 1])),
        ];
        typed_pairs(Variant::Postgres, &cols, &mut pairs);
        assert_eq!(pairs[0].1, json!("01"));
        assert_eq!(pairs[1].1, json!([0, 1]));
    }

    /// A table from pgvector on a variant without vectors (a conversion
    /// within the family keeps its types) is refused with the reason, not
    /// scripted with pgvector's syntax; a vector type the variant lacks too.
    #[test]
    fn variants_without_the_type_refuse_the_table() {
        let mut t = table();
        t.indexes
            .push(ix("i", &["v"], vix(Some("hnsw"), Some("cosine"), &[])));
        for v in [
            Variant::Materialize,
            Variant::H2,
            Variant::Yellowbrick,
            Variant::Redshift,
        ] {
            let why = table_refusal(v, &t, true, true).unwrap();
            assert!(
                why.contains("no tiene vectores") && why.contains("«v»"),
                "{v:?}: {why}"
            );
            let only_index = TableSchema {
                columns: vec![col("v", "real[]")],
                ..t.clone()
            };
            let why = table_refusal(v, &only_index, true, true).unwrap();
            assert!(why.contains("índices vectoriales"), "{v:?}: {why}");
        }
        assert!(table_refusal(Variant::Postgres, &t, true, true).is_none());
        // CockroachDB has no sparse vectors; CrateDB's need their dimension.
        let why = table_refusal(Variant::Cockroach, &t, true, false).unwrap();
        assert!(why.contains("sparsevec(5)"), "{why}");
        let crate_t = TableSchema {
            columns: vec![col("id", "integer"), col("v", "vector")],
            ..Default::default()
        };
        assert!(table_refusal(Variant::CrateDb, &crate_t, true, false).is_some());
        // The driver's DDL says it.
        let d = crate::drivers()
            .into_iter()
            .find(|d| d.info().id == "materialize")
            .unwrap();
        let e = d
            .table_ddl(
                &t,
                dbine_driver::DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(
            e.to_string().contains("Materialize no tiene vectores"),
            "{e}"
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
            schema: Some("public".into()),
            name: "items".into(),
        }
    }

    fn req(query: VectorQuery) -> VectorSearch {
        VectorSearch {
            column: "embedding".into(),
            query,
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

    fn dense(v: &[f64]) -> VectorQuery {
        VectorQuery::Dense { values: v.to_vec() }
    }

    fn where_is_null(base: &str) -> dbine_driver::Result<String> {
        Ok(format!("{base}\nWHERE \"cat\" IS NULL"))
    }

    #[test]
    fn pgvector_orders_by_the_operator_of_the_metric() {
        let mut r = req(dense(&[1.0, 2.5, -3.0]));
        let s = search(Variant::Postgres, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, (\"embedding\" <=> '[1,2.5,-3]') AS distance FROM \"public\".\"items\"\nORDER BY \"embedding\" <=> '[1,2.5,-3]'\nLIMIT 5"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        for (m, op) in [("l2", "<->"), ("ip", "<#>"), ("l1", "<+>")] {
            r.metric = Some(m.into());
            let s = search(Variant::Postgres, &target(), &r, &where_is_null).unwrap();
            assert!(
                s.text
                    .contains(&format!("ORDER BY \"embedding\" {op} '[1,2.5,-3]'")),
                "{m}"
            );
        }
    }

    #[test]
    fn filters_and_threshold_wrap_the_nearest() {
        let mut r = req(dense(&[1.0]));
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        r.threshold = Some(0.25);
        let s = search(Variant::Postgres, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, (\"embedding\" <=> '[1]') AS distance FROM \"public\".\"items\"\nWHERE \"cat\" IS NULL\nORDER BY \"embedding\" <=> '[1]'\nLIMIT 5\n) AS nearest\nWHERE distance <= 0.25\nORDER BY distance"
        );
    }

    #[test]
    fn sparse_and_bit_queries_use_their_own_text() {
        let mut r = req(VectorQuery::Sparse {
            indices: vec![0, 3],
            values: vec![0.5, 2.0],
            dims: Some(5),
        });
        let s = search(Variant::Postgres, &target(), &r, &where_is_null).unwrap();
        assert!(s.text.contains("<=> '{1:0.5,4:2}/5'"), "{}", s.text);
        r.query = dense(&[1.0, 0.0, 1.0]);
        r.metric = Some("hamming".into());
        let s = search(Variant::Postgres, &target(), &r, &where_is_null).unwrap();
        assert!(s.text.contains("<~> '101'"), "{}", s.text);
    }

    #[test]
    fn cockroach_and_risingwave_take_their_metrics_only() {
        let mut r = req(dense(&[1.0]));
        r.metric = Some("l1".into());
        assert!(search(Variant::Cockroach, &target(), &r, &where_is_null).is_err());
        search(Variant::RisingWave, &target(), &r, &where_is_null).unwrap();
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: None,
        };
        r.metric = None;
        assert!(search(Variant::Cockroach, &target(), &r, &where_is_null).is_err());
    }

    #[test]
    fn cratedb_matches_with_knn_and_scores_higher_closer() {
        let mut r = req(dense(&[1.0, 2.5]));
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        let s = search(Variant::CrateDb, &target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, _score AS score FROM \"public\".\"items\"\nWHERE KNN_MATCH(\"embedding\", [1,2.5], 5)\n  AND (\"cat\" IS NULL)\nORDER BY _score DESC\nLIMIT 5"
        );
        assert!(s.higher_is_closer);
        r.metric = Some("cosine".into());
        assert!(search(Variant::CrateDb, &target(), &r, &where_is_null).is_err());
    }

    /// CrateDB's own condition goes before the grid's, which comes from
    /// the browse only when it starts with the search's own query: a
    /// table name with a line break stays in its quotes, and a browse
    /// that doesn't start with it is refused.
    #[test]
    fn cratedb_takes_the_grids_condition_only_after_its_query() {
        let mut r = req(dense(&[1.0, 2.5]));
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        let odd = ObjectRef {
            kind: "table".into(),
            schema: Some("doc".into()),
            name: "t\nx".into(),
        };
        let filtered = |q: &str| {
            dbine_driver::filter::insert_where(q, "\"cat\" IS NULL")
                .ok_or_else(|| dbine_driver::Error::Unsupported("x".into()))
        };
        let s = search(Variant::CrateDb, &odd, &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, _score AS score FROM \"doc\".\"t\nx\"\nWHERE KNN_MATCH(\"embedding\", [1,2.5], 5)\n  AND (\"cat\" IS NULL)\nORDER BY _score DESC\nLIMIT 5"
        );
        let elsewhere = |_: &str| Ok("SELECT * FROM \"x\"\nWHERE \"cat\" IS NULL".to_string());
        assert!(search(Variant::CrateDb, &target(), &r, &elsewhere).is_err());
    }

    #[test]
    fn engines_without_vectors_have_no_search() {
        assert!(search_spec(Variant::Redshift).is_none());
        assert!(search(
            Variant::Materialize,
            &target(),
            &req(dense(&[1.0])),
            &where_is_null
        )
        .is_err());
        assert!(search_spec(Variant::Postgres).unwrap().sparse);
    }
}
