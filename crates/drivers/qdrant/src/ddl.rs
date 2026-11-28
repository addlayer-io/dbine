//! The collection designer ("Nueva colección") and the scripts built from a
//! [`TableSchema`], in console syntax.
//!
//! How a collection is a `TableSchema` (the same both ways: what
//! [`crate::schema`] reads is what this writes):
//!
//! - **Columns.** `id` (the point id: always there, never created), the
//!   payload fields (Qdrant has no payload schema: they're only told about
//!   in a comment) and one column per vector: `vector(768)`,
//!   `vector(768, float16)`, `vector(768, uint8)`, `multivector(128)` (several
//!   vectors per point, compared with `max_sim`) or `sparse_vector`. A
//!   lone dense vector named `vector` is the collection's unnamed default
//!   one (the column option `unnamed` says it outright). Column options:
//!   `on_disk` (the vectors stored on disk), and for sparse vectors
//!   `modifier` (`idf`), `on_disk`, `datatype` and `full_scan_threshold` of
//!   their index.
//! - **Vector indexes** ([`IndexDef::vector`]), one per dense vector, named
//!   after it: its distance (`cosine`, `l2`, `ip`, `l1` are `Cosine`,
//!   `Euclid`, `Dot`, `Manhattan`), `hnsw` with `m` and `ef_construction`
//!   (`ef_construct`) or `flat` (`m: 0`, no graph), and `quantization`
//!   (`int8`, `binary`, `pq`). The rest of the vector's `hnsw_config` and
//!   its exact `quantization_config` travel as JSON in the index options. A
//!   dense vector without one gets `Cosine` and Qdrant's HNSW defaults (it
//!   needs a distance), and the script says so.
//! - **Payload indexes**: the other indexes, on one payload field each,
//!   their type in `kind` (`keyword`, `integer`, `float`, `bool`, `geo`,
//!   `datetime`, `text`, `uuid`; when empty, the column's type says it) and
//!   their parameters in the options (`tokenizer`, `lowercase`, `is_tenant`,
//!   `range`…). Qdrant has no unique or partial ones: they're made plain,
//!   and the script says so.
//! - **Table options**: `shard_number`, `replication_factor`,
//!   `write_consistency_factor`, `on_disk_payload`, `sharding_method`, and
//!   as JSON `hnsw_config`, `optimizers_config`, `wal_config`,
//!   `quantization_config`, `strict_mode_config`.

use crate::collection::seg;
use crate::edit::VectorKind;
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, ColumnDef, CreateTemplate, DdlParts, DesignerSpec, Error, Field, FieldKind, IndexDef,
    Result, TableSchema, VectorIndexSpec, VectorParamSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// Qdrant's payload index types.
pub const PAYLOAD_TYPES: &[&str] = &[
    "keyword", "integer", "float", "bool", "geo", "datetime", "text", "uuid",
];

/// Qdrant's HNSW defaults (`m`, `ef_construct`).
pub const DEFAULT_M: u64 = 16;
pub const DEFAULT_EF: u64 = 100;

/// Collection options given as JSON objects, in the order a definition
/// writes them.
pub const JSON_OPTIONS: &[&str] = &[
    "hnsw_config",
    "optimizers_config",
    "wal_config",
    "quantization_config",
    "strict_mode_config",
];

/// Collection options given as one value.
pub const SCALAR_OPTIONS: &[&str] = &[
    "shard_number",
    "sharding_method",
    "replication_factor",
    "write_consistency_factor",
    "read_fan_out_factor",
    "on_disk_payload",
];

fn tri(key: &'static str, label: &'static str, help: &'static str) -> Field {
    Field::new(
        key,
        label,
        FieldKind::Select(vec![("", "Por defecto"), ("true", "Sí"), ("false", "No")]),
    )
    .help(help)
}

fn json_field(key: &'static str, label: &'static str, placeholder: &'static str) -> Field {
    Field::new(key, label, FieldKind::Textarea)
        .placeholder(placeholder)
        .help("Un objeto JSON, como lo toma la API de Qdrant. Vacío: el valor por defecto del servidor.")
}

pub fn designer() -> DesignerSpec {
    let p =
        |key: &'static str, algorithms: &[&'static str], default: &'static str| VectorParamSpec {
            key,
            algorithms: algorithms.to_vec(),
            default,
        };
    DesignerSpec {
        kind: kinds::COLLECTION,
        label: "Nueva colección",
        data_types: vec![
            "vector(768)",
            "vector(768, float16)",
            "vector(768, uint8)",
            "multivector(128)",
            "sparse_vector",
            "keyword",
            "integer",
            "float",
            "bool",
            "datetime",
            "text",
            "uuid",
            "geo",
        ],
        schemas: false,
        // Every point has its id: no column makes it.
        primary_key: false,
        auto_increment: false,
        defaults: false,
        nullability: false,
        comments: false,
        indexes: true,
        foreign_keys: false,
        column_options: vec![
            tri(
                "on_disk",
                "En disco",
                "Sí: los vectores se guardan en disco y no en memoria (en un vector disperso, su índice).",
            ),
            Field::new(
                "modifier",
                "Modificador",
                FieldKind::Select(vec![("", "Ninguno"), ("idf", "IDF")]),
            )
            .help("Solo vectores dispersos: IDF pondera cada término por su rareza en la colección, como BM25."),
        ],
        table_options: vec![
            Field::new("shard_number", "Shards", FieldKind::Number).placeholder("1"),
            Field::new("replication_factor", "Réplicas", FieldKind::Number).placeholder("1"),
            Field::new(
                "write_consistency_factor",
                "Réplicas que confirman cada escritura",
                FieldKind::Number,
            )
            .placeholder("1"),
            tri(
                "on_disk_payload",
                "Payload en disco",
                "Sí: el payload se guarda en disco y se lee al pedirlo (los índices de payload siguen en memoria).",
            ),
            json_field("hnsw_config", "HNSW de la colección (JSON)", r#"{"m": 16, "ef_construct": 100}"#),
            json_field(
                "quantization_config",
                "Cuantización de la colección (JSON)",
                r#"{"scalar": {"type": "int8", "always_ram": true}}"#,
            ),
            json_field(
                "optimizers_config",
                "Optimizadores (JSON)",
                r#"{"indexing_threshold": 10000}"#,
            ),
            json_field("wal_config", "WAL (JSON)", r#"{"wal_capacity_mb": 32}"#),
            json_field(
                "strict_mode_config",
                "Modo estricto (JSON)",
                r#"{"enabled": true, "max_query_limit": 1000}"#,
            ),
        ],
        columns_required: false,
        vector_indexes: Some(VectorIndexSpec {
            algorithms: vec!["hnsw", "flat"],
            metrics: vec![metric::COSINE, metric::L2, metric::IP, metric::L1],
            params: vec![
                p(param::M, &["hnsw"], "16"),
                p(param::EF_CONSTRUCTION, &["hnsw"], "100"),
                // int8, binary or pq; empty: the collection's.
                p(param::QUANTIZATION, &[], ""),
            ],
            filter_columns: false,
        }),
    }
}

pub fn templates() -> Vec<CreateTemplate> {
    vec![
        CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Nueva colección (script)",
            template: r#"# Una colección con un vector denso, uno disperso y un índice de payload.
PUT /collections/{name}
{
  "vectors": {
    "text": { "size": 768, "distance": "Cosine" }
  },
  "sparse_vectors": {
    "bm25": { "modifier": "idf" }
  }
}

PUT /collections/{name}/index?wait=true
{ "field_name": "category", "field_schema": "keyword" }"#
                .into(),
        },
        CreateTemplate {
            kind: crate::ALIAS,
            label: "Nuevo alias",
            template: r#"POST /collections/aliases
{
  "actions": [
    { "create_alias": { "collection_name": "mi_coleccion", "alias_name": "{name}" } }
  ]
}"#
            .into(),
        },
        CreateTemplate {
            kind: "payload_index",
            label: "Nuevo índice de payload",
            template: r#"PUT /collections/mi_coleccion/index?wait=true
{ "field_name": "{name}", "field_schema": "keyword" }"#
                .into(),
        },
    ]
}

fn opt<'a>(m: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// `"true"` / `"false"` as booleans, numbers as numbers, JSON objects and
/// lists as JSON, the rest as text.
pub fn scalar(v: &str) -> J {
    let t = v.trim();
    match t {
        "true" => J::Bool(true),
        "false" => J::Bool(false),
        _ if t.starts_with('{') || t.starts_with('[') => {
            J::parse(t).unwrap_or_else(|_| J::Str(t.to_string()))
        }
        _ => serde_json::from_str::<serde_json::Number>(t)
            .map_or_else(|_| J::Str(t.to_string()), J::Num),
    }
}

/// A JSON object option, or why it isn't one.
pub fn json_opt(m: &BTreeMap<String, String>, key: &str) -> Result<Option<Obj>> {
    match opt(m, key) {
        None => Ok(None),
        Some(v) => match J::parse(v) {
            Ok(J::Obj(o)) => Ok(Some(o)),
            _ => Err(Error::Query(format!(
                "La opción «{key}» tiene que ser un objeto JSON."
            ))),
        },
    }
}

/// The name of a collection, checked.
pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Query("Falta el nombre de la colección.".into()));
    }
    if name.contains(['/', '\\']) || name.chars().any(char::is_control) || name.len() > 255 {
        return Err(Error::Query(format!(
            "El nombre de colección «{name}» no es válido: sin barras ni caracteres de control, hasta 255 bytes."
        )));
    }
    Ok(())
}

/// Qdrant's distance for a metric (the standard names, or Qdrant's own).
pub fn distance_of(m: &str) -> Result<&'static str> {
    Ok(match m.trim().to_ascii_lowercase().as_str() {
        "cosine" => "Cosine",
        "l2" | "euclid" | "euclidean" => "Euclid",
        "ip" | "dot" | "inner_product" => "Dot",
        "l1" | "manhattan" => "Manhattan",
        other => {
            return Err(Error::Query(format!(
                "Qdrant no tiene la distancia «{other}»: usá cosine, l2, ip o l1."
            )))
        }
    })
}

/// The standard metric of a Qdrant distance.
pub fn metric_of(distance: &str) -> String {
    match distance {
        "Cosine" => metric::COSINE.into(),
        "Euclid" => metric::L2.into(),
        "Dot" => metric::IP.into(),
        "Manhattan" => metric::L1.into(),
        other => other.to_ascii_lowercase(),
    }
}

/// A vector column's type, as this driver and others spell it.
#[derive(Debug, Clone, PartialEq)]
pub struct VecType {
    pub kind: VectorKind,
    pub dims: Option<u32>,
    /// Qdrant's `datatype` when it isn't float32: `float16`, `uint8`.
    pub datatype: Option<&'static str>,
    /// An element Qdrant doesn't keep (int8, bits, float64), stored as
    /// float32: the values don't change.
    pub widened: Option<String>,
}

/// The vector a column type holds (`vector(768)`, `vector(3, uint8)`,
/// `multivector(128)`, `sparse_vector`; and other engines' `halfvec(3)`,
/// `dense_vector(3)`, `VECTOR(3, FLOAT32)`, `sparsevec(5)`…). `None` for a
/// payload type.
pub fn vector_type(data_type: &str) -> Option<VecType> {
    let t = data_type.trim().to_ascii_lowercase();
    let (head, args) = match t.split_once('(') {
        Some((h, rest)) => (h.trim().to_string(), rest.trim_end_matches(')').to_string()),
        None => (t.clone(), String::new()),
    };
    let (kind, half) = match head.as_str() {
        "vector" | "dense_vector" | "knn_vector" | "real_vector" | "float_vector" => {
            (VectorKind::Dense, false)
        }
        "halfvec" | "half_vector" => (VectorKind::Dense, true),
        "multivector" => (VectorKind::Multi, false),
        "sparse_vector" | "sparsevec" => (VectorKind::Sparse, false),
        _ => return None,
    };
    let mut out = VecType {
        kind,
        dims: None,
        datatype: half.then_some("float16"),
        widened: None,
    };
    if kind == VectorKind::Sparse {
        return Some(out);
    }
    for a in args.split(',').map(str::trim).filter(|a| !a.is_empty()) {
        if let Ok(d) = a.parse::<u32>() {
            out.dims.get_or_insert(d);
            continue;
        }
        match a {
            "float32" | "f32" | "float" | "float4" | "real" => out.datatype = None,
            "float16" | "f16" | "half" => out.datatype = Some("float16"),
            "uint8" | "u8" => out.datatype = Some("uint8"),
            other => out.widened = Some(other.to_string()),
        }
    }
    Some(out)
}

/// The payload index type of a column type, as Qdrant names it or as a
/// SQL engine would (`varchar` is a keyword, `bigint` an integer…).
pub fn payload_type_of(data_type: &str) -> Option<&'static str> {
    let t = data_type.trim().to_ascii_lowercase();
    let head = t.split(['(', ' ']).next().unwrap_or_default();
    if let Some(q) = PAYLOAD_TYPES.iter().find(|q| **q == t || **q == head) {
        return Some(q);
    }
    Some(match head {
        "string" | "varchar" | "char" | "nvarchar" | "nchar" | "character" | "citext"
        | "varchar2" | "nvarchar2" | "enum" => "keyword",
        "int" | "int2" | "int4" | "int8" | "bigint" | "smallint" | "tinyint" | "mediumint"
        | "serial" | "bigserial" | "long" | "short" | "byte" => "integer",
        "double" | "real" | "float4" | "float8" | "numeric" | "decimal" | "number" | "money" => {
            "float"
        }
        "boolean" | "bit" => "bool",
        "timestamp" | "timestamptz" | "date" | "datetime2" | "datetimeoffset" | "smalldatetime"
        | "time" => "datetime",
        "uniqueidentifier" => "uuid",
        "geo_point" | "point" | "geography" | "geometry" => "geo",
        _ => return None,
    })
}

/// A column's vector, if it holds one.
pub fn column_vector(c: &ColumnDef) -> Option<VecType> {
    vector_type(&c.data_type)
}

/// The vector index on column `col`.
pub fn vector_index_of<'a>(t: &'a TableSchema, col: &str) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.first().map(|c| c.trim()) == Some(col.trim()))
}

/// The payload field a column or index column names.
pub fn field_name(column: &str) -> String {
    let c = column.trim();
    c.strip_prefix("payload.").unwrap_or(c).to_string()
}

/// `m` and `ef_construct` of the collection's HNSW (its option, else
/// Qdrant's defaults).
pub fn collection_hnsw(t: &TableSchema) -> Result<(u64, u64)> {
    let h = json_opt(&t.options, "hnsw_config")?.unwrap_or_default();
    let get = |k: &str, d: u64| {
        h.iter()
            .find(|(n, _)| n == k)
            .and_then(|(_, v)| v.as_u64())
            .unwrap_or(d)
    };
    Ok((get("m", DEFAULT_M), get("ef_construct", DEFAULT_EF)))
}

/// What a quantization config is, in short (`int8`, `binary`, `pq`).
pub fn quantization_name(q: &J) -> Option<String> {
    let o = q.as_obj()?;
    let (kind, _) = o.first()?;
    Some(
        match kind.as_str() {
            "scalar" => "int8",
            "product" => "pq",
            other => other,
        }
        .to_string(),
    )
}

/// A vector's quantization: its exact JSON when the short name still says
/// the same, else the short name's.
fn quantization(ix: &IndexDef, column: &str) -> Result<Option<J>> {
    let short = ix
        .vector
        .as_ref()
        .and_then(|v| v.params.get(param::QUANTIZATION))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let exact = opt(&ix.options, "quantization_config").and_then(|j| J::parse(j).ok());
    if let Some(e) = &exact {
        if short.is_none() || short == quantization_name(e) {
            return Ok(Some(e.clone()));
        }
    }
    let one = |k: &str, v: J| J::Obj(vec![(k.to_string(), v)]);
    Ok(match short.as_deref() {
        None | Some("none") => None,
        Some("int8" | "scalar") => Some(one(
            "scalar",
            J::Obj(vec![("type".into(), J::Str("int8".into()))]),
        )),
        Some("binary") => Some(one("binary", J::Obj(Vec::new()))),
        Some("pq" | "product") => Some(one(
            "product",
            J::Obj(vec![("compression".into(), J::Str("x16".into()))]),
        )),
        Some(other) => {
            return Err(Error::Query(format!(
            "Vector «{column}»: Qdrant no tiene la cuantización «{other}»: usá int8, binary o pq."
        )))
        }
    })
}

fn num(n: u64) -> J {
    J::Num(n.into())
}

/// A dense (or multi) vector's params: size, distance, datatype, storage,
/// HNSW and quantization. Notes go to `notes`.
fn dense_params(
    t: &TableSchema,
    c: &ColumnDef,
    v: &VecType,
    hnsw: (u64, u64),
    notes: &mut Vec<String>,
) -> Result<Obj> {
    let name = c.name.trim();
    let Some(dims) = v.dims.filter(|d| *d > 0) else {
        return Err(Error::Query(format!(
            "Falta la dimensión del vector «{name}» (por ejemplo vector(768))."
        )));
    };
    if let Some(w) = &v.widened {
        notes.push(format!(
            "«{name}»: Qdrant no guarda vectores {w}; se guarda como float32 (los valores no cambian)."
        ));
    }
    let ix = vector_index_of(t, name);
    let vi = ix.and_then(|i| i.vector.as_ref());
    let distance = match vi
        .and_then(|v| v.metric.as_deref())
        .filter(|m| !m.trim().is_empty())
    {
        Some(m) => distance_of(m)?,
        None => {
            notes.push(format!(
                "«{name}» no tiene índice vectorial: Qdrant pide una distancia, se usa Cosine con el índice HNSW por defecto."
            ));
            "Cosine"
        }
    };
    let mut p: Obj = vec![
        ("size".into(), num(dims as u64)),
        ("distance".into(), J::Str(distance.into())),
    ];
    if let Some(dt) = v.datatype {
        p.push(("datatype".into(), J::Str(dt.into())));
    }
    if let Some(d) = opt(&c.options, "on_disk") {
        p.push(("on_disk".into(), scalar(d)));
    }
    if v.kind == VectorKind::Multi {
        p.push((
            "multivector_config".into(),
            J::Obj(vec![("comparator".into(), J::Str("max_sim".into()))]),
        ));
    }
    if let Some(ix) = ix {
        // The vector's own HNSW: its extras, then m and ef_construct where
        // they aren't the collection's.
        let mut h = match opt(&ix.options, "hnsw_config").map(J::parse) {
            Some(Ok(J::Obj(o))) => o,
            _ => Obj::new(),
        };
        h.retain(|(k, _)| k != "m" && k != "ef_construct");
        let vp = vi.map(|v| &v.params);
        let get = |k: &str| {
            vp.and_then(|p| p.get(k))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| {
                    s.parse::<u64>().map_err(|_| {
                        Error::Query(format!(
                            "Vector «{name}»: «{k}» tiene que ser un número entero."
                        ))
                    })
                })
                .transpose()
        };
        let algorithm = vi
            .and_then(|v| v.algorithm.as_deref())
            .map(|a| a.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let (m, ef) = match algorithm.as_str() {
            "flat" => (Some(0), None),
            "" | "hnsw" => (
                get(param::M)?,
                get(param::EF_CONSTRUCTION)?.or(get("ef_construct")?),
            ),
            other => {
                return Err(Error::Query(format!(
                    "Vector «{name}»: Qdrant indexa con HNSW (o sin grafo, flat), no con «{other}»."
                )))
            }
        };
        let mut head = Obj::new();
        if let Some(m) = m.filter(|m| *m != hnsw.0) {
            head.push(("m".into(), num(m)));
        }
        if let Some(ef) = ef.filter(|ef| *ef != hnsw.1) {
            head.push(("ef_construct".into(), num(ef)));
        }
        head.extend(h);
        if !head.is_empty() {
            p.push(("hnsw_config".into(), J::Obj(head)));
        }
        if let Some(q) = quantization(ix, name)? {
            p.push(("quantization_config".into(), q));
        }
    }
    Ok(p)
}

/// A sparse vector's params: its modifier and its index's settings.
fn sparse_params(c: &ColumnDef) -> Obj {
    let mut p = Obj::new();
    let mut index = Obj::new();
    for k in ["on_disk", "datatype", "full_scan_threshold"] {
        if let Some(v) = opt(&c.options, k) {
            index.push((k.to_string(), scalar(v)));
        }
    }
    if !index.is_empty() {
        p.push(("index".into(), J::Obj(index)));
    }
    if let Some(m) = opt(&c.options, "modifier") {
        p.push(("modifier".into(), J::Str(m.to_string())));
    }
    p
}

/// What a collection is made of.
#[derive(Debug, Default)]
pub struct Plan {
    /// The body of `PUT /collections/<c>`.
    pub body: Obj,
    /// Said above the create (Spanish).
    pub notes: Vec<String>,
    /// Payload indexes: the field, its `field_schema` and what to say about it.
    pub indexes: Vec<(String, J, Option<String>)>,
}

/// The vector indexes, checked: one per dense vector, on its column alone.
fn check_vector_indexes(t: &TableSchema) -> Result<()> {
    let mut seen: Vec<&str> = Vec::new();
    for ix in t.indexes.iter().filter(|i| i.vector.is_some()) {
        let name = ix.name.trim();
        let [col] = ix.columns.as_slice() else {
            return Err(Error::Query(format!(
                "El índice vectorial «{name}» va sobre un solo vector."
            )));
        };
        let col = col.trim();
        let v = t
            .columns
            .iter()
            .find(|c| c.name.trim() == col)
            .and_then(column_vector);
        match v.map(|v| v.kind) {
            None => {
                return Err(Error::Query(format!(
                    "El índice vectorial «{name}» es sobre «{col}», que no es un vector."
                )))
            }
            Some(VectorKind::Sparse) => {
                return Err(Error::Query(format!(
                    "El índice vectorial «{name}»: un vector disperso no lleva índice HNSW (su índice es propio, con las opciones de la columna)."
                )))
            }
            _ => {}
        }
        if seen.contains(&col) {
            return Err(Error::Query(format!(
                "El vector «{col}» tiene más de un índice vectorial."
            )));
        }
        seen.push(col);
    }
    Ok(())
}

/// A payload index's field and `field_schema`, and what to say about it.
fn payload_index(t: &TableSchema, ix: &IndexDef) -> Result<(String, J, Option<String>)> {
    let name = ix.name.trim();
    let [col] = ix.columns.as_slice() else {
        return Err(Error::Query(format!(
            "El índice «{name}»: en Qdrant cada índice de payload es sobre un solo campo."
        )));
    };
    let column = t.columns.iter().find(|c| c.name.trim() == col.trim());
    if column.and_then(column_vector).is_some() {
        return Err(Error::Query(format!(
            "El índice «{name}» es sobre el vector «{col}»: marcalo como vectorial."
        )));
    }
    let kind = ix
        .kind
        .as_deref()
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| PAYLOAD_TYPES.contains(&k.as_str()));
    let ty = match kind {
        Some(k) => k,
        None => column
            .and_then(|c| payload_type_of(&c.data_type))
            .map(str::to_string)
            .ok_or_else(|| {
                Error::Query(format!(
                    "El índice «{name}»: falta su tipo (keyword, integer, float, bool, geo, datetime, text o uuid)."
                ))
            })?,
    };
    let mut notes = Vec::new();
    if ix.unique {
        notes.push("Qdrant no tiene índices únicos: se crea como uno común");
    }
    if ix.filter.as_deref().is_some_and(|f| !f.trim().is_empty()) {
        notes.push("Qdrant no tiene índices parciales: se crea sobre todos los puntos");
    }
    let params: Obj = ix
        .options
        .iter()
        .filter(|(k, v)| k.as_str() != "type" && !v.trim().is_empty())
        .map(|(k, v)| (k.clone(), scalar(v)))
        .collect();
    let schema = if params.is_empty() {
        J::Str(ty)
    } else {
        let mut o: Obj = vec![("type".into(), J::Str(ty))];
        o.extend(params);
        J::Obj(o)
    };
    let note = (!notes.is_empty()).then(|| format!("Índice «{name}»: {}.", notes.join("; ")));
    Ok((field_name(col), schema, note))
}

/// The collection `t` describes.
pub fn plan(t: &TableSchema) -> Result<Plan> {
    check_vector_indexes(t)?;
    let hnsw = collection_hnsw(t)?;
    let mut out = Plan::default();
    let mut dense: Vec<(&ColumnDef, Obj)> = Vec::new();
    let mut sparse: Obj = Vec::new();
    let mut payload: Vec<&str> = Vec::new();
    for c in &t.columns {
        let name = c.name.trim();
        if name.is_empty() || name == "id" {
            continue;
        }
        match column_vector(c) {
            Some(v) if v.kind == VectorKind::Sparse => {
                sparse.push((name.to_string(), J::Obj(sparse_params(c))))
            }
            Some(v) => dense.push((c, dense_params(t, c, &v, hnsw, &mut out.notes)?)),
            None => payload.push(name),
        }
    }
    let unnamed_opt = |c: &ColumnDef| opt(&c.options, "unnamed").map(|v| v == "true");
    let unnamed = match dense.as_slice() {
        [(c, _)] => unnamed_opt(c).unwrap_or(c.name.trim() == "vector"),
        many => {
            if many.iter().any(|(c, _)| unnamed_opt(c) == Some(true)) {
                return Err(Error::Query(
                    "Qdrant no mezcla el vector sin nombre con vectores con nombre: poneles nombre a todos.".into(),
                ));
            }
            false
        }
    };
    if unnamed {
        let (_, p) = dense.remove(0);
        out.body.push(("vectors".into(), J::Obj(p)));
    } else if !dense.is_empty() {
        let named: Obj = dense
            .into_iter()
            .map(|(c, p)| (c.name.trim().to_string(), J::Obj(p)))
            .collect();
        out.body.push(("vectors".into(), J::Obj(named)));
    }
    if !sparse.is_empty() {
        out.body.push(("sparse_vectors".into(), J::Obj(sparse)));
    }
    for k in SCALAR_OPTIONS {
        if let Some(v) = opt(&t.options, k) {
            let j = scalar(v);
            let ok = match *k {
                "sharding_method" => matches!(&j, J::Str(_)),
                "on_disk_payload" => matches!(&j, J::Bool(_)),
                _ => j.as_u64().is_some(),
            };
            if !ok {
                return Err(Error::Query(format!(
                    "La opción «{k}» no es válida: «{v}»."
                )));
            }
            out.body.push((k.to_string(), j));
        }
    }
    for k in JSON_OPTIONS {
        if let Some(o) = json_opt(&t.options, k)? {
            out.body.push((k.to_string(), J::Obj(o)));
        }
    }
    if !payload.is_empty() {
        out.notes.push(format!(
            "Campos del payload: {}. Qdrant no tiene esquema de payload: se guardan como llegan; solo sus índices se crean.",
            payload.join(", ")
        ));
    }
    for ix in t.indexes.iter().filter(|i| i.vector.is_none()) {
        out.indexes.push(payload_index(t, ix)?);
    }
    Ok(out)
}

/// A `#` comment line, on one line.
fn comment(s: &str) -> String {
    format!("# {}", s.replace(['\n', '\r'], " "))
}

/// The request that creates payload index `field` on `path`.
pub fn index_request(path: &str, field: &str, schema: &J) -> String {
    let body = J::Obj(vec![
        ("field_name".into(), J::Str(field.to_string())),
        ("field_schema".into(), schema.clone()),
    ]);
    format!("PUT {path}/index?wait=true\n{}", body.pretty())
}

/// `DELETE` / `PUT` of the collection and its payload index requests (which
/// wait, so what runs next finds them).
pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let name = t.name.trim();
    check_name(name)?;
    let path = format!("/collections/{}", seg(name));
    let plan = plan(t)?;
    let mut out = Vec::new();
    if parts.drop {
        // Dropping a collection that isn't there answers `false`: no error.
        out.push(format!("DELETE {path}"));
    }
    if parts.create {
        let mut s = String::new();
        if parts.if_exists && !parts.drop {
            s.push_str(&comment(
                "No hay «si no existe» para colecciones: si ya existe, la petición falla.",
            ));
            s.push('\n');
        }
        for n in &plan.notes {
            s.push_str(&comment(n));
            s.push('\n');
        }
        s.push_str(&format!("PUT {path}\n{}", J::Obj(plan.body).pretty()));
        out.push(s);
    }
    if parts.indexes {
        for (field, schema, note) in &plan.indexes {
            let mut s = note
                .as_deref()
                .map(|n| comment(n) + "\n")
                .unwrap_or_default();
            s.push_str(&index_request(&path, field, schema));
            out.push(s);
        }
    }
    Ok(out.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::VectorIndex;
    use dbine_driver_elasticsearch::console::{self, Command};

    fn col(name: &str, ty: &str, opts: &[(&str, &str)]) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            options: opts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn vix(col: &str, algorithm: &str, metric: &str, params: &[(&str, &str)]) -> IndexDef {
        IndexDef {
            name: col.into(),
            columns: vec![col.into()],
            vector: Some(VectorIndex {
                algorithm: (!algorithm.is_empty()).then(|| algorithm.into()),
                metric: (!metric.is_empty()).then(|| metric.into()),
                params: params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }),
            ..Default::default()
        }
    }

    fn pix(name: &str, col: &str, kind: &str, opts: &[(&str, &str)]) -> IndexDef {
        IndexDef {
            name: name.into(),
            columns: vec![col.into()],
            kind: (!kind.is_empty()).then(|| kind.into()),
            options: opts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn table(columns: Vec<ColumnDef>, indexes: Vec<IndexDef>) -> TableSchema {
        TableSchema {
            kind: "collection".into(),
            name: "docs".into(),
            columns,
            indexes,
            ..Default::default()
        }
    }

    /// The requests of a script: method, path and body.
    fn requests(script: &str) -> Vec<(String, String, J)> {
        console::parse(script)
            .unwrap()
            .into_iter()
            .map(|c| match c {
                Command::Http(r) => (
                    r.method,
                    r.path,
                    r.body.map(|b| J::parse(&b).unwrap()).unwrap_or(J::Null),
                ),
                Command::Sql(s) => panic!("{s}"),
            })
            .collect()
    }

    fn all() -> DdlParts {
        DdlParts {
            create: true,
            indexes: true,
            ..Default::default()
        }
    }

    #[test]
    fn vector_types_in_this_and_other_spellings() {
        let v = |s: &str| vector_type(s).unwrap();
        assert_eq!(
            (v("vector(768)").dims, v("vector(768)").datatype),
            (Some(768), None)
        );
        assert_eq!(v("vector(3, uint8)").datatype, Some("uint8"));
        assert_eq!(v("vector(3, float16)").datatype, Some("float16"));
        assert_eq!(v("halfvec(3)").datatype, Some("float16"));
        assert_eq!(v("VECTOR(3, FLOAT32)").datatype, None);
        assert_eq!(v("dense_vector(3, byte)").widened.as_deref(), Some("byte"));
        assert_eq!(v("multivector(128)").kind, VectorKind::Multi);
        assert_eq!(v("sparse_vector").kind, VectorKind::Sparse);
        assert_eq!(v("sparsevec(5)").kind, VectorKind::Sparse);
        assert!(vector_type("keyword").is_none());
        assert!(vector_type("vectors").is_none());
        assert_eq!(payload_type_of("text"), Some("text"));
        assert_eq!(payload_type_of("varchar(20)"), Some("keyword"));
        assert_eq!(payload_type_of("bigint"), Some("integer"));
        assert_eq!(payload_type_of("double precision"), Some("float"));
        assert_eq!(
            payload_type_of("timestamp with time zone"),
            Some("datetime")
        );
        assert_eq!(payload_type_of("jsonb"), None);
    }

    #[test]
    fn a_collection_with_named_vectors_sparse_ones_and_payload_indexes() {
        let mut t = table(
            vec![
                col("id", "integer", &[]),
                col("title", "keyword", &[]),
                col("body", "text", &[]),
                col("text", "vector(4)", &[("on_disk", "true")]),
                col("image", "vector(3, uint8)", &[]),
                col("colbert", "multivector(2)", &[]),
                col(
                    "bm25",
                    "sparse_vector",
                    &[("modifier", "idf"), ("on_disk", "true")],
                ),
            ],
            vec![
                vix(
                    "text",
                    "hnsw",
                    "cosine",
                    &[("m", "32"), ("ef_construction", "100")],
                ),
                vix("image", "", "ip", &[("quantization", "binary")]),
                vix("colbert", "flat", "cosine", &[]),
                pix("idx_title", "title", "", &[]),
                pix(
                    "idx_body",
                    "body",
                    "text",
                    &[("tokenizer", "word"), ("lowercase", "true")],
                ),
            ],
        );
        t.options.insert("shard_number".into(), "2".into());
        t.options.insert("on_disk_payload".into(), "true".into());
        t.options.insert(
            "quantization_config".into(),
            r#"{"scalar":{"type":"int8"}}"#.into(),
        );
        let script = table_ddl(&t, all()).unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 3, "{script}");
        let (m, p, body) = &reqs[0];
        assert_eq!((m.as_str(), p.as_str()), ("PUT", "/collections/docs"));
        assert_eq!(
            body.get("vectors").unwrap().compact(),
            r#"{"text":{"size":4,"distance":"Cosine","on_disk":true,"hnsw_config":{"m":32}},"image":{"size":3,"distance":"Dot","datatype":"uint8","quantization_config":{"binary":{}}},"colbert":{"size":2,"distance":"Cosine","multivector_config":{"comparator":"max_sim"},"hnsw_config":{"m":0}}}"#
        );
        assert_eq!(
            body.get("sparse_vectors").unwrap().compact(),
            r#"{"bm25":{"index":{"on_disk":true},"modifier":"idf"}}"#
        );
        assert_eq!(body.get("shard_number").and_then(J::as_u64), Some(2));
        assert_eq!(body.get("on_disk_payload").and_then(J::as_bool), Some(true));
        assert!(body.at(&["quantization_config", "scalar"]).is_some());
        assert_eq!(reqs[1].1, "/collections/docs/index?wait=true");
        assert_eq!(
            reqs[1].2.compact(),
            r#"{"field_name":"title","field_schema":"keyword"}"#
        );
        assert_eq!(
            reqs[2].2.compact(),
            r#"{"field_name":"body","field_schema":{"type":"text","lowercase":true,"tokenizer":"word"}}"#
        );
        // Payload fields without an index: told about, not created.
        assert!(
            script.contains("# Campos del payload: title, body."),
            "{script}"
        );
    }

    #[test]
    fn the_default_vector_and_a_vector_without_an_index() {
        let t = table(vec![col("vector", "vector(2)", &[])], vec![]);
        let script = table_ddl(&t, all()).unwrap();
        let reqs = requests(&script);
        assert_eq!(
            reqs[0].2.compact(),
            r#"{"vectors":{"size":2,"distance":"Cosine"}}"#
        );
        assert!(script.contains("no tiene índice vectorial"), "{script}");
        // Named `vector` when the column says so.
        let t = table(
            vec![col("vector", "vector(2)", &[("unnamed", "false")])],
            vec![vix("vector", "hnsw", "l1", &[])],
        );
        assert_eq!(
            requests(&table_ddl(&t, all()).unwrap())[0].2.compact(),
            r#"{"vectors":{"vector":{"size":2,"distance":"Manhattan"}}}"#
        );
        // The unnamed vector can't go with named ones.
        let t = table(
            vec![
                col("vector", "vector(2)", &[("unnamed", "true")]),
                col("other", "vector(2)", &[]),
            ],
            vec![],
        );
        assert!(table_ddl(&t, all()).is_err());
        // No vectors at all: an empty collection.
        let t = table(vec![col("title", "keyword", &[])], vec![]);
        assert_eq!(
            requests(&table_ddl(&t, all()).unwrap())[0].2.compact(),
            "{}"
        );
    }

    #[test]
    fn exact_settings_travel_in_the_options() {
        let mut hnsw_ix = vix(
            "text",
            "hnsw",
            "cosine",
            &[
                ("m", "16"),
                ("ef_construction", "100"),
                ("quantization", "pq"),
            ],
        );
        hnsw_ix.options.insert(
            "hnsw_config".into(),
            r#"{"payload_m":8,"on_disk":true}"#.into(),
        );
        hnsw_ix.options.insert(
            "quantization_config".into(),
            r#"{"product":{"compression":"x32","always_ram":true}}"#.into(),
        );
        let mut t = table(vec![col("text", "vector(4)", &[])], vec![hnsw_ix.clone()]);
        // The collection's HNSW is 32/200: the vector's 16/100 is its own.
        t.options.insert(
            "hnsw_config".into(),
            r#"{"m":32,"ef_construct":200}"#.into(),
        );
        let reqs = requests(&table_ddl(&t, all()).unwrap());
        assert_eq!(
            reqs[0].2.at(&["vectors", "text"]).unwrap().compact(),
            r#"{"size":4,"distance":"Cosine","hnsw_config":{"m":16,"ef_construct":100,"payload_m":8,"on_disk":true},"quantization_config":{"product":{"compression":"x32","always_ram":true}}}"#
        );
        // Another quantization chosen: the short name's, not the old JSON.
        hnsw_ix
            .vector
            .as_mut()
            .unwrap()
            .params
            .insert("quantization".into(), "int8".into());
        let t = table(vec![col("text", "vector(4)", &[])], vec![hnsw_ix]);
        let reqs = requests(&table_ddl(&t, all()).unwrap());
        assert_eq!(
            reqs[0]
                .2
                .at(&["vectors", "text", "quantization_config"])
                .unwrap()
                .compact(),
            r#"{"scalar":{"type":"int8"}}"#
        );
    }

    #[test]
    fn what_qdrant_cant_make_is_said() {
        let err = |t: TableSchema| table_ddl(&t, all()).unwrap_err().to_string();
        assert!(err(table(vec![col("v", "vector", &[])], vec![])).contains("dimensión"));
        assert!(err(table(
            vec![col("v", "vector(2)", &[])],
            vec![vix("v", "ivfflat", "cosine", &[])]
        ))
        .contains("HNSW"));
        assert!(err(table(
            vec![col("v", "vector(2)", &[])],
            vec![vix("v", "hnsw", "hamming", &[])]
        ))
        .contains("hamming"));
        assert!(err(table(
            vec![col("t", "keyword", &[])],
            vec![vix("t", "hnsw", "cosine", &[])]
        ))
        .contains("no es un vector"));
        assert!(err(table(
            vec![col("s", "sparse_vector", &[])],
            vec![vix("s", "hnsw", "cosine", &[])]
        ))
        .contains("disperso"));
        assert!(err(table(
            vec![col("j", "jsonb", &[])],
            vec![pix("ix", "j", "", &[])]
        ))
        .contains("falta su tipo"));
        let two = IndexDef {
            name: "ix".into(),
            columns: vec!["a".into(), "b".into()],
            kind: Some("keyword".into()),
            ..Default::default()
        };
        assert!(err(table(vec![], vec![two])).contains("un solo campo"));
        let mut t = table(vec![], vec![]);
        t.options.insert("hnsw_config".into(), "m=16".into());
        assert!(err(t).contains("hnsw_config"));
        let mut t = table(vec![], vec![]);
        t.name = "a/b".into();
        assert!(err(t).contains("no es válido"));
        // Unique and partial indexes are made plain, and the script says so.
        let mut ix = pix("ix_email", "email", "", &[]);
        ix.unique = true;
        let t = table(vec![col("email", "varchar(100)", &[])], vec![ix]);
        let script = table_ddl(&t, all()).unwrap();
        assert!(script.contains("no tiene índices únicos"), "{script}");
        assert!(script.contains(r#""field_schema": "keyword""#), "{script}");
        // An element Qdrant doesn't keep: float32, said.
        let script = table_ddl(
            &table(vec![col("v", "dense_vector(3, byte)", &[])], vec![]),
            all(),
        )
        .unwrap();
        assert!(script.contains("float32"), "{script}");
    }

    #[test]
    fn parts_drop_create_and_indexes() {
        let t = table(
            vec![col("v", "vector(2)", &[]), col("k", "keyword", &[])],
            vec![pix("k", "k", "", &[])],
        );
        let only = |parts: DdlParts| {
            requests(&table_ddl(&t, parts).unwrap())
                .into_iter()
                .map(|(m, p, _)| format!("{m} {p}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            only(DdlParts {
                drop: true,
                create: true,
                indexes: true,
                ..Default::default()
            }),
            [
                "DELETE /collections/docs",
                "PUT /collections/docs",
                "PUT /collections/docs/index?wait=true"
            ]
        );
        assert_eq!(
            only(DdlParts {
                indexes: true,
                ..Default::default()
            }),
            ["PUT /collections/docs/index?wait=true"]
        );
        let guarded = table_ddl(
            &t,
            DdlParts {
                create: true,
                if_exists: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(guarded.starts_with("# No hay «si no existe»"), "{guarded}");
    }

    #[test]
    fn the_designer_and_the_templates() {
        let d = designer();
        assert_eq!(d.kind, "collection");
        assert!(!d.primary_key && d.indexes && !d.columns_required);
        let v = d.vector_indexes.unwrap();
        assert_eq!(v.algorithms, ["hnsw", "flat"]);
        assert_eq!(v.metrics, ["cosine", "l2", "ip", "l1"]);
        for ty in &d.data_types {
            assert!(
                vector_type(ty).is_some() || PAYLOAD_TYPES.contains(ty),
                "{ty}"
            );
        }
        for tpl in templates() {
            let text = tpl.template.replace("{name}", "x");
            assert!(!requests(&text).is_empty(), "{}", tpl.label);
        }
    }
}
