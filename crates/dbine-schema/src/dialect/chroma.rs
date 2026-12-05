//! Chroma: a collection is the table and a record is a row, as the driver
//! reads one (`database_schema`) and writes one (`table_ddl`):
//!
//! - `id` is the record's id, a text. Every record has one, and it's the
//!   only key Chroma has.
//! - `document` and `uri` are the record's own texts.
//! - The metadata has no schema. A key's type is what its values are
//!   (`string`, `integer`, `float`, `boolean`; `array`, a list of one of
//!   them), which Chroma records with the key's inverted index.
//! - `embedding`, one per record (`vector(768)`; its size fixed by the first
//!   one written), searched by its HNSW index with a space: `cosine`, `l2`
//!   or `ip`. Chroma's own server has no sparse vectors (`sparse_vector` is
//!   only read, from collections that have one).
//!
//! Decisions from other engines:
//!
//! - **The id**: a key of one column is the id (renamed `id`); its values go
//!   as text (`1` becomes `"1"`). Any other key stays in the metadata, and
//!   each record gets a new UUID when copied (copying again duplicates the
//!   records). A column named like one of the record's own fields (`id`,
//!   `document`, `uri`, `embedding`, `distance`, `score`) that isn't it goes
//!   to the metadata as `metadata.<name>`, the name the driver gives such a
//!   key; the copy pairs columns by their target names, so it follows.
//! - **The document and the uri**: a text column named `document` or `uri`
//!   is the record's own.
//! - **Flat metadata**: a key holds a text, an integer (64 bits), a float,
//!   a boolean or a list of one of them. What isn't one goes as its text,
//!   said: a JSON object as its JSON (Chroma refuses objects in metadata),
//!   a list the source gives as text (PostgreSQL's arrays) as that text,
//!   dates and times as text (filtered by equality: Chroma's `$gt` and `$lt`
//!   are for numbers), binaries as hex or base64. A list the source gives
//!   as JSON stays a list when its values are of one type. A NULL is a key
//!   left out of the record.
//! - **One embedding per record**: the dense vector with a vector index (the
//!   first, if several have one; else the first dense vector) is
//!   `embedding`. The others stay in the metadata as lists of numbers,
//!   without an index or similarity search: said. A table without
//!   a dense vector can't be loaded (Chroma needs an embedding in every
//!   record), said.
//! - **Vectors** are float32 lists: float64 and int32 lose precision; bits
//!   become 0 and 1, searched by l2 where the source used Hamming (on 0 and
//!   1, the squared distance Chroma uses is the count of bits that differ).
//! - **Sparse vectors** stay in the metadata as their text (pgvector's
//!   `{1:0.5}/30000`), without an index or similarity search: said.
//! - **The vector index**: HNSW with `m` (`max_neighbors`),
//!   `ef_construction` and `ef_search`; SPANN becomes HNSW, with the
//!   parameters both have; another algorithm becomes HNSW, without its
//!   parameters, said. The spaces
//!   `cosine`, `l2` and `ip`; another distance leaves the index out. A
//!   vector without an index gets l2 (Chroma's default, which keeps the
//!   values as they come), said. Chroma doesn't quantize from its API.
//! - **Other indexes** aren't needed: Chroma indexes every metadata key with
//!   an inverted index of its own. There are no unique indexes.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{ColumnDef, IndexDef, KeyDef, TableSchema, VectorElement as E, VectorIndex};
use std::collections::BTreeMap;

/// HNSW parameters Chroma takes, besides `m`.
const HNSW_PARAMS: &[&str] = &[
    "ef_construction",
    "ef_search",
    "num_threads",
    "resize_factor",
    "sync_threshold",
    "batch_size",
];
pub struct Chroma;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: Chroma = Chroma;
    (driver_id == "chroma").then_some(&D as &dyn Dialect)
}

/// What storing `e` as float32 does to its values (`None`: nothing).
fn as_float32(e: E) -> Option<(Severity, IssueCode, &'static str)> {
    use IssueCode::*;
    use Severity::*;
    Some(match e {
        E::F32 | E::Other => return None,
        E::F64 => (Loss, PrecisionLoss, "Chroma guarda los embeddings en float32: los valores de 64 bits pierden precisión."),
        E::I32 => (Loss, PrecisionLoss, "Vector de enteros de 32 bits como float32: los valores pasados de 16777216 (2^24) se redondean."),
        E::I8 | E::U8 => (Info, TypeChanged, "Vector de enteros de 8 bits como float32: Chroma guarda los embeddings en float32 (los valores no cambian)."),
        E::F16 | E::Bf16 => (Info, TypeChanged, "Vector de media precisión como float32: Chroma guarda los embeddings en float32 (los valores no cambian)."),
        E::Bit => (Warning, TypeApproximated, "Vector de bits como float32, un 0 o un 1 por dimensión: Chroma no tiene vectores de bits."),
    })
}

fn render_vector(t: &L) -> Rendered {
    use IssueCode::*;
    use Severity::*;
    let L::Vector {
        dims,
        element,
        sparse,
    } = t
    else {
        return Rendered::exact("string");
    };
    if *sparse {
        return Rendered::exact("string").with(
            Warning,
            TypeApproximated,
            "Chroma no tiene vectores dispersos: queda en los metadatos como su texto, sin índice ni búsqueda por similitud.",
        );
    }
    let r = Rendered::exact(match dims {
        Some(n) => format!("vector({n})"),
        None => "vector".into(),
    });
    match as_float32(*element) {
        Some((sev, code, msg)) => r.with(sev, code, msg),
        None => r,
    }
}

/// What a column of the target is, by its rendered type.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Field {
    Dense,
    Text,
    Other,
    Missing,
}

fn field(t: &TableSchema, col: &str) -> Field {
    let Some(c) = t.columns.iter().find(|c| c.name == col) else {
        return Field::Missing;
    };
    let ty = c.data_type.trim().to_ascii_lowercase();
    if ty == "vector" || ty.starts_with("vector(") {
        Field::Dense
    } else if ty == "string" {
        Field::Text
    } else {
        Field::Other
    }
}

/// Renames column `from` to `to`, and the indexes and key that name it.
fn rename_column(t: &mut TableSchema, from: &str, to: &str) {
    for c in t.columns.iter_mut().filter(|c| c.name == from) {
        c.name = to.to_string();
    }
    for ix in &mut t.indexes {
        for c in ix.columns.iter_mut().chain(ix.include.iter_mut()) {
            if c == from {
                *c = to.to_string();
            }
        }
    }
    if let Some(k) = &mut t.primary_key {
        for c in k.columns.iter_mut().filter(|c| *c == from) {
            *c = to.to_string();
        }
    }
}

/// A name Chroma takes for a collection: 3 to 512 of `[a-zA-Z0-9._-]`,
/// starting and ending with a letter or digit, without `..`.
fn collection_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while s.contains("..") {
        s = s.replace("..", "._");
    }
    let s = s.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let mut s: String = s.chars().take(512).collect();
    while s.ends_with(|c: char| !c.is_ascii_alphanumeric()) {
        s.pop();
    }
    if s.len() < 3 {
        s = format!("coleccion_{s}")
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_string();
    }
    s
}

/// The record id: the key when it's one column (renamed `id`, as text);
/// otherwise a new text column `id`, every record a new UUID. A column
/// named `id` that isn't the key moves to `metadata.id`.
fn record_id(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    let key = t.primary_key.take().map(|k| k.columns).unwrap_or_default();
    let id = match key.as_slice() {
        [c] if t.columns.iter().any(|x| &x.name == c) => Some(c.clone()),
        _ => None,
    };
    if id.as_deref() != Some("id") && t.columns.iter().any(|c| c.name == "id") {
        rename_column(t, "id", "metadata.id");
        report.push(
            Info,
            IdentifierRenamed,
            table,
            Some("id"),
            "«id» no es el id de los registros: queda en los metadatos, como la columna «metadata.id».",
        );
    }
    match id {
        Some(c) => {
            if c != "id" {
                rename_column(t, &c, "id");
                report.push(
                    Info,
                    IdentifierRenamed,
                    table,
                    Some(&c),
                    format!("La clave «{c}» es el id de cada registro: pasa a llamarse «id»."),
                );
            }
            if let Some(col) = t.columns.iter_mut().find(|x| x.name == "id") {
                if col.data_type != "string" {
                    report.push(
                        Info,
                        TypeChanged,
                        table,
                        Some("id"),
                        format!(
                            "Chroma identifica cada registro por un texto: los valores de la clave ({}) van como texto, por ejemplo 1 como «1».",
                            col.data_type
                        ),
                    );
                    col.data_type = "string".into();
                }
            }
        }
        None => {
            if key.is_empty() {
                report.push(
                    Info,
                    PrimaryKeyAdded,
                    table,
                    None,
                    "Cada registro de Chroma tiene un id de texto: al copiar, cada fila recibe un UUID nuevo (copiar de nuevo duplica los registros).",
                );
            } else {
                report.push(
                    Warning,
                    PrimaryKeyDropped,
                    table,
                    None,
                    format!(
                        "Chroma identifica cada registro por un id de texto, y la clave ({}) tiene varias columnas: quedan en los metadatos, y al copiar cada registro recibe un UUID nuevo (copiar de nuevo duplica los registros).",
                        key.join(", ")
                    ),
                );
            }
            t.columns.insert(
                0,
                ColumnDef {
                    name: "id".into(),
                    data_type: "string".into(),
                    ..Default::default()
                },
            );
        }
    }
    if let Some(c) = t.columns.iter_mut().find(|c| c.name == "id") {
        c.nullable = false;
    }
    t.primary_key = Some(KeyDef {
        name: None,
        columns: vec!["id".into()],
    });
}

/// The dense vector that is the record's embedding: the first with a
/// vector index, else the first.
fn embedding_of(t: &TableSchema) -> Option<String> {
    let dense: Vec<&ColumnDef> = t
        .columns
        .iter()
        .filter(|c| field(t, &c.name) == Field::Dense)
        .collect();
    dense
        .iter()
        .find(|c| {
            t.indexes
                .iter()
                .any(|i| i.vector.is_some() && i.columns == [c.name.clone()])
        })
        .or(dense.first())
        .map(|c| c.name.clone())
}

/// Columns named like the record's own fields, but not them, to the
/// metadata; metadata keys Chroma refuses (`#…`, `$…`) renamed.
fn own_names(t: &mut TableSchema, table: &str, embedding: Option<&str>, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    let names: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
    for name in names {
        let moved = match name.as_str() {
            "id" => false,
            "document" | "uri" => field(t, &name) != Field::Text,
            "embedding" => embedding != Some("embedding"),
            "distance" | "score" => true,
            _ => false,
        };
        if moved {
            let to = format!("metadata.{name}");
            rename_column(t, &name, &to);
            report.push(
                Info,
                IdentifierRenamed,
                table,
                Some(&name),
                format!("«{name}» no es el campo propio del registro de Chroma con ese nombre: queda en los metadatos, como la columna «{to}»."),
            );
        } else if name.starts_with(['#', '$']) {
            let to = format!("_{}", name.trim_start_matches(['#', '$']));
            rename_column(t, &name, &to);
            report.push(
                Info,
                IdentifierRenamed,
                table,
                Some(&name),
                format!("Chroma no acepta claves de los metadatos que empiezan con «#» o «$»: «{name}» pasa a llamarse «{to}»."),
            );
        }
    }
}

/// The indexes Chroma makes: the embedding's vector index, and none other
/// (every metadata key has its own inverted index).
fn indexes(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    let mut kept: Vec<IndexDef> = Vec::new();
    for ix in std::mem::take(&mut t.indexes) {
        let name = ix.name.clone();
        let col = ix.columns.first().cloned().unwrap_or_default();
        let out = if ix.vector.is_some() {
            match field(t, &col) {
                _ if ix.columns.len() != 1 => Some((Dropped, format!("El índice «{name}» no se crea: Chroma indexa un solo vector, el embedding."))),
                _ if col != "embedding" => Some((Dropped, format!("El índice «{name}» no se crea: «{col}» no es el embedding del registro, el único vector que Chroma indexa."))),
                _ if kept.iter().any(|k| k.vector.is_some()) => Some((Dropped, format!("El índice «{name}» no se crea: el embedding ya tiene su índice, y Chroma busca cada colección con una sola distancia."))),
                _ => None,
            }
        } else if ix.columns.iter().all(|c| c == "id") {
            Some((
                Info,
                format!("El índice «{name}» no hace falta: Chroma indexa el id de cada registro."),
            ))
        } else if ix.unique {
            Some((Warning, format!("El índice «{name}» no se crea: Chroma no tiene índices únicos (el id es lo único que no se repite); cada clave de los metadatos tiene su propio índice invertido.")))
        } else {
            Some((Info, format!("El índice «{name}» no hace falta: Chroma indexa cada clave de los metadatos con un índice invertido.")))
        };
        match out {
            None => kept.push(IndexDef {
                unique: false,
                filter: None,
                include: Vec::new(),
                ..ix
            }),
            Some((sev, msg)) => report.push(sev, IndexDropped, table, Some(&name), msg),
        }
    }
    t.indexes = kept;
}

impl Dialect for Chroma {
    fn id(&self) -> &'static str {
        "chroma"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        match t.name.as_str() {
            "vector" => L::Vector {
                dims: t.arg_u32(0),
                element: E::F32,
                sparse: false,
            },
            "sparse_vector" => L::Vector {
                dims: None,
                element: E::F32,
                sparse: true,
            },
            "string" | "text" => L::Text { unicode: true },
            "integer" | "int" => L::int(8),
            "float" => L::Float { bytes: 8 },
            "boolean" | "bool" => L::Bool,
            // A list of one scalar type, or what a sample shows.
            "array" | "object" => L::Json { binary: true },
            _ => L::Other {
                native: t.raw.clone(),
            },
        }
    }

    fn render_type(&self, t: &L) -> Rendered {
        use IssueCode::*;
        use Severity::*;
        let text = |msg: &str| Rendered::exact("string").with(Warning, TypeApproximated, msg);
        match t {
            L::Vector { .. } => render_vector(t),
            L::Bool => Rendered::exact("boolean"),
            L::Int { bytes, unsigned } => match L::signed_bytes_for(*bytes, *unsigned) {
                1..=8 => Rendered::exact("integer"),
                _ if *unsigned && *bytes == 8 => Rendered::exact("integer").with(Warning, RangeLoss, "Entero sin signo de 8 bytes: los enteros de Chroma son de 64 bits con signo y no toman los valores pasados de 9223372036854775807."),
                _ => Rendered::exact("float").with(Loss, RangeLoss, "Entero de más de 8 bytes como float: pierde precisión pasados los 15 dígitos."),
            },
            L::Decimal { precision: Some(p), scale: Some(0) } if *p <= 18 => Rendered::exact("integer"),
            L::Decimal { precision: Some(p), .. } if *p <= 15 => Rendered::exact("float").with(Info, TypeChanged, "Chroma no tiene decimales exactos: float (coma flotante de 64 bits), exacto hasta 15 dígitos."),
            L::Decimal { .. } => Rendered::exact("float").with(Loss, PrecisionLoss, "Chroma no tiene decimales exactos: float (coma flotante de 64 bits) pierde precisión pasados los 15 dígitos."),
            L::Float { .. } => Rendered::exact("float"),
            L::Money => Rendered::exact("float").with(Info, TypeChanged, "Moneda como float (coma flotante)."),
            L::Char { .. } | L::Varchar { .. } | L::Text { .. } => Rendered::exact("string"),
            L::Binary { .. } | L::Varbinary { .. } | L::Blob => text("Los metadatos de Chroma no tienen binarios: el valor va como texto (hexadecimal o base64)."),
            L::Bit { .. } => text("Cadena de bits como texto de 0 y 1."),
            L::Date => text("Chroma no tiene fechas: la fecha queda como texto (AAAA-MM-DD), que se filtra por igualdad, no por rango ($gt y $lt son solo para números)."),
            L::Time { .. } => text("Chroma no tiene hora del día: queda como texto, que se filtra por igualdad, no por rango."),
            L::Timestamp { .. } => text("Chroma no tiene fechas: la fecha y hora queda como texto, que se filtra por igualdad, no por rango ($gt y $lt son solo para números)."),
            L::Interval => text("Chroma no tiene intervalos: queda como texto."),
            L::Year => Rendered::exact("integer").with(Info, TypeChanged, "Año como integer."),
            L::Uuid => Rendered::exact("string"),
            L::Json { .. } | L::Map { .. } => text("Los metadatos de Chroma son planos (textos, números, booleanos y listas de uno de ellos): un objeto JSON queda como su texto, y no se filtra por sus campos; una lista de valores de un mismo tipo queda como lista."),
            L::Xml => Rendered::exact("string").with(Info, TypeApproximated, "XML como texto."),
            L::Enum { values } => Rendered::exact("string").with(Info, TypeApproximated, format!("Enumerado como texto. Valores: {}.", values.join(", "))),
            L::Set { .. } => text("Conjunto como texto: los metadatos que DBine escribe en Chroma son valores sueltos."),
            L::Array { .. } => text("Los metadatos de Chroma son planos: una lista de valores de un mismo tipo queda como lista cuando el origen la da como JSON, y como su texto cuando la da como texto (las de PostgreSQL, por ejemplo)."),
            L::Geometry { .. } => text("Chroma no tiene datos espaciales: el valor queda como texto (WKT o GeoJSON)."),
            L::Inet | L::MacAddr => Rendered::exact("string"),
            L::RowVersion => text("No hay versión de fila automática: el valor se copia como texto y no se actualiza solo."),
            L::Other { native } => Rendered::exact(native.clone()),
        }
    }

    /// Chroma has no defaults: a record holds what it's given.
    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            // The embedding's vector index (see `finalize`).
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: false,
            comments: false,
            // A collection's name, in characters.
            max_identifier: 512,
            // Chroma keeps names as written. As in the other JSON engines,
            // the upper-case names of Oracle or Db2 are folded; mixed case
            // stays.
            case: IdentCase::Lower,
            vector_indexes: true,
            vectors: true,
        }
    }

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        let table = t.name.clone();
        t.kind = dbine_driver::kinds::COLLECTION.into();
        let name = collection_name(&t.name);
        if name != t.name {
            report.push(
                Severity::Info,
                IssueCode::IdentifierRenamed,
                &table,
                Some(&table),
                format!("Nombre de colección válido para Chroma: «{name}»."),
            );
            t.name = name;
        }
        record_id(t, &table, report);
        let embedding = embedding_of(t);
        own_names(t, &table, embedding.as_deref(), report);
        // One embedding: the chosen vector, as `embedding`; the others, text.
        if let Some(e) = &embedding {
            if e != "embedding" {
                rename_column(t, e, "embedding");
                report.push(
                    Severity::Info,
                    IssueCode::IdentifierRenamed,
                    &table,
                    Some(e),
                    format!(
                        "«{e}» es el embedding de cada registro: en Chroma se llama «embedding»."
                    ),
                );
            }
        }
        let others: Vec<String> = t
            .columns
            .iter()
            .filter(|c| c.name != "embedding" && field(t, &c.name) == Field::Dense)
            .map(|c| c.name.clone())
            .collect();
        for o in &others {
            if let Some(c) = t.columns.iter_mut().find(|c| &c.name == o) {
                c.data_type = "array".into();
            }
            report.push(
                Severity::Warning,
                IssueCode::TypeApproximated,
                &table,
                Some(o),
                format!("Chroma guarda un solo embedding por registro: «{o}» queda en los metadatos como una lista de números, sin índice vectorial ni búsqueda por similitud."),
            );
        }
        if embedding.is_none() {
            report.push(
                Severity::Warning,
                IssueCode::TableChanged,
                &table,
                None,
                "La tabla no tiene un vector denso: Chroma necesita el embedding de cada registro, y las filas se pueden copiar solo si alguien agrega una columna «embedding» con un vector por fila.",
            );
        }
        indexes(t, &table, report);
        // The embedding without an index: l2, Chroma's default, which keeps
        // the values as they come.
        let indexed = t.indexes.iter().any(|i| i.vector.is_some());
        if embedding.is_some() && !indexed {
            report.push(
                Severity::Warning,
                IssueCode::IndexChanged,
                &table,
                Some("embedding"),
                "«embedding» no tiene índice vectorial: Chroma lo indexa con HNSW y la distancia l2 (euclídea), que guarda los valores como llegan.",
            );
            t.indexes.push(IndexDef {
                name: "embedding".into(),
                columns: vec!["embedding".into()],
                vector: Some(VectorIndex {
                    algorithm: Some("hnsw".into()),
                    metric: Some(metric::L2.into()),
                    params: BTreeMap::new(),
                }),
                ..Default::default()
            });
        }
        // What keeps no type: the metadata keys.
        let keys: Vec<&str> = t
            .columns
            .iter()
            .filter(|c| !matches!(c.name.as_str(), "id" | "document" | "uri" | "embedding"))
            .map(|c| c.name.as_str())
            .collect();
        if !keys.is_empty() {
            report.push(
                Severity::Info,
                IssueCode::TypeChanged,
                &table,
                None,
                format!(
                    "Chroma no declara las claves de los metadatos ({}): su tipo sale de los valores que se escriben, y un NULL queda como clave ausente del registro.",
                    keys.join(", ")
                ),
            );
        }
    }

    /// Another engine's vector index in Chroma's terms (see the module's
    /// docs). A sparse vector's isn't made: the vector goes to the metadata.
    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        match ctx.column {
            Some(L::Vector { sparse: true, .. }) => return Err(
                "Chroma no tiene vectores dispersos (el vector queda como texto en los metadatos)"
                    .into(),
            ),
            Some(L::Vector { .. }) | None => {}
            Some(_) => return Err("su columna no es un vector en Chroma".into()),
        }
        let bits = matches!(
            ctx.column,
            Some(L::Vector {
                element: E::Bit,
                ..
            })
        );
        let mut notes = Vec::new();
        let distance = v
            .metric
            .as_deref()
            .map(|m| m.trim().to_ascii_lowercase())
            .filter(|m| !m.is_empty());
        let distance = match distance.as_deref() {
            None => {
                notes.push(
                    "el origen no dice su distancia: queda l2, la de Chroma por defecto"
                        .to_string(),
                );
                metric::L2
            }
            Some(metric::COSINE) => metric::COSINE,
            Some(metric::L2) => metric::L2,
            Some(metric::IP) => metric::IP,
            Some(metric::HAMMING) if bits => {
                notes.push("la distancia hamming queda l2: sobre los 0 y 1 de un vector de bits, la distancia al cuadrado que usa Chroma es la cantidad de bits que difieren".to_string());
                metric::L2
            }
            Some(m) => {
                return Err(format!(
                    "Chroma no tiene la distancia «{m}» (tiene cosine, l2 e ip)"
                ))
            }
        };
        let algorithm = v
            .algorithm
            .as_deref()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty());
        let (algorithm, known): (&str, Option<&[&str]>) = match algorithm.as_deref() {
            None => ("hnsw", Some(HNSW_PARAMS)),
            Some("spann") => {
                notes.push(
                    "el índice SPANN queda HNSW, con los parámetros que tienen los dos: el servidor propio de Chroma indexa con HNSW"
                        .to_string(),
                );
                ("hnsw", Some(HNSW_PARAMS))
            }
            Some(a) if a.contains("hnsw") => ("hnsw", Some(HNSW_PARAMS)),
            Some("flat") => {
                notes
                    .push("Chroma no tiene búsqueda exacta: el índice flat queda HNSW".to_string());
                ("hnsw", None)
            }
            Some(a) => {
                notes.push(format!(
                    "el algoritmo «{a}» queda HNSW, sin sus parámetros: el servidor propio de Chroma indexa con HNSW"
                ));
                ("hnsw", None)
            }
        };
        let mut params = BTreeMap::new();
        for (k, x) in &v.params {
            let x = x.trim();
            if x.is_empty() {
                continue;
            }
            if k == param::QUANTIZATION {
                if x != "none" {
                    notes.push(format!(
                        "Chroma no cuantiza los vectores desde su API: la cuantización «{x}» no se aplica"
                    ));
                }
                continue;
            }
            let Some(known) = known else { continue };
            let ours = k == param::M && algorithm == "hnsw" || known.contains(&k.as_str());
            if !ours {
                notes.push(format!(
                    "«{k}» no es un parámetro de un índice {} de Chroma: se deja",
                    algorithm.to_ascii_uppercase()
                ));
                continue;
            }
            if x.parse::<f64>().is_err() {
                notes.push(format!(
                    "«{k}» = «{x}» no es un número: queda el valor por defecto de Chroma"
                ));
                continue;
            }
            params.insert(k.clone(), x.to_string());
        }
        let mut m = VectorIndexMapping::new(
            None,
            VectorIndex {
                algorithm: Some(algorithm.into()),
                metric: Some(distance.into()),
                params,
            },
        );
        m.notes = notes;
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::VectorIndexPair as _;
    use crate::parse::parse;

    #[test]
    fn types_both_ways() {
        let d = Chroma;
        for (native, back) in [
            ("string", "string"),
            ("integer", "integer"),
            ("float", "float"),
            ("boolean", "boolean"),
            ("vector(3)", "vector(3)"),
            ("vector", "vector"),
        ] {
            let l = d.parse_type(&parse(native));
            assert_eq!(d.render_type(&l).native, back, "{native}");
        }
        assert_eq!(d.parse_type(&parse("array")), L::Json { binary: true });
        // Flat metadata: JSON and lists as text, said.
        let r = d.render_type(&L::Json { binary: true });
        assert_eq!(r.native, "string");
        assert_eq!(r.notes[0].severity, Severity::Warning);
        let r = d.render_type(&L::Array {
            of: Box::new(L::int(4)),
        });
        assert_eq!(r.native, "string");
        // float64 vectors lose precision as float32.
        let r = d.render_type(&L::Vector {
            dims: Some(4),
            element: E::F64,
            sparse: false,
        });
        assert_eq!(r.native, "vector(4)");
        assert_eq!(r.notes[0].code, IssueCode::PrecisionLoss);
        // A sparse vector is read, but Chroma's own server has none: it goes
        // to the metadata as its text, said.
        let sparse = d.parse_type(&parse("sparse_vector"));
        assert!(matches!(sparse, L::Vector { sparse: true, .. }));
        let r = d.render_type(&sparse);
        assert_eq!(r.native, "string");
        assert_eq!(r.notes[0].severity, Severity::Warning);
    }

    #[test]
    fn collection_names() {
        assert_eq!(collection_name("docs"), "docs");
        assert_eq!(collection_name("a b"), "a_b");
        assert_eq!(collection_name("_x_"), "coleccion_x");
        assert_eq!(collection_name("ab"), "coleccion_ab");
        assert_eq!(collection_name("a..b"), "a._b");
        assert_eq!(collection_name("ñandú"), "and");
        assert!(collection_name(&"x".repeat(600)).len() <= 512);
    }

    #[test]
    fn vector_indexes_in_chromas_terms() {
        let d = Chroma;
        let v = |a: Option<&str>, m: Option<&str>, p: &[(&str, &str)]| VectorIndex {
            algorithm: a.map(str::to_string),
            metric: m.map(str::to_string),
            params: p
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let dense = L::Vector {
            dims: Some(4),
            element: E::F32,
            sparse: false,
        };
        let (_, i) = d
            .vector_index_pair(
                &v(
                    Some("hnsw"),
                    Some("cosine"),
                    &[("m", "16"), ("ef_search", "40"), ("x", "1")],
                ),
                Some(&dense),
            )
            .unwrap();
        assert_eq!(i.params.len(), 2, "{i:?}");
        let (_, i) = d
            .vector_index_pair(
                &v(
                    Some("spann"),
                    Some("ip"),
                    &[("search_nprobe", "64"), ("m", "8")],
                ),
                Some(&dense),
            )
            .unwrap();
        // SPANN becomes HNSW: what both have stays (`m`), SPANN's own goes.
        assert_eq!(i.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(i.params.get("m").map(String::as_str), Some("8"));
        assert!(!i.params.contains_key("search_nprobe"));
        // A sparse vector's index isn't made.
        let sparse = L::Vector {
            dims: None,
            element: E::F32,
            sparse: true,
        };
        assert!(d
            .vector_index_pair(&v(None, Some("ip"), &[]), Some(&sparse))
            .is_err());
        assert!(d
            .vector_index_pair(&v(None, Some("l1"), &[]), Some(&dense))
            .is_err());
        assert!(d
            .vector_index_pair(
                &v(None, Some("cosine"), &[]),
                Some(&L::Text { unicode: true })
            )
            .is_err());
    }
}
