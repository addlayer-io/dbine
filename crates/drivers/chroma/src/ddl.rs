//! The collection designer ("Nueva colección") and the scripts built from a
//! [`TableSchema`], in console syntax.
//!
//! How a collection is a `TableSchema` (the same both ways: what
//! [`crate::schema`] reads is what this writes):
//!
//! - **Columns.** `id` and `document` (every record has them: never
//!   created), `uri` when records have one, the metadata keys (Chroma
//!   declares none: they're told about in a comment), the embedding
//!   (`vector(768)`: Chroma keeps one per record and fixes its size with the
//!   first one written). Column option: `inverted_index` (`false`: Chroma
//!   doesn't index that metadata key).
//! - **The vector index** ([`IndexDef::vector`]) on the embedding: `hnsw`,
//!   its space (`cosine`, `l2`, `ip`) and parameters: `m`
//!   (`max_neighbors`), `ef_construction`, `ef_search` and the rest by
//!   Chroma's names. Without one the collection gets `l2` (Chroma's
//!   default, which doesn't normalize the vectors), and the script says so.
//! - **What only Chroma Cloud had** (shutting down) is never offered nor
//!   written: a SPANN index (read from an existing collection, or a clone of
//!   one) is made HNSW with its space, as Chroma's own server does with a
//!   SPANN configuration; a sparse vector column (`sparse_vector`, which the
//!   own server refuses) gets no index, and the collection is made without
//!   it. Both are said in the script. [`crate::schema`] still reads them
//!   from an existing collection, and [`crate::sync`] still changes a SPANN
//!   index's parameters in place.
//! - **Table options**: `metadata` (the collection's own, a JSON object)
//!   and `embedding_function` (what the clients use, JSON).
//!
//! The request is `POST /collections` with the `configuration`; or, when a
//! key's index differs from the defaults (an inverted index off), with the
//! `schema` (Chroma takes one or the other).

use crate::collection::{metadata_value_type, without_nulls};
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, ColumnDef, CreateTemplate, DdlParts, DesignerSpec, Error, Field, FieldKind, IndexDef,
    Result, TableSchema, VectorIndexSpec, VectorParamSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// The record's own columns: never made, never dropped.
pub const OWN_COLUMNS: &[&str] = &["id", "document", "uri"];

/// HNSW parameters Chroma changes in place (`PUT …/collections/<c>`).
pub const HNSW_UPDATABLE: &[&str] = &[
    "ef_search",
    "max_neighbors",
    "num_threads",
    "resize_factor",
    "sync_threshold",
    "batch_size",
];
/// SPANN parameters Chroma changes in place (an existing SPANN index, on
/// Chroma Cloud: see [`crate::sync`]).
pub const SPANN_UPDATABLE: &[&str] = &["ef_search", "search_nprobe"];

/// Every HNSW parameter Chroma knows, by its own name.
pub const HNSW_PARAMS: &[&str] = &[
    "ef_construction",
    "ef_search",
    "max_neighbors",
    "num_threads",
    "resize_factor",
    "sync_threshold",
    "batch_size",
];
/// Every SPANN parameter Chroma knows (read and changed, never made).
pub const SPANN_PARAMS: &[&str] = &[
    "search_nprobe",
    "search_rng_factor",
    "search_rng_epsilon",
    "nreplica_count",
    "write_nprobe",
    "write_rng_factor",
    "write_rng_epsilon",
    "split_threshold",
    "num_samples_kmeans",
    "initial_lambda",
    "reassign_neighbor_count",
    "merge_threshold",
    "num_centers_to_merge_to",
    "ef_construction",
    "ef_search",
    "max_neighbors",
    "center_drift_threshold",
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
        .help("Un objeto JSON, como lo toma la API de Chroma. Vacío: ninguno.")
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
            "string",
            "integer",
            "float",
            "boolean",
        ],
        schemas: false,
        // Every record has its id: no column makes it.
        primary_key: false,
        auto_increment: false,
        defaults: false,
        nullability: false,
        comments: false,
        indexes: true,
        foreign_keys: false,
        column_options: vec![tri(
            "inverted_index",
            "Índice invertido",
            "No: Chroma no indexa esta clave de los metadatos (no se puede filtrar por ella, y escribir es más rápido).",
        )],
        table_options: vec![
            json_field(
                "metadata",
                "Metadatos de la colección (JSON)",
                r#"{"descripcion": "…"}"#,
            ),
            json_field(
                "embedding_function",
                "Función de embedding (JSON)",
                r#"{"type": "known", "name": "openai", "config": {"model_name": "text-embedding-3-small"}}"#,
            ),
        ],
        columns_required: false,
        // HNSW only. These parameters are every algorithm's (an empty list),
        // so an existing collection's SPANN index (Chroma Cloud), which the
        // designer still shows, keeps showing them.
        vector_indexes: Some(VectorIndexSpec {
            algorithms: vec!["hnsw"],
            metrics: vec![metric::COSINE, metric::L2, metric::IP],
            params: vec![
                p(param::M, &[], "16"),
                p(param::EF_CONSTRUCTION, &[], "100"),
                p("ef_search", &[], "100"),
            ],
            filter_columns: false,
        }),
    }
}

pub fn templates() -> Vec<CreateTemplate> {
    vec![CreateTemplate {
        kind: kinds::COLLECTION,
        label: "Nueva colección (script)",
        template: r#"# Una colección con su índice HNSW (distancia coseno) y sus metadatos.
POST /collections
{
  "name": "{name}",
  "metadata": { "descripcion": "…" },
  "configuration": {
    "hnsw": { "space": "cosine", "ef_construction": 100, "max_neighbors": 16 }
  }
}"#
        .into(),
    }]
}

fn opt<'a>(m: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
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

/// A collection name as Chroma takes it: 3 to 512 characters, letters,
/// digits, `.`, `_` and `-`, starting and ending with a letter or digit, no
/// `..`.
pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Query("Falta el nombre de la colección.".into()));
    }
    let ok_chars = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    let ends = |b: Option<u8>| b.is_some_and(|b| b.is_ascii_alphanumeric());
    if !(3..=512).contains(&name.len())
        || !ok_chars
        || !ends(name.bytes().next())
        || !ends(name.bytes().last())
        || name.contains("..")
    {
        return Err(Error::Query(format!(
            "El nombre de colección «{name}» no es válido en Chroma: de 3 a 512 caracteres, solo letras, números, «.», «_» y «-», empezando y terminando con letra o número, sin «..»."
        )));
    }
    Ok(())
}

/// Chroma's space for a metric (the standard names, or Chroma's own).
pub fn space_of(m: &str) -> Result<&'static str> {
    Ok(match m.trim().to_ascii_lowercase().as_str() {
        "cosine" => "cosine",
        "l2" | "euclid" | "euclidean" => "l2",
        "ip" | "dot" | "inner_product" => "ip",
        other => {
            return Err(Error::Query(format!(
                "Chroma no tiene la distancia «{other}»: usá cosine, l2 o ip."
            )))
        }
    })
}

/// Whether a column type is a dense vector (`vector(768)`, and other
/// engines' `halfvec(3)`, `dense_vector(3)`, `VECTOR(3, FLOAT32)`…), and
/// its size.
pub fn dense_of(data_type: &str) -> Option<Option<u32>> {
    let t = data_type.trim().to_ascii_lowercase();
    let (head, args) = match t.split_once('(') {
        Some((h, rest)) => (h.trim().to_string(), rest.trim_end_matches(')').to_string()),
        None => (t.clone(), String::new()),
    };
    match head.as_str() {
        "vector" | "dense_vector" | "knn_vector" | "real_vector" | "float_vector" | "halfvec"
        | "half_vector" => Some(
            args.split(',')
                .map(str::trim)
                .find_map(|a| a.parse::<u32>().ok()),
        ),
        _ => None,
    }
}

/// Whether a column type is a sparse vector.
pub fn is_sparse_type(data_type: &str) -> bool {
    let t = data_type.trim().to_ascii_lowercase();
    let head = t.split('(').next().unwrap_or_default().trim();
    matches!(head, "sparse_vector" | "sparsevec")
}

/// The vector index on column `col`.
pub fn vector_index_of<'a>(t: &'a TableSchema, col: &str) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.first().map(|c| c.trim()) == Some(col.trim()))
}

/// A parameter's value as a JSON number, or why not.
fn number(key: &str, v: &str) -> Result<J> {
    serde_json::from_str::<serde_json::Number>(v.trim())
        .map(J::Num)
        .map_err(|_| {
            Error::Query(format!(
                "El parámetro «{key}» tiene que ser un número: «{v}»."
            ))
        })
}

/// The embedding's index as Chroma's `hnsw` or `spann` settings (with the
/// space): `(algorithm, settings)`.
pub fn index_settings(
    t: &TableSchema,
    column: &str,
    notes: &mut Vec<String>,
) -> Result<(String, Obj)> {
    let Some(ix) = vector_index_of(t, column) else {
        notes.push(format!(
            "«{column}» no tiene índice vectorial: Chroma lo indexa con HNSW y la distancia l2 (euclídea), que no normaliza los vectores."
        ));
        return Ok(("hnsw".into(), vec![("space".into(), J::Str("l2".into()))]));
    };
    let vi = ix.vector.as_ref().expect("a vector index");
    let algorithm = match vi.algorithm.as_deref().map(str::trim).unwrap_or("") {
        "" | "hnsw" | "HNSW" => "hnsw",
        "spann" | "SPANN" => "spann",
        other => {
            return Err(Error::Query(format!(
                "Chroma indexa los vectores con HNSW o SPANN, no con «{other}»."
            )))
        }
    };
    let space = match vi.metric.as_deref().filter(|m| !m.trim().is_empty()) {
        Some(m) => space_of(m)?,
        None => {
            notes.push(format!(
                "El índice de «{column}» no dice su distancia: Chroma usa l2 (euclídea)."
            ));
            "l2"
        }
    };
    let known = if algorithm == "hnsw" {
        HNSW_PARAMS
    } else {
        SPANN_PARAMS
    };
    let mut settings: Obj = vec![("space".into(), J::Str(space.into()))];
    for (k, v) in &vi.params {
        let key = match k.as_str() {
            param::M => "max_neighbors",
            other => other,
        };
        if v.trim().is_empty() {
            continue;
        }
        if key == param::QUANTIZATION {
            notes.push(format!(
                "Chroma no cuantiza los vectores de «{column}» desde su API: «{v}» no se aplica."
            ));
            continue;
        }
        if !known.contains(&key) {
            return Err(Error::Query(format!(
                "Chroma no tiene el parámetro «{k}» en un índice {}.",
                algorithm.to_ascii_uppercase()
            )));
        }
        settings.retain(|(n, _)| n != key);
        settings.push((key.to_string(), number(k, v)?));
    }
    Ok((algorithm.to_string(), settings))
}

/// The schema key override a column asks for: a metadata key's inverted
/// index turned off. (A sparse vector's index is never made: see the
/// module's docs.)
fn key_override(c: &ColumnDef) -> Result<Option<J>> {
    if opt(&c.options, "inverted_index") != Some("false") {
        return Ok(None);
    }
    let Some(vt) = metadata_value_type(&c.data_type) else {
        return Err(Error::Query(format!(
            "«{}»: Chroma apaga el índice de una clave de texto, entero, decimal o booleano, no de «{}».",
            c.name, c.data_type
        )));
    };
    Ok(Some(J::Obj(vec![(
        vt.to_string(),
        J::Obj(vec![(
            format!("{vt}_inverted_index"),
            J::Obj(vec![
                ("enabled".into(), J::Bool(false)),
                ("config".into(), J::Obj(Obj::new())),
            ]),
        )]),
    )])))
}

/// The index a new collection gets for `column`: HNSW. A SPANN one (read
/// from an existing collection of Chroma Cloud's, or a clone of one) keeps
/// its space and the parameters HNSW takes too; the rest are said.
fn as_hnsw(
    column: &str,
    algorithm: String,
    settings: Obj,
    notes: &mut Vec<String>,
) -> (String, Obj) {
    if algorithm != "spann" {
        return (algorithm, settings);
    }
    let (kept, dropped): (Obj, Obj) = settings
        .into_iter()
        .partition(|(k, _)| k == "space" || HNSW_PARAMS.contains(&k.as_str()));
    notes.push(format!(
        "Chroma crea el índice de «{column}» con HNSW, no con SPANN, y la misma distancia."
    ));
    if !dropped.is_empty() {
        let names: Vec<&str> = dropped.iter().map(|(k, _)| k.as_str()).collect();
        notes.push(format!(
            "Los parámetros de SPANN que HNSW no tiene no se aplican: {}.",
            names.join(", ")
        ));
    }
    ("hnsw".into(), kept)
}

/// What `POST /collections` takes for `t`, and the notes the script says
/// first.
#[derive(Debug, Default)]
pub struct Plan {
    pub body: Obj,
    pub notes: Vec<String>,
}

/// The collection `t` describes.
pub fn plan(t: &TableSchema) -> Result<Plan> {
    let mut out = Plan::default();
    let name = t.name.trim();
    let mut dense: Vec<(&ColumnDef, Option<u32>)> = Vec::new();
    let mut keys: Obj = Vec::new();
    let mut metadata: Vec<&str> = Vec::new();
    for c in &t.columns {
        let col = c.name.trim();
        if col.is_empty() || OWN_COLUMNS.contains(&col) {
            continue;
        }
        if let Some(dims) = dense_of(&c.data_type) {
            dense.push((c, dims));
            continue;
        }
        let key = col
            .strip_prefix("metadata.")
            .filter(|k| crate::rows::RESERVED.contains(k))
            .unwrap_or(col);
        if is_sparse_type(&c.data_type) {
            out.notes.push(format!(
                "«{col}» es un vector disperso: el servidor propio de Chroma no los guarda, y la colección se crea sin él."
            ));
            continue;
        }
        if let Some(o) = key_override(c)? {
            keys.push((key.to_string(), o));
        }
        metadata.push(key);
    }
    if dense.len() > 1 {
        let names: Vec<&str> = dense.iter().map(|(c, _)| c.name.trim()).collect();
        return Err(Error::Query(format!(
            "Chroma guarda un solo embedding por registro, y la colección tiene {} columnas vector: {}.",
            names.len(),
            names.join(", ")
        )));
    }
    let (algorithm, settings) = match dense.first() {
        Some((c, dims)) => {
            let col = c.name.trim();
            if col != "embedding" {
                out.notes.push(format!(
                    "«{col}» es el embedding de cada registro: Chroma lo muestra como «embedding»."
                ));
            }
            if let Some(d) = dims {
                out.notes.push(format!(
                    "Chroma fija el tamaño de los embeddings ({d}) con el primero que se escribe."
                ));
            }
            let (algorithm, settings) = index_settings(t, col, &mut out.notes)?;
            as_hnsw(col, algorithm, settings, &mut out.notes)
        }
        None => {
            out.notes.push(
                "La colección no tiene columna vector: Chroma necesita un embedding en cada registro."
                    .into(),
            );
            let (algorithm, settings) = index_settings(t, "embedding", &mut Vec::new())?;
            as_hnsw("embedding", algorithm, settings, &mut Vec::new())
        }
    };
    for ix in t.indexes.iter().filter(|i| i.vector.is_none()) {
        let col = ix.columns.first().map(|c| c.trim()).unwrap_or_default();
        let name = &ix.name;
        out.notes.push(if ix.unique {
            format!("Índice «{name}» ({col}): Chroma no tiene índices únicos; cada clave de los metadatos ya tiene su índice invertido.")
        } else {
            format!("Índice «{name}» ({col}): Chroma indexa cada clave de los metadatos por su cuenta.")
        });
    }
    if !metadata.is_empty() {
        out.notes.push(format!(
            "Claves de los metadatos: {}. Chroma no las declara: se guardan como llegan.",
            metadata.join(", ")
        ));
    }
    out.body.push(("name".into(), J::Str(name.to_string())));
    if let Some(m) = json_opt(&t.options, "metadata")? {
        if !m.is_empty() {
            out.body.push(("metadata".into(), J::Obj(m)));
        }
    }
    let ef = json_opt(&t.options, "embedding_function")?;
    if keys.is_empty() {
        let mut config: Obj = vec![(algorithm, J::Obj(settings))];
        if let Some(ef) = ef {
            config.push(("embedding_function".into(), J::Obj(ef)));
        }
        out.body.push(("configuration".into(), J::Obj(config)));
    } else {
        // The schema carries the embedding's index too.
        let space = settings
            .iter()
            .find(|(k, _)| k == "space")
            .map(|(_, v)| v.clone())
            .unwrap_or(J::Str("l2".into()));
        let params: Obj = settings.into_iter().filter(|(k, _)| k != "space").collect();
        let mut config: Obj = vec![("space".into(), space)];
        if let Some(ef) = ef {
            config.push(("embedding_function".into(), J::Obj(ef)));
        }
        config.push((algorithm, J::Obj(params)));
        keys.push((
            "#embedding".into(),
            J::Obj(vec![(
                "float_list".into(),
                J::Obj(vec![(
                    "vector_index".into(),
                    J::Obj(vec![
                        ("enabled".into(), J::Bool(true)),
                        ("config".into(), J::Obj(config)),
                    ]),
                )]),
            )]),
        ));
        out.body.push((
            "schema".into(),
            without_nulls(&J::Obj(vec![
                ("defaults".into(), J::Obj(Vec::new())),
                ("keys".into(), J::Obj(keys)),
            ])),
        ));
    }
    Ok(out)
}

/// A `#` comment line, on one line.
pub fn comment(s: &str) -> String {
    format!("# {}", s.replace(['\n', '\r'], " "))
}

/// `DELETE` (DBine's, its records with a list first: see
/// [`crate::drop_guard`]) and `POST` of the collection. Its indexes are
/// made with it.
pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let name = t.name.trim();
    check_name(name)?;
    let mut out = Vec::new();
    if parts.drop {
        out.push(crate::drop_guard::request(name));
    }
    if parts.create {
        let mut plan = plan(t)?;
        if parts.if_exists && !parts.drop {
            // Chroma's own "if not exists".
            plan.body.push(("get_or_create".into(), J::Bool(true)));
        }
        let mut s = String::new();
        for n in &plan.notes {
            s.push_str(&comment(n));
            s.push('\n');
        }
        s.push_str(&format!(
            "POST /collections\n{}",
            J::Obj(plan.body).pretty()
        ));
        out.push(s);
    }
    Ok(out.join("\n\n"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dbine_driver::VectorIndex;
    use dbine_driver_elasticsearch::console::{self, Command};

    pub(crate) fn col(name: &str, ty: &str, opts: &[(&str, &str)]) -> ColumnDef {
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

    pub(crate) fn vix(
        col: &str,
        algorithm: &str,
        metric: &str,
        params: &[(&str, &str)],
    ) -> IndexDef {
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
                Command::Sql(s) => panic!("SQL in the script: {s}"),
            })
            .collect()
    }

    const ALL: DdlParts = DdlParts {
        drop: false,
        if_exists: false,
        create: true,
        indexes: true,
        foreign_keys: false,
    };

    #[test]
    fn the_collection_with_its_hnsw_index_and_metadata() {
        let mut t = table(
            vec![
                col("id", "string", &[]),
                col("document", "string", &[]),
                col("title", "string", &[]),
                col("n", "integer", &[]),
                col("embedding", "vector(3)", &[]),
            ],
            vec![vix(
                "embedding",
                "hnsw",
                "cosine",
                &[("m", "24"), ("ef_construction", "200"), ("ef_search", "50")],
            )],
        );
        t.options
            .insert("metadata".into(), r#"{"owner":"it"}"#.into());
        let script = table_ddl(&t, ALL).unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 1);
        let (method, path, body) = &reqs[0];
        assert_eq!((method.as_str(), path.as_str()), ("POST", "/collections"));
        assert_eq!(body.get("name").and_then(J::as_str), Some("docs"));
        assert_eq!(
            body.at(&["metadata", "owner"]).and_then(J::as_str),
            Some("it")
        );
        assert_eq!(
            body.at(&["configuration", "hnsw"]).unwrap().compact(),
            r#"{"space":"cosine","ef_construction":200,"ef_search":50,"max_neighbors":24}"#
        );
        assert!(body.get("schema").is_none());
        // The notes: the size Chroma fixes, the metadata keys it doesn't declare.
        assert!(
            script.contains("# Chroma fija el tamaño de los embeddings (3)"),
            "{script}"
        );
        assert!(script.contains("title, n"), "{script}");
    }

    #[test]
    fn drop_if_exists() {
        let t = table(
            vec![col("embedding", "vector(3)", &[])],
            vec![vix("embedding", "hnsw", "ip", &[("ef_search", "64")])],
        );
        let parts = DdlParts { drop: true, ..ALL };
        let reqs = requests(&table_ddl(&t, parts).unwrap());
        assert_eq!(reqs[0].0, "DELETE");
        assert_eq!(reqs[0].1, "/collections/docs?dbine_records_first=true");
        assert_eq!(
            reqs[1].2.at(&["configuration", "hnsw"]).unwrap().compact(),
            r#"{"space":"ip","ef_search":64}"#
        );
        // "If not exists": Chroma's get_or_create.
        let parts = DdlParts {
            if_exists: true,
            ..ALL
        };
        let reqs = requests(&table_ddl(&t, parts).unwrap());
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].2.get("get_or_create").and_then(J::as_bool),
            Some(true)
        );
        // Only the drop.
        let parts = DdlParts {
            drop: true,
            create: false,
            ..ALL
        };
        assert_eq!(
            table_ddl(&t, parts).unwrap(),
            "DELETE /collections/docs?dbine_records_first=true"
        );
    }

    #[test]
    fn a_vector_without_an_index_gets_l2() {
        let t = table(vec![col("emb", "vector(768)", &[])], vec![]);
        let script = table_ddl(&t, ALL).unwrap();
        let body = &requests(&script)[0].2;
        assert_eq!(
            body.at(&["configuration", "hnsw", "space"])
                .and_then(J::as_str),
            Some("l2")
        );
        assert!(script.contains("l2 (euclídea)"), "{script}");
        assert!(script.contains("«emb» es el embedding"), "{script}");
    }

    #[test]
    fn a_key_without_its_index_makes_a_schema() {
        let t = table(
            vec![
                col("body", "string", &[("inverted_index", "false")]),
                col("n", "integer", &[("inverted_index", "false")]),
                col("embedding", "vector(3)", &[]),
            ],
            vec![vix("embedding", "hnsw", "cosine", &[("m", "20")])],
        );
        let body = requests(&table_ddl(&t, ALL).unwrap()).remove(0).2;
        assert!(body.get("configuration").is_none());
        let keys = body.at(&["schema", "keys"]).unwrap();
        assert_eq!(
            keys.get("body").unwrap().compact(),
            r#"{"string":{"string_inverted_index":{"enabled":false,"config":{}}}}"#
        );
        assert_eq!(
            keys.get("n").unwrap().compact(),
            r#"{"int":{"int_inverted_index":{"enabled":false,"config":{}}}}"#
        );
        assert_eq!(
            keys.get("#embedding").unwrap().compact(),
            r#"{"float_list":{"vector_index":{"enabled":true,"config":{"space":"cosine","hnsw":{"max_neighbors":20}}}}}"#
        );
    }

    /// What only Chroma Cloud had is never written, also when the schema
    /// comes from an existing collection (a clone, a migration): SPANN is
    /// made HNSW with its space, a sparse vector gets no index, and the
    /// script says both.
    #[test]
    fn spann_and_sparse_vectors_are_never_written() {
        let t = table(
            vec![
                col("embedding", "vector(3)", &[]),
                col("bm25", "sparse_vector", &[("bm25", "true")]),
                col("genre", "string", &[]),
            ],
            vec![vix(
                "embedding",
                "spann",
                "ip",
                &[("search_nprobe", "64"), ("ef_search", "90")],
            )],
        );
        let script = table_ddl(&t, ALL).unwrap();
        assert!(!script.contains("\"spann\""), "{script}");
        assert!(!script.contains("sparse_vector"), "{script}");
        assert!(!script.contains("bm25\""), "{script}");
        let body = requests(&script).remove(0).2;
        assert!(body.get("schema").is_none(), "{script}");
        assert_eq!(
            body.at(&["configuration", "hnsw"]).unwrap().compact(),
            r#"{"space":"ip","ef_search":90}"#
        );
        assert!(
            script.contains("# Chroma crea el índice de «embedding» con HNSW, no con SPANN"),
            "{script}"
        );
        assert!(script.contains("no se aplican: search_nprobe."), "{script}");
        assert!(
            script.contains("# «bm25» es un vector disperso"),
            "{script}"
        );
        // The metadata keys the comment lists: not the sparse vector.
        assert!(
            script.contains("Claves de los metadatos: genre."),
            "{script}"
        );
        // Nothing to say for a SPANN index with only what HNSW has.
        let t = table(
            vec![col("embedding", "vector(3)", &[])],
            vec![vix("embedding", "spann", "cosine", &[])],
        );
        let script = table_ddl(&t, ALL).unwrap();
        assert!(!script.contains("no se aplican"), "{script}");
        assert_eq!(
            requests(&script)[0]
                .2
                .at(&["configuration", "hnsw"])
                .unwrap()
                .compact(),
            r#"{"space":"cosine"}"#
        );
    }

    #[test]
    fn what_chroma_cant_make_is_refused_with_the_reason() {
        let two = table(
            vec![col("a", "vector(3)", &[]), col("b", "vector(4)", &[])],
            vec![],
        );
        let e = table_ddl(&two, ALL).unwrap_err().to_string();
        assert!(e.contains("un solo embedding"), "{e}");
        for (algo, metric, params) in [
            ("ivfflat", "cosine", vec![]),
            ("hnsw", "l1", vec![]),
            ("hnsw", "cosine", vec![("lists", "10")]),
            ("hnsw", "cosine", vec![("m", "x")]),
        ] {
            let t = table(
                vec![col("embedding", "vector(3)", &[])],
                vec![vix("embedding", algo, metric, &params)],
            );
            assert!(table_ddl(&t, ALL).is_err(), "{algo} {metric} {params:?}");
        }
        let bad = TableSchema {
            name: "a b".into(),
            ..table(vec![], vec![])
        };
        assert!(table_ddl(&bad, ALL).is_err());
        for name in ["ab", "-abc", "abc-", "a..b", "ñandú"] {
            assert!(check_name(name).is_err(), "{name}");
        }
        assert!(check_name("my_docs.v2-x").is_ok());
        let e = table_ddl(
            &table(
                vec![col("geo", "geometry", &[("inverted_index", "false")])],
                vec![],
            ),
            ALL,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("geo"), "{e}");
    }

    #[test]
    fn other_indexes_are_notes() {
        let mut unique = IndexDef {
            name: "ux_title".into(),
            columns: vec!["title".into()],
            unique: true,
            ..Default::default()
        };
        let script = table_ddl(
            &table(
                vec![
                    col("title", "string", &[]),
                    col("embedding", "vector(3)", &[]),
                ],
                vec![unique.clone()],
            ),
            ALL,
        )
        .unwrap();
        assert!(script.contains("no tiene índices únicos"), "{script}");
        unique.unique = false;
        let script =
            table_ddl(&table(vec![col("title", "string", &[])], vec![unique]), ALL).unwrap();
        assert!(script.contains("por su cuenta"), "{script}");
        assert_eq!(requests(&script).len(), 1);
    }

    #[test]
    fn the_designer_and_its_template() {
        let d = designer();
        assert_eq!(d.kind, "collection");
        let vi = d.vector_indexes.unwrap();
        assert_eq!(vi.algorithms, ["hnsw"]);
        assert_eq!(vi.metrics, ["cosine", "l2", "ip"]);
        let t = templates();
        let script = t[0].template.replace("{name}", "dbine_x");
        let reqs = requests(&script);
        assert_eq!(reqs[0].1, "/collections");
    }

    /// Chroma Cloud is shutting down: the designer offers nothing only it
    /// had, neither SPANN nor sparse vector (BM25) columns.
    #[test]
    fn the_designer_offers_nothing_only_chroma_cloud_had() {
        let d = designer();
        let vi = d.vector_indexes.as_ref().unwrap();
        assert!(!vi.algorithms.contains(&"spann"), "{:?}", vi.algorithms);
        for p in &vi.params {
            assert!(!p.algorithms.contains(&"spann"), "{}", p.key);
            assert!(
                !["search_nprobe", "write_nprobe"].contains(&p.key),
                "{}",
                p.key
            );
        }
        assert!(
            !d.data_types.iter().any(|t| is_sparse_type(t)),
            "{:?}",
            d.data_types
        );
        let keys: Vec<&str> = d.column_options.iter().map(|f| f.key).collect();
        assert_eq!(keys, ["inverted_index"]);
        let texts: Vec<&str> = d
            .column_options
            .iter()
            .chain(&d.table_options)
            .flat_map(|f| [f.label, f.help, f.placeholder])
            .collect();
        for t in texts {
            assert!(!t.contains("Chroma Cloud") && !t.contains("BM25"), "{t}");
        }
    }
}
