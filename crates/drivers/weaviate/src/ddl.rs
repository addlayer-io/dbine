//! The collection designer ("Nueva colección") and the scripts built from a
//! [`TableSchema`], in console syntax.
//!
//! How a collection is a `TableSchema` (the same both ways: what
//! [`crate::schema`] reads is what this writes):
//!
//! - **Columns.** `id` (the object's UUID: always there, never created),
//!   the properties with Weaviate's data types (`text`, `int`, `number`,
//!   `boolean`, `date`, `uuid`, `geoCoordinates`, `phoneNumber`, `blob`,
//!   `object`, their `[]` lists, or the collections a cross-reference points
//!   at: `Author, Editor`), and one column per vector: `vector` or
//!   `multivector` (several vectors per object), with the size read from its
//!   objects when it has any (`vector(768)`: Weaviate's schema has none, an
//!   index takes the size of its first vector). A lone vector column named
//!   `vector` is the collection's default vector; any other is a named
//!   vector. Property options: `tokenization`, `index_filterable`,
//!   `index_searchable`, `index_range_filters` and, for objects,
//!   `nested_properties` (JSON). A vector's option `vectorizer` is its
//!   module (JSON, as `vectorConfig` takes it; empty: none, DBine or the user
//!   give the vectors).
//! - **Vector indexes** ([`IndexDef::vector`]), one per vector, named after
//!   it: `hnsw`, `flat` or `dynamic`; the distance (`cosine`, `ip`, `l2`,
//!   `hamming`, `l1` are Weaviate's `cosine`, `dot`, `l2-squared`, `hamming`,
//!   `manhattan`); `m` (`maxConnections`) and `ef_construction`
//!   (`efConstruction`); the quantization (`pq`, `bq`, `sq`, `rq`). The rest
//!   of `vectorIndexConfig` travels as JSON in the index option `config`. A
//!   vector without an index row gets Weaviate's defaults (HNSW, cosine), and
//!   the script says so.
//! - **Other indexes** are a property's inverted indexes: an index on a
//!   column turns on its `indexFilterable` (kind `searchable`:
//!   `indexSearchable`; `range`: `indexRangeFilters`). Weaviate has no
//!   unique or partial ones: they're made plain, and the script says so.
//! - **Table options**: `multi_tenancy`, `auto_tenant_creation`,
//!   `auto_tenant_activation`, and as JSON `inverted_index_config`,
//!   `replication_config`, `sharding_config` and `module_config`. The
//!   comment is the description.

use crate::class::Class;
use crate::rows::vector_type as vector_type_name;
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, ColumnDef, CreateTemplate, DdlParts, DesignerSpec, Error, Field, FieldKind, IndexDef,
    KeyDef, Result, TableSchema, VectorIndex, VectorIndexSpec, VectorParamSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// Weaviate's data types, besides cross-references.
pub const DATA_TYPES: &[&str] = &[
    "text",
    "int",
    "number",
    "boolean",
    "date",
    "uuid",
    "geoCoordinates",
    "phoneNumber",
    "blob",
    "object",
    "text[]",
    "int[]",
    "number[]",
    "boolean[]",
    "date[]",
    "uuid[]",
    "object[]",
];

/// The quantizations a vector index takes.
pub const QUANTIZATIONS: &[&str] = &["pq", "bq", "sq", "rq"];

/// Table options given as JSON objects, as `/v1/schema` names them.
pub const JSON_OPTIONS: &[(&str, &str)] = &[
    ("inverted_index_config", "invertedIndexConfig"),
    ("replication_config", "replicationConfig"),
    ("sharding_config", "shardingConfig"),
    ("module_config", "moduleConfig"),
];

/// Multi-tenancy's options: the table option and Weaviate's key.
pub const TENANCY: &[(&str, &str)] = &[
    ("multi_tenancy", "enabled"),
    ("auto_tenant_creation", "autoTenantCreation"),
    ("auto_tenant_activation", "autoTenantActivation"),
];

/// A property's options: the column option and Weaviate's key.
pub const PROPERTY_FLAGS: &[(&str, &str)] = &[
    ("index_filterable", "indexFilterable"),
    ("index_searchable", "indexSearchable"),
    ("index_range_filters", "indexRangeFilters"),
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
        .help("Un objeto JSON, como lo toma /v1/schema de Weaviate. Vacío: el valor por defecto del servidor.")
}

pub fn designer() -> DesignerSpec {
    let p =
        |key: &'static str, algorithms: &[&'static str], default: &'static str| VectorParamSpec {
            key,
            algorithms: algorithms.to_vec(),
            default,
        };
    let mut data_types: Vec<&'static str> = vec!["vector", "multivector"];
    data_types.extend(DATA_TYPES);
    DesignerSpec {
        kind: kinds::COLLECTION,
        label: "Nueva colección",
        data_types,
        schemas: false,
        // Every object has its id: no column makes it.
        primary_key: false,
        auto_increment: false,
        defaults: false,
        nullability: false,
        comments: true,
        indexes: true,
        foreign_keys: false,
        column_options: vec![
            Field::new(
                "tokenization",
                "Tokenización",
                FieldKind::Select(vec![
                    ("", "Por defecto (word)"),
                    ("word", "word"),
                    ("lowercase", "lowercase"),
                    ("whitespace", "whitespace"),
                    ("field", "field"),
                    ("trigram", "trigram"),
                    ("gse", "gse"),
                    ("kagome_ja", "kagome_ja"),
                    ("kagome_kr", "kagome_kr"),
                ]),
            )
            .help("Solo textos: cómo se parte el texto para buscarlo y filtrarlo (field: el valor entero)."),
            tri(
                "index_filterable",
                "Índice para filtrar",
                "El índice invertido que usan los filtros (where). Por defecto, sí.",
            ),
            tri(
                "index_searchable",
                "Índice para buscar",
                "Solo textos: el índice de BM25 y de la búsqueda híbrida. Por defecto, sí.",
            ),
            tri(
                "index_range_filters",
                "Índice de rangos",
                "Solo números y fechas: acelera los filtros de mayor y menor. Por defecto, no.",
            ),
            Field::new("nested_properties", "Propiedades anidadas (JSON)", FieldKind::Textarea)
                .placeholder(r#"[{"name": "ciudad", "dataType": ["text"]}]"#)
                .help("Solo object y object[]: sus propiedades, como las toma /v1/schema de Weaviate (nestedProperties)."),
            Field::new("vectorizer", "Vectorizador (JSON)", FieldKind::Textarea)
                .placeholder(r#"{"text2vec-openai": {"model": "text-embedding-3-small"}}"#)
                .help("Solo vectores: el módulo que los calcula, como lo toma vectorConfig. Vacío: ninguno, los vectores se escriben con los objetos."),
        ],
        table_options: vec![
            tri(
                "multi_tenancy",
                "Multi-tenancy",
                "Sí: los objetos viven en tenants, cada uno aparte. No se puede cambiar después de crear la colección.",
            ),
            tri(
                "auto_tenant_creation",
                "Crear tenants al escribir",
                "Sí: un objeto de un tenant que no existe lo crea.",
            ),
            tri(
                "auto_tenant_activation",
                "Activar tenants al usarlos",
                "Sí: un tenant inactivo se activa al leerlo o escribirlo.",
            ),
            json_field(
                "inverted_index_config",
                "Índice invertido (JSON)",
                r#"{"bm25": {"b": 0.75, "k1": 1.2}, "indexNullState": true}"#,
            ),
            json_field("replication_config", "Replicación (JSON)", r#"{"factor": 1}"#),
            json_field("sharding_config", "Shards (JSON)", r#"{"desiredCount": 1}"#),
            json_field("module_config", "Módulos (JSON)", r#"{"generative-openai": {}}"#),
        ],
        columns_required: false,
        vector_indexes: Some(VectorIndexSpec {
            algorithms: vec!["hnsw", "flat", "dynamic"],
            metrics: vec![
                metric::COSINE,
                metric::IP,
                metric::L2,
                metric::HAMMING,
                metric::L1,
            ],
            params: vec![
                p(param::M, &["hnsw", "dynamic"], "32"),
                p(param::EF_CONSTRUCTION, &["hnsw", "dynamic"], "128"),
                // pq, bq, sq or rq; empty: none.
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
            template: r#"# Una colección con dos propiedades y un vector con nombre.
POST /v1/schema
{
  "class": "{name}",
  "properties": [
    { "name": "title", "dataType": ["text"] },
    { "name": "category", "dataType": ["text"], "tokenization": "field" }
  ],
  "vectorConfig": {
    "text": {
      "vectorizer": { "none": {} },
      "vectorIndexType": "hnsw",
      "vectorIndexConfig": { "distance": "cosine" }
    }
  }
}"#
            .into(),
        },
        CreateTemplate {
            kind: crate::TENANT,
            label: "Nuevo tenant",
            template: r#"POST /v1/schema/MiColeccion/tenants
[{ "name": "{name}" }]"#
                .into(),
        },
    ]
}

fn opt<'a>(m: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

fn flag(m: &BTreeMap<String, String>, key: &str) -> Result<Option<bool>> {
    match opt(m, key) {
        None => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(other) => Err(Error::Query(format!(
            "La opción «{key}» es true o false, no «{other}»."
        ))),
    }
}

/// A JSON option, or why it isn't one.
pub fn json_opt(m: &BTreeMap<String, String>, key: &str) -> Result<Option<J>> {
    match opt(m, key) {
        None => Ok(None),
        Some(v) => match J::parse(v) {
            Ok(j @ (J::Obj(_) | J::Arr(_))) => Ok(Some(j)),
            _ => Err(Error::Query(format!(
                "La opción «{key}» tiene que ser JSON (un objeto o una lista)."
            ))),
        },
    }
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// A collection's name as Weaviate keeps it (with a capital first letter),
/// or why it isn't one.
pub fn class_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta el nombre de la colección.".into()));
    }
    if !valid_name(name) || name.starts_with('_') {
        return Err(Error::Query(format!(
            "El nombre de colección «{name}» no es válido en Weaviate: letras, números y _, empezando por una letra."
        )));
    }
    let mut c = name.chars();
    Ok(c.next()
        .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
        .unwrap_or_default())
}

/// Weaviate's distance for a metric (the standard names, or Weaviate's own).
pub fn distance_of(m: &str) -> Result<&'static str> {
    Ok(match m.trim().to_ascii_lowercase().as_str() {
        "cosine" => "cosine",
        "ip" | "dot" | "inner_product" => "dot",
        "l2" | "l2-squared" | "euclid" | "euclidean" => "l2-squared",
        "hamming" => "hamming",
        "l1" | "manhattan" => "manhattan",
        other => {
            return Err(Error::Query(format!(
                "Weaviate no tiene la distancia «{other}»: usá cosine, ip, l2, hamming o l1."
            )))
        }
    })
}

/// The standard metric of a Weaviate distance.
pub fn metric_of(distance: &str) -> String {
    match distance {
        "cosine" => metric::COSINE.into(),
        "dot" => metric::IP.into(),
        "l2-squared" => metric::L2.into(),
        "hamming" => metric::HAMMING.into(),
        "manhattan" => metric::L1.into(),
        other => other.to_string(),
    }
}

/// Whether a column type holds vectors: `Some(multi)`. Other engines'
/// spellings count (`vector(768)`, `halfvec(3)`, `dense_vector(3)`…); a
/// sparse vector is refused (Weaviate has none).
pub fn vector_kind(column: &str, data_type: &str) -> Result<Option<bool>> {
    let t = data_type.trim().to_ascii_lowercase();
    let head = t.split('(').next().unwrap_or_default().trim();
    match head {
        "vector" | "dense_vector" | "knn_vector" | "real_vector" | "float_vector" | "halfvec"
        | "half_vector" => Ok(Some(false)),
        "multivector" => Ok(Some(true)),
        "sparse_vector" | "sparsevec" => Err(Error::Query(format!(
            "Weaviate no tiene vectores dispersos («{column}»): su búsqueda por palabras es BM25 sobre las propiedades de texto."
        ))),
        _ => Ok(None),
    }
}

/// A property's data type: Weaviate's, a few common spellings, or the
/// collections of a cross-reference.
pub fn data_type_of(column: &str, data_type: &str) -> Result<Vec<String>> {
    let t = data_type.trim();
    if let Some(known) = DATA_TYPES.iter().find(|d| d.eq_ignore_ascii_case(t)) {
        return Ok(vec![known.to_string()]);
    }
    let alias = match t.to_ascii_lowercase().as_str() {
        "string" | "varchar" => Some("text"),
        "integer" | "int64" | "bigint" | "long" => Some("int"),
        "float" | "double" | "float64" | "decimal" | "real" => Some("number"),
        "bool" => Some("boolean"),
        "datetime" | "timestamp" | "timestamptz" => Some("date"),
        _ => None,
    };
    if let Some(a) = alias {
        return Ok(vec![a.to_string()]);
    }
    let targets: Vec<String> = t.split(',').map(|s| s.trim().to_string()).collect();
    if !targets.is_empty()
        && targets
            .iter()
            .all(|x| valid_name(x) && x.starts_with(|c: char| c.is_ascii_uppercase()))
    {
        return Ok(targets);
    }
    Err(Error::Query(format!(
        "Weaviate no tiene el tipo «{t}» («{column}»): usá text, int, number, boolean, date, uuid, geoCoordinates, phoneNumber, blob, object, sus listas (text[]…) o el nombre de una colección para una referencia."
    )))
}

/// The vector index of column `col`, if the table has one.
pub fn vector_index_of<'a>(t: &'a TableSchema, col: &str) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.first().is_some_and(|c| c == col))
}

/// A property's name from its column (`properties.<name>` is a renamed one).
pub fn property_name(column: &str) -> &str {
    column.strip_prefix("properties.").unwrap_or(column)
}

fn set(o: &mut Obj, key: &str, v: J) {
    match o.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = v,
        None => o.push((key.to_string(), v)),
    }
}

fn num(n: u64) -> J {
    J::Num(n.into())
}

/// A vector's `vectorIndexType` and `vectorIndexConfig`.
fn vector_index(
    t: &TableSchema,
    c: &ColumnDef,
    multi: bool,
    notes: &mut Vec<String>,
) -> Result<(String, Obj)> {
    let ix = vector_index_of(t, &c.name);
    let mut config = match ix.and_then(|i| json_opt(&i.options, "config").transpose()) {
        Some(Ok(J::Obj(o))) => o,
        Some(Ok(_)) => {
            return Err(Error::Query(format!(
                "La opción «config» del índice de «{}» tiene que ser un objeto JSON.",
                c.name
            )))
        }
        Some(Err(e)) => return Err(e),
        None => Obj::new(),
    };
    let Some(vi) = ix.and_then(|i| i.vector.as_ref()) else {
        notes.push(format!(
            "«{}» no tiene índice vectorial: Weaviate le da HNSW con distancia cosine (sus valores por defecto).",
            c.name
        ));
        if multi {
            set(
                &mut config,
                "multivector",
                J::Obj(vec![("enabled".into(), J::Bool(true))]),
            );
        }
        return Ok(("hnsw".into(), config));
    };
    let algorithm = vi
        .algorithm
        .as_deref()
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| "hnsw".into());
    if !["hnsw", "flat", "dynamic"].contains(&algorithm.as_str()) {
        return Err(Error::Query(format!(
            "Weaviate no tiene el índice vectorial «{algorithm}» («{}»): usá hnsw, flat o dynamic.",
            c.name
        )));
    }
    if multi && algorithm != "hnsw" {
        return Err(Error::Query(format!(
            "Weaviate indexa varios vectores por objeto solo con hnsw («{}»).",
            c.name
        )));
    }
    if let Some(m) = vi.metric.as_deref().filter(|m| !m.trim().is_empty()) {
        set(&mut config, "distance", J::Str(distance_of(m)?.into()));
    }
    let number = |key: &str| -> Result<Option<u64>> {
        match vi
            .params
            .get(key)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
        {
            None => Ok(None),
            Some(v) => v.parse::<u64>().map(Some).map_err(|_| {
                Error::Query(format!(
                    "«{key}» del índice de «{}» tiene que ser un entero: «{v}».",
                    c.name
                ))
            }),
        }
    };
    if algorithm != "flat" {
        if let Some(m) = number(param::M)? {
            set(&mut config, "maxConnections", num(m));
        }
        if let Some(ef) = number(param::EF_CONSTRUCTION)? {
            set(&mut config, "efConstruction", num(ef));
        }
    }
    if let Some(q) = vi
        .params
        .get(param::QUANTIZATION)
        .map(|q| q.trim().to_ascii_lowercase())
    {
        if !q.is_empty() && !QUANTIZATIONS.contains(&q.as_str()) {
            return Err(Error::Query(format!(
                "Weaviate no tiene la cuantización «{q}» («{}»): usá pq, bq, sq o rq.",
                c.name
            )));
        }
        // The one chosen is on; any other the config brings, off.
        for name in QUANTIZATIONS {
            let on = *name == q;
            match config.iter_mut().find(|(k, _)| k == name) {
                Some((_, J::Obj(o))) => set(o, "enabled", J::Bool(on)),
                Some(slot) if on => slot.1 = J::Obj(vec![("enabled".into(), J::Bool(true))]),
                None if on => config.push((
                    name.to_string(),
                    J::Obj(vec![("enabled".into(), J::Bool(true))]),
                )),
                _ => {}
            }
        }
    }
    if multi {
        let mut mv = match config.iter().find(|(k, _)| k == "multivector") {
            Some((_, J::Obj(o))) => o.clone(),
            _ => Obj::new(),
        };
        set(&mut mv, "enabled", J::Bool(true));
        set(&mut config, "multivector", J::Obj(mv));
    }
    Ok((algorithm, config))
}

/// The class `/v1/schema` creates for a table, and the notes its script
/// gives (what Weaviate does another way).
pub fn class_json(t: &TableSchema) -> Result<(J, Vec<String>)> {
    let name = class_name(&t.name)?;
    let mut notes = Vec::new();
    if name != t.name.trim() {
        notes.push(format!(
            "Weaviate escribe los nombres de colección con mayúscula inicial: {} es {name}.",
            t.name.trim()
        ));
    }
    // Inverted indexes on properties, from the other indexes.
    let mut flags: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
    for ix in t.indexes.iter().filter(|i| i.vector.is_none()) {
        let key = match ix.kind.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("searchable") => "indexSearchable",
            Some("range" | "rangefilters" | "range_filters") => "indexRangeFilters",
            _ => "indexFilterable",
        };
        if ix.unique {
            notes.push(format!(
                "Weaviate no tiene índices únicos: {} es un índice común.",
                ix.name
            ));
        }
        if ix.filter.as_deref().is_some_and(|f| !f.trim().is_empty()) {
            notes.push(format!(
                "Weaviate no tiene índices parciales: {} indexa todos los objetos.",
                ix.name
            ));
        }
        for col in &ix.columns {
            flags
                .entry(property_name(col).to_string())
                .or_default()
                .push(key);
        }
    }
    let vector_cols: Vec<(&ColumnDef, bool)> = t
        .columns
        .iter()
        .map(|c| vector_kind(&c.name, &c.data_type).map(|k| k.map(|m| (c, m))))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    let default_vector = vector_cols.len() == 1 && vector_cols[0].0.name == "vector";
    let mut properties = Vec::new();
    for c in &t.columns {
        if c.name == "id" || vector_cols.iter().any(|(v, _)| v.name == c.name) {
            continue;
        }
        let pname = property_name(&c.name);
        if !valid_name(pname) {
            return Err(Error::Query(format!(
                "El nombre de propiedad «{pname}» no es válido en Weaviate: letras, números y _, sin puntos ni espacios."
            )));
        }
        let data_type = data_type_of(&c.name, &c.data_type)?;
        let mut p: Obj = vec![
            ("name".into(), J::Str(pname.to_string())),
            (
                "dataType".into(),
                J::Arr(data_type.iter().cloned().map(J::Str).collect()),
            ),
        ];
        if let Some(d) = c.comment.as_deref().filter(|d| !d.trim().is_empty()) {
            p.push(("description".into(), J::Str(d.to_string())));
        }
        if let Some(tk) = opt(&c.options, "tokenization") {
            p.push(("tokenization".into(), J::Str(tk.to_string())));
        }
        for (key, weaviate) in PROPERTY_FLAGS {
            let on = flags.get(pname).is_some_and(|f| f.contains(weaviate));
            match flag(&c.options, key)? {
                _ if on => set(&mut p, weaviate, J::Bool(true)),
                Some(b) => set(&mut p, weaviate, J::Bool(b)),
                None => {}
            }
        }
        if data_type[0].starts_with("object") {
            match json_opt(&c.options, "nested_properties")? {
                Some(n @ J::Arr(_)) => p.push(("nestedProperties".into(), n)),
                _ => {
                    return Err(Error::Query(format!(
                        "Weaviate necesita las propiedades de «{}» ({}): escribilas en la opción «nested_properties», por ejemplo [{{\"name\": \"a\", \"dataType\": [\"text\"]}}].",
                        c.name, data_type[0]
                    )))
                }
            }
        }
        properties.push(J::Obj(p));
    }
    let mut body: Obj = vec![("class".into(), J::Str(name))];
    if let Some(d) = t.comment.as_deref().filter(|d| !d.trim().is_empty()) {
        body.push(("description".into(), J::Str(d.to_string())));
    }
    body.push(("properties".into(), J::Arr(properties)));
    let mut vector_config = Obj::new();
    for (c, multi) in &vector_cols {
        let (index_type, config) = vector_index(t, c, *multi, &mut notes)?;
        if default_vector {
            let vectorizer = opt(&c.options, "vectorizer").unwrap_or("none");
            body.push(("vectorizer".into(), J::Str(vectorizer.to_string())));
            body.push(("vectorIndexType".into(), J::Str(index_type)));
            body.push(("vectorIndexConfig".into(), J::Obj(config)));
            continue;
        }
        if !valid_name(&c.name) {
            return Err(Error::Query(format!(
                "El nombre de vector «{}» no es válido en Weaviate: letras, números y _.",
                c.name
            )));
        }
        let vectorizer = match json_opt(&c.options, "vectorizer")? {
            Some(v @ J::Obj(_)) => v,
            Some(_) => {
                return Err(Error::Query(format!(
                    "El vectorizador de «{}» tiene que ser un objeto JSON, como {{\"text2vec-openai\": {{}}}}.",
                    c.name
                )))
            }
            None => J::Obj(vec![("none".into(), J::Obj(Vec::new()))]),
        };
        vector_config.push((
            c.name.clone(),
            J::Obj(vec![
                ("vectorizer".into(), vectorizer),
                ("vectorIndexType".into(), J::Str(index_type)),
                ("vectorIndexConfig".into(), J::Obj(config)),
            ]),
        ));
    }
    if !vector_config.is_empty() {
        body.push(("vectorConfig".into(), J::Obj(vector_config)));
    }
    let mut tenancy = Obj::new();
    for (key, weaviate) in TENANCY {
        if let Some(b) = flag(&t.options, key)? {
            tenancy.push((weaviate.to_string(), J::Bool(b)));
        }
    }
    let tenants = tenancy
        .iter()
        .any(|(k, v)| k == "enabled" && *v == J::Bool(true));
    if !tenancy.is_empty() {
        body.push(("multiTenancyConfig".into(), J::Obj(tenancy)));
    }
    for (key, weaviate) in JSON_OPTIONS {
        match json_opt(&t.options, key)? {
            // Weaviate refuses shards with tenants: each tenant is one.
            Some(_) if *key == "sharding_config" && tenants => {}
            Some(v @ J::Obj(_)) => body.push((weaviate.to_string(), v)),
            Some(_) => {
                return Err(Error::Query(format!(
                    "La opción «{key}» tiene que ser un objeto JSON."
                )))
            }
            None => {}
        }
    }
    // A cross-reference is a property already; any other key can't be made.
    let is_reference = |fk: &dbine_driver::ForeignKeyDef| {
        fk.columns.len() == 1
            && t.columns.iter().any(|c| {
                c.name == fk.columns[0] && c.data_type.split(',').any(|x| x.trim() == fk.ref_table)
            })
    };
    if !t.foreign_keys.iter().all(is_reference) {
        notes.push(
            "Weaviate no tiene claves foráneas: una referencia entre colecciones es una propiedad cuyo tipo es la colección (por ejemplo Author).".into(),
        );
    }
    Ok((J::Obj(body), notes))
}

/// A `#` line: a line break in `s` (a name from another engine), a carriage
/// return too, which the editor takes as a line end, stays in it.
fn comment(s: &str) -> String {
    format!("# {}", s.replace(['\n', '\r'], " "))
}

/// The table's script: its `DELETE` (with `drop`), and the `POST` that
/// creates it with its vector and inverted indexes (with `create`).
pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let name = class_name(&t.name)?;
    let mut out = Vec::new();
    if parts.drop {
        out.push(format!("DELETE /v1/schema/{name}"));
    }
    if parts.create {
        let (body, notes) = class_json(t)?;
        let mut text = String::new();
        for n in &notes {
            text.push_str(&comment(n));
            text.push('\n');
        }
        if parts.if_exists {
            text.push_str(&comment(
                "Weaviate no tiene IF NOT EXISTS: si la colección ya existe, la petición falla y no la cambia.",
            ));
            text.push('\n');
        }
        text.push_str(&format!("POST /v1/schema\n{}", body.pretty()));
        out.push(text);
    }
    Ok(out.join("\n\n"))
}

/// The name of the quantization a vector index has on.
pub(crate) fn quantization_on(config: &J) -> Option<&'static str> {
    QUANTIZATIONS.iter().copied().find(|q| {
        config
            .at(&[q, "enabled"])
            .and_then(J::as_bool)
            .unwrap_or(false)
    })
}

/// A collection as a [`TableSchema`], the way [`table_ddl`] writes it back.
/// `dims`: each vector's size, from its objects.
pub fn table_schema(c: &Class, dims: &dyn Fn(&str) -> Option<u32>) -> TableSchema {
    let without_nulls = crate::collection::without_nulls;
    let vector_names: Vec<String> = c.vectors.iter().map(|v| v.column()).collect();
    let mut columns = vec![ColumnDef {
        name: "id".into(),
        data_type: "uuid".into(),
        nullable: false,
        ..Default::default()
    }];
    for p in &c.properties {
        let mut options = BTreeMap::new();
        if let Some(tk) = &p.tokenization {
            options.insert("tokenization".into(), tk.clone());
        }
        for (key, weaviate) in PROPERTY_FLAGS {
            if let Some(b) = p.raw.get(weaviate).and_then(J::as_bool) {
                options.insert(key.to_string(), b.to_string());
            }
        }
        if let Some(n) = p
            .raw
            .get("nestedProperties")
            .filter(|n| n.as_arr().is_some())
        {
            options.insert("nested_properties".into(), without_nulls(n).compact());
        }
        columns.push(ColumnDef {
            name: if vector_names.contains(&p.name) {
                format!("properties.{}", p.name)
            } else {
                p.name.clone()
            },
            data_type: p.type_name(),
            nullable: true,
            comment: p
                .raw
                .get("description")
                .and_then(J::as_str)
                .filter(|d| !d.is_empty())
                .map(str::to_string),
            options,
            ..Default::default()
        });
    }
    let mut indexes = Vec::new();
    for v in &c.vectors {
        let column = v.column();
        let mut options = BTreeMap::new();
        let raw_vectorizer = if v.name.is_empty() {
            c.raw.get("vectorizer").cloned()
        } else {
            c.raw.at(&["vectorConfig", &v.name, "vectorizer"]).cloned()
        };
        match raw_vectorizer {
            Some(J::Str(s)) if s != "none" => {
                options.insert("vectorizer".into(), s);
            }
            Some(o @ J::Obj(_)) if v.vectorizer != "none" => {
                options.insert("vectorizer".into(), without_nulls(&o).compact());
            }
            _ => {}
        }
        columns.push(ColumnDef {
            name: column.clone(),
            data_type: vector_type_name(v.multi, dims(&v.name)),
            nullable: true,
            options,
            ..Default::default()
        });
        let mut vi = VectorIndex {
            algorithm: Some(v.index_type.clone()),
            metric: Some(metric_of(&v.distance)),
            params: BTreeMap::new(),
        };
        if v.index_type != "flat" {
            for (key, weaviate) in [
                (param::M, "maxConnections"),
                (param::EF_CONSTRUCTION, "efConstruction"),
            ] {
                if let Some(n) = v.index_config.get(weaviate).and_then(J::as_u64) {
                    vi.params.insert(key.into(), n.to_string());
                }
            }
        }
        if let Some(q) = quantization_on(&v.index_config) {
            vi.params.insert(param::QUANTIZATION.into(), q.into());
        }
        let mut ix_options = BTreeMap::new();
        if let J::Obj(o) = without_nulls(&v.index_config) {
            let rest: Obj = o
                .into_iter()
                .filter(|(k, _)| {
                    !matches!(k.as_str(), "distance" | "maxConnections" | "efConstruction")
                })
                .collect();
            if !rest.is_empty() {
                ix_options.insert("config".into(), J::Obj(rest).compact());
            }
        }
        indexes.push(IndexDef {
            name: column.clone(),
            columns: vec![column],
            options: ix_options,
            vector: Some(vi),
            ..Default::default()
        });
    }
    let mut options = BTreeMap::new();
    for (key, weaviate) in TENANCY {
        if let Some(b) = c
            .raw
            .at(&["multiTenancyConfig", weaviate])
            .and_then(J::as_bool)
        {
            options.insert(key.to_string(), b.to_string());
        }
    }
    let creatable = crate::collection::creatable(c);
    for (key, weaviate) in JSON_OPTIONS {
        if let Some(v) = creatable
            .get(weaviate)
            .filter(|v| v.as_obj().is_some_and(|o| !o.is_empty()))
        {
            options.insert(key.to_string(), v.compact());
        }
    }
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: c.name.clone(),
        columns,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes,
        comment: c
            .raw
            .get("description")
            .and_then(J::as_str)
            .filter(|d| !d.is_empty())
            .map(str::to_string),
        options,
        foreign_keys: crate::deps::foreign_keys(c),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::tests::ARTICLE;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn col(name: &str, data_type: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            ..Default::default()
        }
    }

    fn vindex(column: &str, algorithm: &str, metric: &str, params: &[(&str, &str)]) -> IndexDef {
        IndexDef {
            name: column.into(),
            columns: vec![column.into()],
            vector: Some(VectorIndex {
                algorithm: Some(algorithm.into()),
                metric: Some(metric.into()),
                params: params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }),
            ..Default::default()
        }
    }

    /// The class of a table's script.
    fn posted(t: &TableSchema) -> J {
        let ddl = table_ddl(
            t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        let at = ddl.find("POST /v1/schema\n").expect(&ddl);
        j(&ddl[at + "POST /v1/schema\n".len()..])
    }

    #[test]
    fn a_designed_collection_is_its_schema_request() {
        let mut title = col("title", "text");
        title.comment = Some("El título".into());
        title.options.insert("tokenization".into(), "field".into());
        title
            .options
            .insert("index_searchable".into(), "false".into());
        let mut meta = col("meta", "object");
        meta.options.insert(
            "nested_properties".into(),
            r#"[{"name":"a","dataType":["text"]}]"#.into(),
        );
        let t = TableSchema {
            kind: "collection".into(),
            name: "articles".into(),
            comment: Some("Noticias".into()),
            columns: vec![
                col("id", "uuid"),
                title,
                col("n", "integer"),
                col("tags", "text[]"),
                col("by", "Author"),
                meta,
                col("text", "vector(768)"),
                col("colbert", "multivector"),
                col("image", "vector"),
            ],
            indexes: vec![
                vindex(
                    "text",
                    "hnsw",
                    "cosine",
                    &[
                        ("m", "16"),
                        ("ef_construction", "64"),
                        ("quantization", "pq"),
                    ],
                ),
                vindex("colbert", "hnsw", "ip", &[]),
                vindex("image", "flat", "l2", &[("m", "8")]),
                IndexDef {
                    name: "n_range".into(),
                    columns: vec!["n".into()],
                    kind: Some("range".into()),
                    unique: true,
                    ..Default::default()
                },
            ],
            options: [
                ("multi_tenancy", "true"),
                ("auto_tenant_creation", "true"),
                ("inverted_index_config", r#"{"indexNullState":true}"#),
                ("sharding_config", r#"{"desiredCount":2}"#),
            ]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let ddl = table_ddl(
            &t,
            DdlParts {
                drop: true,
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(ddl.starts_with("DELETE /v1/schema/Articles\n\n# "), "{ddl}");
        assert!(ddl.contains("articles es Articles"), "{ddl}");
        assert!(ddl.contains("únicos"), "{ddl}");
        let body = posted(&t);
        assert_eq!(body.get("class").and_then(J::as_str), Some("Articles"));
        assert_eq!(
            body.get("description").and_then(J::as_str),
            Some("Noticias")
        );
        let props = body.get("properties").and_then(J::as_arr).unwrap();
        assert_eq!(
            props[0].compact(),
            r#"{"name":"title","dataType":["text"],"description":"El título","tokenization":"field","indexSearchable":false}"#
        );
        assert_eq!(
            props[1].compact(),
            r#"{"name":"n","dataType":["int"],"indexRangeFilters":true}"#
        );
        assert_eq!(props[3].compact(), r#"{"name":"by","dataType":["Author"]}"#);
        assert!(props[4].get("nestedProperties").is_some());
        assert_eq!(props.len(), 5);
        assert_eq!(
            body.at(&["vectorConfig", "text"]).unwrap().compact(),
            r#"{"vectorizer":{"none":{}},"vectorIndexType":"hnsw","vectorIndexConfig":{"distance":"cosine","maxConnections":16,"efConstruction":64,"pq":{"enabled":true}}}"#
        );
        assert_eq!(
            body.at(&["vectorConfig", "colbert", "vectorIndexConfig"])
                .unwrap()
                .compact(),
            r#"{"distance":"dot","multivector":{"enabled":true}}"#
        );
        // A flat index takes no graph settings.
        assert_eq!(
            body.at(&["vectorConfig", "image", "vectorIndexConfig"])
                .unwrap()
                .compact(),
            r#"{"distance":"l2-squared"}"#
        );
        assert_eq!(
            body.get("multiTenancyConfig").unwrap().compact(),
            r#"{"enabled":true,"autoTenantCreation":true}"#
        );
        assert!(body.get("invertedIndexConfig").is_some());
        // Shards don't go with tenants: Weaviate refuses them.
        assert!(body.get("shardingConfig").is_none());
    }

    #[test]
    fn the_default_vector_and_a_vector_without_an_index() {
        let t = TableSchema {
            name: "Docs".into(),
            columns: vec![col("title", "text"), col("vector", "vector(3)")],
            ..Default::default()
        };
        let ddl = table_ddl(
            &t,
            DdlParts {
                create: true,
                if_exists: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            ddl.contains("# «vector» no tiene índice vectorial"),
            "{ddl}"
        );
        assert!(ddl.contains("IF NOT EXISTS"), "{ddl}");
        let body = posted(&t);
        assert_eq!(body.get("vectorizer").and_then(J::as_str), Some("none"));
        assert_eq!(
            body.get("vectorIndexType").and_then(J::as_str),
            Some("hnsw")
        );
        assert!(body.get("vectorConfig").is_none());
        // Drop alone: no create.
        assert_eq!(
            table_ddl(
                &t,
                DdlParts {
                    drop: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            "DELETE /v1/schema/Docs"
        );
    }

    /// An index name from another engine goes into the notes' comments:
    /// a line break in it (a carriage return too, which the editor takes
    /// as a line end) stays inside its comment.
    #[test]
    fn a_name_with_a_line_break_stays_in_its_comment() {
        let t = TableSchema {
            name: "Docs".into(),
            columns: vec![col("title", "text")],
            indexes: vec![dbine_driver::IndexDef {
                name: "ix\r\nGET /v1/y".into(),
                columns: vec!["title".into()],
                unique: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let ddl = table_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        for l in ddl.split(['\n', '\r']).filter(|l| l.contains("GET /v1/")) {
            assert!(l.starts_with("# "), "{ddl:?}");
        }
    }

    #[test]
    fn what_weaviate_cant_make_is_refused_with_the_reason() {
        let one = |c: ColumnDef| TableSchema {
            name: "A".into(),
            columns: vec![c],
            ..Default::default()
        };
        for (c, needle) in [
            (col("x", "sparse_vector"), "dispersos"),
            (col("x", "money"), "money"),
            (col("x", "object"), "nested_properties"),
            (col("a.b", "text"), "a.b"),
        ] {
            let e = table_ddl(
                &one(c),
                DdlParts {
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap_err()
            .to_string();
            assert!(e.contains(needle), "{needle}: {e}");
        }
        let mut t = one(col("v", "vector"));
        t.indexes = vec![vindex("v", "ivfflat", "cosine", &[])];
        assert!(table_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
        t.indexes = vec![vindex("v", "hnsw", "jaccard", &[])];
        assert!(table_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
        t.indexes = vec![vindex("v", "hnsw", "cosine", &[("quantization", "int8")])];
        assert!(table_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
        assert!(class_name("9x").is_err());
        assert!(class_name("").is_err());
        assert_eq!(class_name("a_b2").unwrap(), "A_b2");
    }

    #[test]
    fn a_collection_reads_back_as_it_is_written() {
        let raw = ARTICLE.replace(
            r#""multiTenancyConfig":{"enabled":false},"#,
            r#""multiTenancyConfig":{"enabled":false},"replicationConfig":{"factor":1},"#,
        );
        let class = crate::class::parse(&j(&raw));
        let t = table_schema(&class, &|v| (v == "text").then_some(4));
        let got: Vec<(&str, &str)> = t
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(got[0], ("id", "uuid"));
        assert_eq!(got[8], ("by", "Author, Editor"));
        assert_eq!(
            &got[10..],
            [
                ("text", "vector(4)"),
                ("colbert", "multivector"),
                ("image", "vector")
            ]
        );
        let text_ix = vector_index_of(&t, "text")
            .unwrap()
            .vector
            .as_ref()
            .unwrap();
        assert_eq!(text_ix.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(text_ix.metric.as_deref(), Some("cosine"));
        assert_eq!(
            text_ix.params.get("ef_construction").map(String::as_str),
            Some("128")
        );
        assert_eq!(
            vector_index_of(&t, "image")
                .unwrap()
                .vector
                .as_ref()
                .unwrap()
                .metric
                .as_deref(),
            Some("l2")
        );
        let colbert = t.columns.iter().find(|c| c.name == "colbert").unwrap();
        assert_eq!(
            colbert.options.get("vectorizer").map(String::as_str),
            Some(r#"{"text2colbert-jinaai":{}}"#)
        );
        assert_eq!(t.comment.as_deref(), Some("news"));
        assert_eq!(
            t.options.get("multi_tenancy").map(String::as_str),
            Some("false")
        );
        assert!(t.options.contains_key("inverted_index_config"));
        assert!(t.options.contains_key("replication_config"));
        // Written back: the same class.
        let body = posted(&t);
        let again = table_schema(&crate::class::parse(&body), &|v| (v == "text").then_some(4));
        assert_eq!(again.columns, t.columns);
        assert_eq!(again.indexes, t.indexes);
        assert_eq!(again.options, t.options);
        assert_eq!(again.comment, t.comment);
    }

    #[test]
    fn the_designer_offers_what_weaviate_has() {
        let d = designer();
        assert_eq!(d.kind, "collection");
        assert!(d.data_types.contains(&"geoCoordinates"));
        let v = d.vector_indexes.unwrap();
        assert_eq!(v.algorithms, ["hnsw", "flat", "dynamic"]);
        for m in v.metrics {
            assert!(distance_of(m).is_ok(), "{m}");
            assert_eq!(metric_of(distance_of(m).unwrap()), m);
        }
        assert_eq!(templates().len(), 2);
    }
}
