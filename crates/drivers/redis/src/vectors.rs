//! Vectors (embeddings) in Redis and the servers that speak its protocol.
//!
//! - **Search indexes** (`FT.*`: RediSearch in Redis Stack and Redis 8,
//!   valkey-search, Dragonfly): a `VECTOR` field of an index over hashes is
//!   a packed blob of its `TYPE` (`FLOAT32`, `FLOAT64`, `FLOAT16`,
//!   `BFLOAT16`, `INT8`, `UINT8`), and of an index over JSON documents an
//!   array. [`FtIndex`] is one index as `FT.INFO` describes it (each server
//!   words it its own way), and gives back its `FT.CREATE`.
//! - **Vector sets** (Redis 8): a key of type `vectorset`, its elements with
//!   a vector each (`VEMB`) and JSON attributes (`VGETATTR`).
//!
//! DBine shows a vector as its canonical text (`[0.1,0.2,0.3]`, see
//! [`dbine_driver::vector`]): a blob is decoded by the `TYPE` of the index
//! that covers its key, and a vector edited in the grid is written back as
//! that blob, in a double-quoted argument with `\xHH` escapes.
//!
//! DBine spells a vector field's type `VECTOR(3, FLOAT32)` (dimension and
//! element type), in describes, the designer and transfers.

use crate::shape::text_of;
use dbine_driver::vector::{self, metric, param};
use dbine_driver::{VectorElement, VectorIndex, VectorMeta};
use redis::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The element type of a vector field (`TYPE` in `FT.CREATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VType {
    #[default]
    F32,
    F64,
    F16,
    Bf16,
    I8,
    U8,
}

impl VType {
    pub const ALL: [VType; 6] = [
        VType::F32,
        VType::F64,
        VType::F16,
        VType::Bf16,
        VType::I8,
        VType::U8,
    ];

    /// `FLOAT32`, `float64`, `fp16`, `bfloat16`, `int8`, `uint8`…
    pub fn parse(s: &str) -> Option<VType> {
        Some(match s.trim().to_ascii_uppercase().as_str() {
            "FLOAT32" | "FP32" | "F32" => VType::F32,
            "FLOAT64" | "FP64" | "F64" => VType::F64,
            "FLOAT16" | "FP16" | "F16" => VType::F16,
            "BFLOAT16" | "BF16" => VType::Bf16,
            "INT8" | "I8" => VType::I8,
            "UINT8" | "U8" => VType::U8,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            VType::F32 => "FLOAT32",
            VType::F64 => "FLOAT64",
            VType::F16 => "FLOAT16",
            VType::Bf16 => "BFLOAT16",
            VType::I8 => "INT8",
            VType::U8 => "UINT8",
        }
    }

    pub fn element(self) -> VectorElement {
        match self {
            VType::F32 => VectorElement::F32,
            VType::F64 => VectorElement::F64,
            VType::F16 => VectorElement::F16,
            VType::Bf16 => VectorElement::Bf16,
            VType::I8 => VectorElement::I8,
            VType::U8 => VectorElement::U8,
        }
    }

    /// A blob of this type as the canonical vector text; `None` when its
    /// length isn't `dims` elements of it (`dims` `None`: any length).
    pub fn decode(self, b: &[u8], dims: Option<u32>) -> Option<String> {
        let size = match self {
            VType::F32 => 4,
            VType::F64 => 8,
            VType::F16 | VType::Bf16 => 2,
            VType::I8 | VType::U8 => 1,
        };
        if b.is_empty() || dims.is_some_and(|d| d as usize * size != b.len()) {
            return None;
        }
        Some(match self {
            VType::F32 => vector::text(vector::from_f32_le(b)?),
            VType::F64 => vector::text(vector::from_f64_le(b)?),
            VType::F16 => vector::text(vector::from_f16_le(b)?),
            VType::Bf16 => vector::text(vector::from_bf16_le(b)?),
            VType::I8 => vector::text(vector::from_i8(b)),
            VType::U8 => vector::text(vector::from_u8(b)),
        })
    }

    /// The blob of these numbers.
    pub fn encode(self, v: &[f64]) -> Vec<u8> {
        match self {
            VType::F32 => vector::to_f32_le(v),
            VType::F64 => vector::to_f64_le(v),
            VType::F16 => vector::to_f16_le(v),
            VType::Bf16 => vector::to_bf16_le(v),
            VType::I8 => vector::to_i8(v),
            VType::U8 => vector::to_u8(v),
        }
    }
}

/// `VECTOR(3, FLOAT32)`.
pub fn spell(dims: u32, t: VType) -> String {
    format!("VECTOR({dims}, {})", t.name())
}

/// A vector type as typed in the designer or read from another engine:
/// `VECTOR(3, FLOAT32)`, `vector(3)` (float32), `vector(3, int8)`,
/// `vector<float, 3>` (Cassandra), `VECTOR(FLOAT32, 3)` (Oracle)… The
/// dimension, when it says one, and the element type.
pub fn parse_spelling(s: &str) -> Option<(Option<u32>, VType)> {
    let t = s.trim();
    let lower = t.to_ascii_lowercase();
    // pgvector's halfvec and libSQL's F32_BLOB too.
    let (rest, mut ty) = if let Some(r) = lower.strip_prefix("halfvec") {
        (r, VType::F16)
    } else if let Some(r) = lower.strip_prefix("f32_blob") {
        (r, VType::F32)
    } else {
        (lower.strip_prefix("vector")?, VType::F32)
    };
    let inner = rest
        .trim()
        .strip_prefix(['(', '<'])
        .and_then(|r| r.strip_suffix([')', '>']))
        .unwrap_or("");
    let mut dims = None;
    for part in inner.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Ok(n) = part.parse::<u32>() {
            dims = Some(n);
        } else if let Some(v) = VType::parse(part) {
            ty = v;
        } else {
            match part {
                "float" | "real" | "float4" => ty = VType::F32,
                "double" | "float8" => ty = VType::F64,
                "tinyint" => ty = VType::I8,
                "*" => {}
                _ => return None,
            }
        }
    }
    if !rest.trim().is_empty() && inner.is_empty() && !rest.trim().starts_with(['(', '<']) {
        return None;
    }
    Some((dims, ty))
}

/// A vector value of a script or a cell (a JSON array of numbers, or text
/// that holds one) as the blob of `t`.
#[cfg(test)]
pub fn pack(v: &serde_json::Value, t: VType) -> Option<Vec<u8>> {
    vector::parse_value(v).map(|n| t.encode(&n))
}

/// Bytes as a double-quoted editor argument (`"\x00\x00\x80?"`): printable
/// ASCII as it is, everything else as `\xHH`.
pub fn quote_bytes(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 4 + 2);
    s.push('"');
    for &c in b {
        match c {
            b'"' => s.push_str("\\\""),
            b'\\' => s.push_str("\\\\"),
            0x20..=0x7e => s.push(c as char),
            _ => s.push_str(&format!("\\x{c:02x}")),
        }
    }
    s.push('"');
    s
}

/// One vector field of a search index.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FtVector {
    /// `HNSW`, `FLAT`, `SVS-VAMANA`.
    pub algorithm: String,
    pub ty: VType,
    pub dims: u32,
    /// `COSINE`, `L2`, `IP`.
    pub metric: String,
    /// Build and search settings, as `FT.CREATE` names them (`M`,
    /// `EF_CONSTRUCTION`, `EF_RUNTIME`, `COMPRESSION`…), in order.
    pub params: Vec<(String, String)>,
}

impl FtVector {
    pub fn meta(&self) -> VectorMeta {
        VectorMeta::dense(Some(self.dims), self.ty.element())
    }

    /// As [`dbine_driver::IndexDef::vector`] has it: lower-case algorithm,
    /// standard metric and parameter names.
    pub fn index(&self) -> VectorIndex {
        VectorIndex {
            algorithm: Some(self.algorithm.to_ascii_lowercase()),
            metric: Some(metric_std(&self.metric)),
            params: self
                .params
                .iter()
                .map(|(k, v)| (param_std(k), v.clone()))
                .collect(),
        }
    }

    /// From an [`IndexDef::vector`](dbine_driver::IndexDef::vector) and the
    /// field's type.
    pub fn from_index(v: &VectorIndex, ty: VType, dims: u32) -> Result<FtVector, String> {
        let algorithm = v
            .algorithm
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or("hnsw")
            .to_ascii_uppercase();
        if !matches!(algorithm.as_str(), "HNSW" | "FLAT" | "SVS-VAMANA") {
            return Err(format!(
                "Redis no tiene el algoritmo «{algorithm}»: HNSW, FLAT o SVS-VAMANA"
            ));
        }
        let metric = match v.metric.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            None => "COSINE".to_string(),
            Some(m) => metric_ft(m).ok_or_else(|| {
                format!("Redis no tiene la distancia «{m}»: coseno (COSINE), euclídea (L2) o producto interno (IP)")
            })?,
        };
        let mut params: Vec<(String, String)> = v
            .params
            .iter()
            .filter(|(_, val)| !val.trim().is_empty())
            .map(|(k, val)| (param_ft(k), val.trim().to_string()))
            .collect();
        // In the order FT.INFO lists them, so what is read and what is
        // made compare alike.
        let rank = |k: &str| {
            VECTOR_PARAMS
                .iter()
                .position(|p| p.eq_ignore_ascii_case(k))
                .unwrap_or(VECTOR_PARAMS.len())
        };
        params.sort_by_key(|(k, _)| rank(k));
        Ok(FtVector {
            algorithm,
            ty,
            dims,
            metric,
            params,
        })
    }
}

/// `COSINE` → `cosine`, `L2` → `l2`, `IP` → `ip`.
fn metric_std(m: &str) -> String {
    match m.to_ascii_uppercase().as_str() {
        "COSINE" => metric::COSINE.into(),
        "L2" => metric::L2.into(),
        "IP" => metric::IP.into(),
        other => other.to_ascii_lowercase(),
    }
}

/// A standard metric (or Redis' own) as `DISTANCE_METRIC`.
fn metric_ft(m: &str) -> Option<String> {
    let m = m.trim().to_ascii_lowercase();
    Some(
        match m.as_str() {
            "cosine" => "COSINE",
            "l2" | "euclidean" => "L2",
            "ip" | "dot" | "dot_product" | "inner_product" => "IP",
            _ => return None,
        }
        .into(),
    )
}

/// A build parameter's `FT.CREATE` name as the standard one, or the
/// engine's in lower case.
fn param_std(k: &str) -> String {
    match k.to_ascii_uppercase().as_str() {
        "M" => param::M.into(),
        "EF_CONSTRUCTION" => param::EF_CONSTRUCTION.into(),
        "COMPRESSION" => param::QUANTIZATION.into(),
        other => other.to_ascii_lowercase(),
    }
}

/// A standard (or engine) parameter name as `FT.CREATE` writes it.
fn param_ft(k: &str) -> String {
    match k.trim().to_ascii_lowercase().as_str() {
        "m" => "M".into(),
        "ef_construction" => "EF_CONSTRUCTION".into(),
        "quantization" => "COMPRESSION".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// Vector settings `FT.CREATE` takes, as `FT.INFO` names them (lower
/// case); the rest of what `FT.INFO` says (sizes, memory) isn't one.
const VECTOR_PARAMS: &[&str] = &[
    "m",
    "ef_construction",
    "ef_runtime",
    "epsilon",
    "initial_cap",
    "block_size",
    "graph_max_degree",
    "construction_window_size",
    "search_window_size",
    "compression",
    "training_threshold",
    "reduce",
    "leanvec_dim",
];

/// One field of a search index.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FtField {
    /// The hash field or the JSONPath (`$.emb`).
    pub identifier: String,
    /// Its name in queries and results (`AS`).
    pub attribute: String,
    /// `TEXT`, `TAG`, `NUMERIC`, `GEO`, `GEOSHAPE`, `VECTOR`.
    pub kind: String,
    pub vector: Option<FtVector>,
    /// The rest of a non-vector field's `FT.CREATE` arguments (`WEIGHT 2`,
    /// `SEPARATOR ;`, `SORTABLE`…).
    pub args: Vec<String>,
}

impl FtField {
    /// The type as DBine shows it: `TEXT`, `TAG`… or `VECTOR(3, FLOAT32)`.
    pub fn data_type(&self) -> String {
        match &self.vector {
            Some(v) => spell(v.dims, v.ty),
            None => self.kind.clone(),
        }
    }

    pub fn is(&self, name: &str) -> bool {
        self.attribute == name || self.identifier == name
    }
}

/// A search index, as `FT.INFO` describes it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FtIndex {
    pub name: String,
    /// Over JSON documents (`ON JSON`), not hashes.
    pub on_json: bool,
    /// Key prefixes it covers (empty, or `""`: every key).
    pub prefixes: Vec<String>,
    pub filter: Option<String>,
    /// Index-wide `FT.CREATE` options before `SCHEMA`, as it takes them
    /// (`LANGUAGE spanish`, `SCORE 0.5`, `NOOFFSETS`, `STOPWORDS 2 a b`…):
    /// those that aren't the server's default.
    pub options: Vec<String>,
    pub fields: Vec<FtField>,
}

/// valkey-search's defaults for a text index, which its `FT.INFO` lists
/// whether set or not.
const VALKEY_PUNCTUATION: &str = ",.<>{}[]\"':;!@#$%^&*()-+=~/\\|?";
const VALKEY_STOPWORDS: &[&str] = &[
    "a", "is", "the", "an", "and", "are", "as", "at", "be", "but", "by", "for", "if", "in", "into",
    "it", "no", "not", "of", "on", "or", "such", "that", "their", "then", "there", "these", "they",
    "this", "to", "was", "will", "with",
];

/// Index-wide flags, in the order `FT.CREATE` lists them.
const INDEX_FLAGS: &[&str] = &["MAXTEXTFIELDS", "NOOFFSETS", "NOHL", "NOFIELDS", "NOFREQS"];

/// The index-wide options of `FT.INFO`'s reply (`top`, and its
/// `index_definition`, `def`) that aren't the server's default, as
/// `FT.CREATE` takes them.
fn index_options(top: &[(String, &Value)], def: &[(String, &Value)]) -> Vec<String> {
    let mut o: Vec<String> = Vec::new();
    let mut push = |k: &str, v: String| {
        o.push(k.to_string());
        o.push(v);
    };
    // RediSearch and Dragonfly say it in the definition, valkey-search at
    // the top.
    if let Some(l) = text(def, "default_language")
        .or_else(|| text(top, "language"))
        .filter(|l| !l.eq_ignore_ascii_case("english"))
    {
        push("LANGUAGE", l);
    }
    if let Some(f) = text(def, "language_field").filter(|f| f != "__language") {
        push("LANGUAGE_FIELD", f);
    }
    if let Some(sc) = get(def, "default_score")
        .map(number)
        .filter(|sc| sc.parse::<f64>().map_or(!sc.is_empty(), |x| x != 1.0))
    {
        push("SCORE", sc);
    }
    if let Some(f) = text(def, "score_field").filter(|f| f != "__score") {
        push("SCORE_FIELD", f);
    }
    if let Some(f) = text(def, "payload_field").filter(|f| f != "__payload") {
        push("PAYLOAD_FIELD", f);
    }
    if let Some(p) = text(top, "punctuation").filter(|p| p != VALKEY_PUNCTUATION) {
        push("PUNCTUATION", p);
    }
    if let Some(n) = text(top, "min_stem_size").filter(|n| n != "4") {
        push("MINSTEMSIZE", n);
    }
    let flags: Vec<String> = get(top, "index_options")
        .map(items)
        .unwrap_or_default()
        .into_iter()
        .map(|f| text_of(f).to_ascii_uppercase())
        .collect();
    let valkey_no_offsets = text(top, "with_offsets").is_some_and(|w| w == "0");
    for f in INDEX_FLAGS {
        if flags.iter().any(|x| x == f) || (*f == "NOOFFSETS" && valkey_no_offsets) {
            o.push(f.to_string());
        }
    }
    // Stop words: RediSearch and Dragonfly list them only when set,
    // valkey-search always.
    let words = |k: &str| {
        get(top, k).map(|v| {
            items(v)
                .into_iter()
                .map(text_of)
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
        })
    };
    let stop = match (words("stopwords_list"), words("stop_words")) {
        (Some(w), _) => Some(w),
        (None, Some(w)) => {
            let mut a: Vec<&str> = w.iter().map(String::as_str).collect();
            let mut b = VALKEY_STOPWORDS.to_vec();
            a.sort_unstable();
            b.sort_unstable();
            (a != b).then_some(w)
        }
        _ => None,
    };
    // In order: the servers keep them in a set (Dragonfly lists them in
    // another order each time), and two lists that differ only in order
    // are the same.
    if let Some(mut w) = stop {
        w.sort_unstable();
        o.push("STOPWORDS".into());
        o.push(w.len().to_string());
        o.extend(w);
    }
    o
}

/// Flags RediSearch lists bare among a field's attributes (RESP2).
const FLAGS: &[&str] = &[
    "SORTABLE",
    "UNF",
    "NOSTEM",
    "NOINDEX",
    "CASESENSITIVE",
    "WITHSUFFIXTRIE",
    "INDEXEMPTY",
    "INDEXMISSING",
];

fn items(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) | Value::Set(a) => a.iter().collect(),
        Value::Map(m) => m.iter().flat_map(|(k, v)| [k, v]).collect(),
        Value::Attribute { data, .. } => items(data),
        _ => Vec::new(),
    }
}

/// A reply's `key value` pairs (RESP2 flat array or RESP3 map), keys in
/// lower case; with `flags`, bare flag words are kept apart.
fn pairs(v: &Value, flags: bool) -> (Vec<(String, &Value)>, Vec<String>) {
    let mut out = Vec::new();
    let mut found = Vec::new();
    if let Value::Map(m) = v {
        for (k, val) in m {
            out.push((text_of(k).to_ascii_lowercase(), val));
        }
        return (out, found);
    }
    let list = items(v);
    let mut i = 0;
    while i < list.len() {
        let k = text_of(list[i]);
        if flags && FLAGS.contains(&k.to_ascii_uppercase().as_str()) {
            found.push(k.to_ascii_uppercase());
            i += 1;
            continue;
        }
        if let Some(val) = list.get(i + 1) {
            out.push((k.to_ascii_lowercase(), *val));
        }
        i += 2;
    }
    (out, found)
}

fn get<'a>(pairs: &'a [(String, &'a Value)], k: &str) -> Option<&'a Value> {
    pairs.iter().find(|(n, _)| n == k).map(|(_, v)| *v)
}

fn text(pairs: &[(String, &Value)], k: &str) -> Option<String> {
    get(pairs, k).map(text_of).filter(|s| !s.is_empty())
}

/// A number from `FT.INFO` as `FT.CREATE` takes it (`"0.01"`, `16`).
fn number(v: &Value) -> String {
    match v {
        Value::Double(f) => f.to_string(),
        other => text_of(other),
    }
}

impl FtIndex {
    /// `FT.INFO <name>`'s reply, in RediSearch's words (Redis Stack, Redis
    /// 8, Dragonfly) or valkey-search's. `None` when it isn't one.
    pub fn from_info(name: &str, reply: &Value) -> Option<FtIndex> {
        let (top, _) = pairs(reply, false);
        let def = get(&top, "index_definition")?;
        let (def, _) = pairs(def, false);
        let on_json = text(&def, "key_type").is_some_and(|k| k.eq_ignore_ascii_case("json"));
        let prefixes = get(&def, "prefixes")
            .map(|p| match p {
                Value::Array(_) | Value::Set(_) => items(p).into_iter().map(text_of).collect(),
                other => vec![text_of(other)],
            })
            .unwrap_or_default();
        let filter = text(&def, "filter");
        let options = index_options(&top, &def);
        let mut fields = Vec::new();
        for a in get(&top, "attributes").map(items).unwrap_or_default() {
            if let Some(f) = field(a) {
                fields.push(f);
            }
        }
        Some(FtIndex {
            name: text(&top, "index_name").unwrap_or_else(|| name.to_string()),
            on_json,
            prefixes,
            filter,
            options,
            fields,
        })
    }

    /// The attributes of the vector fields whose settings `FT.INFO`
    /// doesn't report (RediSearch before 2.8): their `FT.CREATE` needs them
    /// written in.
    pub fn unreported_vectors(&self) -> Vec<&str> {
        self.fields
            .iter()
            .filter(|f| f.kind == "VECTOR" && f.vector.is_none())
            .map(|f| f.attribute.as_str())
            .collect()
    }

    /// Whether the index covers `key` (by its prefixes).
    pub fn covers(&self, key: &[u8]) -> bool {
        self.prefixes.is_empty() || self.prefixes.iter().any(|p| key.starts_with(p.as_bytes()))
    }

    /// The vector field named `name` (hash field or attribute).
    pub fn vector_field(&self, name: &str) -> Option<&FtVector> {
        self.fields
            .iter()
            .find(|f| f.is(name))
            .and_then(|f| f.vector.as_ref())
    }

    /// The vector field stored in the hash field `name` (its identifier).
    pub fn hash_vector_field(&self, name: &str) -> Option<&FtVector> {
        self.fields
            .iter()
            .find(|f| f.identifier == name)
            .and_then(|f| f.vector.as_ref())
    }

    /// Whether `other` takes the same documents the same way: what the
    /// scripts need of an index (where it searches, its fields and their
    /// vector types).
    pub fn same_shape(&self, other: &FtIndex) -> bool {
        let fields = |i: &FtIndex| {
            i.fields
                .iter()
                .map(|f| {
                    (
                        f.identifier.clone(),
                        f.attribute.clone(),
                        f.vector.as_ref().map(|v| (v.ty, v.dims)),
                    )
                })
                .collect::<Vec<_>>()
        };
        self.on_json == other.on_json
            && self.prefixes == other.prefixes
            && fields(self) == fields(other)
    }

    /// `FT.CREATE`'s arguments (the command name first).
    pub fn create_args(&self) -> Vec<String> {
        let mut a = vec![
            "FT.CREATE".to_string(),
            self.name.clone(),
            "ON".into(),
            if self.on_json { "JSON" } else { "HASH" }.into(),
        ];
        let prefixes: Vec<&String> = self.prefixes.iter().filter(|p| !p.is_empty()).collect();
        if !prefixes.is_empty() {
            a.push("PREFIX".into());
            a.push(prefixes.len().to_string());
            a.extend(prefixes.into_iter().cloned());
        }
        if let Some(f) = &self.filter {
            a.push("FILTER".into());
            a.push(f.clone());
        }
        a.extend(self.options.iter().cloned());
        a.push("SCHEMA".into());
        for f in &self.fields {
            a.push(f.identifier.clone());
            if f.attribute != f.identifier && !f.attribute.is_empty() {
                a.push("AS".into());
                a.push(f.attribute.clone());
            }
            match &f.vector {
                Some(v) => {
                    a.push("VECTOR".into());
                    a.push(v.algorithm.clone());
                    let mut p = vec![
                        "TYPE".to_string(),
                        v.ty.name().into(),
                        "DIM".into(),
                        v.dims.to_string(),
                        "DISTANCE_METRIC".into(),
                        v.metric.clone(),
                    ];
                    for (k, val) in &v.params {
                        p.push(k.clone());
                        p.push(val.clone());
                    }
                    a.push(p.len().to_string());
                    a.extend(p);
                }
                None => {
                    a.push(f.kind.clone());
                    a.extend(f.args.iter().cloned());
                }
            }
        }
        a
    }

    /// The `FT.CREATE` line, as the editor runs it.
    pub fn create_command(&self) -> String {
        crate::ddl::line_of(&self.create_args())
    }

    /// The index's definition: the `FT.CREATE` that makes it, and a `#`
    /// line naming the vector fields whose settings `FT.INFO` doesn't
    /// report (each as the console writes it: a line break in a name
    /// stays in the comment).
    pub fn definition(&self) -> String {
        let mut s = self.create_command();
        let unknown: Vec<String> = self
            .unreported_vectors()
            .into_iter()
            .map(crate::command::quote_arg)
            .collect();
        if !unknown.is_empty() {
            s.push_str(&format!(
                "\n# FT.INFO de este servidor no informa la configuración de {}: completá su algoritmo, TYPE, DIM y DISTANCE_METRIC antes de ejecutarlo.",
                unknown.join(", ")
            ));
        }
        s
    }
}

/// One attribute of `FT.INFO`.
fn field(a: &Value) -> Option<FtField> {
    // valkey-search: every attribute is a pair (its flags are 0/1 values)
    // and `index` holds a vector's settings; RediSearch lists its flags
    // bare (RESP2) or in `flags` (RESP3).
    let valkey = items(a)
        .iter()
        .any(|x| text_of(x).eq_ignore_ascii_case("user_indexed_memory"));
    let (p, mut flags) = pairs(a, !valkey);
    let identifier = text(&p, "identifier")?;
    let attribute = text(&p, "attribute").unwrap_or_else(|| identifier.clone());
    let kind = text(&p, "type")?.to_ascii_uppercase();
    if let Some(Value::Array(list)) = get(&p, "flags") {
        flags.extend(list.iter().map(|f| text_of(f).to_ascii_uppercase()));
    }
    let on = |k: &str| get(&p, k).is_some_and(|v| matches!(text_of(v).as_str(), "1" | "true"));
    if valkey {
        for (k, flag) in [
            ("casesensitive", "CASESENSITIVE"),
            ("no_stem", "NOSTEM"),
            ("with_suffix_trie", "WITHSUFFIXTRIE"),
        ] {
            if on(k) {
                flags.push(flag.into());
            }
        }
    }
    let mut f = FtField {
        identifier,
        attribute,
        kind: kind.clone(),
        ..Default::default()
    };
    if kind == "VECTOR" {
        // Kept without its settings where FT.INFO doesn't report them
        // (RediSearch before 2.8): a VECTOR field of unknown type.
        f.vector = match get(&p, "index") {
            Some(ix) => valkey_vector(ix),
            None => redisearch_vector(&p),
        };
        return Some(f);
    }
    // A non-vector field's arguments, as FT.CREATE takes them (Dragonfly
    // writes the weight `1.000000`).
    if let Some(w) = get(&p, "weight")
        .map(number)
        .filter(|w| w.parse::<f64>().map_or(!w.is_empty(), |x| x != 1.0))
    {
        f.args.extend(["WEIGHT".into(), w]);
    }
    if let Some(s) = text(&p, "separator").filter(|s| s != ",") {
        f.args.extend(["SEPARATOR".into(), s]);
    }
    if let Some(ph) = text(&p, "phonetic") {
        f.args.extend(["PHONETIC".into(), ph]);
    }
    for flag in FLAGS {
        if flags.iter().any(|x| x == flag) {
            f.args.push(flag.to_string());
        }
    }
    Some(f)
}

/// RediSearch's vector attribute: `algorithm`, `data_type`, `dim`,
/// `distance_metric` and its settings, side by side.
fn redisearch_vector(p: &[(String, &Value)]) -> Option<FtVector> {
    let ty = VType::parse(&text(p, "data_type")?)?;
    let dims = text(p, "dim")?.parse().ok()?;
    let algorithm = text(p, "algorithm")?.to_ascii_uppercase();
    let params = VECTOR_PARAMS
        .iter()
        .filter_map(|k| {
            let v = number(get(p, k)?);
            (!v.is_empty()).then(|| (k.to_ascii_uppercase(), compression(k, v)))
        })
        // Dragonfly's INITIAL_CAP is 1000; Redis doesn't report it.
        .filter(|(k, v)| !server_default(&algorithm, k, v, DRAGONFLY_INITIAL_CAP))
        .collect();
    Some(FtVector {
        algorithm,
        ty,
        dims,
        metric: text(p, "distance_metric")?.to_ascii_uppercase(),
        params,
    })
}

/// valkey-search's and Dragonfly's `INITIAL_CAP` when an index doesn't
/// set it.
const VALKEY_INITIAL_CAP: &str = "10240";
const DRAGONFLY_INITIAL_CAP: &str = "1000";

/// Whether `value` is what the server uses for the setting `key` of an
/// `algorithm` index that doesn't set it, as Redis, valkey-search and
/// Dragonfly document it (`initial_cap`: that server's). `FT.INFO` reports
/// some of those defaults, each server its own (Redis 8 its HNSW and
/// SVS-VAMANA settings but never `INITIAL_CAP`, `BLOCK_SIZE` or `EPSILON`;
/// valkey-search its capacity and FLAT block size; Dragonfly all of them
/// but the block size), so they are left out of what is read: two indexes
/// made the same way read the same on each server, a sync between them
/// leaves nothing to change, and a script never writes an uncompressed
/// SVS-VAMANA's `NO_COMPRESSION`, which `FT.CREATE` refuses.
fn server_default(algorithm: &str, key: &str, value: &str, initial_cap: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let default = match (algorithm.to_ascii_uppercase().as_str(), key.as_str()) {
        (_, "initial_cap") => initial_cap,
        ("HNSW", "m") => "16",
        ("HNSW", "ef_construction") => "200",
        ("HNSW", "ef_runtime") => "10",
        ("HNSW" | "SVS-VAMANA", "epsilon") => "0.01",
        ("FLAT", "block_size") => "1024",
        ("SVS-VAMANA", "graph_max_degree") => "32",
        ("SVS-VAMANA", "construction_window_size") => "200",
        ("SVS-VAMANA", "search_window_size") => "10",
        ("SVS-VAMANA", "training_threshold") => "10240",
        ("SVS-VAMANA", "compression") => "NO_COMPRESSION",
        _ => return false,
    };
    match (value.trim().parse::<f64>(), default.parse::<f64>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => value.trim().eq_ignore_ascii_case(default),
    }
}

/// SVS' compression as `FT.CREATE` takes it: where the server can't use
/// LVQ (no Intel CPU) it reports the scalar quantization it fell back to
/// (`GlobalSQ8`), which is what an `LVQ8` asks for there.
fn compression(k: &str, v: String) -> String {
    if k == "compression" && v.eq_ignore_ascii_case("GlobalSQ8") {
        "LVQ8".into()
    } else {
        v
    }
}

/// valkey-search's vector attribute: `index` → `dimensions`,
/// `distance_metric`, `data_type`, `capacity`, `algorithm` → `name` and its
/// settings.
fn valkey_vector(ix: &Value) -> Option<FtVector> {
    let (p, _) = pairs(ix, false);
    let ty = VType::parse(&text(&p, "data_type")?)?;
    let dims = text(&p, "dimensions")?.parse().ok()?;
    let (alg, _) = pairs(get(&p, "algorithm")?, false);
    let algorithm = text(&alg, "name")?.to_ascii_uppercase();
    let mut params: Vec<(String, String)> = VECTOR_PARAMS
        .iter()
        .filter_map(|k| {
            let v = number(get(&alg, k)?);
            (!v.is_empty()).then(|| (k.to_ascii_uppercase(), v))
        })
        .collect();
    if let Some(c) = get(&p, "capacity").map(number).filter(|c| !c.is_empty()) {
        params.push(("INITIAL_CAP".into(), c));
    }
    params.retain(|(k, v)| !server_default(&algorithm, k, v, VALKEY_INITIAL_CAP));
    // In the order the scripts write them (see `FtVector::from_index`).
    params.sort_by_key(|(k, _)| {
        VECTOR_PARAMS
            .iter()
            .position(|p| p.eq_ignore_ascii_case(k))
            .unwrap_or(VECTOR_PARAMS.len())
    });
    Some(FtVector {
        algorithm,
        ty,
        dims,
        metric: text(&p, "distance_metric")?.to_ascii_uppercase(),
        params,
    })
}

/// What the scripts (which run without a session) know of the servers'
/// vectors, per server (`host:port`, as each session connected) and
/// database: the search indexes the sessions read (by name) and each
/// vector set's quantization (by key). A server's entries go when its last
/// session closes, an index's when a session drops it, and a full read
/// replaces them all (so a dropped index doesn't linger).
///
/// The scripts don't say which connection they are for (the driver's
/// contract gives them no session), so a lookup looks at every open
/// server: when two of them disagree on what it needs (a field that is a
/// vector of another type, an index of the same name with other fields) it
/// refuses instead of guessing.
#[derive(Debug, Default)]
pub struct Known {
    servers: HashMap<String, ServerKnown>,
}

#[derive(Debug, Default)]
struct ServerKnown {
    /// Open sessions to the server.
    sessions: usize,
    /// Database → index name → index.
    indexes: HashMap<i64, HashMap<String, FtIndex>>,
    /// Database → vector set → `VADD`'s quantization flag (`Q8`,
    /// `NOQUANT`, `BIN`).
    vsets: HashMap<i64, HashMap<String, String>>,
}

pub type Shared = Arc<Mutex<Known>>;

/// Why a script can't tell which open connection it is for.
fn ambiguous(what: &str) -> String {
    format!(
        "DBine no sabe para cuál de las conexiones abiertas es este script: {what}. Cerrá la conexión que no corresponde o escribí el comando a mano."
    )
}

impl Known {
    /// A session to `server` opened.
    pub fn attach(&mut self, server: &str) {
        self.servers.entry(server.to_string()).or_default().sessions += 1;
    }

    /// A session to `server` closed: with the last one, what was read of it
    /// goes.
    pub fn detach(&mut self, server: &str) {
        if let Some(s) = self.servers.get_mut(server) {
            s.sessions = s.sessions.saturating_sub(1);
            if s.sessions == 0 {
                self.servers.remove(server);
            }
        }
    }

    fn server(&mut self, server: &str) -> &mut ServerKnown {
        self.servers.entry(server.to_string()).or_default()
    }

    /// Every search index of `server`'s database `db`, as just read.
    pub fn set_indexes(&mut self, server: &str, db: i64, list: &[FtIndex]) {
        self.server(server).indexes.insert(
            db,
            list.iter().map(|i| (i.name.clone(), i.clone())).collect(),
        );
    }

    /// One search index, as just read.
    pub fn put_index(&mut self, server: &str, db: i64, ix: &FtIndex) {
        self.server(server)
            .indexes
            .entry(db)
            .or_default()
            .insert(ix.name.clone(), ix.clone());
    }

    /// An index that is gone (`FT.DROPINDEX`, or `FT.INFO` doesn't find it).
    pub fn forget_index(&mut self, server: &str, db: i64, name: &str) {
        if let Some(m) = self
            .servers
            .get_mut(server)
            .and_then(|s| s.indexes.get_mut(&db))
        {
            m.remove(name);
        }
    }

    /// What was read of a database (`db`) or of the whole server (`None`):
    /// after `FLUSHDB`, `FLUSHALL`, `SWAPDB`.
    pub fn forget_db(&mut self, server: &str, db: Option<i64>) {
        if let Some(s) = self.servers.get_mut(server) {
            match db {
                Some(d) => {
                    s.indexes.remove(&d);
                    s.vsets.remove(&d);
                }
                None => {
                    s.indexes.clear();
                    s.vsets.clear();
                }
            }
        }
    }

    /// A vector set's quantization flag, as `VINFO` said.
    pub fn put_vset(&mut self, server: &str, db: i64, key: &str, flag: &str) {
        self.server(server)
            .vsets
            .entry(db)
            .or_default()
            .insert(key.to_string(), flag.to_string());
    }

    /// The index `name` of one server's database (a session's own).
    pub fn index_at(&self, server: &str, db: i64, name: &str) -> Option<&FtIndex> {
        self.servers.get(server)?.indexes.get(&db)?.get(name)
    }

    fn all_indexes(&self) -> impl Iterator<Item = &FtIndex> {
        self.servers
            .values()
            .flat_map(|s| s.indexes.values())
            .flat_map(|m| m.values())
    }

    /// The search index `name`, for a script: `None` when no open session
    /// read it, an error when two servers have different ones.
    #[cfg(test)]
    pub fn index(&self, name: &str) -> Result<Option<&FtIndex>, String> {
        self.index_for(name, &Types::default())
    }

    /// [`Known::index`] for a script that knows its columns' types: when
    /// the open servers have different indexes `name`, the one whose vector
    /// fields are of those types (Redis' own spelling) is the script's.
    /// When none is, as [`Known::index`]; the script then still writes each
    /// vector in the column's own type (see `document_vector` in `ddl`),
    /// and takes only the keys' prefix and the fields' paths from the
    /// index. Indexes whose vector fields agree but that differ in
    /// something else (a prefix, a text field) are still told apart only
    /// by the server: the script is refused.
    pub fn index_for(&self, name: &str, types: &Types) -> Result<Option<&FtIndex>, String> {
        let named = || self.all_indexes().filter(move |i| i.name == name);
        let agrees = |ix: &FtIndex| {
            ix.fields
                .iter()
                .all(|f| match (&f.vector, types.own(&f.attribute)) {
                    (Some(v), Some(t)) => t.ty == v.ty && t.dims.is_none_or(|d| d == v.dims),
                    _ => true,
                })
        };
        if !types.is_empty() && named().any(&agrees) && !named().all(&agrees) {
            return Self::one_index(name, named().filter(|i| agrees(i)));
        }
        Self::one_index(name, named())
    }

    fn one_index<'a>(
        name: &str,
        candidates: impl Iterator<Item = &'a FtIndex>,
    ) -> Result<Option<&'a FtIndex>, String> {
        let mut found: Option<&FtIndex> = None;
        for ix in candidates {
            match found {
                None => found = Some(ix),
                Some(f) if f.same_shape(ix) => {}
                Some(_) => {
                    return Err(ambiguous(&format!(
                        "dos servidores tienen un índice {name} con campos distintos"
                    )))
                }
            }
        }
        Ok(found)
    }

    /// The vector field `field` of the hash `key`, for a script: its type
    /// and dimension, from the indexes over hashes that cover the key.
    /// `None` when none does; an error when two servers say different
    /// things.
    pub fn hash_vector(&self, key: &str, field: &str) -> Result<Option<&FtVector>, String> {
        let mut found: Option<&FtVector> = None;
        let covering = self
            .all_indexes()
            .filter(|i| !i.on_json && i.covers(key.as_bytes()))
            .filter_map(|i| i.hash_vector_field(field));
        for v in covering {
            match found {
                None => found = Some(v),
                Some(f) if (f.ty, f.dims) == (v.ty, v.dims) => {}
                Some(f) => {
                    return Err(ambiguous(&format!(
                        "el campo {field} de {key} es {} en un servidor y {} en otro",
                        spell(f.dims, f.ty),
                        spell(v.dims, v.ty)
                    )))
                }
            }
        }
        Ok(found)
    }

    /// The quantization flag `VADD` needs for the vector set `key`, when
    /// the open sessions read it and agree on it.
    pub fn vset_flag(&self, key: &str) -> Option<&str> {
        let mut flags = self
            .servers
            .values()
            .flat_map(|s| s.vsets.values())
            .filter_map(|m| m.get(key));
        let first = flags.next()?;
        flags.all(|f| f == first).then_some(first.as_str())
    }
}

/// A column's vector type as a script's caller gives it (see
/// [`dbine_driver::Driver::insert_script_typed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Typed {
    pub ty: VType,
    pub dims: Option<u32>,
    /// Spelled the way Redis' fields are (`VECTOR(3, FLOAT16)`, from the
    /// target's results or describe): the field's type on the server, which
    /// decides the blob. Otherwise another engine's vector type
    /// (`vector(3)`, `vector<float, 3>`, `halfvec(3)`) or only the
    /// column's [`VectorMeta`]: a hint, after the index that covers the key.
    pub own: bool,
}

/// The vector columns of a script's types, by name.
#[derive(Debug, Clone, Default)]
pub struct Types(HashMap<String, Typed>);

/// Redis' own spelling of a vector field's type: `VECTOR(3, FLOAT16)`.
pub fn own_spelling(s: &str) -> Option<(u32, VType)> {
    let t = s.trim();
    let head = t.get(..6)?;
    if !head.eq_ignore_ascii_case("vector") {
        return None;
    }
    let inner = t[6..].trim().strip_prefix('(')?.strip_suffix(')')?;
    let (dims, ty) = inner.split_once(',')?;
    let ty = ty.trim();
    let ty = VType::ALL
        .into_iter()
        .find(|v| v.name().eq_ignore_ascii_case(ty))?;
    Some((dims.trim().parse().ok()?, ty))
}

impl Types {
    pub fn of(columns: &[dbine_driver::ResultColumn]) -> Types {
        let mut m = HashMap::new();
        for c in columns {
            let typed = if let Some((dims, ty)) = own_spelling(&c.type_name) {
                Some(Typed {
                    ty,
                    dims: Some(dims),
                    own: true,
                })
            } else if let Some(meta) = c.vector.as_ref().filter(|m| !m.sparse) {
                let ty = match meta.element {
                    VectorElement::F64 => VType::F64,
                    VectorElement::F16 => VType::F16,
                    VectorElement::Bf16 => VType::Bf16,
                    VectorElement::I8 => VType::I8,
                    VectorElement::U8 => VType::U8,
                    // 32-bit integers fit doubles exactly.
                    VectorElement::I32 => VType::F64,
                    // Bits and unknown numbers as floats, what hashes
                    // usually hold.
                    _ => VType::F32,
                };
                Some(Typed {
                    ty,
                    dims: meta.dims,
                    own: false,
                })
            } else {
                parse_spelling(&c.type_name)
                    .filter(|_| !c.type_name.trim().is_empty())
                    .map(|(dims, ty)| Typed {
                        ty,
                        dims,
                        own: false,
                    })
            };
            if let Some(t) = typed {
                m.insert(c.name.clone(), t);
            }
        }
        Types(m)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, column: &str) -> Option<Typed> {
        self.0.get(column).copied()
    }

    /// The column's type when it is Redis' own spelling.
    pub fn own(&self, column: &str) -> Option<Typed> {
        self.get(column).filter(|t| t.own)
    }
}

/// Whether a refused `FT.INFO` says the index doesn't exist: RediSearch
/// (`Unknown index name`, Redis 8's `Index not found`), Dragonfly (`no
/// such index`), valkey-search (`Index with name '…' not found`).
pub fn no_such_index(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("unknown index")
        || e.contains("index not found")
        || e.contains("such index")
        || (e.contains("index with name") && e.contains("not found"))
}

/// `VINFO`'s `quant-type` as `VADD`'s flag.
pub fn quant_flag(quant_type: &str) -> Option<&'static str> {
    Some(match quant_type.trim().to_ascii_lowercase().as_str() {
        "int8" | "q8" => "Q8",
        "f32" | "noquant" | "float32" => "NOQUANT",
        "bin" | "binary" => "BIN",
        _ => return None,
    })
}

/// A vector of a vector set (`VEMB`'s reply: its numbers, dequantized) as
/// the canonical text, as 32-bit floats (what the set keeps).
pub fn vemb_text(v: &Value) -> Option<String> {
    let nums: Option<Vec<f32>> = items(v)
        .into_iter()
        .map(|x| match x {
            Value::Double(f) => Some(*f as f32),
            Value::Int(i) => Some(*i as f32),
            other => text_of(other).trim().parse::<f64>().ok().map(|f| f as f32),
        })
        .collect();
    nums.filter(|n| !n.is_empty()).map(vector::text)
}

/// `VADD key VALUES n v1 … vn element [flag]`'s arguments.
pub fn vadd_args(key: &str, element: &str, v: &[f64], flag: Option<&str>) -> Vec<String> {
    let mut a = vec![
        "VADD".to_string(),
        key.to_string(),
        "VALUES".into(),
        v.len().to_string(),
    ];
    a.extend(v.iter().map(|x| {
        // The shortest text that reads back the same 32-bit float.
        let t = vector::text([*x as f32]);
        t[1..t.len() - 1].to_string()
    }));
    a.push(element.to_string());
    if let Some(f) = flag {
        a.push(f.to_string());
    }
    a
}

/// A search index's fields as a table's columns, for describes: the
/// document's key first (`id`), then each field with its type.
pub fn index_columns(ix: &FtIndex) -> Vec<(String, String)> {
    std::iter::once(("id".to_string(), "key".to_string()))
        .chain(
            ix.fields
                .iter()
                .map(|f| (f.attribute.clone(), f.data_type())),
        )
        .collect()
}

/// Which server speaks the protocol: their search modules differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    /// RediSearch (Redis Stack, Redis 8): every type and algorithm, and
    /// vector sets.
    Redis,
    /// valkey-search: `FLOAT32`, and `FLOAT16` and `BFLOAT16` since 1.3,
    /// HNSW and FLAT; indexes in any database.
    Valkey,
    /// Dragonfly: every type, HNSW and FLAT; indexes in database 0.
    Dragonfly,
}

impl Server {
    pub fn of(driver_id: &str) -> Server {
        match driver_id {
            "valkey" => Server::Valkey,
            "dragonfly" => Server::Dragonfly,
            _ => Server::Redis,
        }
    }

    /// The vector types its indexes take.
    pub fn types(self) -> &'static [VType] {
        match self {
            Server::Valkey => &[VType::F32, VType::F16, VType::Bf16],
            _ => &VType::ALL,
        }
    }

    pub fn algorithms(self) -> Vec<&'static str> {
        match self {
            Server::Redis => vec!["hnsw", "flat", "svs-vamana"],
            _ => vec!["hnsw", "flat"],
        }
    }

    /// Search indexes cover only database 0 (RediSearch, Dragonfly), or
    /// each database its own (valkey-search).
    pub fn indexes_in(self, db: i64) -> bool {
        self == Server::Valkey || db == 0
    }
}

/// What a refused `FT.CREATE` / `FT.ALTER` (`cmd`) asked for that not every
/// server version has: the vector types and algorithms newer than FLOAT32,
/// FLOAT64, HNSW and FLAT, with the versions that brought them, to say
/// along with the server's error. `None` when it asked for none.
pub fn create_hint(cmd: &[Vec<u8>], server: Server) -> Option<String> {
    let has = |w: &str| cmd.iter().any(|a| a.eq_ignore_ascii_case(w.as_bytes()));
    let asked = |words: &[&'static str]| -> Vec<&'static str> {
        words.iter().copied().filter(|w| has(w)).collect()
    };
    if server == Server::Valkey {
        let never = asked(&["FLOAT64", "INT8", "UINT8", "SVS-VAMANA"]);
        if !never.is_empty() {
            return Some(format!(
                "valkey-search indexa vectores FLOAT32, FLOAT16 y BFLOAT16 con HNSW o FLAT: no tiene {}.",
                never.join(", ")
            ));
        }
        let newer = asked(&["FLOAT16", "BFLOAT16"]);
        return (!newer.is_empty()).then(|| {
            format!(
                "Puede que este servidor no tenga {}: valkey-search indexa FLOAT16 y BFLOAT16 desde la versión 1.3.",
                newer.join(", ")
            )
        });
    }
    let used = asked(&["FLOAT16", "BFLOAT16", "INT8", "UINT8", "SVS-VAMANA"]);
    if used.is_empty() {
        return None;
    }
    // SVS-VAMANA takes two of the types.
    if has("SVS-VAMANA")
        && ["FLOAT64", "BFLOAT16", "INT8", "UINT8"]
            .iter()
            .any(|t| has(t))
    {
        return Some("El algoritmo SVS-VAMANA indexa solo vectores FLOAT32 y FLOAT16.".into());
    }
    Some(format!(
        "Puede que este servidor no tenga {}: FLOAT16 y BFLOAT16 están desde Redis Stack 7.4 (RediSearch 2.10), INT8 y UINT8 desde Redis 8.0, y SVS-VAMANA desde Redis 8.2.",
        used.join(", ")
    ))
}

/// The build parameters the designer offers per algorithm, with their
/// defaults, as each server takes them.
pub fn designer_params(server: Server) -> Vec<dbine_driver::VectorParamSpec> {
    let p = |key: &'static str, algorithms: &[&'static str], default: &'static str| {
        dbine_driver::VectorParamSpec {
            key,
            algorithms: algorithms.to_vec(),
            default,
        }
    };
    match server {
        Server::Valkey => {
            return vec![
                p(param::M, &["hnsw"], "16"),
                p(param::EF_CONSTRUCTION, &["hnsw"], "200"),
                p("ef_runtime", &["hnsw"], "10"),
                p("initial_cap", &[], "10240"),
                p("block_size", &["flat"], "1024"),
            ]
        }
        Server::Dragonfly => {
            return vec![
                p(param::M, &["hnsw"], "16"),
                p(param::EF_CONSTRUCTION, &["hnsw"], "200"),
                p("ef_runtime", &["hnsw"], "10"),
                p("epsilon", &["hnsw"], "0.01"),
                p("initial_cap", &[], "1000"),
            ]
        }
        Server::Redis => {}
    }
    vec![
        p(param::M, &["hnsw"], "16"),
        p(param::EF_CONSTRUCTION, &["hnsw"], "200"),
        p("ef_runtime", &["hnsw"], "10"),
        p("epsilon", &["hnsw", "svs-vamana"], "0.01"),
        p("block_size", &["flat"], "1024"),
        p("graph_max_degree", &["svs-vamana"], "32"),
        p("construction_window_size", &["svs-vamana"], "200"),
        p("search_window_size", &["svs-vamana"], "10"),
        p(param::QUANTIZATION, &["svs-vamana"], ""),
        p("training_threshold", &["svs-vamana"], ""),
    ]
}

/// One document of a search result: its id, what was asked besides
/// (score, payload, sort key) and its fields.
type Doc = (
    serde_json::Value,
    Vec<serde_json::Value>,
    Vec<(String, serde_json::Value)>,
);

/// The fields a `RETURN n id [AS name] …` (or `LOAD n @id [AS name] …`)
/// clause of `args` asks for: each name the result gives it → the field
/// it is (`@` dropped). `None` without the clause (or with `LOAD *`).
fn returned(args: &[Vec<u8>], word: &str) -> Option<Vec<(String, String)>> {
    let at = args
        .iter()
        .skip(3)
        .position(|a| a.eq_ignore_ascii_case(word.as_bytes()))?
        + 3;
    let n: usize = std::str::from_utf8(args.get(at + 1)?)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let list = &args[(at + 2).min(args.len())..(at + 2 + n).min(args.len())];
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let mut out = Vec::new();
    let mut i = 0;
    while i < list.len() {
        let id = text(&list[i]);
        let id = id.strip_prefix('@').unwrap_or(&id).to_string();
        if list
            .get(i + 1)
            .is_some_and(|a| a.eq_ignore_ascii_case(b"AS"))
        {
            out.push((list.get(i + 2).map_or_else(|| id.clone(), |a| text(a)), id));
            i += 3;
        } else {
            out.push((id.clone(), id));
            i += 1;
        }
    }
    Some(out)
}

/// The vector field of `index` a result field `name` is: by its name, or
/// by the field an alias of `aliases` stands for.
fn result_vector<'a>(
    index: Option<&'a FtIndex>,
    aliases: &[(String, String)],
    name: &str,
) -> Option<&'a FtVector> {
    let ix = index?;
    let field = aliases
        .iter()
        .find(|(alias, _)| alias == name)
        .map_or(name, |(_, id)| id.as_str());
    ix.vector_field(field)
}

/// A vector field's value in a result as the canonical text: a hash's
/// blob decoded by the field's type, a JSON index's array (`[1.5,2]`, or
/// `[[1.5,2]]` with DIALECT 3) as it is.
fn result_vector_cell(index: &FtIndex, vf: &FtVector, v: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::BulkString(b) if !index.on_json => vf
            .ty
            .decode(b, Some(vf.dims))
            .map(J::String)
            .unwrap_or_else(|| crate::shape::cell(v)),
        _ => {
            let c = crate::shape::cell(v);
            match c.as_str().and_then(json_vector) {
                Some(s) => J::String(s),
                None => c,
            }
        }
    }
}

/// A search result's documents (`FT.SEARCH`'s reply) as rows: `id`, the
/// score and payload when asked for, then every field in order of
/// appearance. A vector field of `index` (also under a `RETURN … AS`
/// alias) is decoded to its text and its column marked; on a JSON index a
/// returned vector is already an array.
pub fn search_table(
    args: &[Vec<u8>],
    reply: &Value,
    index: Option<&FtIndex>,
) -> crate::shape::Table {
    use serde_json::Value as J;
    // The options, after the index and the query.
    let has = |w: &str| {
        args.iter()
            .skip(3)
            .any(|a| a.eq_ignore_ascii_case(w.as_bytes()))
    };
    let aliases = returned(args, "RETURN").unwrap_or_default();
    // `RETURN 0` is NOCONTENT too.
    let return_none = returned(args, "RETURN").is_some_and(|r| r.is_empty());
    let (scores, payloads, sortkeys, content) = (
        has("WITHSCORES"),
        has("WITHPAYLOADS"),
        has("WITHSORTKEYS"),
        !has("NOCONTENT") && !return_none,
    );
    let list = items(reply);
    let mut t = crate::shape::Table::default();
    let Some(total) = list.first() else {
        return t;
    };
    let mut names: Vec<String> = Vec::new();
    // Each document: its id, the score / payload / sort key asked for, and
    // its fields.
    let mut docs: Vec<Doc> = Vec::new();
    let mut i = 1;
    while i < list.len() {
        let id = crate::shape::cell(list[i]);
        i += 1;
        let mut extra = Vec::new();
        for on in [scores, payloads, sortkeys] {
            if on && i < list.len() {
                extra.push(crate::shape::cell(list[i]));
                i += 1;
            }
        }
        let mut fields = Vec::new();
        if content && i < list.len() {
            let (kv, _) = pairs(list[i], false);
            // `pairs` lowers the keys: take the names from the reply.
            let raw = items(list[i]);
            for (n, (_, v)) in kv.iter().enumerate() {
                let name = raw.get(n * 2).map(|k| text_of(k)).unwrap_or_default();
                if !names.contains(&name) {
                    names.push(name.clone());
                }
                let cell = match (index, result_vector(index, &aliases, &name)) {
                    (Some(ix), Some(vf)) => result_vector_cell(ix, vf, v),
                    _ => crate::shape::cell(v),
                };
                fields.push((name, cell));
            }
            i += 1;
        }
        docs.push((id, extra, fields));
    }
    t.columns.push("id".into());
    if scores {
        t.columns.push("score".into());
    }
    if payloads {
        t.columns.push("payload".into());
    }
    if sortkeys {
        t.columns.push("sortkey".into());
    }
    let fixed = t.columns.len();
    t.columns.extend(names.iter().cloned());
    t.vectors = vec![None; t.columns.len()];
    t.types = vec![String::new(); t.columns.len()];
    for (n, name) in names.iter().enumerate() {
        if let Some(v) = result_vector(index, &aliases, name) {
            t.vectors[fixed + n] = Some(v.meta());
            t.types[fixed + n] = spell(v.dims, v.ty);
        }
    }
    for (id, extra, mut fields) in docs {
        let mut row = vec![id];
        row.extend(extra);
        for n in &names {
            let pos = fields.iter().position(|(k, _)| k == n);
            row.push(pos.map_or(J::Null, |p| fields.swap_remove(p).1));
        }
        t.rows.push(row);
    }
    t.message = Some(matched(&args[0], &text_of(total)));
    t
}

/// `FT.SEARCH: 3 documentos coinciden` (one document in the singular).
fn matched(command: &[u8], total: &str) -> String {
    let command = String::from_utf8_lossy(command).to_ascii_uppercase();
    if total.trim() == "1" {
        format!("{command}: 1 documento coincide")
    } else {
        format!("{command}: {total} documentos coinciden")
    }
}

/// A JSON vector as RediSearch returns it (`[1.5,2]`, or `[[1.5,2]]` with
/// DIALECT 3) as the canonical text.
fn json_vector(s: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    let v = match v {
        serde_json::Value::Array(a) if a.len() == 1 && a[0].is_array() => a[0].clone(),
        v => v,
    };
    vector::parse_value(&v).map(vector::text)
}

/// `FT.AGGREGATE`'s rows (`[n, [f, v…], …]`, or with a cursor
/// `[[n, rows…], cursor]`): one row each, its fields as columns. A vector
/// field of `index` that `LOAD` brings (also under an alias) is decoded to
/// its text and its column marked.
pub fn aggregate_table(
    args: &[Vec<u8>],
    reply: &Value,
    index: Option<&FtIndex>,
) -> crate::shape::Table {
    let aliases = returned(args, "LOAD").unwrap_or_default();
    let list = items(reply);
    let (rows, cursor) = match list.first() {
        Some(Value::Array(_)) => (items(list[0]), list.get(1).map(|c| text_of(c))),
        _ => (list, None),
    };
    let mut names: Vec<String> = Vec::new();
    let mut parsed = Vec::new();
    for r in rows.into_iter().skip(1) {
        let raw = items(r);
        let mut fields = Vec::new();
        for kv in raw.chunks(2) {
            let name = text_of(kv[0]);
            if !names.contains(&name) {
                names.push(name.clone());
            }
            let cell = match (kv.get(1), index, result_vector(index, &aliases, &name)) {
                (None, _, _) => serde_json::Value::Null,
                (Some(v), Some(ix), Some(vf)) => result_vector_cell(ix, vf, v),
                (Some(v), _, _) => crate::shape::cell(v),
            };
            fields.push((name, cell));
        }
        parsed.push(fields);
    }
    let mut t = crate::shape::Table {
        columns: names.clone(),
        vectors: vec![None; names.len()],
        types: vec![String::new(); names.len()],
        ..Default::default()
    };
    for (n, name) in names.iter().enumerate() {
        if let Some(v) = result_vector(index, &aliases, name) {
            t.vectors[n] = Some(v.meta());
            t.types[n] = spell(v.dims, v.ty);
        }
    }
    for mut fields in parsed {
        t.rows.push(
            names
                .iter()
                .map(|n| {
                    fields
                        .iter()
                        .position(|(k, _)| k == n)
                        .map_or(serde_json::Value::Null, |p| fields.swap_remove(p).1)
                })
                .collect(),
        );
    }
    if let Some(c) = cursor {
        t.message = Some(format!("FT.AGGREGATE: cursor {c}"));
    }
    t
}

/// `FT.HYBRID`'s reply (Redis 8.4: `total_results`, `results`,
/// `warnings`, `execution_time`): its results as [`aggregate_table`]'s
/// rows (`__key`, `__score` and what `LOAD` brings, a vector field of
/// `index` decoded and its column marked), the count and any warning as the
/// message.
pub fn hybrid_table(
    args: &[Vec<u8>],
    reply: &Value,
    index: Option<&FtIndex>,
) -> crate::shape::Table {
    let (pairs, _) = pairs(reply, false);
    let total = get(&pairs, "total_results").map(text_of);
    let results: Vec<Value> = get(&pairs, "results")
        .map(|r| items(r).into_iter().cloned().collect())
        .unwrap_or_default();
    let rows = Value::Array(std::iter::once(Value::Int(0)).chain(results).collect());
    let mut t = aggregate_table(args, &rows, index);
    let mut message = vec![matched(
        &args[0],
        &total.unwrap_or_else(|| t.rows.len().to_string()),
    )];
    if let Some(w) = get(&pairs, "warnings") {
        message.extend(items(w).into_iter().map(text_of).filter(|w| !w.is_empty()));
    }
    t.message = Some(message.join("; "));
    t
}

/// The most neighbours valkey-search's KNN returns (more is an error).
pub const VALKEY_KNN_MAX: u32 = 10_000;

/// Why an `FT.SEARCH` (`args`) of valkey-search may have left documents
/// out: its query is a KNN of [`VALKEY_KNN_MAX`] neighbours (what
/// [`browse`] reads an index without a NUMERIC field with), they all came
/// back, and the caller would have taken more (`max_rows`). `None`
/// otherwise.
pub fn knn_capped(args: &[Vec<u8>], rows: usize, max_rows: usize) -> Option<String> {
    let max = VALKEY_KNN_MAX as usize;
    let query = String::from_utf8_lossy(args.get(2)?).to_ascii_uppercase();
    let k: usize = query
        .split("KNN")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    (k >= max && rows >= max && max_rows > max).then(|| {
        format!(
            "valkey-search devuelve como mucho {max} documentos por consulta KNN: el índice puede tener más, que no se leyeron."
        )
    })
}

/// The command that shows a search index's first `limit` documents: all
/// of them (`*`), a JSON index's attributes returned (so its vectors come
/// as columns of their own). valkey-search has no `*`: a range over a
/// numeric field, or else the documents nearest a unit vector, at most
/// [`VALKEY_KNN_MAX`] of them.
pub fn browse(name: &str, ix: Option<&FtIndex>, server: Server, limit: u32) -> String {
    use crate::command::quote_arg;
    let q = quote_arg(name);
    let Some(ix) = ix else {
        return format!("FT.SEARCH {q} * LIMIT 0 {limit}");
    };
    // A JSON index's attributes, each in a column (its whole document
    // otherwise comes in `$`).
    let ret = if ix.on_json && !ix.fields.is_empty() {
        let attrs: Vec<String> = ix.fields.iter().map(|f| quote_arg(&f.attribute)).collect();
        format!(" RETURN {} {}", attrs.len(), attrs.join(" "))
    } else {
        String::new()
    };
    if server == Server::Valkey {
        if let Some(f) = ix.fields.iter().find(|f| f.kind == "NUMERIC") {
            return format!(
                "FT.SEARCH {q} {}{ret} LIMIT 0 {limit}",
                quote_arg(&format!("@{}:[-inf +inf]", f.attribute))
            );
        }
        if let Some((f, v)) = ix
            .fields
            .iter()
            .find_map(|f| f.vector.as_ref().map(|v| (f, v)))
        {
            let mut unit = vec![0.0; v.dims as usize];
            if let Some(first) = unit.first_mut() {
                *first = 1.0;
            }
            let limit = limit.clamp(1, VALKEY_KNN_MAX);
            return format!(
                "FT.SEARCH {q} {} PARAMS 2 q {}{ret} LIMIT 0 {limit} DIALECT 2",
                quote_arg(&format!("*=>[KNN {limit} @{} $q]", f.attribute)),
                quote_bytes(&v.ty.encode(&unit))
            );
        }
    }
    format!("FT.SEARCH {q} *{ret} LIMIT 0 {limit}")
}

/// `VSIM`'s reply (`element [score] [attributes]` each, as asked) as a
/// table.
pub fn vsim_table(args: &[Vec<u8>], reply: &Value) -> Option<crate::shape::Table> {
    use serde_json::Value as J;
    let has = |w: &str| {
        args.iter()
            .skip(2)
            .any(|a| a.eq_ignore_ascii_case(w.as_bytes()))
    };
    let (scores, attrs) = (has("WITHSCORES"), has("WITHATTRIBS"));
    let Value::Array(list) = reply else {
        return None;
    };
    let width = 1 + scores as usize + attrs as usize;
    let mut t = crate::shape::Table {
        columns: vec!["element".into()],
        ..Default::default()
    };
    if scores {
        t.columns.push("score".into());
    }
    if attrs {
        t.columns.push("attributes".into());
    }
    for chunk in list.chunks(width) {
        let mut row = vec![crate::shape::cell(&chunk[0])];
        let mut i = 1;
        if scores {
            let s = chunk.get(i).map(text_of).unwrap_or_default();
            row.push(
                s.parse::<f64>()
                    .map_or(J::String(s), dbine_driver::json_f64),
            );
            i += 1;
        }
        if attrs {
            row.push(chunk.get(i).map_or(J::Null, crate::shape::cell));
        }
        t.rows.push(row);
    }
    Some(t)
}

/// Commands whose reply holds no change to the indexes: the rest of
/// `FT.*` (`FT.CREATE`, `FT.ALTER`, `FT.DROPINDEX`…) makes the session
/// read them again.
pub(crate) const FT_READS: &[&str] = &[
    "FT.SEARCH",
    "FT.AGGREGATE",
    "FT.INFO",
    "FT._LIST",
    "FT.EXPLAIN",
    "FT.EXPLAINCLI",
    "FT.PROFILE",
    "FT.TAGVALS",
    "FT.SPELLCHECK",
    "FT.SYNDUMP",
    "FT.DICTDUMP",
    "FT.HYBRID",
    "FT.CONFIG",
    "FT.CURSOR",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Value {
        Value::BulkString(s.as_bytes().to_vec())
    }
    fn arr(v: Vec<Value>) -> Value {
        Value::Array(v)
    }

    #[test]
    fn blobs_round_trip_per_type() {
        let v = [0.5, -2.0, 3.25];
        for t in VType::ALL {
            let blob = t.encode(&v);
            let back = t.decode(&blob, Some(3)).unwrap();
            let want = match t {
                VType::I8 => "[1,-2,3]",
                VType::U8 => "[1,0,3]",
                _ => "[0.5,-2,3.25]",
            };
            assert_eq!(back, want, "{t:?}");
            assert_eq!(VType::parse(t.name()), Some(t));
            // The wrong length isn't that vector.
            assert_eq!(t.decode(&blob, Some(4)), None, "{t:?}");
        }
        assert_eq!(
            VType::F32
                .decode(&vector::to_f32_le(&[0.1, 0.2, 0.3]), None)
                .unwrap(),
            "[0.1,0.2,0.3]"
        );
        assert_eq!(VType::F32.decode(&[1, 2, 3], None), None);
        assert_eq!(VType::F32.decode(&[], None), None);
    }

    #[test]
    fn spellings() {
        assert_eq!(spell(3, VType::F32), "VECTOR(3, FLOAT32)");
        for (s, want) in [
            ("VECTOR(3, FLOAT32)", Some((Some(3), VType::F32))),
            ("vector(1536)", Some((Some(1536), VType::F32))),
            ("vector(2, int8)", Some((Some(2), VType::I8))),
            ("Vector(4, BFLOAT16)", Some((Some(4), VType::Bf16))),
            ("vector<float, 3>", Some((Some(3), VType::F32))),
            ("vector<double, 2>", Some((Some(2), VType::F64))),
            ("VECTOR(FLOAT64, 8)", Some((Some(8), VType::F64))),
            ("VECTOR(*, FLOAT32)", Some((None, VType::F32))),
            ("vector", Some((None, VType::F32))),
            ("halfvec(4)", Some((Some(4), VType::F16))),
            ("F32_BLOB(8)", Some((Some(8), VType::F32))),
            ("vectors", None),
            ("string", None),
            ("vector(3, text)", None),
        ] {
            assert_eq!(parse_spelling(s), want, "{s}");
        }
    }

    #[test]
    fn blob_arguments_parse_back() {
        let blob = VType::F32.encode(&[1.0, 0.1, -2.0]);
        let q = quote_bytes(&blob);
        assert!(q.starts_with('"') && q.contains("\\x"), "{q}");
        let args = crate::command::parse_line(&format!("HSET k f {q} # FLOAT32")).unwrap();
        assert_eq!(args[3], blob);
        assert_eq!(args.len(), 4);
        assert_eq!(quote_bytes(b"a\"\\"), "\"a\\\"\\\\\"");
        assert_eq!(
            pack(&serde_json::json!([1, 2]), VType::F64).unwrap(),
            vector::to_f64_le(&[1.0, 2.0])
        );
        assert_eq!(
            pack(&serde_json::json!("[1,2]"), VType::U8).unwrap(),
            [1, 2]
        );
        assert_eq!(pack(&serde_json::json!("hola"), VType::F32), None);
    }

    /// `FT.INFO` as Redis 8 answers it (RESP2), with a bare flag.
    fn redis8_info() -> Value {
        arr(vec![
            b("index_name"),
            b("docs"),
            b("index_options"),
            arr(vec![]),
            b("index_definition"),
            arr(vec![
                b("key_type"),
                b("HASH"),
                b("prefixes"),
                arr(vec![b("doc:")]),
                b("default_score"),
                b("1"),
            ]),
            b("attributes"),
            arr(vec![
                arr(vec![
                    b("identifier"),
                    b("title"),
                    b("attribute"),
                    b("title"),
                    b("type"),
                    b("TEXT"),
                    b("WEIGHT"),
                    b("2"),
                    b("SORTABLE"),
                ]),
                arr(vec![
                    b("identifier"),
                    b("emb"),
                    b("attribute"),
                    b("emb"),
                    b("type"),
                    b("VECTOR"),
                    b("algorithm"),
                    b("HNSW"),
                    b("data_type"),
                    b("FLOAT32"),
                    b("dim"),
                    Value::Int(3),
                    b("distance_metric"),
                    b("COSINE"),
                    b("M"),
                    Value::Int(8),
                    b("ef_construction"),
                    Value::Int(100),
                    b("ef_runtime"),
                    Value::Int(10),
                ]),
                arr(vec![
                    b("identifier"),
                    b("tag"),
                    b("attribute"),
                    b("lang"),
                    b("type"),
                    b("TAG"),
                    b("SEPARATOR"),
                    b(";"),
                ]),
            ]),
            b("num_docs"),
            Value::Int(0),
        ])
    }

    #[test]
    fn redisearch_info() {
        let ix = FtIndex::from_info("docs", &redis8_info()).unwrap();
        assert!(!ix.on_json);
        assert_eq!(ix.prefixes, ["doc:"]);
        assert_eq!(ix.fields.len(), 3);
        assert_eq!(ix.fields[0].args, ["WEIGHT", "2", "SORTABLE"]);
        let v = ix.vector_field("emb").unwrap();
        assert_eq!((v.dims, v.ty, v.metric.as_str()), (3, VType::F32, "COSINE"));
        assert_eq!(
            v.index(),
            VectorIndex {
                algorithm: Some("hnsw".into()),
                metric: Some("cosine".into()),
                // EF_RUNTIME 10 is the server's default: left out.
                params: [("m", "8"), ("ef_construction", "100")]
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }
        );
        assert_eq!(ix.fields[2].data_type(), "TAG");
        assert_eq!(ix.fields[1].data_type(), "VECTOR(3, FLOAT32)");
        assert_eq!(
            ix.create_command(),
            "FT.CREATE docs ON HASH PREFIX 1 doc: SCHEMA title TEXT WEIGHT 2 SORTABLE \
             emb VECTOR HNSW 10 TYPE FLOAT32 DIM 3 DISTANCE_METRIC COSINE M 8 EF_CONSTRUCTION 100 \
             tag AS lang TAG SEPARATOR ;"
        );
        assert!(ix.covers(b"doc:1") && !ix.covers(b"other:1"));
        // Back from what the designer stores.
        let again = FtVector::from_index(&v.index(), VType::F32, 3).unwrap();
        assert_eq!(&again, v);
        assert!(FtVector::from_index(
            &VectorIndex {
                metric: Some("l1".into()),
                ..Default::default()
            },
            VType::F32,
            3
        )
        .is_err());
    }

    #[test]
    fn valkey_info() {
        let info = arr(vec![
            b("index_name"),
            b("docs"),
            b("index_definition"),
            arr(vec![
                b("key_type"),
                b("JSON"),
                b("prefixes"),
                arr(vec![b("j:")]),
            ]),
            b("attributes"),
            arr(vec![
                arr(vec![
                    b("identifier"),
                    b("$.v"),
                    b("attribute"),
                    b("v"),
                    b("user_indexed_memory"),
                    Value::Int(0),
                    b("type"),
                    b("VECTOR"),
                    b("index"),
                    arr(vec![
                        b("capacity"),
                        Value::Int(10240),
                        b("dimensions"),
                        Value::Int(2),
                        b("distance_metric"),
                        b("IP"),
                        b("size"),
                        b("0"),
                        b("data_type"),
                        b("FLOAT32"),
                        b("algorithm"),
                        arr(vec![
                            b("name"),
                            b("HNSW"),
                            b("m"),
                            Value::Int(16),
                            b("ef_construction"),
                            Value::Int(200),
                            b("ef_runtime"),
                            Value::Int(10),
                        ]),
                    ]),
                ]),
                arr(vec![
                    b("identifier"),
                    b("$.tag"),
                    b("attribute"),
                    b("tag"),
                    b("user_indexed_memory"),
                    Value::Int(0),
                    b("type"),
                    b("TAG"),
                    b("SEPARATOR"),
                    b(","),
                    b("CASESENSITIVE"),
                    Value::Int(1),
                    b("size"),
                    b("0"),
                ]),
                arr(vec![
                    b("identifier"),
                    b("$.lang"),
                    b("attribute"),
                    b("lang"),
                    b("user_indexed_memory"),
                    Value::Int(0),
                    b("type"),
                    b("TAG"),
                    b("SEPARATOR"),
                    b(","),
                    b("CASESENSITIVE"),
                    Value::Int(0),
                ]),
            ]),
        ]);
        let ix = FtIndex::from_info("docs", &info).unwrap();
        assert!(ix.on_json);
        let v = ix.vector_field("v").unwrap();
        assert_eq!((v.dims, v.metric.as_str()), (2, "IP"));
        assert_eq!(
            ix.create_command(),
            "FT.CREATE docs ON JSON PREFIX 1 j: SCHEMA $.v AS v VECTOR HNSW 6 TYPE FLOAT32 DIM 2 DISTANCE_METRIC IP \
             $.tag AS tag TAG CASESENSITIVE $.lang AS lang TAG"
        );
    }

    /// One vector attribute of `FT.INFO`, as RediSearch (Redis 8,
    /// Dragonfly) lists it: `settings` beside the type, or as valkey-search
    /// does (`valkey`): under `index`, with the settings under `algorithm`
    /// and the capacity beside them.
    fn info_with(valkey: bool, algorithm: &str, settings: &[(&str, &str)]) -> Value {
        let mut attr = vec![b("identifier"), b("emb"), b("attribute"), b("emb")];
        if valkey {
            let mut alg = vec![b("name"), b(algorithm)];
            let mut index = vec![
                b("dimensions"),
                Value::Int(3),
                b("distance_metric"),
                b("L2"),
                b("data_type"),
                b("FLOAT32"),
            ];
            for (k, v) in settings {
                if *k == "capacity" {
                    index.extend([b(k), b(v)]);
                } else {
                    alg.extend([b(k), b(v)]);
                }
            }
            index.extend([b("algorithm"), arr(alg)]);
            attr.extend([b("type"), b("VECTOR"), b("index"), arr(index)]);
        } else {
            attr.extend([
                b("type"),
                b("VECTOR"),
                b("algorithm"),
                b(algorithm),
                b("data_type"),
                b("FLOAT32"),
                b("dim"),
                Value::Int(3),
                b("distance_metric"),
                b("L2"),
            ]);
            for (k, v) in settings {
                attr.extend([b(k), b(v)]);
            }
        }
        arr(vec![
            b("index_name"),
            b("ix"),
            b("index_definition"),
            arr(vec![
                b("key_type"),
                b("HASH"),
                b("prefixes"),
                arr(vec![b("d:")]),
            ]),
            b("attributes"),
            arr(vec![arr(attr)]),
        ])
    }

    fn read_index(info: Value) -> VectorIndex {
        FtIndex::from_info("ix", &info)
            .unwrap()
            .vector_field("emb")
            .unwrap()
            .index()
    }

    /// The same index, made without settings, as each server reports it
    /// (Redis 8.10, valkey-search 1.x on Valkey 9.1, Dragonfly 2.0, what
    /// their `FT.INFO` gave): the servers' defaults are left out, so they
    /// read alike and compare equal; a setting that isn't the default
    /// stays.
    #[test]
    fn server_defaults_are_left_out() {
        let bare = |alg: &str| VectorIndex {
            algorithm: Some(alg.into()),
            metric: Some("l2".into()),
            params: Default::default(),
        };
        let hnsw = [
            info_with(
                false,
                "HNSW",
                &[
                    ("M", "16"),
                    ("ef_construction", "200"),
                    ("ef_runtime", "10"),
                ],
            ),
            info_with(
                true,
                "HNSW",
                &[
                    ("capacity", "10240"),
                    ("m", "16"),
                    ("ef_construction", "200"),
                    ("ef_runtime", "10"),
                ],
            ),
            info_with(
                false,
                "HNSW",
                &[
                    ("initial_cap", "1000"),
                    ("M", "16"),
                    ("ef_construction", "200"),
                    ("ef_runtime", "10"),
                    ("epsilon", "0.010000"),
                ],
            ),
        ];
        for info in hnsw {
            assert_eq!(read_index(info), bare("hnsw"));
        }
        for info in [
            info_with(false, "FLAT", &[]),
            info_with(
                true,
                "FLAT",
                &[("capacity", "10240"), ("block_size", "1024")],
            ),
            info_with(false, "FLAT", &[("initial_cap", "1000")]),
        ] {
            assert_eq!(read_index(info), bare("flat"));
        }
        // SVS-VAMANA: no compression is the default (and `FT.CREATE`
        // doesn't take `NO_COMPRESSION`); LVQ8 read back as the scalar
        // quantization it fell back to.
        assert_eq!(
            read_index(info_with(
                false,
                "SVS-VAMANA",
                &[
                    ("graph_max_degree", "32"),
                    ("construction_window_size", "200"),
                    ("compression", "NO_COMPRESSION"),
                ],
            )),
            bare("svs-vamana")
        );
        let lvq = read_index(info_with(
            false,
            "SVS-VAMANA",
            &[
                ("graph_max_degree", "32"),
                ("construction_window_size", "200"),
                ("compression", "GlobalSQ8"),
                ("training_threshold", "10240"),
            ],
        ));
        assert_eq!(
            lvq.params.into_iter().collect::<Vec<_>>(),
            [("quantization".to_string(), "LVQ8".to_string())]
        );
        // Settings that aren't the default stay, on each server.
        let set = read_index(info_with(
            true,
            "HNSW",
            &[
                ("capacity", "500"),
                ("m", "8"),
                ("ef_construction", "200"),
                ("ef_runtime", "20"),
            ],
        ));
        assert_eq!(
            set.params.into_iter().collect::<Vec<_>>(),
            [
                ("ef_runtime".to_string(), "20".to_string()),
                ("initial_cap".to_string(), "500".to_string()),
                ("m".to_string(), "8".to_string()),
            ]
        );
        // Dragonfly's capacity default isn't valkey-search's.
        let df = read_index(info_with(false, "FLAT", &[("initial_cap", "10240")]));
        assert_eq!(
            df.params.get("initial_cap").map(String::as_str),
            Some("10240")
        );
    }

    #[test]
    fn search_results_decode_vectors() {
        let ix = FtIndex::from_info("docs", &redis8_info()).unwrap();
        let blob = VType::F32.encode(&[0.1, 0.2, 0.3]);
        let reply = arr(vec![
            Value::Int(2),
            b("doc:1"),
            arr(vec![
                b("title"),
                b("hola"),
                b("emb"),
                Value::BulkString(blob),
            ]),
            b("doc:2"),
            arr(vec![b("title"), b("chau"), b("__emb_score"), b("0.5")]),
        ]);
        let args: Vec<Vec<u8>> = ["FT.SEARCH", "docs", "*"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        let t = search_table(&args, &reply, Some(&ix));
        assert_eq!(t.columns, ["id", "title", "emb", "__emb_score"]);
        assert_eq!(t.rows[0][2], serde_json::json!("[0.1,0.2,0.3]"));
        assert_eq!(t.rows[1][2], serde_json::Value::Null);
        assert_eq!(
            t.vectors[2],
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(t.types[2], "VECTOR(3, FLOAT32)");
        assert!(t.message.unwrap().contains("2 documentos"));
        // WITHSCORES and NOCONTENT.
        let args: Vec<Vec<u8>> = ["FT.SEARCH", "docs", "*", "WITHSCORES", "NOCONTENT"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        let t = search_table(
            &args,
            &arr(vec![Value::Int(1), b("doc:1"), b("0.75")]),
            None,
        );
        assert_eq!(t.columns, ["id", "score"]);
        assert_eq!(
            t.rows,
            vec![vec![serde_json::json!("doc:1"), serde_json::json!("0.75")]]
        );
        // JSON vectors come as arrays (DIALECT 3 wraps them once more).
        assert_eq!(json_vector("[[1.5,2]]").as_deref(), Some("[1.5,2]"));
        assert_eq!(json_vector("[1.50, 2]").as_deref(), Some("[1.5,2]"));
        assert_eq!(json_vector("\"x\""), None);
    }

    fn argv(line: &str) -> Vec<Vec<u8>> {
        line.split(' ').map(|w| w.as_bytes().to_vec()).collect()
    }

    /// `RETURN 0` brings no fields (as NOCONTENT); a vector field under a
    /// `RETURN … AS` alias, or brought by FT.AGGREGATE's `LOAD`, is decoded.
    #[test]
    fn returned_fields_and_aliases() {
        let ix = FtIndex::from_info("docs", &redis8_info()).unwrap();
        let t = search_table(
            &argv("FT.SEARCH docs * RETURN 0"),
            &arr(vec![Value::Int(2), b("doc:1"), b("doc:2")]),
            Some(&ix),
        );
        assert_eq!(t.columns, ["id"]);
        assert_eq!(t.rows.len(), 2);
        let blob = VType::F32.encode(&[0.1, 0.2, 0.3]);
        let reply = arr(vec![
            Value::Int(1),
            b("doc:1"),
            arr(vec![b("e"), Value::BulkString(blob.clone())]),
        ]);
        let t = search_table(
            &argv("FT.SEARCH docs * RETURN 3 emb AS e"),
            &reply,
            Some(&ix),
        );
        assert_eq!(t.rows[0][1], serde_json::json!("[0.1,0.2,0.3]"));
        assert_eq!(t.types[1], "VECTOR(3, FLOAT32)");
        // A query word that reads like an option isn't one.
        let t = search_table(
            &argv("FT.SEARCH docs NOCONTENT"),
            &arr(vec![
                Value::Int(1),
                b("doc:1"),
                arr(vec![b("title"), b("x")]),
            ]),
            Some(&ix),
        );
        assert_eq!(t.columns, ["id", "title"]);
        // FT.AGGREGATE … LOAD 3 @emb AS v.
        let reply = arr(vec![
            Value::Int(1),
            arr(vec![b("v"), Value::BulkString(blob), b("title"), b("x")]),
        ]);
        let t = aggregate_table(
            &argv("FT.AGGREGATE docs * LOAD 4 @emb AS v @title"),
            &reply,
            Some(&ix),
        );
        assert_eq!(t.columns, ["v", "title"]);
        assert_eq!(t.rows[0][0], serde_json::json!("[0.1,0.2,0.3]"));
        assert_eq!(
            t.vectors[0],
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(t.vectors[1], None);
        // On a JSON index, the array LOAD brings.
        let mut j = ix.clone();
        j.on_json = true;
        let reply = arr(vec![Value::Int(1), arr(vec![b("emb"), b("[1.5,2,3]")])]);
        let t = aggregate_table(&argv("FT.AGGREGATE docs * LOAD 1 @emb"), &reply, Some(&j));
        assert_eq!(t.rows[0][0], serde_json::json!("[1.5,2,3]"));
    }

    /// Index-wide options, as each server's FT.INFO says them.
    #[test]
    fn index_wide_options() {
        let info = arr(vec![
            b("index_name"),
            b("p"),
            b("index_options"),
            arr(vec![b("NOFREQS"), b("NOOFFSETS"), b("NOHL")]),
            b("index_definition"),
            arr(vec![
                b("key_type"),
                b("HASH"),
                b("prefixes"),
                arr(vec![b("p:")]),
                b("default_language"),
                b("spanish"),
                b("language_field"),
                b("lang"),
                b("default_score"),
                b("0.5"),
                b("score_field"),
                b("sc"),
                b("payload_field"),
                b("pl"),
            ]),
            b("attributes"),
            arr(vec![arr(vec![
                b("identifier"),
                b("t"),
                b("attribute"),
                b("t"),
                b("type"),
                b("TEXT"),
                b("WEIGHT"),
                b("1"),
            ])]),
            b("stopwords_list"),
            arr(vec![b("bar"), b("foo")]),
        ]);
        let ix = FtIndex::from_info("p", &info).unwrap();
        assert_eq!(
            ix.create_command(),
            "FT.CREATE p ON HASH PREFIX 1 p: LANGUAGE spanish LANGUAGE_FIELD lang SCORE 0.5 SCORE_FIELD sc \
             PAYLOAD_FIELD pl NOOFFSETS NOHL NOFREQS STOPWORDS 2 bar foo SCHEMA t TEXT"
        );
        // valkey-search: at the top, defaults listed too.
        let mut words: Vec<Value> = VALKEY_STOPWORDS.iter().map(|w| b(w)).collect();
        let valkey = |punct: &str, stop: Vec<Value>, offsets: &str, stem: &str| {
            arr(vec![
                b("index_name"),
                b("v"),
                b("index_definition"),
                arr(vec![
                    b("key_type"),
                    b("HASH"),
                    b("prefixes"),
                    arr(vec![b("v:")]),
                    b("default_score"),
                    b("1"),
                ]),
                b("attributes"),
                arr(vec![]),
                b("punctuation"),
                b(punct),
                b("stop_words"),
                arr(stop),
                b("with_offsets"),
                b(offsets),
                b("min_stem_size"),
                b(stem),
                b("language"),
                b("english"),
            ])
        };
        let ix =
            FtIndex::from_info("v", &valkey(VALKEY_PUNCTUATION, words.clone(), "1", "4")).unwrap();
        assert!(ix.options.is_empty(), "{:?}", ix.options);
        words.reverse();
        let ix = FtIndex::from_info("v", &valkey(".,", vec![b("foo")], "0", "3")).unwrap();
        assert_eq!(
            ix.options,
            [
                "PUNCTUATION",
                ".,",
                "MINSTEMSIZE",
                "3",
                "NOOFFSETS",
                "STOPWORDS",
                "1",
                "foo"
            ]
        );
        let ix = FtIndex::from_info("v", &valkey(VALKEY_PUNCTUATION, words, "1", "4")).unwrap();
        assert!(ix.options.is_empty());
        let ix = FtIndex::from_info("v", &valkey(VALKEY_PUNCTUATION, vec![], "1", "4")).unwrap();
        assert_eq!(ix.options, ["STOPWORDS", "0"]);
    }

    /// A vector field FT.INFO reports without its settings (RediSearch
    /// before 2.8) stays, as a VECTOR of unknown type.
    #[test]
    fn a_vector_field_without_settings_stays() {
        let info = arr(vec![
            b("index_name"),
            b("old"),
            b("index_definition"),
            arr(vec![
                b("key_type"),
                b("HASH"),
                b("prefixes"),
                arr(vec![b("o:")]),
            ]),
            b("attributes"),
            arr(vec![arr(vec![
                b("identifier"),
                b("emb"),
                b("attribute"),
                b("emb"),
                b("type"),
                b("VECTOR"),
            ])]),
        ]);
        let ix = FtIndex::from_info("old", &info).unwrap();
        assert_eq!(ix.fields.len(), 1);
        assert_eq!(ix.fields[0].data_type(), "VECTOR");
        assert!(ix.vector_field("emb").is_none());
        assert_eq!(ix.unreported_vectors(), ["emb"]);
        assert_eq!(
            index_columns(&ix)[1],
            ("emb".to_string(), "VECTOR".to_string())
        );
        assert!(ix.definition().ends_with("\n# FT.INFO de este servidor no informa la configuración de emb: completá su algoritmo, TYPE, DIM y DISTANCE_METRIC antes de ejecutarlo."), "{}", ix.definition());
        // An attribute named with a line break (whoever made the index
        // chose it) stays in the comment: the definition is one command.
        let mut odd = ix.clone();
        odd.fields[0].attribute = "emb\nPING\n#".into();
        let d = odd.definition();
        let placed = crate::command::parse_placed(&d).unwrap();
        assert_eq!(placed.len(), 1, "{d}");
        assert_eq!(d.lines().count(), 2, "{d}");
    }

    #[test]
    fn create_hints() {
        let cmd = argv("FT.CREATE i SCHEMA v VECTOR HNSW 6 TYPE FLOAT16 DIM 2 DISTANCE_METRIC L2");
        let h = create_hint(&cmd, Server::Redis).unwrap();
        assert!(
            h.starts_with("Puede que este servidor no tenga FLOAT16:"),
            "{h}"
        );
        // valkey-search: FLOAT16 and BFLOAT16 from 1.3, the rest never.
        let h = create_hint(&cmd, Server::Valkey).unwrap();
        assert_eq!(
            h,
            "Puede que este servidor no tenga FLOAT16: valkey-search indexa FLOAT16 y BFLOAT16 desde la versión 1.3."
        );
        for never in ["FLOAT64", "INT8", "UINT8"] {
            let c = argv(&format!(
                "FT.CREATE i SCHEMA v VECTOR FLAT 6 TYPE {never} DIM 2 DISTANCE_METRIC L2"
            ));
            let h = create_hint(&c, Server::Valkey).unwrap();
            assert_eq!(
                h,
                format!("valkey-search indexa vectores FLOAT32, FLOAT16 y BFLOAT16 con HNSW o FLAT: no tiene {never}.")
            );
        }
        let plain =
            argv("FT.CREATE i SCHEMA v VECTOR HNSW 6 TYPE FLOAT32 DIM 2 DISTANCE_METRIC L2");
        assert_eq!(create_hint(&plain, Server::Redis), None);
        assert_eq!(create_hint(&plain, Server::Valkey), None);
        let svs =
            argv("FT.CREATE i SCHEMA v VECTOR SVS-VAMANA 6 TYPE INT8 DIM 2 DISTANCE_METRIC L2");
        let h = create_hint(&svs, Server::Redis).unwrap();
        assert_eq!(
            h,
            "El algoritmo SVS-VAMANA indexa solo vectores FLOAT32 y FLOAT16."
        );
        let svs16 =
            argv("FT.CREATE i SCHEMA v VECTOR SVS-VAMANA 6 TYPE FLOAT16 DIM 2 DISTANCE_METRIC L2");
        let h = create_hint(&svs16, Server::Dragonfly).unwrap();
        assert!(h.contains("no tenga FLOAT16, SVS-VAMANA:"), "{h}");
    }

    #[test]
    fn aggregate_rows() {
        let reply = arr(vec![
            Value::Int(2),
            arr(vec![b("lang"), b("es"), b("n"), b("3")]),
            arr(vec![b("lang"), b("en")]),
        ]);
        let t = aggregate_table(&[], &reply, None);
        assert_eq!(t.columns, ["lang", "n"]);
        assert_eq!(
            t.rows[1],
            vec![serde_json::json!("en"), serde_json::Value::Null]
        );
    }

    #[test]
    fn vector_sets() {
        let v = arr(vec![b("0.09921259433031082"), b("0.30000001192092896")]);
        assert_eq!(vemb_text(&v).as_deref(), Some("[0.099212594,0.3]"));
        assert_eq!(
            vemb_text(&arr(vec![Value::Double(1.0), Value::Double(-0.5)])).as_deref(),
            Some("[1,-0.5]")
        );
        assert_eq!(vemb_text(&Value::Nil), None);
        assert_eq!(quant_flag("int8"), Some("Q8"));
        assert_eq!(quant_flag("f32"), Some("NOQUANT"));
        assert_eq!(quant_flag("bin"), Some("BIN"));
        assert_eq!(
            vadd_args("vs", "a b", &[0.1, 2.0], Some("NOQUANT")),
            ["VADD", "vs", "VALUES", "2", "0.1", "2", "a b", "NOQUANT"]
        );
    }

    #[test]
    fn the_registry_finds_a_hash_field() {
        let mut k = Known::default();
        let ix = FtIndex::from_info("docs", &redis8_info()).unwrap();
        k.attach("a:1");
        k.put_index("a:1", 0, &ix);
        assert_eq!(
            k.hash_vector("doc:7", "emb").unwrap().unwrap().ty,
            VType::F32
        );
        assert!(k.hash_vector("doc:7", "title").unwrap().is_none());
        assert!(k.hash_vector("x:7", "emb").unwrap().is_none());
        assert!(k.index("docs").unwrap().is_some());
        // Another server with the same index: no doubt.
        k.attach("b:2");
        k.put_index("b:2", 0, &ix);
        assert!(k.hash_vector("doc:7", "emb").unwrap().is_some());
        assert!(k.index("docs").unwrap().is_some());
        // With another type there: the scripts don't guess.
        let mut other = ix.clone();
        other.fields[1].vector.as_mut().unwrap().ty = VType::F16;
        k.put_index("b:2", 0, &other);
        let e = k.hash_vector("doc:7", "emb").unwrap_err();
        assert!(e.contains("FLOAT32") && e.contains("FLOAT16"), "{e}");
        assert!(k.index("docs").is_err());
        // Its last session closes: what was read of it goes.
        k.detach("b:2");
        assert!(k.hash_vector("doc:7", "emb").unwrap().is_some());
        // A dropped index goes; a full read replaces the list.
        k.forget_index("a:1", 0, "docs");
        assert!(k.index("docs").unwrap().is_none());
        k.set_indexes("a:1", 0, std::slice::from_ref(&ix));
        assert!(k.index_at("a:1", 0, "docs").is_some());
        k.set_indexes("a:1", 0, &[]);
        assert!(k.index_at("a:1", 0, "docs").is_none());
        // Vector sets' quantization: only when the servers agree.
        k.put_vset("a:1", 0, "vs", "Q8");
        assert_eq!(k.vset_flag("vs"), Some("Q8"));
        k.attach("c:3");
        k.put_vset("c:3", 0, "vs", "NOQUANT");
        assert_eq!(k.vset_flag("vs"), None);
        k.forget_db("c:3", None);
        assert_eq!(k.vset_flag("vs"), Some("Q8"));
        assert!(no_such_index("SEARCH_INDEX_NOT_FOUND Index not found: x"));
        assert!(no_such_index("Unknown Index name"));
        assert!(no_such_index("ERR x: no such index"));
        assert!(no_such_index("Index with name 'x' not found in database 0"));
        assert!(!no_such_index("ERR wrong number of arguments"));
    }

    #[test]
    fn script_types_from_result_columns() {
        use dbine_driver::ResultColumn as C;
        assert_eq!(own_spelling("VECTOR(3, FLOAT16)"), Some((3, VType::F16)));
        assert_eq!(own_spelling(" vector( 8 ,uint8 ) "), Some((8, VType::U8)));
        assert_eq!(own_spelling("vector(3)"), None);
        assert_eq!(own_spelling("vector<float, 3>"), None);
        assert_eq!(own_spelling("VECTOR"), None);
        assert_eq!(own_spelling("TEXT"), None);
        let t = Types::of(&[
            C::new("id", "key"),
            C::new("title", "TEXT"),
            C::new("a", "VECTOR(4, BFLOAT16)"),
            C::new("b", "vector(3)"),
            C::new("c", "vector<double, 2>"),
            C::new("d", "").with_vector(VectorMeta::dense(None, VectorElement::U8)),
            C::new("e", "").with_vector(VectorMeta::sparse(Some(9), VectorElement::F32)),
        ]);
        assert!(t.get("id").is_none() && t.get("title").is_none());
        assert_eq!(
            t.own("a"),
            Some(Typed {
                ty: VType::Bf16,
                dims: Some(4),
                own: true
            })
        );
        assert_eq!(
            t.get("b"),
            Some(Typed {
                ty: VType::F32,
                dims: Some(3),
                own: false
            })
        );
        assert!(t.own("b").is_none());
        assert_eq!(t.get("c").map(|x| x.ty), Some(VType::F64));
        assert_eq!(t.get("d").map(|x| (x.ty, x.dims)), Some((VType::U8, None)));
        // Sparse vectors aren't hash blobs.
        assert!(t.get("e").is_none());
        // The index whose fields are of the types, when servers differ.
        let mut k = Known::default();
        let ix = FtIndex::from_info("docs", &redis8_info()).unwrap();
        let mut other = ix.clone();
        other.fields[1].vector.as_mut().unwrap().ty = VType::F16;
        k.put_index("a:1", 0, &ix);
        k.put_index("b:2", 0, &other);
        assert!(k.index("docs").is_err());
        let f16 = Types::of(&[C::new("emb", "VECTOR(3, FLOAT16)")]);
        let got = k.index_for("docs", &f16).unwrap().unwrap();
        assert_eq!(got.fields[1].vector.as_ref().unwrap().ty, VType::F16);
        let f32 = Types::of(&[C::new("emb", "VECTOR(3, FLOAT32)")]);
        let got = k.index_for("docs", &f32).unwrap().unwrap();
        assert_eq!(got.fields[1].vector.as_ref().unwrap().ty, VType::F32);
        // Another dimension: neither; a hint isn't Redis' own: neither.
        assert!(k
            .index_for("docs", &Types::of(&[C::new("emb", "VECTOR(4, FLOAT16)")]))
            .is_err());
        assert!(k
            .index_for("docs", &Types::of(&[C::new("emb", "halfvec(3)")]))
            .is_err());
    }

    /// FT.HYBRID's results (Redis 8.4) as a table: the key, the score and
    /// what LOAD brings, a vector decoded by the index's type.
    #[test]
    fn hybrid_results() {
        let ix = FtIndex::from_info("docs", &redis8_info()).unwrap();
        let blob = Value::BulkString(VType::F32.encode(&[1.0, 0.0, 0.5]));
        let reply = arr(vec![
            b("total_results"),
            Value::Int(2),
            b("results"),
            arr(vec![
                arr(vec![b("__key"), b("doc:1"), b("emb"), blob]),
                arr(vec![b("__key"), b("doc:2")]),
            ]),
            b("warnings"),
            arr(vec![]),
            b("execution_time"),
            b("0.5"),
        ]);
        let args: Vec<Vec<u8>> = [
            "FT.HYBRID",
            "docs",
            "SEARCH",
            "x",
            "LOAD",
            "2",
            "@__key",
            "@emb",
        ]
        .iter()
        .map(|a| a.as_bytes().to_vec())
        .collect();
        let t = hybrid_table(&args, &reply, Some(&ix));
        assert_eq!(t.columns, ["__key", "emb"]);
        assert_eq!(
            t.rows[0],
            [serde_json::json!("doc:1"), serde_json::json!("[1,0,0.5]")]
        );
        assert_eq!(t.rows[1][1], serde_json::Value::Null);
        assert_eq!(t.types[1], "VECTOR(3, FLOAT32)");
        assert!(t.vectors[1].is_some());
        assert_eq!(
            t.message.as_deref(),
            Some("FT.HYBRID: 2 documentos coinciden")
        );
        // A warning goes with the count.
        let warned = arr(vec![
            b("total_results"),
            Value::Int(0),
            b("results"),
            arr(vec![]),
            b("warnings"),
            arr(vec![b("Timeout limit was reached")]),
        ]);
        let t = hybrid_table(&args, &warned, None);
        assert!(t.rows.is_empty());
        assert_eq!(
            t.message.as_deref(),
            Some("FT.HYBRID: 0 documentos coinciden; Timeout limit was reached")
        );
        // One document, in the singular.
        assert_eq!(
            matched(b"ft.search", "1"),
            "FT.SEARCH: 1 documento coincide"
        );
        assert_eq!(
            matched(b"FT.HYBRID", "12"),
            "FT.HYBRID: 12 documentos coinciden"
        );
    }

    /// valkey-search browses an index without numeric fields as the
    /// documents nearest a unit vector: never more than its KNN maximum
    /// (a subset asks for a million rows); a numeric range and the other
    /// servers take the limit as asked.
    #[test]
    fn valkey_browses_at_most_its_knn_maximum() {
        let vector = FtField {
            identifier: "emb".into(),
            attribute: "emb".into(),
            kind: "VECTOR".into(),
            vector: Some(FtVector {
                algorithm: "HNSW".into(),
                ty: VType::F32,
                dims: 2,
                metric: "COSINE".into(),
                params: Vec::new(),
            }),
            args: Vec::new(),
        };
        let ix = FtIndex {
            name: "docs".into(),
            prefixes: vec!["doc:".into()],
            fields: vec![vector.clone()],
            ..Default::default()
        };
        let q = browse("docs", Some(&ix), Server::Valkey, 1_000_000);
        assert!(
            q.contains("\"*=>[KNN 10000 @emb $q]\"") && q.contains("LIMIT 0 10000 "),
            "{q}"
        );
        let q = browse("docs", Some(&ix), Server::Valkey, 200);
        assert!(q.contains("KNN 200 ") && q.contains("LIMIT 0 200 "), "{q}");
        assert_eq!(
            browse("docs", Some(&ix), Server::Redis, 1_000_000),
            "FT.SEARCH docs * LIMIT 0 1000000"
        );
        let mut numeric = ix.clone();
        numeric.fields.push(FtField {
            identifier: "n".into(),
            attribute: "n".into(),
            kind: "NUMERIC".into(),
            ..Default::default()
        });
        assert_eq!(
            browse("docs", Some(&numeric), Server::Valkey, 1_000_000),
            "FT.SEARCH docs \"@n:[-inf +inf]\" LIMIT 0 1000000"
        );
    }

    /// A browse capped at valkey-search's KNN maximum says it may have
    /// left documents out (the subset reports it as partial): only when
    /// every neighbour came back and the caller would take more.
    #[test]
    fn a_capped_valkey_browse_says_it_may_be_partial() {
        let ix = FtIndex {
            name: "docs".into(),
            fields: vec![FtField {
                identifier: "emb".into(),
                attribute: "emb".into(),
                kind: "VECTOR".into(),
                vector: Some(FtVector {
                    algorithm: "HNSW".into(),
                    ty: VType::F32,
                    dims: 2,
                    metric: "COSINE".into(),
                    params: Vec::new(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let args = |limit| {
            crate::command::parse_line(&browse("docs", Some(&ix), Server::Valkey, limit)).unwrap()
        };
        let why = knn_capped(&args(1_000_000), 10_000, 1_000_000).unwrap();
        assert!(why.contains("10000"), "{why}");
        // Fewer documents than the maximum: all of them.
        assert_eq!(knn_capped(&args(1_000_000), 9_999, 1_000_000), None);
        // Asked for the maximum or fewer: what was asked.
        assert_eq!(knn_capped(&args(10_000), 10_000, 10_000), None);
        assert_eq!(knn_capped(&args(200), 200, 200), None);
        // Not a KNN query.
        let all = crate::command::parse_line("FT.SEARCH docs * LIMIT 0 1000000").unwrap();
        assert_eq!(knn_capped(&all, 10_000, 1_000_000), None);
    }
}
