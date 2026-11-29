//! The index designer ("Nuevo índice") and the scripts built from a
//! [`TableSchema`], in console syntax.
//!
//! How an index is a `TableSchema` (the same both ways: what
//! [`crate::schema`] reads is what this writes):
//!
//! - **Columns.** `id` (always there, never created), at most one dense
//!   vector (`vector(1536)`: the index's dimension, its records' `values`)
//!   and at most one sparse vector (`sparse_vector`: a sparse index, or with
//!   a dense one by dot product, a hybrid index). Another engine's vector
//!   column is the record's `values` whatever its name, and its element is
//!   stored as float32 (said). Metadata columns are only told about in a
//!   comment: Pinecone has no metadata schema.
//! - **The vector index**, on the dense vector (or the sparse one): its
//!   distance is the index's metric (`cosine`, `l2`, `ip` are Pinecone's
//!   `cosine`, `euclidean`, `dotproduct`). Pinecone picks the algorithm and
//!   its parameters. A dense vector without one gets `cosine` (Pinecone's
//!   default, said); a sparse vector takes only `dotproduct`.
//! - **Other indexes**: the metadata fields indexed for filtering
//!   (`schema.fields` with `filterable: true` on serverless and BYOC,
//!   `metadata_config.indexed` on pods), declared when the index is made.
//!   Without any, Pinecone indexes every metadata field.
//! - **Table options**: where it runs (`spec`: `serverless`, `pod` or
//!   `byoc`), `cloud`, `region`, `environment`, a pod's `pod_type`, `pods`,
//!   `replicas` and `shards`, `deletion_protection`, and as JSON `tags`,
//!   `read_capacity` (dedicated read nodes) and `embed` (a hosted embedding
//!   model: the index is made with `POST /indexes/create-for-model`).

use crate::index::{seg, ID, SPARSE, VALUES};
use dbine_driver::vector::metric;
use dbine_driver::{
    kinds, ColumnDef, CreateTemplate, DdlParts, DesignerSpec, Error, Field, FieldKind, IndexDef,
    Result, TableSchema, VectorIndexSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// Pinecone's largest dense dimension.
pub const MAX_DIMENSION: u32 = 20_000;

fn json_field(key: &'static str, label: &'static str, placeholder: &'static str) -> Field {
    Field::new(key, label, FieldKind::Textarea)
        .placeholder(placeholder)
        .help("Un objeto JSON, como lo toma la API de Pinecone. Vacío: lo que Pinecone hace por defecto.")
}

pub fn designer() -> DesignerSpec {
    DesignerSpec {
        kind: kinds::COLLECTION,
        label: "Nuevo índice",
        data_types: vec!["vector(1536)", "sparse_vector", "string", "number", "boolean", "list"],
        schemas: false,
        // Every record has its id: no column makes it.
        primary_key: false,
        auto_increment: false,
        defaults: false,
        nullability: false,
        comments: false,
        indexes: true,
        foreign_keys: false,
        column_options: vec![
            json_field("full_text_search", "Búsqueda de texto completo (JSON)", r#"{"language": "es"}"#)
                .help("Solo en un índice de documentos, en un campo string: Pinecone indexa su texto para buscarlo por palabras."),
            Field::new("store_text", "Guardar el texto", FieldKind::Bool)
                .help("Solo en un índice de documentos, en un campo string con búsqueda de texto completo: Pinecone guarda el texto además de indexarlo."),
            json_field("embed", "Modelo de embeddings denso (JSON)", r#"{"model": "llama-text-embed-v2"}"#)
                .help("Solo en un índice de documentos, en un campo string: Pinecone convierte su texto en un vector denso con ese modelo."),
            json_field("sparse_embed", "Modelo de embeddings disperso (JSON)", r#"{"model": "pinecone-sparse-english-v0"}"#)
                .help("Solo en un índice de documentos, en un campo string: Pinecone convierte su texto en un vector disperso con ese modelo."),
        ],
        table_options: vec![
            Field::new(
                "api",
                "Tipo de índice",
                FieldKind::Select(vec![
                    ("vectors", "Vectores (un vector denso y uno disperso por registro)"),
                    ("documents", "Documentos (API 2026-07: campos declarados)"),
                ]),
            )
            .default_value("vectors")
            .help("Un índice de documentos declara sus campos: varios vectores con nombre, textos con búsqueda de texto completo o con un modelo de embeddings; el resto es metadata. Pinecone Local no los tiene."),
            Field::new(
                "spec",
                "Despliegue",
                FieldKind::Select(vec![
                    ("serverless", "Serverless"),
                    ("pod", "Pod (heredado)"),
                    ("byoc", "BYOC (en tu nube)"),
                ]),
            )
            .default_value("serverless")
            .help("Dónde corre el índice. Pinecone ya no da índices pod a las cuentas nuevas."),
            Field::new(
                "cloud",
                "Nube",
                FieldKind::Select(vec![("aws", "AWS"), ("gcp", "Google Cloud"), ("azure", "Azure")]),
            )
            .default_value("aws")
            .when("spec", &["serverless"]),
            Field::new("region", "Región", FieldKind::Text)
                .placeholder("us-east-1")
                .when("spec", &["serverless"]),
            Field::new("environment", "Entorno", FieldKind::Text)
                .placeholder("us-east-1-aws")
                .help("El entorno del pod o del despliegue BYOC.")
                .when("spec", &["pod", "byoc"]),
            Field::new("pod_type", "Tipo de pod", FieldKind::Text)
                .placeholder("p1.x1")
                .when("spec", &["pod"]),
            Field::new("pods", "Pods", FieldKind::Number)
                .placeholder("1")
                .when("spec", &["pod"]),
            Field::new("replicas", "Réplicas", FieldKind::Number)
                .placeholder("1")
                .when("spec", &["pod"]),
            Field::new("shards", "Shards", FieldKind::Number)
                .placeholder("1")
                .when("spec", &["pod"]),
            Field::new(
                "deletion_protection",
                "Protección contra borrado",
                FieldKind::Select(vec![("disabled", "No"), ("enabled", "Sí")]),
            )
            .default_value("disabled")
            .help("Sí: Pinecone no borra el índice hasta que se la quite."),
            json_field("tags", "Etiquetas (JSON)", r#"{"equipo": "busqueda"}"#),
            json_field(
                "read_capacity",
                "Capacidad de lectura (JSON)",
                r#"{"mode": "Dedicated", "dedicated": {"node_type": "b1", "scaling": "Manual", "manual": {"replicas": 1, "shards": 1}}}"#,
            )
            .when("spec", &["serverless", "byoc"]),
            json_field(
                "embed",
                "Modelo de embeddings (JSON)",
                r#"{"model": "llama-text-embed-v2", "field_map": {"text": "chunk_text"}}"#,
            )
            .help("Pinecone convierte en vectores el texto del campo de field_map con ese modelo; el modelo fija la dimensión. Vacío: los vectores los da quien escribe.")
            .when("spec", &["serverless"]),
        ],
        columns_required: false,
        vector_indexes: Some(VectorIndexSpec {
            // Pinecone picks the algorithm and its parameters.
            algorithms: Vec::new(),
            metrics: vec![metric::COSINE, metric::L2, metric::IP],
            params: Vec::new(),
            filter_columns: false,
        }),
    }
}

pub fn templates() -> Vec<CreateTemplate> {
    vec![
        CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Nuevo índice de documentos (script)",
            template: r#"# Un índice de documentos (API 2026-07): sus campos declarados. Lo que no se declara es metadata, filtrable.
POST /indexes
{
  "name": "{name}",
  "deployment": { "deployment_type": "managed", "cloud": "aws", "region": "us-east-1" },
  "schema": {
    "fields": {
      "embedding": { "type": "dense_vector", "dimension": 1536, "metric": "cosine" },
      "body": { "type": "string", "full_text_search": { "language": "es" } }
    }
  },
  "deletion_protection": "disabled"
}"#
            .into(),
        },
        CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Convertir un índice de vectores en uno de documentos (script)",
            template: r#"# Pinecone crea {name} con los registros de <índice> (que no cambia): su vector denso va al campo dense_vector, el disperso al sparse_vector, la metadata queda. El avance se ve en Programadas.
POST /indexes/<índice>/convert
{
  "name": "{name}",
  "schema": {
    "fields": {
      "values": { "type": "dense_vector", "dimension": 1536, "metric": "cosine" }
    }
  },
  "error_mode": { "on_error": "abort" }
}"#
            .into(),
        },
        CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Nuevo índice (script)",
            template: r#"# Un índice serverless de vectores densos de 1536 dimensiones, por coseno.
POST /indexes
{
  "name": "{name}",
  "dimension": 1536,
  "metric": "cosine",
  "vector_type": "dense",
  "spec": { "serverless": { "cloud": "aws", "region": "us-east-1" } },
  "deletion_protection": "disabled"
}"#
            .into(),
        },
        CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Nuevo índice disperso (script)",
            template: r#"# Un índice de vectores dispersos: solo por dotproduct, sin dimensión.
POST /indexes
{
  "name": "{name}",
  "metric": "dotproduct",
  "vector_type": "sparse",
  "spec": { "serverless": { "cloud": "aws", "region": "us-east-1" } }
}"#
            .into(),
        },
        CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Nuevo índice con modelo de embeddings (script)",
            template: r#"# Pinecone convierte en vectores el campo chunk_text de cada registro.
POST /indexes/create-for-model
{
  "name": "{name}",
  "cloud": "aws",
  "region": "us-east-1",
  "embed": { "model": "llama-text-embed-v2", "field_map": { "text": "chunk_text" } }
}"#
            .into(),
        },
    ]
}

/// Pinecone's metric for a distance (the standard names, or Pinecone's own).
pub fn metric_of(m: &str) -> Result<&'static str> {
    Ok(match m.trim().to_ascii_lowercase().as_str() {
        "cosine" => "cosine",
        "l2" | "euclid" | "euclidean" => "euclidean",
        "ip" | "dot" | "dotproduct" | "inner_product" => "dotproduct",
        other => {
            return Err(Error::Query(format!(
                "Pinecone no tiene la distancia «{other}»: usá cosine, l2 (euclidean) o ip (dotproduct)."
            )))
        }
    })
}

/// The standard distance of a Pinecone metric.
pub fn standard_metric(m: &str) -> String {
    match m {
        "cosine" => metric::COSINE.into(),
        "euclidean" => metric::L2.into(),
        "dotproduct" => metric::IP.into(),
        other => other.to_ascii_lowercase(),
    }
}

/// A vector column's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VecKind {
    Dense,
    Sparse,
}

/// A vector column's type, as this driver and others spell it.
#[derive(Debug, Clone, PartialEq)]
pub struct VecType {
    pub kind: VecKind,
    pub dims: Option<u32>,
    /// An element Pinecone doesn't keep (float16, int8, bits, float64),
    /// stored as float32.
    pub widened: Option<String>,
}

/// The vector a column type holds (`vector(768)`, `sparse_vector`; and
/// other engines' `halfvec(3)`, `dense_vector(3)`, `VECTOR(3, FLOAT32)`,
/// `sparsevec(5)`…). `None` for a metadata type.
pub fn vector_type(data_type: &str) -> Option<VecType> {
    let t = data_type.trim().to_ascii_lowercase();
    let (head, args) = match t.split_once('(') {
        Some((h, rest)) => (h.trim().to_string(), rest.trim_end_matches(')').to_string()),
        None => (t.clone(), String::new()),
    };
    let (mut kind, half) = match head.as_str() {
        "vector" | "dense_vector" | "knn_vector" | "real_vector" | "float_vector" => {
            (VecKind::Dense, false)
        }
        "halfvec" | "half_vector" => (VecKind::Dense, true),
        "sparse_vector" | "sparsevec" => (VecKind::Sparse, false),
        _ => return None,
    };
    let mut out = VecType {
        kind,
        dims: None,
        widened: half.then(|| "float16".to_string()),
    };
    for a in args.split(',').map(str::trim).filter(|a| !a.is_empty()) {
        if let Ok(d) = a.parse::<u32>() {
            out.dims.get_or_insert(d);
            continue;
        }
        match a {
            "float32" | "f32" | "float" | "float4" | "real" | "dense" | "*" => {}
            // Oracle's VECTOR(n, FLOAT32, SPARSE).
            "sparse" => kind = VecKind::Sparse,
            other => out.widened = Some(other.to_string()),
        }
    }
    out.kind = kind;
    if kind == VecKind::Sparse {
        out.dims = None;
        out.widened = None;
    }
    Some(out)
}

/// An index's name, checked as Pinecone takes it.
pub fn check_name(name: &str) -> Result<()> {
    let ok = (1..=45).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(Error::Query(format!(
            "El nombre de índice «{name}» no es válido en Pinecone: de 1 a 45 letras minúsculas, números o guiones, que empiece y termine con letra o número."
        )))
    }
}

/// What an index is made of.
#[derive(Debug, Default)]
pub struct Plan {
    /// `/indexes` or `/indexes/create-for-model`.
    pub path: &'static str,
    /// The request's body.
    pub body: Obj,
    /// Said above the request (Spanish).
    pub notes: Vec<String>,
}

/// The vector index on column `col`.
fn vector_index_of<'a>(t: &'a TableSchema, col: &str) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.first().map(|c| c.trim()) == Some(col))
}

fn index_metric(t: &TableSchema, col: &str) -> Result<Option<&'static str>> {
    match vector_index_of(t, col)
        .and_then(|i| i.vector.as_ref())
        .and_then(|v| v.metric.as_deref())
        .filter(|m| !m.trim().is_empty())
    {
        Some(m) => metric_of(m).map(Some),
        None => Ok(None),
    }
}

fn count(m: &BTreeMap<String, String>, key: &str) -> Result<Option<J>> {
    match opt(m, key) {
        None => Ok(None),
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .map(|n| Some(J::Num(n.into())))
            .ok_or_else(|| {
                Error::Query(format!(
                    "La opción «{key}» tiene que ser un número entero positivo: «{v}»."
                ))
            }),
    }
}

/// The index `t` describes.
pub fn plan(t: &TableSchema) -> Result<Plan> {
    let name = t.name.trim();
    check_name(name)?;
    let o = &t.options;
    let mut notes = Vec::new();
    let (mut dense, mut sparse, mut meta): (
        Vec<(&ColumnDef, VecType)>,
        Vec<&ColumnDef>,
        Vec<&str>,
    ) = (Vec::new(), Vec::new(), Vec::new());
    for c in &t.columns {
        let n = c.name.trim();
        if n.is_empty() || n == ID {
            continue;
        }
        match vector_type(&c.data_type) {
            Some(v) if v.kind == VecKind::Sparse => sparse.push(c),
            Some(v) => dense.push((c, v)),
            None => meta.push(n),
        }
    }
    let names = |cs: Vec<&str>| {
        cs.iter()
            .map(|c| format!("«{c}»"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if dense.len() > 1 {
        return Err(Error::Query(format!(
            "Pinecone guarda un solo vector denso por registro: {}.",
            names(dense.iter().map(|(c, _)| c.name.trim()).collect())
        )));
    }
    if sparse.len() > 1 {
        return Err(Error::Query(format!(
            "Pinecone guarda un solo vector disperso por registro: {}.",
            names(sparse.iter().map(|c| c.name.trim()).collect())
        )));
    }
    let deployment = opt(o, "spec").unwrap_or("serverless");
    if !matches!(deployment, "serverless" | "pod" | "byoc") {
        return Err(Error::Query(format!(
            "La opción «spec» es serverless, pod o byoc, no «{deployment}»."
        )));
    }
    // The metadata fields indexed for filtering.
    let vector_cols: Vec<&str> = dense
        .iter()
        .map(|(c, _)| c.name.trim())
        .chain(sparse.iter().map(|c| c.name.trim()))
        .collect();
    let mut filterable: Vec<String> = Vec::new();
    for ix in t.indexes.iter().filter(|i| i.vector.is_none()) {
        let iname = ix.name.trim();
        for c in &ix.columns {
            let col = c.trim();
            if col == ID {
                notes.push(format!("Índice «{iname}»: el id no se indexa, Pinecone encuentra cada registro por su id."));
                continue;
            }
            if vector_cols.contains(&col) {
                return Err(Error::Query(format!(
                    "El índice «{iname}» es sobre el vector «{col}»: marcalo como vectorial."
                )));
            }
            let f = col.strip_prefix("metadata.").unwrap_or(col).to_string();
            if !filterable.contains(&f) {
                filterable.push(f);
            }
        }
        if ix.unique {
            notes.push(format!("Índice «{iname}»: Pinecone no tiene índices únicos; el campo se indexa para filtrar."));
        }
        if ix.filter.as_deref().is_some_and(|f| !f.trim().is_empty()) {
            notes.push(format!("Índice «{iname}»: Pinecone no tiene índices parciales; el campo se indexa para filtrar en todos los registros."));
        }
    }
    let schema = (!filterable.is_empty()).then(|| {
        J::Obj(vec![(
            "fields".into(),
            J::Obj(
                filterable
                    .iter()
                    .map(|f| {
                        (
                            f.clone(),
                            J::Obj(vec![("filterable".into(), J::Bool(true))]),
                        )
                    })
                    .collect(),
            ),
        )])
    });
    let tags = json_opt(o, "tags")?;
    let rc = json_opt(o, "read_capacity")?;
    let dp = match opt(o, "deletion_protection") {
        None => None,
        Some(v @ ("enabled" | "disabled")) => Some(v),
        Some(v) => {
            return Err(Error::Query(format!(
                "La opción «deletion_protection» es enabled o disabled, no «{v}»."
            )))
        }
    };
    let mut tail: Obj = Vec::new();
    if let Some(v) = dp {
        tail.push(("deletion_protection".into(), J::Str(v.into())));
    }
    if let Some(tg) = tags {
        tail.push(("tags".into(), J::Obj(tg)));
    }
    let cloud = J::Str(opt(o, "cloud").unwrap_or("aws").into());
    let region = J::Str(opt(o, "region").unwrap_or("us-east-1").into());

    // A hosted embedding model.
    if let Some(mut embed) = json_opt(o, "embed")? {
        if deployment != "serverless" {
            return Err(Error::Query(
                "Pinecone convierte texto con un modelo solo en índices serverless.".into(),
            ));
        }
        if !embed.iter().any(|(k, _)| k == "metric") {
            if let Some((c, _)) = dense.first() {
                if let Some(m) = index_metric(t, c.name.trim())? {
                    embed.push(("metric".into(), J::Str(m.into())));
                }
            }
        }
        let mut body: Obj = vec![
            ("name".into(), J::Str(name.into())),
            ("cloud".into(), cloud),
            ("region".into(), region),
            ("embed".into(), J::Obj(embed)),
        ];
        if let Some(r) = rc {
            body.push(("read_capacity".into(), J::Obj(r)));
        }
        if let Some(s) = schema {
            body.push(("schema".into(), s));
        }
        body.extend(tail);
        return Ok(Plan {
            path: "/indexes/create-for-model",
            body,
            notes,
        });
    }

    let mut body: Obj = vec![("name".into(), J::Str(name.into()))];
    match (dense.first(), sparse.first()) {
        (Some((c, v)), s) => {
            let col = c.name.trim();
            let Some(dims) = v.dims.filter(|d| *d > 0) else {
                return Err(Error::Query(format!(
                    "Falta la dimensión del vector «{col}» (por ejemplo vector(1536))."
                )));
            };
            if dims > MAX_DIMENSION {
                return Err(Error::Query(format!(
                    "Pinecone guarda vectores densos de hasta {MAX_DIMENSION} dimensiones: «{col}» tiene {dims}."
                )));
            }
            if let Some(w) = &v.widened {
                notes.push(format!(
                    "«{col}»: Pinecone no guarda vectores {w}; se guarda como float32 (los valores no cambian)."
                ));
            }
            if col != VALUES {
                notes.push(format!("«{col}» es el vector denso de cada registro: en Pinecone, «values»."));
            }
            let metric = match index_metric(t, col)? {
                Some(m) => m,
                None => {
                    notes.push(format!(
                        "«{col}» no tiene índice vectorial: Pinecone pide una métrica, se usa cosine."
                    ));
                    "cosine"
                }
            };
            if let Some(s) = s {
                if metric != "dotproduct" {
                    return Err(Error::Query(format!(
                        "Pinecone guarda un vector disperso («{}») junto al denso solo con la métrica dotproduct (ip), no con {metric}.",
                        s.name.trim()
                    )));
                }
                if s.name.trim() != SPARSE {
                    notes.push(format!("«{}» es el vector disperso de cada registro: en Pinecone, «sparse_values».", s.name.trim()));
                }
            }
            body.push(("dimension".into(), J::Num(dims.into())));
            body.push(("metric".into(), J::Str(metric.into())));
            body.push(("vector_type".into(), J::Str("dense".into())));
        }
        (None, Some(c)) => {
            let col = c.name.trim();
            if let Some(m) = index_metric(t, col)?.filter(|m| *m != "dotproduct") {
                return Err(Error::Query(format!(
                    "Un índice disperso de Pinecone busca solo por dotproduct (ip), no por {m}."
                )));
            }
            if deployment == "pod" {
                return Err(Error::Query(
                    "Los índices pod no guardan vectores dispersos solos: usá serverless.".into(),
                ));
            }
            if col != SPARSE {
                notes.push(format!("«{col}» es el vector disperso de cada registro: en Pinecone, «sparse_values»."));
            }
            body.push(("metric".into(), J::Str("dotproduct".into())));
            body.push(("vector_type".into(), J::Str("sparse".into())));
        }
        (None, None) => {
            return Err(Error::Query(
                "Falta el vector: un índice de Pinecone guarda un vector denso (vector(n)), uno disperso (sparse_vector) o los dos; o convierte texto con un modelo (opción embed).".into(),
            ))
        }
    }
    if !meta.is_empty() {
        notes.push(format!(
            "Campos de la metadata: {}. Pinecone no tiene esquema de metadata: se guardan como llegan; solo se declaran los indexados para filtrar.",
            meta.join(", ")
        ));
    }
    let environment = || {
        opt(o, "environment")
            .map(|e| J::Str(e.into()))
            .ok_or_else(|| {
                Error::Query(format!(
                    "Falta el entorno (opción «environment») del índice {deployment}."
                ))
            })
    };
    let mut inner: Obj = Vec::new();
    match deployment {
        "pod" => {
            inner.push(("environment".into(), environment()?));
            inner.push((
                "pod_type".into(),
                J::Str(opt(o, "pod_type").unwrap_or("p1.x1").into()),
            ));
            for k in ["pods", "replicas", "shards"] {
                if let Some(n) = count(o, k)? {
                    inner.push((k.into(), n));
                }
            }
            if !filterable.is_empty() {
                let list = J::Arr(filterable.iter().map(|f| J::Str(f.clone())).collect());
                inner.push((
                    "metadata_config".into(),
                    J::Obj(vec![("indexed".into(), list)]),
                ));
            }
        }
        _ => {
            if deployment == "byoc" {
                inner.push(("environment".into(), environment()?));
            } else {
                inner.push(("cloud".into(), cloud));
                inner.push(("region".into(), region));
            }
            if let Some(r) = rc {
                inner.push(("read_capacity".into(), J::Obj(r)));
            }
            if let Some(s) = schema {
                inner.push(("schema".into(), s));
            }
        }
    }
    body.push((
        "spec".into(),
        J::Obj(vec![(deployment.to_string(), J::Obj(inner))]),
    ));
    body.extend(tail);
    Ok(Plan {
        path: "/indexes",
        body,
        notes,
    })
}

/// `DELETE` / `POST` of the index (see the module's notes).
pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    if crate::documents::is_table(t) {
        return crate::documents::table_ddl(t, parts);
    }
    let name = t.name.trim();
    check_name(name)?;
    let path = format!("/indexes/{}", seg(name));
    let mut out = Vec::new();
    if parts.drop {
        if opt(&t.options, "deletion_protection") == Some("enabled") {
            out.push(format!(
                "{}\nPATCH {path}\n{{\"deletion_protection\":\"disabled\"}}",
                comment(
                    "El índice tiene la protección contra borrado: se le quita antes de borrarlo."
                )
            ));
        }
        out.push(format!("DELETE {path}"));
    }
    if parts.create {
        let plan = plan(t)?;
        let mut s = String::new();
        if parts.if_exists && !parts.drop {
            s.push_str(&comment(
                "Pinecone no tiene «si no existe» para índices: si ya existe, la petición falla.",
            ));
            s.push('\n');
        }
        for n in &plan.notes {
            s.push_str(&comment(n));
            s.push('\n');
        }
        s.push_str(&format!(
            "POST {}\n{}",
            plan.path,
            J::Obj(plan.body).pretty()
        ));
        out.push(s);
    }
    // The metadata fields indexed for filtering go with the create.
    Ok(out.join("\n\n"))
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

/// A `#` comment line, on one line.
pub fn comment(s: &str) -> String {
    format!("# {}", s.replace(['\n', '\r'], " "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::VectorIndex;

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            ..Default::default()
        }
    }

    fn vix(col: &str, metric: &str) -> IndexDef {
        IndexDef {
            name: col.into(),
            columns: vec![col.into()],
            vector: Some(VectorIndex {
                algorithm: None,
                metric: (!metric.is_empty()).then(|| metric.into()),
                params: Default::default(),
            }),
            ..Default::default()
        }
    }

    fn pix(col: &str) -> IndexDef {
        IndexDef {
            name: col.into(),
            columns: vec![col.into()],
            ..Default::default()
        }
    }

    fn table(
        columns: Vec<ColumnDef>,
        indexes: Vec<IndexDef>,
        options: &[(&str, &str)],
    ) -> TableSchema {
        TableSchema {
            kind: kinds::COLLECTION.into(),
            name: "movies".into(),
            columns,
            indexes,
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn body(p: &Plan) -> String {
        J::Obj(p.body.clone()).compact()
    }

    #[test]
    fn the_designer_offers_pinecones_index() {
        let d = designer();
        assert_eq!(d.kind, kinds::COLLECTION);
        assert!(d.indexes && !d.foreign_keys && !d.primary_key);
        let v = d.vector_indexes.as_ref().unwrap();
        assert!(v.algorithms.is_empty());
        assert_eq!(v.metrics, [metric::COSINE, metric::L2, metric::IP]);
        for k in [
            "spec",
            "cloud",
            "region",
            "deletion_protection",
            "tags",
            "read_capacity",
            "embed",
            "pod_type",
        ] {
            assert!(d.table_options.iter().any(|f| f.key == k), "{k}");
        }
        assert!(templates().iter().all(|t| t.template.contains("{name}")));
    }

    #[test]
    fn metrics_and_vector_types() {
        assert_eq!(metric_of("cosine").unwrap(), "cosine");
        assert_eq!(metric_of("l2").unwrap(), "euclidean");
        assert_eq!(metric_of("IP").unwrap(), "dotproduct");
        assert_eq!(metric_of("dotproduct").unwrap(), "dotproduct");
        assert!(metric_of("l1").is_err());
        assert_eq!(standard_metric("euclidean"), metric::L2);
        assert_eq!(standard_metric("dotproduct"), metric::IP);
        assert_eq!(
            vector_type("vector(768)").unwrap(),
            VecType {
                kind: VecKind::Dense,
                dims: Some(768),
                widened: None
            }
        );
        assert_eq!(
            vector_type("halfvec(3)").unwrap().widened.as_deref(),
            Some("float16")
        );
        assert_eq!(vector_type("VECTOR(3, FLOAT32)").unwrap().dims, Some(3));
        assert_eq!(
            vector_type("VECTOR(3, INT8)").unwrap().widened.as_deref(),
            Some("int8")
        );
        assert_eq!(vector_type("sparsevec(5)").unwrap().kind, VecKind::Sparse);
        assert_eq!(vector_type("sparse_vector").unwrap().kind, VecKind::Sparse);
        assert_eq!(vector_type("string"), None);
        assert!(check_name("movies-2").is_ok());
        for bad in ["", "Movies", "my_index", "-a", "a-", &"x".repeat(46)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_serverless_index_by_default() {
        let t = table(
            vec![
                col("id", "string"),
                col("values", "vector(1536)"),
                col("genre", "string"),
            ],
            vec![vix("values", "cosine"), pix("genre")],
            &[
                ("tags", r#"{"team":"x"}"#),
                ("deletion_protection", "enabled"),
            ],
        );
        let p = plan(&t).unwrap();
        assert_eq!(p.path, "/indexes");
        assert_eq!(
            body(&p),
            r#"{"name":"movies","dimension":1536,"metric":"cosine","vector_type":"dense","spec":{"serverless":{"cloud":"aws","region":"us-east-1","schema":{"fields":{"genre":{"filterable":true}}}}},"deletion_protection":"enabled","tags":{"team":"x"}}"#
        );
        assert!(p.notes.iter().any(|n| n.contains("genre")), "{:?}", p.notes);
        // Without a vector index: cosine, said; another engine's vector.
        let t = table(vec![col("embedding", "halfvec(3)")], vec![], &[]);
        let p = plan(&t).unwrap();
        assert!(
            body(&p).contains(r#""dimension":3,"metric":"cosine""#),
            "{}",
            body(&p)
        );
        assert!(
            p.notes.iter().any(|n| n.contains("cosine")),
            "{:?}",
            p.notes
        );
        assert!(
            p.notes.iter().any(|n| n.contains("float32")),
            "{:?}",
            p.notes
        );
        assert!(
            p.notes.iter().any(|n| n.contains("embedding")),
            "{:?}",
            p.notes
        );
    }

    #[test]
    fn hybrid_sparse_pod_byoc_and_integrated() {
        // Dense and sparse: by dot product only.
        let t = table(
            vec![
                col("values", "vector(4)"),
                col("sparse_values", "sparse_vector"),
            ],
            vec![vix("values", "ip")],
            &[],
        );
        assert!(body(&plan(&t).unwrap()).contains(r#""metric":"dotproduct","vector_type":"dense""#));
        let t = table(
            vec![
                col("values", "vector(4)"),
                col("sparse_values", "sparse_vector"),
            ],
            vec![vix("values", "cosine")],
            &[],
        );
        assert!(plan(&t).is_err());
        // Sparse alone.
        let t = table(vec![col("sparse_values", "sparse_vector")], vec![], &[]);
        assert_eq!(
            body(&plan(&t).unwrap()),
            r#"{"name":"movies","metric":"dotproduct","vector_type":"sparse","spec":{"serverless":{"cloud":"aws","region":"us-east-1"}}}"#
        );
        // A pod.
        let t = table(
            vec![col("values", "vector(4)")],
            vec![vix("values", "l2"), pix("genre")],
            &[
                ("spec", "pod"),
                ("environment", "us-east-1-aws"),
                ("pod_type", "p2.x1"),
                ("pods", "2"),
                ("replicas", "2"),
            ],
        );
        assert_eq!(
            body(&plan(&t).unwrap()),
            r#"{"name":"movies","dimension":4,"metric":"euclidean","vector_type":"dense","spec":{"pod":{"environment":"us-east-1-aws","pod_type":"p2.x1","pods":2,"replicas":2,"metadata_config":{"indexed":["genre"]}}}}"#
        );
        assert!(plan(&table(
            vec![col("values", "vector(4)")],
            vec![],
            &[("spec", "pod")]
        ))
        .is_err());
        // BYOC with dedicated read nodes.
        let t = table(
            vec![col("values", "vector(4)")],
            vec![],
            &[
                ("spec", "byoc"),
                ("environment", "my-env"),
                (
                    "read_capacity",
                    r#"{"mode":"Dedicated","dedicated":{"node_type":"b1","scaling":"Manual","manual":{"replicas":1,"shards":1}}}"#,
                ),
            ],
        );
        assert!(body(&plan(&t).unwrap()).contains(
            r#""spec":{"byoc":{"environment":"my-env","read_capacity":{"mode":"Dedicated""#
        ));
        // A hosted embedding model.
        let t = table(
            vec![col("chunk_text", "string")],
            vec![],
            &[
                (
                    "embed",
                    r#"{"model":"llama-text-embed-v2","field_map":{"text":"chunk_text"}}"#,
                ),
                ("region", "eu-west-1"),
            ],
        );
        let p = plan(&t).unwrap();
        assert_eq!(p.path, "/indexes/create-for-model");
        assert_eq!(
            body(&p),
            r#"{"name":"movies","cloud":"aws","region":"eu-west-1","embed":{"model":"llama-text-embed-v2","field_map":{"text":"chunk_text"}}}"#
        );
        // What can't be.
        for bad in [
            table(
                vec![col("a", "vector(3)"), col("b", "vector(3)")],
                vec![],
                &[],
            ),
            table(vec![col("genre", "string")], vec![], &[]),
            table(vec![col("values", "vector")], vec![], &[]),
            table(vec![col("values", "vector(30000)")], vec![], &[]),
            table(
                vec![col("values", "vector(3)")],
                vec![vix("values", "l1")],
                &[],
            ),
            table(
                vec![col("values", "vector(3)")],
                vec![],
                &[("tags", "nope")],
            ),
            table(
                vec![col("values", "vector(3)")],
                vec![],
                &[("spec", "edge")],
            ),
        ] {
            assert!(plan(&bad).is_err(), "{:?}", bad.columns);
        }
    }

    #[test]
    fn the_script_drops_and_creates() {
        let t = table(
            vec![col("values", "vector(3)")],
            vec![vix("values", "ip")],
            &[("deletion_protection", "enabled")],
        );
        let all = table_ddl(
            &t,
            DdlParts {
                drop: true,
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
        let reqs: Vec<&str> = all.split("\n\n").collect();
        assert!(
            reqs[0].contains("PATCH /indexes/movies\n{\"deletion_protection\":\"disabled\"}"),
            "{all}"
        );
        assert_eq!(reqs[1], "DELETE /indexes/movies");
        assert!(reqs[2].starts_with("POST /indexes\n{"), "{all}");
        let create = table_ddl(
            &t,
            DdlParts {
                create: true,
                if_exists: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(create.starts_with("# "), "{create}");
        // The filterable fields go with the create: no index requests.
        assert_eq!(
            table_ddl(
                &t,
                DdlParts {
                    indexes: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            ""
        );
        let parsed = dbine_driver_elasticsearch::console::parse(&all).unwrap();
        assert_eq!(parsed.len(), 3);
    }
}
