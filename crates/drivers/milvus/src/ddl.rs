//! The collection designer ("Nueva colección") and the scripts built from a
//! [`TableSchema`], in console syntax.
//!
//! How a collection is a `TableSchema` (the same both ways: what
//! [`crate::schema`] reads is what this writes):
//!
//! - **Columns** are the fields, with Milvus's types: `Int64`,
//!   `VarChar(255)`, `Array(Int64, 16)`, `JSON`, `FloatVector(768)`,
//!   `Float16Vector(768)`, `BFloat16Vector(768)`, `Int8Vector(768)`,
//!   `BinaryVector(256)`, `SparseFloatVector`… (other engines' types are
//!   mapped: `vector(3)`, `halfvec(3)`, `bit(8)`, `sparsevec`, `varchar(50)`,
//!   `bigint`, `text`…). The primary key is one `Int64` or `VarChar` field;
//!   auto-increment is `autoID`. Column options: `partition_key`,
//!   `clustering_key`, and any other type parameter by its name
//!   (`enable_analyzer`, `analyzer_params`, `enable_match`, `mmap.enabled`…).
//! - **Vector indexes** ([`IndexDef::vector`]): the algorithm is the index
//!   type (`hnsw`, `ivf_flat`, `diskann`, `autoindex`…), the metric
//!   `cosine`, `l2`, `ip`, `hamming`, `jaccard` or `bm25`, the parameters
//!   `m` and `ef_construction` (HNSW's `M` and `efConstruction`), `lists`
//!   (`nlist`) and any other by Milvus's name. A vector without an index
//!   gets `AUTOINDEX` with `L2` (`HAMMING` for a binary one, `IP` for a
//!   sparse one), since Milvus loads no collection with an unindexed vector;
//!   the script says so.
//! - **Scalar indexes**: their type in `kind` (`INVERTED`, `BITMAP`,
//!   `STL_SORT`, `TRIE`, `NGRAM`, `AUTOINDEX`…). Milvus has no unique or
//!   partial ones: they're made plain, and the script says so.
//! - **Table options**: `enableDynamicField`, `shardsNum`, `partitionsNum`,
//!   `consistencyLevel`, `collection.ttl.seconds`, `mmap.enabled`, and as
//!   JSON `properties` (any other) and `functions` (BM25 and the rest). The
//!   table's comment is the collection's description.

use crate::collection::{param_json, type_text, Field, VECTOR_TYPES};
use crate::PREFIX;
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, ColumnDef, CreateTemplate, DdlParts, DesignerSpec, Error, Field as FormField, FieldKind,
    IndexDef, Result, TableSchema, VectorIndexSpec, VectorParamSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// Column options that aren't type parameters.
pub const KEY_OPTIONS: &[&str] = &["partition_key", "clustering_key"];

/// Table options given as one value, as `collections/create` names them.
pub const PARAM_OPTIONS: &[&str] = &["shardsNum", "partitionsNum", "consistencyLevel"];

/// Table options that are collection properties.
pub const PROPERTY_OPTIONS: &[&str] = &["collection.ttl.seconds", "mmap.enabled"];

pub const CONSISTENCY: &[&str] = &["Strong", "Bounded", "Session", "Eventually"];

fn tri(key: &'static str, label: &'static str, help: &'static str) -> FormField {
    FormField::new(
        key,
        label,
        FieldKind::Select(vec![("", "Por defecto"), ("true", "Sí"), ("false", "No")]),
    )
    .help(help)
}

fn json_field(key: &'static str, label: &'static str, placeholder: &'static str) -> FormField {
    FormField::new(key, label, FieldKind::Textarea)
        .placeholder(placeholder)
        .help("JSON, como lo toma la API de Milvus. Vacío: nada.")
}

pub fn designer() -> DesignerSpec {
    let p =
        |key: &'static str, algorithms: &[&'static str], default: &'static str| VectorParamSpec {
            key,
            algorithms: algorithms.to_vec(),
            default,
        };
    let hnsw = ["hnsw", "hnsw_sq", "hnsw_pq", "hnsw_prq"];
    DesignerSpec {
        kind: kinds::COLLECTION,
        label: "Nueva colección",
        data_types: vec![
            "Int64",
            "VarChar(255)",
            "FloatVector(768)",
            "Float16Vector(768)",
            "BFloat16Vector(768)",
            "Int8Vector(768)",
            "BinaryVector(256)",
            "SparseFloatVector",
            "Int8",
            "Int16",
            "Int32",
            "Bool",
            "Float",
            "Double",
            "JSON",
            "Array(VarChar(64), 16)",
            "Array(Int64, 16)",
            "Timestamptz",
            "Geometry",
        ],
        schemas: false,
        primary_key: true,
        auto_increment: true,
        defaults: true,
        nullability: true,
        comments: true,
        indexes: true,
        foreign_keys: false,
        column_options: vec![
            tri(
                "partition_key",
                "Clave de partición",
                "Sí: Milvus reparte las entidades en particiones por el valor de este campo (uno por colección).",
            ),
            tri(
                "clustering_key",
                "Clave de clustering",
                "Sí: la compactación agrupa las entidades por este campo (uno por colección).",
            ),
            tri(
                "enable_analyzer",
                "Analizador de texto",
                "Solo VarChar: lo separa en palabras, para BM25 y text_match.",
            ),
            tri(
                "enable_match",
                "Búsqueda por palabras",
                "Solo VarChar con analizador: permite filtrar con text_match.",
            ),
        ],
        table_options: vec![
            tri(
                "enableDynamicField",
                "Campo dinámico",
                "Sí: las entidades pueden traer claves fuera del esquema, guardadas en $meta.",
            ),
            FormField::new("shardsNum", "Shards", FieldKind::Number).placeholder("1"),
            FormField::new("partitionsNum", "Particiones (con clave de partición)", FieldKind::Number)
                .placeholder("16"),
            FormField::new(
                "consistencyLevel",
                "Consistencia",
                FieldKind::Select(vec![
                    ("", "Por defecto (Bounded)"),
                    ("Strong", "Strong"),
                    ("Bounded", "Bounded"),
                    ("Session", "Session"),
                    ("Eventually", "Eventually"),
                ]),
            ),
            FormField::new("collection.ttl.seconds", "TTL (segundos)", FieldKind::Number)
                .help("Las entidades más viejas que esto se borran solas. Vacío o 0: nunca."),
            tri(
                "mmap.enabled",
                "Memory map",
                "Sí: los datos se leen del disco con mmap en lugar de tenerlos en memoria.",
            ),
            json_field(
                "properties",
                "Otras propiedades (JSON)",
                r#"{"partitionkey.isolation": "true"}"#,
            ),
            json_field(
                "functions",
                "Funciones (JSON)",
                r#"[{"name": "bm25", "type": "BM25", "inputFieldNames": ["texto"], "outputFieldNames": ["dispersos"]}]"#,
            ),
        ],
        columns_required: true,
        vector_indexes: Some(VectorIndexSpec {
            // Every index Milvus builds (see `vector_index_metrics` for
            // which takes which type and metric).
            algorithms: vec![
                "autoindex",
                "hnsw",
                "hnsw_sq",
                "hnsw_pq",
                "hnsw_prq",
                "ivf_flat",
                "ivf_sq8",
                "ivf_pq",
                "ivf_rabitq",
                "diskann",
                "scann",
                "flat",
                "bin_flat",
                "bin_ivf_flat",
                "minhash_lsh",
                "sparse_inverted_index",
                "sparse_wand",
            ],
            metrics: vec![
                metric::COSINE,
                metric::L2,
                metric::IP,
                metric::HAMMING,
                metric::JACCARD,
                "mhjaccard",
                "substructure",
                "superstructure",
                "bm25",
            ],
            params: vec![
                p(param::M, &hnsw, "16"),
                p(param::EF_CONSTRUCTION, &hnsw, "200"),
                p(param::LISTS, &["ivf_flat", "ivf_sq8", "ivf_pq", "ivf_rabitq", "scann", "bin_ivf_flat"], "128"),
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
            template: r#"# Una colección con clave Int64, un texto, un vector y su índice; se carga para consultarla.
POST /v2/vectordb/collections/create
{
  "collectionName": "{name}",
  "schema": {
    "autoID": false,
    "enableDynamicField": true,
    "fields": [
      {"fieldName": "id", "dataType": "Int64", "isPrimary": true},
      {"fieldName": "texto", "dataType": "VarChar", "elementTypeParams": {"max_length": 1024}},
      {"fieldName": "vector", "dataType": "FloatVector", "elementTypeParams": {"dim": 768}}
    ]
  },
  "indexParams": [
    {"fieldName": "vector", "indexName": "vector", "metricType": "COSINE", "indexType": "HNSW", "params": {"M": 16, "efConstruction": 200}}
  ]
}"#
            .into(),
        },
        CreateTemplate {
            kind: crate::ALIAS,
            label: "Nuevo alias",
            template: r#"POST /v2/vectordb/aliases/create
{"aliasName": "{name}", "collectionName": "mi_coleccion"}"#
                .into(),
        },
        CreateTemplate {
            kind: crate::PARTITION,
            label: "Nueva partición",
            template: r#"POST /v2/vectordb/partitions/create
{"collectionName": "mi_coleccion", "partitionName": "{name}"}"#
                .into(),
        },
    ]
}

fn opt<'a>(m: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// The name of a collection or field, checked as Milvus checks it: a
/// letter or `_` first, then letters, digits and `_`, up to 255.
pub fn check_name(field: bool, name: &str) -> Result<()> {
    let mut chars = name.chars();
    let ok = name.len() <= 255
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(Error::Query(if field {
            format!("El nombre de campo «{name}» no es válido en Milvus: empieza con una letra o _, y sigue con letras, dígitos o _ (hasta 255).")
        } else {
            format!("El nombre de colección «{name}» no es válido en Milvus: empieza con una letra o _, y sigue con letras, dígitos o _ (hasta 255).")
        }))
    }
}

/// A type with its parameters split: `Array(VarChar(32), 8)` →
/// `("array", ["VarChar(32)", "8"])`.
fn split_type(t: &str) -> (String, Vec<String>) {
    let t = t.trim();
    let Some(open) = t.find('(') else {
        return (t.to_ascii_lowercase(), Vec::new());
    };
    let head = t[..open].trim().to_ascii_lowercase();
    let inner = t[open + 1..]
        .trim_end()
        .strip_suffix(')')
        .unwrap_or(&t[open + 1..]);
    let (mut args, mut depth, mut cur) = (Vec::new(), 0, String::new());
    for c in inner.chars() {
        match c {
            '(' | '[' | '<' => depth += 1,
            ')' | ']' | '>' => depth -= 1,
            ',' if depth == 0 => {
                args.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().to_string());
    }
    (head, args)
}

/// A field's type from a column's type text: Milvus's own spelling, or
/// another engine's mapped to Milvus's. `None` for a type Milvus has no
/// match for. Notes for what changes go to `notes`.
pub fn field_type(data_type: &str, notes: &mut Vec<String>, column: &str) -> Option<Field> {
    let (head, args) = split_type(data_type);
    let num = |i: usize| args.get(i).and_then(|a| a.trim().parse::<u32>().ok());
    let mut f = Field::default();
    let param = |f: &mut Field, k: &str, v: String| f.params.push((k.to_string(), v));
    let vector = |f: &mut Field, ty: &str, dims: Option<u32>| {
        f.ty = ty.into();
        if let Some(d) = dims {
            f.params.push(("dim".into(), d.to_string()));
        }
    };
    match head.as_str() {
        "int64" | "bigint" | "int8_t" | "long" | "bigserial" => f.ty = "Int64".into(),
        "int32" | "int" | "integer" | "int4" | "serial" | "mediumint" => f.ty = "Int32".into(),
        "int16" | "smallint" | "int2" | "short" => f.ty = "Int16".into(),
        "int8" | "tinyint" | "byte" => f.ty = "Int8".into(),
        "bool" | "boolean" => f.ty = "Bool".into(),
        "float" | "real" | "float4" => f.ty = "Float".into(),
        "double" | "float8" | "double precision" => f.ty = "Double".into(),
        "numeric" | "decimal" | "number" | "money" => {
            notes.push(format!(
                "«{column}»: Milvus no tiene decimales exactos; se guarda como Double."
            ));
            f.ty = "Double".into();
        }
        "varchar" | "string" | "char" | "nvarchar" | "nchar" | "character varying" | "varchar2"
        | "nvarchar2" | "character" | "citext" | "enum" => {
            f.ty = "VarChar".into();
            param(&mut f, "max_length", num(0).unwrap_or(65_535).to_string());
        }
        "text" | "longtext" | "mediumtext" | "ntext" | "clob" => {
            f.ty = "VarChar".into();
            param(&mut f, "max_length", "65535".into());
        }
        "uuid" | "uniqueidentifier" => {
            f.ty = "VarChar".into();
            param(&mut f, "max_length", "36".into());
        }
        "json" | "jsonb" | "object" | "variant" => f.ty = "JSON".into(),
        "timestamptz" | "timestamp with time zone" => f.ty = "Timestamptz".into(),
        "timestamp" | "datetime" | "datetime2" | "date" | "time" | "smalldatetime"
        | "datetimeoffset" => {
            notes.push(format!(
                "«{column}»: se guarda como VarChar(64) con el texto de la fecha (Milvus solo tiene Timestamptz, con zona)."
            ));
            f.ty = "VarChar".into();
            param(&mut f, "max_length", "64".into());
        }
        "geometry" | "geography" => f.ty = "Geometry".into(),
        "array" => {
            let el = field_type(
                args.first().map(String::as_str).unwrap_or(""),
                notes,
                column,
            )?;
            if el.is_vector() || matches!(el.ty.as_str(), "Array" | "JSON") {
                return None;
            }
            f.ty = "Array".into();
            if let Some(ml) = el.param("max_length") {
                param(&mut f, "max_length", ml.to_string());
            }
            f.element = Some(el.ty);
            param(&mut f, "max_capacity", num(1).unwrap_or(4096).to_string());
        }
        "floatvector" | "float_vector" | "vector" | "dense_vector" | "knn_vector"
        | "real_vector" => vector(&mut f, "FloatVector", num(0)),
        "float16vector" | "float16_vector" | "halfvec" | "half_vector" => {
            vector(&mut f, "Float16Vector", num(0))
        }
        "bfloat16vector" | "bfloat16_vector" => vector(&mut f, "BFloat16Vector", num(0)),
        "int8vector" | "int8_vector" => vector(&mut f, "Int8Vector", num(0)),
        "binaryvector" | "binary_vector" | "bit" | "bit_vector" => {
            vector(&mut f, "BinaryVector", num(0))
        }
        "sparsefloatvector" | "sparse_float_vector" | "sparsevec" | "sparse_vector" => {
            f.ty = "SparseFloatVector".into()
        }
        _ => return None,
    }
    // An element named in the vector's type: `vector(3, float16)`.
    if f.ty == "FloatVector" {
        match args.get(1).map(|a| a.to_ascii_lowercase()).as_deref() {
            Some("float16" | "f16" | "half") => f.ty = "Float16Vector".into(),
            Some("bfloat16" | "bf16") => f.ty = "BFloat16Vector".into(),
            Some("int8" | "i8") => f.ty = "Int8Vector".into(),
            Some("bit" | "binary") => f.ty = "BinaryVector".into(),
            Some("float64" | "f64" | "double") => notes.push(format!(
                "«{column}»: Milvus no guarda vectores float64; se guarda como FloatVector (float32)."
            )),
            _ => {}
        }
    }
    Some(f)
}

/// The metric's name as Milvus writes it.
pub fn metric_type(m: &str) -> String {
    match m.trim().to_ascii_lowercase().as_str() {
        "cosine" => "COSINE".into(),
        "l2" | "euclid" | "euclidean" => "L2".into(),
        "ip" | "dot" | "inner_product" => "IP".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// The standard name of a Milvus metric.
pub fn metric_of(m: &str) -> String {
    match m {
        "COSINE" => metric::COSINE.into(),
        "L2" => metric::L2.into(),
        "IP" => metric::IP.into(),
        "HAMMING" => metric::HAMMING.into(),
        "JACCARD" => metric::JACCARD.into(),
        other => other.to_ascii_lowercase(),
    }
}

/// HNSW's family, whose `M` is the standard `m`.
pub fn is_hnsw(index_type: &str) -> bool {
    index_type.to_ascii_uppercase().starts_with("HNSW")
}

/// A vector index parameter's name as Milvus takes it.
pub fn milvus_param(index_type: &str, key: &str) -> String {
    match key {
        param::M if is_hnsw(index_type) => "M".into(),
        param::EF_CONSTRUCTION => "efConstruction".into(),
        param::LISTS => "nlist".into(),
        other => other.into(),
    }
}

/// A Milvus index parameter's name as DBine's standard one, where there is.
pub fn standard_param(index_type: &str, key: &str) -> String {
    match key {
        "M" if is_hnsw(index_type) => param::M.into(),
        "efConstruction" => param::EF_CONSTRUCTION.into(),
        "nlist" => param::LISTS.into(),
        other => other.into(),
    }
}

/// What a collection is made of.
#[derive(Debug, Default)]
pub struct Plan {
    pub name: String,
    pub fields: Vec<Field>,
    pub auto_id: bool,
    pub dynamic: Option<bool>,
    pub description: String,
    /// `shardsNum`, `partitionsNum`, `consistencyLevel`.
    pub params: Obj,
    /// Properties `collections/create` takes (in its `params`, see
    /// [`crate::collection::create_param`]), by property name.
    pub create_properties: Obj,
    /// The rest, by `alter_properties`.
    pub properties: Obj,
    pub functions: Vec<J>,
    /// `indexes/create`'s entries.
    pub indexes: Vec<J>,
    /// Said above the create (Spanish).
    pub notes: Vec<String>,
}

fn default_json(v: &str, f: &Field, column: &str) -> Result<J> {
    let t = v.trim();
    let unquoted = t
        .strip_prefix('\'')
        .and_then(|x| x.strip_suffix('\''))
        .or_else(|| t.strip_prefix('"').and_then(|x| x.strip_suffix('"')));
    let bad = || {
        Error::Query(format!(
            "«{column}»: el valor por defecto «{t}» no es un {}.",
            f.ty
        ))
    };
    Ok(match f.ty.as_str() {
        "Int8" | "Int16" | "Int32" | "Int64" => J::Num(t.parse::<i64>().map_err(|_| bad())?.into()),
        "Float" | "Double" => J::Num(serde_json::from_str(t).map_err(|_| bad())?),
        "Bool" => match t.to_ascii_lowercase().as_str() {
            "true" | "1" => J::Bool(true),
            "false" | "0" => J::Bool(false),
            _ => return Err(bad()),
        },
        "JSON" => J::parse(t).map_err(|_| bad())?,
        _ => J::Str(unquoted.unwrap_or(t).to_string()),
    })
}

/// The field a column is.
fn field_of(t: &TableSchema, c: &ColumnDef, pk: &str, notes: &mut Vec<String>) -> Result<Field> {
    let name = c.name.trim();
    check_name(true, name)?;
    let mut f = field_type(&c.data_type, notes, name).ok_or_else(|| {
        Error::Query(format!(
            "«{name}»: Milvus no tiene el tipo «{}» (por ejemplo Int64, VarChar(255), FloatVector(768), JSON).",
            c.data_type.trim()
        ))
    })?;
    f.name = name.to_string();
    if f.is_vector() && !f.is_sparse() && f.dims().is_none_or(|d| d == 0) {
        return Err(Error::Query(format!(
            "Falta la dimensión del vector «{name}» (por ejemplo FloatVector(768))."
        )));
    }
    f.primary = name == pk;
    if f.primary {
        if !matches!(f.ty.as_str(), "Int64" | "VarChar") {
            return Err(Error::Query(format!(
                "La clave primaria «{name}» tiene que ser Int64 o VarChar en Milvus, no {}.",
                f.ty
            )));
        }
        f.auto_id = c.auto_increment;
    } else {
        f.nullable = c.nullable;
        if c.auto_increment {
            notes.push(format!(
                "«{name}»: Milvus genera solo la clave primaria (autoID); este campo se crea sin valor automático."
            ));
        }
    }
    if let Some(d) = c.default_value.as_deref().filter(|d| !d.trim().is_empty()) {
        if f.primary || f.is_vector() {
            notes.push(format!(
                "«{name}»: Milvus no da valores por defecto a la clave primaria ni a los vectores; se deja sin él."
            ));
        } else {
            f.default = Some(default_json(d, &f, name)?);
        }
    }
    f.partition_key = opt(&c.options, "partition_key") == Some("true");
    f.clustering_key = opt(&c.options, "clustering_key") == Some("true");
    for (k, v) in &c.options {
        let v = v.trim();
        if KEY_OPTIONS.contains(&k.as_str()) || v.is_empty() || f.param(k).is_some() {
            continue;
        }
        f.params.push((k.clone(), v.to_string()));
    }
    // `collections/create` takes no field's description (checked on 3.0).
    if c.comment.as_deref().is_some_and(|d| !d.trim().is_empty()) {
        notes.push(format!(
            "«{name}»: la API REST de Milvus no guarda la descripción de un campo; se crea sin ella."
        ));
    }
    let _ = t;
    Ok(f)
}

/// The vector indexes Milvus builds, loads and searches, by vector type,
/// with the metrics each takes (every combination tried against Milvus
/// 2.6.27). A sparse vector made by BM25 is searched by BM25, any other by
/// inner product. GPU indexes (`GPU_*`) aren't here: a server without a GPU
/// refuses them, and they're passed as written.
pub fn vector_index_metrics(f: &Field, algorithm: &str) -> Option<&'static [&'static str]> {
    const FLOATS: &[&str] = &["L2", "IP", "COSINE"];
    const BINARY_ALL: &[&str] = &[
        "HAMMING",
        "JACCARD",
        "MHJACCARD",
        "SUBSTRUCTURE",
        "SUPERSTRUCTURE",
    ];
    match (f.ty.as_str(), algorithm) {
        (
            "FloatVector" | "Float16Vector" | "BFloat16Vector",
            "FLAT" | "IVF_FLAT" | "IVF_SQ8" | "IVF_PQ" | "IVF_RABITQ" | "HNSW" | "HNSW_SQ"
            | "HNSW_PQ" | "HNSW_PRQ" | "DISKANN" | "SCANN" | "AUTOINDEX",
        ) => Some(FLOATS),
        ("Int8Vector", "HNSW" | "HNSW_SQ" | "HNSW_PQ" | "HNSW_PRQ" | "AUTOINDEX") => Some(FLOATS),
        ("BinaryVector", "HNSW" | "BIN_FLAT" | "MINHASH_LSH") => Some(BINARY_ALL),
        ("BinaryVector", "AUTOINDEX") => Some(&["HAMMING", "JACCARD", "MHJACCARD"]),
        ("BinaryVector", "BIN_IVF_FLAT") => Some(&["HAMMING", "JACCARD"]),
        ("SparseFloatVector", "AUTOINDEX" | "SPARSE_INVERTED_INDEX" | "SPARSE_WAND") => {
            Some(if f.function_output {
                &["BM25"]
            } else {
                &["IP"]
            })
        }
        _ => None,
    }
}

/// The vector indexes a type takes, for the reason a refusal gives.
fn algorithms_for(f: &Field) -> Vec<&'static str> {
    const ALL: &[&str] = &[
        "AUTOINDEX",
        "HNSW",
        "HNSW_SQ",
        "HNSW_PQ",
        "HNSW_PRQ",
        "IVF_FLAT",
        "IVF_SQ8",
        "IVF_PQ",
        "IVF_RABITQ",
        "DISKANN",
        "SCANN",
        "FLAT",
        "BIN_FLAT",
        "BIN_IVF_FLAT",
        "MINHASH_LSH",
        "SPARSE_INVERTED_INDEX",
        "SPARSE_WAND",
    ];
    ALL.iter()
        .copied()
        .filter(|a| vector_index_metrics(f, a).is_some())
        .collect()
}

/// An index of `t` as `indexes/create` takes it.
fn index_json(fields: &[Field], ix: &IndexDef, notes: &mut Vec<String>) -> Result<J> {
    let name = ix.name.trim();
    let [col] = ix.columns.as_slice() else {
        return Err(Error::Query(format!(
            "El índice «{name}»: en Milvus cada índice es sobre un solo campo."
        )));
    };
    let col = col.trim();
    let Some(f) = fields.iter().find(|f| f.name == col) else {
        return Err(Error::Query(format!(
            "El índice «{name}» es sobre «{col}», que no es un campo de la colección."
        )));
    };
    let index_name = if name.is_empty() { col } else { name };
    let mut o: Obj = vec![
        ("fieldName".into(), J::Str(col.into())),
        ("indexName".into(), J::Str(index_name.into())),
    ];
    let mut params = Obj::new();
    match &ix.vector {
        Some(v) => {
            if !f.is_vector() {
                return Err(Error::Query(format!(
                    "El índice vectorial «{index_name}» es sobre «{col}», que no es un vector."
                )));
            }
            let algorithm = v
                .algorithm
                .as_deref()
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .unwrap_or("autoindex")
                .to_ascii_uppercase();
            let gpu = algorithm.starts_with("GPU_");
            let allowed: &[&str] = match vector_index_metrics(f, &algorithm) {
                Some(m) => m,
                None if gpu => {
                    notes.push(format!(
                        "Índice «{index_name}»: {algorithm} se arma solo en un servidor de Milvus con GPU; va como está escrito."
                    ));
                    &["L2", "IP", "COSINE"]
                }
                None => {
                    return Err(Error::Query(format!(
                    "El índice «{index_name}»: Milvus no indexa un {} con {algorithm} (sí con {}).",
                    f.ty,
                    algorithms_for(f).join(", ")
                )))
                }
            };
            let metric = match v.metric.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                Some(m) => metric_type(m),
                None => allowed[0].to_string(),
            };
            if !allowed.contains(&metric.as_str()) {
                return Err(Error::Query(format!(
                    "El índice «{index_name}»: con {algorithm}, un {} se compara con {} en Milvus, no con {metric}.",
                    f.ty,
                    allowed.join(", ")
                )));
            }
            o.push(("metricType".into(), J::Str(metric)));
            o.push(("indexType".into(), J::Str(algorithm.clone())));
            for (k, val) in &v.params {
                if val.trim().is_empty() || k == param::QUANTIZATION {
                    continue;
                }
                params.push((milvus_param(&algorithm, k), param_json(val)));
            }
        }
        None => {
            if f.is_vector() {
                return Err(Error::Query(format!(
                    "El índice «{index_name}» es sobre el vector «{col}»: marcalo como vectorial."
                )));
            }
            let kind = ix
                .kind
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .unwrap_or("AUTOINDEX")
                .to_ascii_uppercase();
            o.push(("indexType".into(), J::Str(kind)));
            // One whole note per case, each translated as is.
            if ix.unique {
                notes.push(format!(
                    "Índice «{index_name}»: Milvus no tiene índices únicos; se crea como uno común."
                ));
            }
            if ix.filter.as_deref().is_some_and(|f| !f.trim().is_empty()) {
                notes.push(format!(
                    "Índice «{index_name}»: Milvus no tiene índices parciales; se crea sobre todas las entidades."
                ));
            }
            // Milvus indexes a JSON field by the type its values are cast to.
            let cast_given = ix
                .options
                .get("json_cast_type")
                .is_some_and(|v| !v.trim().is_empty());
            if f.ty == "JSON" && !cast_given {
                params.push(("json_cast_type".into(), J::Str("JSON".into())));
                notes.push(format!(
                    "Índice «{index_name}» sobre el JSON «{col}»: Milvus pide el tipo al que convierte los valores (json_cast_type); queda JSON, que indexa todas sus rutas. Para una sola, poné json_path y json_cast_type (varchar, double, bool, array_varchar, array_double o array_bool) en las opciones del índice."
                ));
            }
        }
    }
    for (k, v) in &ix.options {
        if !v.trim().is_empty() && !params.iter().any(|(n, _)| n == k) {
            params.push((k.clone(), param_json(v)));
        }
    }
    if !params.is_empty() {
        params.sort_by(|a, b| a.0.cmp(&b.0));
        o.push(("params".into(), J::Obj(params)));
    }
    Ok(J::Obj(o))
}

/// The collection `t` describes.
pub fn plan(t: &TableSchema) -> Result<Plan> {
    let name = t.name.trim();
    check_name(false, name)?;
    let pk = match t.primary_key.as_ref().map(|k| k.columns.as_slice()) {
        Some([one]) => one.trim().to_string(),
        Some([_, _, ..]) => {
            return Err(Error::Query(
                "Milvus tiene una clave primaria de un solo campo (Int64 o VarChar).".into(),
            ))
        }
        _ => {
            return Err(Error::Query(
                "Milvus necesita una clave primaria: un campo Int64 o VarChar.".into(),
            ))
        }
    };
    let mut out = Plan {
        name: name.to_string(),
        description: t.comment.clone().unwrap_or_default().trim().to_string(),
        ..Default::default()
    };
    for c in &t.columns {
        if c.name.trim().is_empty() {
            continue;
        }
        out.fields.push(field_of(t, c, &pk, &mut out.notes)?);
    }
    if !out.fields.iter().any(|f| f.primary) {
        return Err(Error::Query(format!(
            "La clave primaria «{pk}» no es una de las columnas."
        )));
    }
    if !out.fields.iter().any(Field::is_vector) {
        return Err(Error::Query(
            "Una colección de Milvus necesita al menos un vector (por ejemplo FloatVector(768))."
                .into(),
        ));
    }
    if out.fields.iter().filter(|f| f.partition_key).count() > 1 {
        return Err(Error::Query(
            "Milvus tiene una sola clave de partición por colección.".into(),
        ));
    }
    if out.fields.iter().filter(|f| f.clustering_key).count() > 1 {
        return Err(Error::Query(
            "Milvus tiene una sola clave de clustering por colección.".into(),
        ));
    }
    out.auto_id = out.fields.iter().any(|f| f.primary && f.auto_id);
    out.dynamic = opt(&t.options, "enableDynamicField").map(|v| v == "true");
    for k in PARAM_OPTIONS {
        if let Some(v) = opt(&t.options, k) {
            let j = param_json(v);
            let ok = match *k {
                "consistencyLevel" => CONSISTENCY.contains(&v),
                _ => j.as_u64().is_some(),
            };
            if !ok {
                return Err(Error::Query(format!(
                    "La opción «{k}» no es válida: «{v}»."
                )));
            }
            if *k == "partitionsNum" && !out.fields.iter().any(|f| f.partition_key) {
                continue;
            }
            out.params.push((k.to_string(), j));
        }
    }
    for k in PROPERTY_OPTIONS {
        if let Some(v) = opt(&t.options, k) {
            if crate::collection::create_param(k).is_some() {
                out.create_properties.push((k.to_string(), param_json(v)));
            } else {
                out.properties.push((k.to_string(), J::Str(v.to_string())));
            }
        }
    }
    if let Some(p) = opt(&t.options, "properties") {
        match J::parse(p) {
            Ok(J::Obj(o)) => out
                .properties
                .extend(o.into_iter().map(|(k, v)| (k, J::Str(v.text())))),
            _ => {
                return Err(Error::Query(
                    "La opción «properties» tiene que ser un objeto JSON.".into(),
                ))
            }
        }
    }
    if let Some(fs) = opt(&t.options, "functions") {
        match J::parse(fs) {
            Ok(J::Arr(a)) => out.functions = a,
            _ => {
                return Err(Error::Query(
                    "La opción «functions» tiene que ser una lista JSON de funciones.".into(),
                ))
            }
        }
    }
    // A function's output (BM25's sparse vector…) is searched its way.
    for func in &out.functions {
        for name in func
            .get("outputFieldNames")
            .and_then(J::as_arr)
            .unwrap_or_default()
        {
            let name = name.text();
            if let Some(f) = out.fields.iter_mut().find(|f| f.name == name) {
                f.function_output = true;
            }
        }
    }
    let mut indexed: Vec<String> = Vec::new();
    for ix in &t.indexes {
        let j = index_json(&out.fields, ix, &mut out.notes)?;
        if ix.vector.is_some() {
            let col = ix.columns[0].trim().to_string();
            if indexed.contains(&col) {
                return Err(Error::Query(format!(
                    "El vector «{col}» tiene más de un índice vectorial."
                )));
            }
            indexed.push(col);
        }
        out.indexes.push(j);
    }
    // Milvus loads no collection with an unindexed vector.
    for f in out.fields.iter().filter(|f| f.is_vector()) {
        if indexed.contains(&f.name) {
            continue;
        }
        let metric = match f.ty.as_str() {
            "BinaryVector" => "HAMMING",
            "SparseFloatVector" if f.function_output => "BM25",
            "SparseFloatVector" => "IP",
            _ => "L2",
        };
        out.notes.push(format!(
            "«{}» no tiene índice vectorial: Milvus no carga una colección con un vector sin índice; se crea AUTOINDEX con {metric}.",
            f.name
        ));
        out.indexes.push(J::Obj(vec![
            ("fieldName".into(), J::Str(f.name.clone())),
            ("indexName".into(), J::Str(f.name.clone())),
            ("metricType".into(), J::Str(metric.into())),
            ("indexType".into(), J::Str("AUTOINDEX".into())),
        ]));
    }
    // Indexes in the schema's order.
    let pos = |j: &J| {
        let f = j.get("fieldName").map(J::text).unwrap_or_default();
        out.fields.iter().position(|x| x.name == f)
    };
    let mut ix = std::mem::take(&mut out.indexes);
    ix.sort_by_key(|j| (pos(j), j.get("indexName").map(J::text)));
    out.indexes = ix;
    Ok(out)
}

impl Plan {
    /// The body of `collections/create` (without its indexes).
    pub fn create_body(&self) -> J {
        let mut schema: Obj = vec![("autoID".into(), J::Bool(self.auto_id))];
        if let Some(d) = self.dynamic {
            schema.push(("enableDynamicField".into(), J::Bool(d)));
        }
        schema.push((
            "fields".into(),
            J::Arr(
                self.fields
                    .iter()
                    .map(crate::collection::field_json)
                    .collect(),
            ),
        ));
        if !self.functions.is_empty() {
            schema.push(("functions".into(), J::Arr(self.functions.clone())));
        }
        let mut body: Obj = vec![("collectionName".into(), J::Str(self.name.clone()))];
        if !self.description.is_empty() {
            body.push(("description".into(), J::Str(self.description.clone())));
        }
        body.push(("schema".into(), J::Obj(schema)));
        let mut params = self.params.clone();
        params.extend(self.create_properties.iter().filter_map(|(k, v)| {
            crate::collection::create_param(k).map(|p| (p.to_string(), v.clone()))
        }));
        if !params.is_empty() {
            body.push(("params".into(), J::Obj(params)));
        }
        J::Obj(body)
    }

    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }
}

/// A `#` comment line, on one line.
pub fn comment(s: &str) -> String {
    format!("# {}", s.replace(['\n', '\r'], " "))
}

/// A console request of `endpoint` with a compact body.
pub fn req(endpoint: &str, body: J) -> String {
    format!("POST {PREFIX}/{endpoint}\n{}", body.pretty())
}

pub fn named(name: &str) -> J {
    crate::named(name)
}

/// `drop` / `create` of the collection, its other properties, its indexes,
/// and its load (once every vector has an index, so it can be queried).
pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let plan = plan(t)?;
    let name = plan.name.clone();
    let mut out = Vec::new();
    if parts.drop {
        // Dropping a collection that isn't there answers OK: no error.
        out.push(req("collections/drop", named(&name)));
    }
    if parts.create {
        let mut s = String::new();
        if parts.if_exists && !parts.drop {
            s.push_str(&comment(
                "No hay «si no existe» para colecciones: si ya existe, el pedido falla.",
            ));
            s.push('\n');
        }
        for n in &plan.notes {
            s.push_str(&comment(n));
            s.push('\n');
        }
        s.push_str(&req("collections/create", plan.create_body()));
        out.push(s);
        if !plan.properties.is_empty() {
            out.push(req(
                "collections/alter_properties",
                J::Obj(vec![
                    ("collectionName".into(), J::Str(name.clone())),
                    ("properties".into(), J::Obj(plan.properties.clone())),
                ]),
            ));
        }
    }
    if parts.indexes && !plan.indexes.is_empty() {
        out.push(req(
            "indexes/create",
            J::Obj(vec![
                ("collectionName".into(), J::Str(name.clone())),
                ("indexParams".into(), J::Arr(plan.indexes.clone())),
            ]),
        ));
        out.push(req("collections/load", named(&name)));
    }
    Ok(out.join("\n\n"))
}

/// The type text of a plan's field (as the tree shows it).
pub fn shown_type(f: &Field) -> String {
    type_text(
        &f.ty,
        f.element.as_deref(),
        f.param("max_length"),
        f.param("max_capacity"),
        f.dims(),
    )
}

/// Whether a type is one of Milvus's vectors.
pub fn is_vector_type(ty: &str) -> bool {
    VECTOR_TYPES.contains(&ty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{KeyDef, VectorIndex};

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            nullable: false,
            ..Default::default()
        }
    }

    fn table(cols: Vec<ColumnDef>, indexes: Vec<IndexDef>) -> TableSchema {
        TableSchema {
            kind: "collection".into(),
            name: "docs".into(),
            columns: cols,
            primary_key: Some(KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            indexes,
            ..Default::default()
        }
    }

    fn vix(name: &str, col: &str, alg: &str, metric: &str, params: &[(&str, &str)]) -> IndexDef {
        IndexDef {
            name: name.into(),
            columns: vec![col.into()],
            vector: Some(VectorIndex {
                algorithm: Some(alg.into()),
                metric: Some(metric.into()),
                params: params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn types_milvus_and_other_engines() {
        let mut notes = Vec::new();
        let t =
            |s: &str, notes: &mut Vec<String>| field_type(s, notes, "c").map(|f| shown_type(&f));
        assert_eq!(
            t("VarChar(200)", &mut notes).as_deref(),
            Some("VarChar(200)")
        );
        assert_eq!(
            t("Array(VarChar(32), 8)", &mut notes).as_deref(),
            Some("Array(VarChar(32), 8)")
        );
        assert_eq!(
            t("Array(Int64, 16)", &mut notes).as_deref(),
            Some("Array(Int64, 16)")
        );
        assert_eq!(
            t("FloatVector(4)", &mut notes).as_deref(),
            Some("FloatVector(4)")
        );
        assert_eq!(
            t("vector(3)", &mut notes).as_deref(),
            Some("FloatVector(3)")
        );
        assert_eq!(
            t("vector(3, float16)", &mut notes).as_deref(),
            Some("Float16Vector(3)")
        );
        assert_eq!(
            t("halfvec(3)", &mut notes).as_deref(),
            Some("Float16Vector(3)")
        );
        assert_eq!(
            t("bit(16)", &mut notes).as_deref(),
            Some("BinaryVector(16)")
        );
        assert_eq!(
            t("sparsevec(5)", &mut notes).as_deref(),
            Some("SparseFloatVector")
        );
        assert_eq!(t("bigint", &mut notes).as_deref(), Some("Int64"));
        assert_eq!(t("text", &mut notes).as_deref(), Some("VarChar(65535)"));
        assert_eq!(t("jsonb", &mut notes).as_deref(), Some("JSON"));
        assert!(notes.is_empty());
        assert_eq!(t("numeric(10,2)", &mut notes).as_deref(), Some("Double"));
        assert_eq!(notes.len(), 1);
        assert_eq!(t("hstore", &mut notes), None);
        assert_eq!(t("Array(FloatVector(3), 2)", &mut notes), None);
    }

    #[test]
    fn a_collection_from_the_designer() {
        let mut id = col("id", "Int64");
        id.auto_increment = true;
        let mut title = col("title", "VarChar(200)");
        title
            .options
            .insert("enable_analyzer".into(), "true".into());
        title.comment = Some("the title".into());
        let mut cat = col("cat", "VarChar(64)");
        cat.options.insert("partition_key".into(), "true".into());
        let mut price = col("price", "Float");
        price.nullable = true;
        let mut n = col("n", "Int32");
        n.default_value = Some("7".into());
        let mut t = table(
            vec![
                id,
                title,
                cat,
                price,
                n,
                col("emb", "FloatVector(4)"),
                col("bits", "BinaryVector(16)"),
            ],
            vec![
                vix(
                    "emb_idx",
                    "emb",
                    "hnsw",
                    "cosine",
                    &[("m", "16"), ("ef_construction", "200")],
                ),
                IndexDef {
                    name: "cat_idx".into(),
                    columns: vec!["cat".into()],
                    kind: Some("inverted".into()),
                    unique: true,
                    ..Default::default()
                },
            ],
        );
        t.comment = Some("docs".into());
        t.options.insert("enableDynamicField".into(), "true".into());
        t.options.insert("shardsNum".into(), "2".into());
        t.options.insert("partitionsNum".into(), "8".into());
        t.options.insert("consistencyLevel".into(), "Strong".into());
        t.options
            .insert("collection.ttl.seconds".into(), "3600".into());
        t.options.insert("mmap.enabled".into(), "true".into());
        let text = table_ddl(
            &t,
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
        let reqs: Vec<&str> = text.split("\n\n").collect();
        assert_eq!(reqs.len(), 4, "{text}");
        let (comments, create) = reqs[0].split_at(reqs[0].find("POST").unwrap());
        assert!(comments.contains("índices únicos"), "{comments}");
        assert!(
            comments.contains("«bits» no tiene índice vectorial"),
            "{comments}"
        );
        assert!(comments.contains("descripción de un campo"), "{comments}");
        let body = J::parse(create.split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            body.at(&["schema", "fields"]).unwrap().compact(),
            r#"[{"fieldName":"id","dataType":"Int64","isPrimary":true},{"fieldName":"title","dataType":"VarChar","elementTypeParams":{"enable_analyzer":true,"max_length":200}},{"fieldName":"cat","dataType":"VarChar","elementTypeParams":{"max_length":64},"isPartitionKey":true},{"fieldName":"price","dataType":"Float","nullable":true},{"fieldName":"n","dataType":"Int32","defaultValue":7},{"fieldName":"emb","dataType":"FloatVector","elementTypeParams":{"dim":4}},{"fieldName":"bits","dataType":"BinaryVector","elementTypeParams":{"dim":16}}]"#
        );
        assert_eq!(
            body.at(&["schema", "autoID"]).and_then(J::as_bool),
            Some(true)
        );
        assert_eq!(
            body.at(&["schema", "enableDynamicField"])
                .and_then(J::as_bool),
            Some(true)
        );
        assert_eq!(body.get("description").map(J::text), Some("docs".into()));
        // The TTL as `params.ttlSeconds`: Milvus 2.6 ignores `properties`
        // in a create.
        assert_eq!(
            body.get("params").unwrap().compact(),
            r#"{"shardsNum":2,"partitionsNum":8,"consistencyLevel":"Strong","ttlSeconds":3600}"#
        );
        assert!(body.get("properties").is_none());
        assert!(reqs[1].starts_with("POST /v2/vectordb/collections/alter_properties"));
        assert!(reqs[1].contains("mmap.enabled"));
        let ix = J::parse(reqs[2].split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            ix.get("indexParams").unwrap().compact(),
            r#"[{"fieldName":"cat","indexName":"cat_idx","indexType":"INVERTED"},{"fieldName":"emb","indexName":"emb_idx","metricType":"COSINE","indexType":"HNSW","params":{"M":16,"efConstruction":200}},{"fieldName":"bits","indexName":"bits","metricType":"HAMMING","indexType":"AUTOINDEX"}]"#
        );
        assert!(reqs[3].starts_with("POST /v2/vectordb/collections/load"));
        // Drop first, then create; nothing else.
        let text = table_ddl(
            &t,
            DdlParts {
                drop: true,
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(text.starts_with("POST /v2/vectordb/collections/drop\n"));
        assert!(!text.contains("indexes/create"));
    }

    /// An index on a JSON field: Milvus needs the type it casts the values
    /// to. Without one in the index's options, `JSON` (every path), said.
    #[test]
    fn a_json_index_gets_its_cast_type() {
        let cols = || {
            vec![
                col("id", "Int64"),
                col("meta", "JSON"),
                col("emb", "FloatVector(2)"),
            ]
        };
        let ix = |options: &[(&str, &str)]| IndexDef {
            name: "meta_idx".into(),
            columns: vec!["meta".into()],
            kind: Some("INVERTED".into()),
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        };
        let p = plan(&table(cols(), vec![ix(&[])])).unwrap();
        let j = p
            .indexes
            .iter()
            .find(|i| i.get("indexName").map(J::text).as_deref() == Some("meta_idx"))
            .unwrap();
        assert_eq!(
            j.compact(),
            r#"{"fieldName":"meta","indexName":"meta_idx","indexType":"INVERTED","params":{"json_cast_type":"JSON"}}"#
        );
        assert!(
            p.notes
                .iter()
                .any(|n| n.contains("json_cast_type") && n.contains("«meta_idx»")),
            "{:?}",
            p.notes
        );
        // One given: as it is, with its path, unsaid.
        let p = plan(&table(
            cols(),
            vec![ix(&[
                ("json_cast_type", "varchar"),
                ("json_path", "meta[\"a\"]"),
            ])],
        ))
        .unwrap();
        let j = p
            .indexes
            .iter()
            .find(|i| i.get("indexName").map(J::text).as_deref() == Some("meta_idx"))
            .unwrap();
        assert_eq!(
            j.get("params").unwrap().compact(),
            r#"{"json_cast_type":"varchar","json_path":"meta[\"a\"]"}"#
        );
        assert!(!p.notes.iter().any(|n| n.contains("json_cast_type")));
    }

    #[test]
    fn what_milvus_would_refuse_is_refused_with_the_reason() {
        let base = || vec![col("id", "Int64"), col("emb", "FloatVector(4)")];
        let err = |t: TableSchema| plan(&t).unwrap_err().to_string();
        // A metric the type doesn't have, an algorithm for another kind.
        let e = err(table(base(), vec![vix("i", "emb", "hnsw", "hamming", &[])]));
        assert!(e.contains("HAMMING"), "{e}");
        let e = err(table(base(), vec![vix("i", "emb", "bin_flat", "l2", &[])]));
        assert!(e.contains("BIN_FLAT"), "{e}");
        let mut cols = base();
        cols.push(col("bits", "BinaryVector(8)"));
        let e = err(table(cols, vec![vix("i", "bits", "hnsw", "cosine", &[])]));
        assert!(e.contains("COSINE"), "{e}");
        // No dimension, a key of the wrong type, no key, no vector.
        let e = err(table(
            vec![col("id", "Int64"), col("emb", "FloatVector")],
            vec![],
        ));
        assert!(e.contains("dimensión"), "{e}");
        let e = err(table(
            vec![col("id", "Float"), col("emb", "FloatVector(2)")],
            vec![],
        ));
        assert!(e.contains("Int64 o VarChar"), "{e}");
        let mut t = table(base(), vec![]);
        t.primary_key = None;
        assert!(err(t).contains("clave primaria"));
        assert!(err(table(vec![col("id", "Int64")], vec![])).contains("vector"));
        let e = err(table(
            vec![col("id", "Int64"), col("bad name", "FloatVector(2)")],
            vec![],
        ));
        assert!(e.contains("no es válido"), "{e}");
        let e = err(table(vec![col("id", "Int64"), col("x", "hstore")], vec![]));
        assert!(e.contains("hstore"), "{e}");
    }

    #[test]
    fn sparse_vectors_and_bm25() {
        let mut text = col("text", "VarChar(1000)");
        text.options.insert("enable_analyzer".into(), "true".into());
        let mut t = table(
            vec![col("id", "Int64"), text, col("sparse", "SparseFloatVector")],
            vec![vix(
                "sparse",
                "sparse",
                "sparse_inverted_index",
                "bm25",
                &[],
            )],
        );
        t.options.insert(
            "functions".into(),
            r#"[{"name":"bm25","type":"BM25","inputFieldNames":["text"],"outputFieldNames":["sparse"]}]"#.into(),
        );
        let p = plan(&t).unwrap();
        assert_eq!(p.functions.len(), 1);
        assert_eq!(
            p.indexes[0].compact(),
            r#"{"fieldName":"sparse","indexName":"sparse","metricType":"BM25","indexType":"SPARSE_INVERTED_INDEX"}"#
        );
        assert!(p.notes.is_empty(), "{:?}", p.notes);
    }

    /// Every vector type against every algorithm and metric: the designer's
    /// DDL takes exactly what Milvus 2.6.27 builds, loads and searches
    /// (each combination tried live), and refuses the rest with the reason.
    #[test]
    fn vector_indexes_are_exactly_milvuss_matrix() {
        const DENSE: &[&str] = &[
            "FLAT",
            "IVF_FLAT",
            "IVF_SQ8",
            "IVF_PQ",
            "IVF_RABITQ",
            "HNSW",
            "HNSW_SQ",
            "HNSW_PQ",
            "HNSW_PRQ",
            "DISKANN",
            "SCANN",
            "AUTOINDEX",
        ];
        const INT8: &[&str] = &["HNSW", "HNSW_SQ", "HNSW_PQ", "HNSW_PRQ", "AUTOINDEX"];
        const FLOATS: &[&str] = &["L2", "IP", "COSINE"];
        const BINARY: &[(&str, &[&str])] = &[
            (
                "HNSW",
                &[
                    "HAMMING",
                    "JACCARD",
                    "MHJACCARD",
                    "SUBSTRUCTURE",
                    "SUPERSTRUCTURE",
                ],
            ),
            ("AUTOINDEX", &["HAMMING", "JACCARD", "MHJACCARD"]),
            (
                "BIN_FLAT",
                &[
                    "HAMMING",
                    "JACCARD",
                    "MHJACCARD",
                    "SUBSTRUCTURE",
                    "SUPERSTRUCTURE",
                ],
            ),
            ("BIN_IVF_FLAT", &["HAMMING", "JACCARD"]),
            (
                "MINHASH_LSH",
                &[
                    "HAMMING",
                    "JACCARD",
                    "MHJACCARD",
                    "SUBSTRUCTURE",
                    "SUPERSTRUCTURE",
                ],
            ),
        ];
        const SPARSE: &[&str] = &["AUTOINDEX", "SPARSE_INVERTED_INDEX", "SPARSE_WAND"];
        const ALGORITHMS: &[&str] = &[
            "FLAT",
            "IVF_FLAT",
            "IVF_SQ8",
            "IVF_PQ",
            "IVF_RABITQ",
            "HNSW",
            "HNSW_SQ",
            "HNSW_PQ",
            "HNSW_PRQ",
            "DISKANN",
            "SCANN",
            "AUTOINDEX",
            "BIN_FLAT",
            "BIN_IVF_FLAT",
            "MINHASH_LSH",
            "SPARSE_INVERTED_INDEX",
            "SPARSE_WAND",
        ];
        const METRICS: &[&str] = &[
            "L2",
            "IP",
            "COSINE",
            "HAMMING",
            "JACCARD",
            "MHJACCARD",
            "SUBSTRUCTURE",
            "SUPERSTRUCTURE",
            "BM25",
        ];
        let expected = |ty: &str, bm25: bool, alg: &str, metric: &str| -> bool {
            match ty {
                "Int8Vector" => INT8.contains(&alg) && FLOATS.contains(&metric),
                "BinaryVector" => BINARY
                    .iter()
                    .any(|(a, ms)| *a == alg && ms.contains(&metric)),
                "SparseFloatVector" => {
                    SPARSE.contains(&alg) && metric == if bm25 { "BM25" } else { "IP" }
                }
                _ => DENSE.contains(&alg) && FLOATS.contains(&metric),
            }
        };
        let types = [
            ("FloatVector(16)", false),
            ("Float16Vector(16)", false),
            ("BFloat16Vector(16)", false),
            ("Int8Vector(16)", false),
            ("BinaryVector(64)", false),
            ("SparseFloatVector", false),
            ("SparseFloatVector", true),
        ];
        let mut wrong = Vec::new();
        for (ty, bm25) in types {
            let base = ty.split('(').next().unwrap();
            for alg in ALGORITHMS {
                for metric in METRICS {
                    let mut cols = vec![col("id", "Int64"), col("v", ty)];
                    if bm25 {
                        let mut text = col("text", "VarChar(100)");
                        text.options.insert("enable_analyzer".into(), "true".into());
                        cols.push(text);
                    }
                    let mut t = table(
                        cols,
                        vec![vix(
                            "v",
                            "v",
                            &alg.to_ascii_lowercase(),
                            &metric.to_ascii_lowercase(),
                            &[],
                        )],
                    );
                    if bm25 {
                        t.options.insert(
                            "functions".into(),
                            r#"[{"name":"bm25","type":"BM25","inputFieldNames":["text"],"outputFieldNames":["v"]}]"#.into(),
                        );
                    }
                    let got = plan(&t);
                    let want = expected(base, bm25, alg, metric);
                    if got.is_ok() != want {
                        wrong.push(format!(
                            "{ty}{} {alg}/{metric}: {}",
                            if bm25 { " (BM25)" } else { "" },
                            match &got {
                                Ok(_) => "taken".to_string(),
                                Err(e) => format!("refused: {e}"),
                            }
                        ));
                    }
                    if let Err(e) = got {
                        assert!(e.to_string().contains(base), "{e}");
                    }
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "{} wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
        // The designer offers every algorithm and metric there is.
        let spec = designer().vector_indexes.unwrap();
        for a in ALGORITHMS {
            assert!(
                spec.algorithms.contains(&a.to_ascii_lowercase().as_str()),
                "{a}"
            );
        }
        for m in METRICS {
            assert!(
                spec.metrics.contains(&m.to_ascii_lowercase().as_str()),
                "{m}"
            );
        }
    }

    #[test]
    fn param_names_both_ways() {
        assert_eq!(milvus_param("HNSW", "m"), "M");
        assert_eq!(milvus_param("IVF_PQ", "m"), "m");
        assert_eq!(milvus_param("IVF_FLAT", "lists"), "nlist");
        assert_eq!(standard_param("HNSW", "efConstruction"), "ef_construction");
        assert_eq!(standard_param("IVF_PQ", "m"), "m");
        assert_eq!(metric_of("COSINE"), "cosine");
        assert_eq!(metric_of("BM25"), "bm25");
        assert_eq!(metric_type("l2"), "L2");
    }
}
