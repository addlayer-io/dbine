//! Pinecone: an index is the table and a record is a row, as the driver
//! reads one (`database_schema`) and writes one (`table_ddl`):
//!
//! - `id` is the record's id, a text: every record has one, and it's the
//!   only key Pinecone has.
//! - The metadata has no schema. A key's type is the JSON type a sample
//!   shows: `string`, `number` (a 64-bit float), `boolean` or `list` (a list
//!   of texts, the only list Pinecone keeps).
//! - At most one dense vector, `values` (`vector(1536)`), and at most one
//!   sparse vector, `sparse_values` (`sparse_vector`, positions from 0).
//!   The index searches by one metric (`cosine`, `l2`, `ip`: Pinecone's
//!   `cosine`, `euclidean`, `dotproduct`); a sparse vector, alone or next to
//!   the dense one, only by `dotproduct`. Pinecone picks the algorithm.
//! - The metadata fields indexed for filtering are its other indexes, of
//!   one field each. With none declared, Pinecone indexes every field; with
//!   some, only those can be filtered.
//!
//! Decisions from other engines:
//!
//! - **Types** are what the driver's load writes: text, numbers, booleans
//!   and lists of text as they are, dates and times as ISO 8601 text,
//!   decimals as numbers, and JSON, lists of anything else and binaries as
//!   their text.
//! - **The record id**: a key of one column is the id (renamed `id`), as
//!   text. Any other key stays in the metadata, filterable field by field,
//!   and each record gets a new UUID when copied (copying again duplicates
//!   the records). A column named `id`, `values`, `sparse_values` or `score`
//!   that isn't one of those goes to the metadata as `metadata.<name>`, the
//!   name the driver gives such a key.
//! - **Vectors**: the dense vector with a vector index (else the first one)
//!   is `values`, float32 (a loss for float64 and int32); the first sparse
//!   one is `sparse_values`. Another vector, or one without a dimension or
//!   past Pinecone's 20,000, stays in the metadata as its JSON text
//!   (`metadata.<name>`), searched by nothing.
//! - **The vector index** keeps its distance where Pinecone has it; another
//!   one (l1, jaccard) is left out, and Hamming on bits is euclidean (the
//!   same order on 0s and 1s). A dense vector without an index gets
//!   euclidean, which supposes nothing about the vectors' length (the
//!   designer's own default stays cosine, said). With a sparse vector next
//!   to it, the index is by dot product, said.
//! - **More vectors than that** (two dense, or two sparse): a document
//!   index (API 2026-07, which Pinecone Local doesn't have), where each
//!   vector is a field with its own metric (euclidean without an index),
//!   the key is `_id`, and the rest is metadata, every field filterable (the
//!   other indexes go, said). Names starting with `_` or `$` are Pinecone's:
//!   the character goes.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{ColumnDef, IndexDef, KeyDef, TableSchema, VectorElement as E, VectorIndex};
use std::collections::BTreeMap;

/// The record's own columns, besides its metadata.
const ID: &str = "id";
const VALUES: &str = "values";
const SPARSE: &str = "sparse_values";
/// What the driver names a metadata key that's one of the record's own.
const RESERVED: &[&str] = &[ID, VALUES, SPARSE, "score"];

/// Pinecone's largest dense dimension.
const MAX_DIMENSION: u32 = 20_000;

/// An index's name: at most 45 bytes.
const MAX_NAME: usize = 45;

/// Integers a 64-bit float holds exactly: up to 2^53.
const EXACT_DIGITS: u32 = 15;

pub struct Pinecone;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: Pinecone = Pinecone;
    (driver_id == "pinecone").then_some(&D as &dyn Dialect)
}

/// A metadata key's type, as a sample shows it.
fn metadata_type(t: &str) -> L {
    match t {
        "string" => L::Text { unicode: true },
        "number" => L::Float { bytes: 8 },
        // A document index's integer field (an older index's type).
        "integer" => L::Int {
            bytes: 8,
            unsigned: false,
        },
        "boolean" => L::Bool,
        "list" => L::Array {
            of: Box::new(L::Text { unicode: true }),
        },
        "object" => L::Json { binary: true },
        _ => L::Other {
            native: t.to_string(),
        },
    }
}

/// What storing `e` as float32 does to its values (`None`: nothing).
fn as_float32(e: E) -> Option<(Severity, IssueCode, &'static str)> {
    use IssueCode::*;
    use Severity::*;
    Some(match e {
        E::F32 | E::Other => return None,
        E::F64 => (Loss, PrecisionLoss, "Pinecone guarda los vectores en float32: los valores de 64 bits pierden precisión."),
        E::I32 => (Loss, PrecisionLoss, "Vector de enteros de 32 bits como float32: los valores pasados de 16777216 (2^24) se redondean."),
        E::I8 | E::U8 => (Info, TypeChanged, "Vector de enteros de 8 bits como float32: Pinecone guarda solo float32 (los valores no cambian)."),
        E::F16 | E::Bf16 => (Info, TypeChanged, "Vector de media precisión como float32: Pinecone guarda solo float32 (los valores no cambian)."),
        E::Bit => (Warning, TypeApproximated, "Vector de bits como float32, un 0 o un 1 por dimensión: Pinecone no tiene vectores de bits."),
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
    let with_element = |r: Rendered| match as_float32(*element) {
        Some((sev, code, msg)) => r.with(sev, code, msg),
        None => r,
    };
    if *sparse {
        let r = Rendered::exact("sparse_vector");
        let r = match dims {
            Some(n) => r.with(Info, TypeChanged, format!("Pinecone no fija la dimensión de los vectores dispersos: queda sparse_vector, sin la dimensión {n}.")),
            None => r,
        };
        return with_element(r);
    }
    match dims {
        // `finalize` keeps it in the metadata as text, and says so.
        None => Rendered::exact("vector"),
        Some(n) if *n > MAX_DIMENSION => Rendered::exact("vector").with(
            Warning,
            TypeApproximated,
            format!("Pinecone guarda vectores densos de hasta {MAX_DIMENSION} dimensiones, y este tiene {n}."),
        ),
        Some(n) => with_element(Rendered::exact(format!("vector({n})"))),
    }
}

/// What a column of the target is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// A dense vector Pinecone can index: `vector(n)`.
    Dense,
    /// A dense vector it can't: no dimension, or too many.
    Unindexable,
    Sparse,
    Metadata,
}

fn kind_of(c: &ColumnDef) -> Kind {
    let t = c.data_type.trim().to_ascii_lowercase();
    if t == "sparse_vector" {
        return Kind::Sparse;
    }
    if t == "vector" {
        return Kind::Unindexable;
    }
    match t
        .strip_prefix("vector(")
        .and_then(|r| r.strip_suffix(')'))
        .and_then(|n| n.trim().parse::<u32>().ok())
    {
        Some(n) if (1..=MAX_DIMENSION).contains(&n) => Kind::Dense,
        Some(_) => Kind::Unindexable,
        None => Kind::Metadata,
    }
}

/// Renames column `from` to `to`, and the indexes and the key that name it.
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

/// A name Pinecone takes for an index: 1 to 45 lower-case letters, digits
/// or hyphens, starting and ending with a letter or digit.
fn index_name(name: &str) -> String {
    let mut s = String::new();
    for c in name.to_lowercase().chars() {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else {
            '-'
        };
        if !(c == '-' && s.ends_with('-')) {
            s.push(c);
        }
    }
    let mut s = s.trim_matches('-').to_string();
    s.truncate(MAX_NAME);
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() {
        "indice".into()
    } else {
        s
    }
}

/// The vector index on column `col`.
fn vector_index_of<'a>(t: &'a TableSchema, col: &str) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.first().map(String::as_str) == Some(col))
}

/// A metric as the IDE names it, lower case; `None` when not said.
fn metric_name(v: &VectorIndex) -> Option<String> {
    v.metric
        .as_deref()
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
}

/// Why a vector goes to the metadata as text.
enum Moved {
    /// Another dense vector: the record's is this one.
    Dense(String),
    /// Another sparse vector.
    Sparse(String),
    /// No dimension, or too many.
    Unindexable,
}

impl Moved {
    /// Its vector index's warning, a whole sentence.
    fn index(&self, ix: &str) -> String {
        match self {
            Moved::Dense(main) => format!("El índice vectorial «{ix}» no se crea: Pinecone guarda un solo vector denso por registro, «values» (de «{main}»)."),
            Moved::Sparse(main) => format!("El índice vectorial «{ix}» no se crea: Pinecone guarda un solo vector disperso por registro, «sparse_values» (de «{main}»)."),
            Moved::Unindexable => format!("El índice vectorial «{ix}» no se crea: Pinecone indexa solo vectores densos con dimensión, de hasta {MAX_DIMENSION}."),
        }
    }

    /// The column's warning, a whole sentence.
    fn column(&self, c: &str, to: &str) -> String {
        match self {
            Moved::Dense(main) => format!("Pinecone guarda un solo vector denso por registro, «values» (de «{main}»): «{c}» queda en la metadata como texto JSON («{to}»), sin búsqueda vectorial."),
            Moved::Sparse(main) => format!("Pinecone guarda un solo vector disperso por registro, «sparse_values» (de «{main}»): «{c}» queda en la metadata como texto JSON («{to}»), sin búsqueda vectorial."),
            Moved::Unindexable => format!("Pinecone indexa solo vectores densos con dimensión, de hasta {MAX_DIMENSION}: «{c}» queda en la metadata como texto JSON («{to}»), sin búsqueda vectorial."),
        }
    }
}

/// A vector of the record: its source's name, and its name now.
type Named = Option<(String, String)>;

/// The vectors: the dense vector the index searches becomes `values` and
/// the first sparse one `sparse_values`; any other vector goes to the
/// metadata as text.
fn vectors(t: &mut TableSchema, table: &str, report: &mut Report) -> (Named, Named) {
    use IssueCode::*;
    use Severity::*;
    let of = |k: Kind, t: &TableSchema| -> Vec<String> {
        t.columns
            .iter()
            .filter(|c| kind_of(c) == k)
            .map(|c| c.name.clone())
            .collect()
    };
    let dense = of(Kind::Dense, t);
    let main = dense
        .iter()
        .find(|c| vector_index_of(t, c).is_some())
        .or(dense.first())
        .cloned();
    let sparse = of(Kind::Sparse, t);
    let main_sparse = sparse.first().cloned();
    // What can't be the index's vector: its JSON text, in the metadata.
    let mut moved: Vec<(String, Moved)> = Vec::new();
    for c in dense.iter().filter(|c| Some(*c) != main.as_ref()) {
        moved.push((c.clone(), Moved::Dense(main.clone().unwrap_or_default())));
    }
    for c in sparse.iter().filter(|c| Some(*c) != main_sparse.as_ref()) {
        moved.push((
            c.clone(),
            Moved::Sparse(main_sparse.clone().unwrap_or_default()),
        ));
    }
    for c in of(Kind::Unindexable, t) {
        moved.push((c, Moved::Unindexable));
    }
    for (c, why) in moved {
        let to = format!("metadata.{c}");
        // Its vector index, which nothing searches now.
        let mut kept = Vec::new();
        for ix in std::mem::take(&mut t.indexes) {
            if ix.vector.is_some() && ix.columns.first() == Some(&c) {
                report.push(
                    Dropped,
                    IndexDropped,
                    table,
                    Some(&ix.name),
                    why.index(&ix.name),
                );
            } else {
                kept.push(ix);
            }
        }
        t.indexes = kept;
        if let Some(col) = t.columns.iter_mut().find(|x| x.name == c) {
            col.data_type = "string".into();
        }
        rename_column(t, &c, &to);
        report.push(
            Warning,
            TypeApproximated,
            table,
            Some(&c),
            why.column(&c, &to),
        );
    }
    let mut named = |from: Option<String>, sparse: bool, t: &mut TableSchema| {
        let from = from?;
        let to = if sparse { SPARSE } else { VALUES };
        if from != to {
            rename_column(t, &from, to);
            let message = if sparse {
                format!("«{from}» es el vector disperso de cada registro: en Pinecone, «sparse_values».")
            } else {
                format!("«{from}» es el vector denso de cada registro: en Pinecone, «values».")
            };
            report.push(Info, IdentifierRenamed, table, Some(&from), message);
        }
        Some((from, to.to_string()))
    };
    let main = named(main, false, t);
    let main_sparse = named(main_sparse, true, t);
    (main, main_sparse)
}

/// The record id: the key when it's one column (renamed `id`, as text);
/// otherwise a new `id`, every record a new UUID, and the key's fields
/// returned to be filterable.
fn record_id(t: &mut TableSchema, table: &str, report: &mut Report) -> Vec<String> {
    use IssueCode::*;
    use Severity::*;
    let key = t.primary_key.take().map(|k| k.columns).unwrap_or_default();
    let mut to_index = Vec::new();
    match key.as_slice() {
        [c] => {
            if c != ID {
                rename_column(t, c, ID);
                report.push(
                    Info,
                    IdentifierRenamed,
                    table,
                    Some(c),
                    format!("La clave «{c}» es el id de cada registro: pasa a llamarse «id»."),
                );
            }
            if let Some(col) = t.columns.iter_mut().find(|x| x.name == ID) {
                // As text, the id keeps every value: what its type said
                // about numbers or dates doesn't apply.
                report.issues.retain(|i| {
                    !(i.table.eq_ignore_ascii_case(table)
                        && i.object
                            .as_deref()
                            .is_some_and(|o| o.eq_ignore_ascii_case(c))
                        && matches!(
                            i.code,
                            RangeLoss
                                | PrecisionLoss
                                | TypeChanged
                                | TypeApproximated
                                | NullabilityChanged
                        ))
                });
                if col.data_type != "string" {
                    report.push(
                        Info,
                        TypeChanged,
                        table,
                        Some(c),
                        format!("Pinecone guarda el id de cada registro como texto: el valor de «{c}» se copia como texto (el 1 queda «1»)."),
                    );
                    col.data_type = "string".into();
                }
            }
        }
        _ => {
            to_index = key
                .iter()
                .filter(|c| t.columns.iter().any(|x| &x.name == *c))
                .cloned()
                .collect();
            if key.is_empty() {
                report.push(
                    Info,
                    PrimaryKeyAdded,
                    table,
                    None,
                    "Cada registro de Pinecone tiene un id: al copiar, cada fila recibe un UUID nuevo (copiar de nuevo duplica los registros).",
                );
            } else {
                report.push(
                    Warning,
                    PrimaryKeyDropped,
                    table,
                    None,
                    format!(
                        "Pinecone identifica cada registro por un id solo, y la clave ({}) es de varias columnas: queda en la metadata, indexada para filtrar, y al copiar cada registro recibe un UUID nuevo (copiar de nuevo duplica los registros).",
                        key.join(", ")
                    ),
                );
            }
            t.columns.insert(
                0,
                ColumnDef {
                    name: ID.into(),
                    data_type: "string".into(),
                    ..Default::default()
                },
            );
        }
    }
    if let Some(c) = t.columns.iter_mut().find(|c| c.name == ID) {
        c.nullable = false;
    }
    t.primary_key = Some(KeyDef {
        name: None,
        columns: vec![ID.into()],
    });
    to_index
}

/// The indexes Pinecone makes: one vector index, on the dense vector (or on
/// the sparse one when it's alone), and the metadata fields indexed for
/// filtering, one each.
fn indexes(
    t: &mut TableSchema,
    table: &str,
    dense: Option<&str>,
    sparse: Option<&str>,
    report: &mut Report,
) {
    use IssueCode::*;
    use Severity::*;
    super::couchdb::unique_to_plain(t, report, "Pinecone");
    let searched = dense.or(sparse);
    let mut vector: Option<IndexDef> = None;
    let mut fields: Vec<IndexDef> = Vec::new();
    for ix in std::mem::take(&mut t.indexes) {
        let name = ix.name.clone();
        if let Some(v) = &ix.vector {
            let col = ix.columns.first().cloned().unwrap_or_default();
            if ix.columns.len() != 1 {
                report.push(
                    Dropped,
                    IndexDropped,
                    table,
                    Some(&name),
                    format!("El índice vectorial «{name}» no se crea: Pinecone lo crea sobre un vector solo."),
                );
            } else if dense.is_some() && Some(col.as_str()) == sparse {
                // Searched with the dense one, by the index's metric.
                let m = metric_name(v).filter(|m| m != metric::IP);
                match m {
                    None => report.push(Info, IndexDropped, table, Some(&name), format!("El índice «{name}» no hace falta: Pinecone busca el vector disperso junto al denso, con la métrica del índice (dotproduct).")),
                    Some(m) => report.push(Warning, IndexDropped, table, Some(&name), format!("El índice vectorial «{name}» no se crea: Pinecone busca el vector disperso junto al denso, por dotproduct (ip), no por «{m}».")),
                }
            } else if Some(col.as_str()) != searched {
                report.push(Dropped, IndexDropped, table, Some(&name), format!("El índice vectorial «{name}» no se crea: Pinecone lo crea sobre el vector del índice, y «{col}» no lo es en el destino."));
            } else if vector.is_some() {
                report.push(Dropped, IndexDropped, table, Some(&name), format!("El índice vectorial «{name}» no se crea: «{col}» ya tiene el suyo, y Pinecone busca cada índice con una sola métrica."));
            } else {
                vector = Some(IndexDef {
                    unique: false,
                    filter: None,
                    kind: None,
                    ..ix
                });
            }
            continue;
        }
        if ix.columns.len() > 1 {
            report.push(
                Info,
                IndexChanged,
                table,
                Some(&name),
                format!(
                    "Pinecone indexa cada campo de la metadata por separado: el índice «{name}» queda como uno por campo ({}).",
                    ix.columns.join(", ")
                ),
            );
        }
        for col in &ix.columns {
            let why = if col == ID {
                Some((
                    Info,
                    format!("El índice «{name}» no hace falta sobre «{col}»: Pinecone encuentra cada registro por su id."),
                ))
            } else if Some(col.as_str()) == dense || Some(col.as_str()) == sparse {
                Some((
                    Dropped,
                    format!("El índice «{name}» no se crea sobre «{col}»: es un vector, y Pinecone indexa campos de la metadata."),
                ))
            } else if !t.columns.iter().any(|c| &c.name == col) {
                Some((
                    Dropped,
                    format!("El índice «{name}» no se crea sobre «{col}»: Pinecone indexa campos de la metadata, y «{col}» no es uno."),
                ))
            } else if fields.iter().any(|f| f.columns == [col.clone()]) {
                Some((
                    Info,
                    format!("El índice «{name}» no hace falta sobre «{col}»: ese campo ya está indexado."),
                ))
            } else {
                None
            };
            match why {
                Some((sev, message)) => report.push(sev, IndexDropped, table, Some(&name), message),
                None => fields.push(IndexDef {
                    name: col.clone(),
                    columns: vec![col.clone()],
                    ..Default::default()
                }),
            }
        }
    }
    t.indexes = vector.into_iter().chain(fields).collect();
}

impl Dialect for Pinecone {
    fn id(&self) -> &'static str {
        "pinecone"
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
            _ if t.raw.trim().is_empty() => L::Text { unicode: true },
            _ => metadata_type(t.raw.trim()),
        }
    }

    fn render_type(&self, t: &L) -> Rendered {
        use IssueCode::*;
        use Severity::*;
        let text =
            |why: &str| Rendered::exact("string").with(Warning, TypeApproximated, why.to_string());
        match t {
            L::Vector { .. } => render_vector(t),
            L::Bool => Rendered::exact("boolean"),
            L::Int { bytes, unsigned } => match L::signed_bytes_for(*bytes, *unsigned) {
                1..=4 => Rendered::exact("number"),
                _ => Rendered::exact("number").with(Loss, RangeLoss, "Pinecone guarda los números como coma flotante de 64 bits: los enteros son exactos hasta 9007199254740992 (2^53); los más grandes se redondean."),
            },
            L::Decimal { precision: Some(p), .. } if *p <= EXACT_DIGITS =>Rendered::exact("number").with(Info, TypeChanged, "Pinecone no tiene decimales exactos: number (coma flotante de 64 bits), exacto hasta 15 dígitos."),
            L::Decimal { .. } => Rendered::exact("number").with(Loss, PrecisionLoss, "Pinecone no tiene decimales exactos: number (coma flotante de 64 bits) pierde precisión pasados los 15 dígitos."),
            L::Float { .. } => Rendered::exact("number"),
            L::Money => Rendered::exact("number").with(Info, TypeChanged, "Moneda como number (coma flotante de 64 bits)."),
            L::Char { .. } | L::Varchar { .. } | L::Text { .. } => Rendered::exact("string"),
            L::Uuid | L::Inet | L::MacAddr => Rendered::exact("string"),
            L::Binary { .. } | L::Varbinary { .. } | L::Blob => text("La metadata de Pinecone no tiene binarios: el valor va como texto (base64)."),
            L::Bit { .. } => text("Cadena de bits como texto de 0 y 1."),
            L::Date | L::Time { .. } | L::Timestamp { .. } | L::Interval => text("Pinecone no tiene fechas ni horas: el valor queda como texto ISO 8601, y sus filtros de rango ($gt, $lt) comparan números, no textos."),
            L::Year => Rendered::exact("number").with(Info, TypeChanged, "Año como number."),
            L::Json { .. } | L::Map { .. } => text("La metadata de Pinecone no guarda objetos: el JSON queda como texto."),
            L::Xml => Rendered::exact("string").with(Info, TypeApproximated, "XML como texto."),
            L::Enum { values } => Rendered::exact("string").with(Info, TypeApproximated, format!("Enumerado como texto. Valores: {}.", values.join(", "))),
            L::Set { .. } => Rendered::exact("list").with(Info, TypeChanged, "Conjunto como lista de textos: un filtro $in encuentra cualquiera de sus valores."),
            L::Array { of } => match self.render_type(of).native.as_str() {
                "string" if matches!(**of, L::Char { .. } | L::Varchar { .. } | L::Text { .. } | L::Uuid) => Rendered::exact("list"),
                _ => text("Pinecone guarda solo listas de textos: la lista queda como su texto."),
            },
            L::Geometry { .. } => text("Pinecone no tiene datos espaciales: el valor queda como texto (GeoJSON)."),
            L::RowVersion => text("No hay versión de fila automática: el valor se copia como texto y no se actualiza solo."),
            L::Other { native } => Rendered::exact(native.clone()),
        }
    }

    /// Pinecone has no defaults: a record holds what it's given.
    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            // The vector index and the filterable fields (see `finalize`).
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: false,
            comments: false,
            // A metadata key's name; the index's own (45) is fit in
            // `finalize`.
            max_identifier: 255,
            // Index names are lower case; as in the other JSON engines,
            // the upper-case names of Oracle or Db2 are folded.
            case: IdentCase::Lower,
            vector_indexes: true,
            vectors: true,
        }
    }

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        use IssueCode::*;
        use Severity::*;
        let table = t.name.clone();
        t.kind = dbine_driver::kinds::COLLECTION.into();
        t.schema = None;
        let name = index_name(&t.name);
        if name != t.name {
            report.push(
                Info,
                IdentifierRenamed,
                &table,
                Some(&table),
                format!("Nombre de índice válido para Pinecone: «{name}»."),
            );
            t.name = name;
        }
        // More vectors than a vector index holds: a document index.
        let count = |k: Kind| t.columns.iter().filter(|c| kind_of(c) == k).count();
        if count(Kind::Dense) > 1 || count(Kind::Sparse) > 1 {
            return documents(t, &table, report);
        }
        // A metadata column named like one of the record's own: by the
        // name the driver gives it (the key and the vectors keep theirs).
        let key: Vec<String> = t
            .primary_key
            .as_ref()
            .map(|k| k.columns.clone())
            .unwrap_or_default();
        let single_key = (key.len() == 1).then(|| key[0].clone());
        let reserved: Vec<String> = t
            .columns
            .iter()
            .filter(|c| RESERVED.contains(&c.name.as_str()))
            .filter(|c| kind_of(c) == Kind::Metadata && Some(&c.name) != single_key.as_ref())
            .map(|c| c.name.clone())
            .collect();
        for c in reserved {
            let to = format!("metadata.{c}");
            rename_column(t, &c, &to);
            report.push(
                Info,
                IdentifierRenamed,
                &table,
                Some(&c),
                format!("«{c}» es un campo de la metadata: queda con ese nombre, como la columna «{to}»."),
            );
        }
        let (dense, sparse) = vectors(t, &table, report);
        let key_fields = record_id(t, &table, report);
        let now = |v: &Named| v.as_ref().map(|(_, n)| n.clone());
        indexes(
            t,
            &table,
            now(&dense).as_deref(),
            now(&sparse).as_deref(),
            report,
        );
        // The key's fields, when they aren't the id: filterable.
        for col in key_fields {
            if !t
                .indexes
                .iter()
                .any(|i| i.vector.is_none() && i.columns == [col.clone()])
            {
                t.indexes.push(IndexDef {
                    name: col.clone(),
                    columns: vec![col],
                    ..Default::default()
                });
            }
        }
        let has_index = |t: &TableSchema| t.indexes.iter().any(|i| i.vector.is_some());
        match (&dense, &sparse) {
            (None, None) => report.push(
                Dropped,
                TableChanged,
                &table,
                None,
                "Pinecone guarda un vector por registro y esta tabla no tiene ninguno: el índice no se puede crear así. Agregale una columna vector(n), o usá un modelo de Pinecone que convierta texto en vectores (opción embed).",
            ),
            // The dense vector's metric, by dot product next to a sparse one.
            (Some((d, values)), s) => {
                if !has_index(t) {
                    let m = if s.is_some() { metric::IP } else { metric::L2 };
                    let message = if s.is_some() {
                        format!("«{d}» no tiene índice vectorial: con el vector disperso al lado, Pinecone busca por dotproduct (ip).")
                    } else {
                        format!("«{d}» no tiene índice vectorial: Pinecone pide una métrica para el índice; queda euclidean (l2), que no supone vectores de largo 1 (el diseñador de índices propone cosine, la de Pinecone por defecto).")
                    };
                    report.push(Warning, IndexChanged, &table, Some(d), message);
                    t.indexes.insert(0, vector_on(values, m));
                } else if s.is_some() {
                    let ix = t.indexes.iter_mut().find(|i| i.vector.is_some()).unwrap();
                    let v = ix.vector.as_mut().unwrap();
                    if metric_name(v).as_deref() != Some(metric::IP) {
                        let message = match metric_name(v) {
                            Some(m) => format!(
                                "El índice vectorial «{}» queda por dotproduct (ip) en lugar de «{m}»: Pinecone guarda un vector disperso junto al denso solo con dotproduct (con vectores de largo 1, cosine y dotproduct ordenan igual).",
                                ix.name
                            ),
                            None => format!(
                                "El índice vectorial «{}» queda por dotproduct (ip), no por la distancia del origen: Pinecone guarda un vector disperso junto al denso solo con dotproduct (con vectores de largo 1, cosine y dotproduct ordenan igual).",
                                ix.name
                            ),
                        };
                        report.push(Warning, IndexChanged, &table, Some(&ix.name), message);
                        v.metric = Some(metric::IP.into());
                    }
                }
            }
            // A sparse index: only by dot product.
            (None, Some((_, s))) => match t.indexes.iter_mut().find(|i| i.vector.is_some()) {
                None => t.indexes.insert(0, vector_on(s, metric::IP)),
                Some(ix) => {
                    let v = ix.vector.as_mut().unwrap();
                    if let Some(m) = metric_name(v).filter(|m| m != metric::IP) {
                        report.push(
                            Warning,
                            IndexChanged,
                            &table,
                            Some(&ix.name),
                            format!("El índice vectorial «{}» queda por dotproduct (ip) en lugar de «{m}»: Pinecone busca los vectores dispersos solo por dotproduct.", ix.name),
                        );
                    }
                    v.metric = Some(metric::IP.into());
                }
            },
        }
        // The index's vector is in every record: the dense one, or the
        // sparse one when it's alone.
        if let Some((source, now)) = dense.as_ref().or(sparse.as_ref()) {
            required(t, &table, source, now, report);
        }
        // Filtering: with fields declared, Pinecone indexes only those.
        let filterable: Vec<&str> = t
            .indexes
            .iter()
            .filter(|i| i.vector.is_none())
            .filter_map(|i| i.columns.first().map(String::as_str))
            .collect();
        let metadata: Vec<&str> = t
            .columns
            .iter()
            .filter(|c| kind_of(c) == Kind::Metadata && c.name != ID)
            .map(|c| c.name.as_str())
            .collect();
        let unfiltered: Vec<&str> = metadata
            .iter()
            .copied()
            .filter(|c| !filterable.contains(c))
            .collect();
        if !filterable.is_empty() && !unfiltered.is_empty() {
            report.push(
                Info,
                IndexChanged,
                &table,
                None,
                format!(
                    "Pinecone indexa para filtrar solo los campos declarados ({}): con el índice creado así, no se puede filtrar por los demás ({}).",
                    filterable.join(", "),
                    unfiltered.join(", ")
                ),
            );
        }
        if !metadata.is_empty() {
            report.push(
                Info,
                TypeChanged,
                &table,
                None,
                format!(
                    "Pinecone no tiene esquema de metadata: los campos ({}) no guardan su tipo, que solo dice cómo van los valores; al leer el índice, su tipo sale de los valores.",
                    metadata.join(", ")
                ),
            );
        }
    }

    /// Another engine's vector index in Pinecone's terms (see the module's
    /// docs): its metric; Pinecone picks the algorithm and its parameters.
    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        match ctx.column {
            // Searched by dot product: `finalize` says what that changes.
            Some(L::Vector { sparse: true, .. }) => {
                return Ok(VectorIndexMapping::new(
                    None,
                    VectorIndex {
                        algorithm: None,
                        metric: v.metric.clone(),
                        params: BTreeMap::new(),
                    },
                ))
            }
            Some(L::Vector { dims: None, .. }) => {
                return Err("Pinecone necesita la dimensión del vector".into())
            }
            Some(L::Vector { dims: Some(n), .. }) if *n > MAX_DIMENSION => {
                return Err(format!(
                    "Pinecone indexa vectores de hasta {MAX_DIMENSION} dimensiones"
                ))
            }
            Some(L::Vector { .. }) | None => {}
            Some(_) => return Err("su columna no es un vector en Pinecone".into()),
        }
        let bits = matches!(
            ctx.column,
            Some(L::Vector {
                element: E::Bit,
                ..
            })
        );
        let mut notes = Vec::new();
        let distance = match metric_name(v).as_deref() {
            None => {
                notes.push("el origen no dice su distancia (la de su motor por defecto) y Pinecone pide una: queda cosine".to_string());
                metric::COSINE
            }
            Some(metric::COSINE) => metric::COSINE,
            Some(metric::L2) => metric::L2,
            Some(metric::IP) => metric::IP,
            Some(metric::HAMMING) if bits => {
                notes.push("la distancia hamming queda euclidean (l2): sobre los 0 y 1 de un vector de bits ordena igual (es la raíz de la cantidad de bits que difieren)".to_string());
                metric::L2
            }
            Some(m) => {
                return Err(format!(
                    "Pinecone no tiene la distancia «{m}» (tiene cosine, l2 o euclidean, e ip o dotproduct)"
                ))
            }
        };
        let algorithm = v
            .algorithm
            .as_deref()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty());
        let params: Vec<&str> = v
            .params
            .iter()
            .filter(|(_, x)| !x.trim().is_empty())
            .map(|(k, _)| k.as_str())
            .filter(|k| *k != param::QUANTIZATION || !v.params[*k].eq_ignore_ascii_case("none"))
            .collect();
        match algorithm.as_deref() {
            Some("flat") => notes.push("la búsqueda exacta (flat) queda aproximada: Pinecone elige el algoritmo del índice".to_string()),
            Some(a) if !params.is_empty() => notes.push(format!(
                "Pinecone elige el algoritmo del índice y sus parámetros: «{a}» ({}) no se pasa",
                params.join(", ")
            )),
            None if !params.is_empty() => notes.push(format!(
                "Pinecone elige el algoritmo del índice y sus parámetros: {} no se pasan",
                params.join(", ")
            )),
            _ => {}
        }
        let mut m = VectorIndexMapping::new(
            None,
            VectorIndex {
                algorithm: None,
                metric: Some(distance.into()),
                params: BTreeMap::new(),
            },
        );
        m.notes = notes;
        Ok(m)
    }
}

/// Column `now` (`source` in the source) is in every record: NOT NULL, and
/// a source that allows nulls in it is said not to copy those rows.
fn required(t: &mut TableSchema, table: &str, source: &str, now: &str, report: &mut Report) {
    if let Some(c) = t.columns.iter_mut().find(|c| c.name == now) {
        c.nullable = false;
    }
    // The conversion's "no NOT NULL" note: the source didn't allow nulls.
    let note = |i: &crate::issue::Issue| {
        i.code == IssueCode::NullabilityChanged
            && i.table.eq_ignore_ascii_case(table)
            && i.object
                .as_deref()
                .is_some_and(|o| o.eq_ignore_ascii_case(source))
    };
    let not_null = report.issues.iter().any(note);
    report.issues.retain(|i| !note(i));
    if !not_null {
        report.push(
            Severity::Warning,
            IssueCode::NullabilityChanged,
            table,
            Some(source),
            format!("Pinecone pide «{now}» en cada registro de este índice: una fila con «{source}» nulo no se puede copiar."),
        );
    }
}

/// A document index (API 2026-07), for a table with more vectors than a
/// vector index holds: each vector is a field with its own metric, the key
/// is `_id`, the rest is metadata, every field of it filterable.
fn documents(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    t.options.insert("api".into(), "documents".into());
    report.push(
        Info,
        TableChanged,
        table,
        None,
        "Con más de un vector, el destino es un índice de documentos (API 2026-07): cada vector es un campo con nombre y su propia métrica, y lo demás es metadata. Pinecone Local no los tiene, y la conexión tiene que usar la API 2026-04 o posterior.",
    );
    // Names starting with `_` or `$` are Pinecone's.
    let reserved: Vec<String> = t
        .columns
        .iter()
        .filter(|c| c.name.starts_with(['_', '$']))
        .map(|c| c.name.clone())
        .collect();
    for from in reserved {
        let base = from.trim_start_matches(['_', '$']).to_string();
        let mut to = if base.is_empty() {
            "campo".to_string()
        } else {
            base
        };
        while t.columns.iter().any(|c| c.name == to) {
            to.push('_');
        }
        rename_column(t, &from, &to);
        report.push(
            Info,
            IdentifierRenamed,
            table,
            Some(&from),
            format!("Pinecone reserva los nombres que empiezan con _ o $: «{from}» queda «{to}»."),
        );
    }
    // The key: one column is the `_id`, as text.
    let key: Vec<String> = t
        .primary_key
        .as_ref()
        .map(|k| k.columns.clone())
        .unwrap_or_default();
    match key.as_slice() {
        [k] => {
            rename_column(t, k, "_id");
            if let Some(c) = t.columns.iter_mut().find(|c| c.name == "_id") {
                c.data_type = "string".into();
                c.nullable = false;
            }
            report.push(
                Info,
                IdentifierRenamed,
                table,
                Some(k),
                format!("La clave «{k}» es el _id de cada documento, como texto."),
            );
        }
        [] => report.push(
            Warning,
            TableChanged,
            table,
            None,
            "Cada documento de Pinecone tiene un _id: al copiar, cada fila recibe un UUID nuevo (copiar de nuevo duplica los documentos).",
        ),
        many => {
            t.primary_key = None;
            report.push(
                Warning,
                TableChanged,
                table,
                None,
                format!(
                    "Pinecone identifica cada documento por un _id solo, y la clave ({}) es de varias columnas: queda en la metadata, filtrable, y al copiar cada documento recibe un UUID nuevo (copiar de nuevo duplica los documentos).",
                    many.join(", ")
                ),
            );
        }
    }
    // Each vector, its field and its metric.
    let columns: Vec<(String, Kind)> = t
        .columns
        .iter()
        .map(|c| (c.name.clone(), kind_of(c)))
        .collect();
    for (name, kind) in columns {
        match kind {
            Kind::Dense if vector_index_of(t, &name).is_none() => {
                report.push(
                    Warning,
                    IndexChanged,
                    table,
                    Some(&name),
                    format!("«{name}» no tiene índice vectorial: Pinecone pide una métrica para cada campo vectorial; queda euclidean (l2), que no supone vectores de largo 1."),
                );
                t.indexes.push(vector_on(&name, metric::L2));
            }
            Kind::Sparse => match t
                .indexes
                .iter_mut()
                .find(|i| i.vector.is_some() && i.columns.first() == Some(&name))
            {
                None => t.indexes.push(vector_on(&name, metric::IP)),
                Some(ix) => {
                    let v = ix.vector.as_mut().unwrap();
                    if let Some(m) = metric_name(v).filter(|m| m != metric::IP) {
                        report.push(
                            Warning,
                            IndexChanged,
                            table,
                            Some(&ix.name),
                            format!("El índice vectorial «{}» queda por dotproduct (ip) en lugar de «{m}»: Pinecone busca los vectores dispersos solo por dotproduct.", ix.name),
                        );
                    }
                    v.metric = Some(metric::IP.into());
                }
            },
            Kind::Unindexable => {
                if let Some(c) = t.columns.iter_mut().find(|c| c.name == name) {
                    c.data_type = "string".into();
                }
                t.indexes
                    .retain(|i| !(i.vector.is_some() && i.columns.first() == Some(&name)));
                report.push(
                    Warning,
                    TypeChanged,
                    table,
                    Some(&name),
                    format!("Pinecone indexa solo vectores densos con dimensión, de hasta {MAX_DIMENSION}: «{name}» queda en la metadata como texto JSON, sin búsqueda vectorial."),
                );
            }
            _ => {}
        }
    }
    // Every metadata field is filterable: no other index.
    let dropped: Vec<String> = t
        .indexes
        .iter()
        .filter(|i| i.vector.is_none())
        .map(|i| i.name.clone())
        .collect();
    t.indexes.retain(|i| i.vector.is_some());
    for n in dropped {
        report.push(
            Info,
            IndexDropped,
            table,
            Some(&n),
            format!("Un índice de documentos filtra por todos sus campos de metadata: el índice «{n}» no hace falta."),
        );
    }
}

fn vector_on(col: &str, m: &str) -> IndexDef {
    IndexDef {
        name: col.to_string(),
        columns: vec![col.to_string()],
        vector: Some(VectorIndex {
            algorithm: None,
            metric: Some(m.into()),
            params: BTreeMap::new(),
        }),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::VectorIndexPair as _;
    use crate::parse::parse;

    fn v(dims: Option<u32>, element: E) -> L {
        L::Vector {
            dims,
            element,
            sparse: false,
        }
    }

    fn ix(algorithm: Option<&str>, metric: Option<&str>, params: &[(&str, &str)]) -> VectorIndex {
        VectorIndex {
            algorithm: algorithm.map(str::to_string),
            metric: metric.map(str::to_string),
            params: params
                .iter()
                .map(|(k, x)| (k.to_string(), x.to_string()))
                .collect(),
        }
    }

    #[test]
    fn parses_the_driver_s_types() {
        let p = |s: &str| Pinecone.parse_type(&parse(s));
        assert_eq!(p("string"), L::Text { unicode: true });
        assert_eq!(p("number"), L::Float { bytes: 8 });
        assert_eq!(p("boolean"), L::Bool);
        assert_eq!(
            p("list"),
            L::Array {
                of: Box::new(L::Text { unicode: true })
            }
        );
        assert_eq!(p("object"), L::Json { binary: true });
        assert_eq!(p("vector(1536)"), v(Some(1536), E::F32));
        assert_eq!(p("vector"), v(None, E::F32));
        assert_eq!(
            p("sparse_vector"),
            L::Vector {
                dims: None,
                element: E::F32,
                sparse: true
            }
        );
        assert_eq!(
            p("gizmo"),
            L::Other {
                native: "gizmo".into()
            }
        );
        // What the driver's own spellings parse to renders back the same.
        for s in [
            "string",
            "number",
            "boolean",
            "list",
            "vector(8)",
            "sparse_vector",
        ] {
            assert_eq!(Pinecone.render_type(&p(s)).native, s, "{s}");
            assert!(Pinecone.render_type(&p(s)).notes.is_empty(), "{s}");
        }
    }

    #[test]
    fn renders_every_variant() {
        let r = |t: L| Pinecone.render_type(&t);
        assert_eq!(r(L::Bool).native, "boolean");
        assert_eq!(r(L::int(4)).native, "number");
        assert!(r(L::int(4)).notes.is_empty());
        let big = r(L::int(8));
        assert_eq!(
            (big.native.as_str(), big.notes[0].severity),
            ("number", Severity::Loss)
        );
        let d = r(L::Decimal {
            precision: Some(10),
            scale: Some(2),
        });
        assert_eq!(
            (d.native.as_str(), d.notes[0].severity),
            ("number", Severity::Info)
        );
        let d = r(L::Decimal {
            precision: Some(30),
            scale: Some(2),
        });
        assert_eq!(d.notes[0].severity, Severity::Loss);
        assert_eq!(r(L::Float { bytes: 4 }).native, "number");
        assert_eq!(r(L::Money).native, "number");
        assert_eq!(r(L::Uuid).native, "string");
        for t in [
            L::Date,
            L::Interval,
            L::Blob,
            L::Json { binary: true },
            L::Geometry {
                kind: None,
                srid: None,
                geography: false,
            },
        ] {
            let x = r(t.clone());
            assert_eq!(x.native, "string", "{t:?}");
            assert_eq!(x.notes[0].code, IssueCode::TypeApproximated, "{t:?}");
        }
        assert_eq!(r(L::Set { values: vec![] }).native, "list");
        assert_eq!(
            r(L::Array {
                of: Box::new(L::Varchar {
                    len: Some(3),
                    unicode: true
                })
            })
            .native,
            "list"
        );
        assert_eq!(
            r(L::Array {
                of: Box::new(L::int(4))
            })
            .native,
            "string"
        );
        assert_eq!(r(L::Other { native: "x".into() }).native, "x");
        assert_eq!(
            Pinecone.render_default(&DefaultValue::Number("1".into()), &L::int(4)),
            None
        );
    }

    #[test]
    fn vectors_are_float32_with_a_dimension() {
        let r = |t: L| Pinecone.render_type(&t);
        assert_eq!(r(v(Some(4), E::F16)).native, "vector(4)");
        assert_eq!(r(v(Some(4), E::F16)).notes[0].severity, Severity::Info);
        assert_eq!(r(v(Some(4), E::F64)).notes[0].severity, Severity::Loss);
        assert_eq!(r(v(Some(4), E::Bit)).notes[0].severity, Severity::Warning);
        // No dimension, or too many: `finalize` keeps it as metadata.
        assert_eq!(r(v(None, E::F32)).native, "vector");
        assert_eq!(r(v(Some(30_000), E::F32)).native, "vector");
        let sp = |dims| L::Vector {
            dims,
            element: E::F32,
            sparse: true,
        };
        assert_eq!(r(sp(None)).native, "sparse_vector");
        assert!(r(sp(None)).notes.is_empty());
        assert_eq!(r(sp(Some(5))).notes[0].severity, Severity::Info);
    }

    #[test]
    fn vector_indexes_in_pinecone_terms() {
        let map = |i: VectorIndex| Pinecone.vector_index_pair(&i, None).unwrap().1;
        for m in ["cosine", "l2", "ip"] {
            assert_eq!(
                map(ix(Some("hnsw"), Some(m), &[])),
                ix(None, Some(m), &[]),
                "{m}"
            );
        }
        let ctx = VectorIndexCtx::default();
        let hnsw = Pinecone
            .vector_index(&ix(Some("hnsw"), Some("cosine"), &[("m", "16")]), &ctx)
            .unwrap();
        assert!(hnsw.notes[0].contains("«hnsw» (m)"), "{:?}", hnsw.notes);
        assert!(Pinecone
            .vector_index(&ix(Some("hnsw"), Some("l2"), &[]), &ctx)
            .unwrap()
            .notes
            .is_empty());
        let none = Pinecone.vector_index(&ix(None, None, &[]), &ctx).unwrap();
        assert_eq!(none.index.metric.as_deref(), Some("cosine"));
        assert_eq!(none.notes.len(), 1);
        for m in ["l1", "jaccard", "hamming"] {
            assert!(Pinecone
                .vector_index_pair(&ix(Some("hnsw"), Some(m), &[]), None)
                .unwrap_err()
                .contains(m));
        }
        // Bits by Hamming: euclidean, the same order.
        let bits = v(Some(16), E::Bit);
        let ctx = VectorIndexCtx {
            column: Some(&bits),
            target_driver: Some("pinecone"),
        };
        let b = Pinecone
            .vector_index(&ix(Some("hnsw"), Some("hamming"), &[]), &ctx)
            .unwrap();
        assert_eq!(b.index.metric.as_deref(), Some("l2"));
        assert!(Pinecone
            .vector_index_pair(&ix(None, Some("l2"), &[]), Some(&v(None, E::F32)))
            .unwrap_err()
            .contains("dimensión"));
    }

    #[test]
    fn index_names_pinecone_takes() {
        assert_eq!(index_name("Docs_2026"), "docs-2026");
        assert_eq!(index_name("--a  b__"), "a-b");
        assert_eq!(index_name("ñandú"), "and");
        assert_eq!(index_name("___"), "indice");
        let long = index_name(&"x".repeat(60));
        assert_eq!(long.len(), 45);
    }
}
