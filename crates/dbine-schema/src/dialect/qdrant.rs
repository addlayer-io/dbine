//! Qdrant: a collection is the table and a point is a row, as the driver
//! reads one (`database_schema`) and writes one (`table_ddl`):
//!
//! - `id` is the point id, an unsigned integer or a UUID (`integer`,
//!   `uuid`). Every point has one, and it's the only key Qdrant has.
//! - The payload has no schema. A field's type is its payload index's
//!   (`keyword`, `integer`, `float`, `bool`, `geo`, `datetime`, `text`,
//!   `uuid`) or, without one, the JSON type a sample shows (`string`,
//!   `integer`, `float`, `boolean`, `array`, `object`).
//! - One column per vector: `vector(768)`, `vector(768, float16)`,
//!   `vector(768, uint8)`, `multivector(128)` (several vectors per point)
//!   and `sparse_vector`, each dense one with its vector index (HNSW, or
//!   `flat`: no graph).
//!
//! Decisions from other engines:
//!
//! - **Types** are the payload index a field would take: strings are
//!   `keyword` (exact match, what the source's ordinary indexes serve),
//!   whole decimals `integer`, other numbers `float`, dates and timestamps
//!   `datetime` (microseconds, UTC), points `geo`, a list its elements'
//!   type. What has no payload index type (JSON, other spatial data, lists
//!   of those) is `object` or `array`, and an index on it is left out. A
//!   field without an index keeps no type at all: a note per table lists
//!   them.
//! - **The point id**: a key of one integer or UUID column is the id (and is
//!   renamed `id`). Any other key stays in the payload, indexed field by
//!   field, and each point gets a new UUID when copied (copying again
//!   duplicates the points). A column named `id` that isn't the id goes to
//!   the payload as `payload.id`, the name the driver gives a payload key
//!   `id`; the copy pairs columns by their target names, so it follows.
//! - **Vectors** keep their size; float16 and uint8 keep their element and
//!   the rest are float32 (a loss for float64 and int32). Bits become 0 and
//!   1, searched by Manhattan where the source used Hamming (the same
//!   distance on them). Sparse vectors are Qdrant's own, searched by inner
//!   product with their inverted index: their vector indexes aren't needed,
//!   said. A vector without a dimension is a payload list. A multivector is
//!   JSON (a list of lists) anywhere else, and its index is left out.
//! - **Vector indexes**: HNSW with `m` and `ef_construction` (another
//!   algorithm becomes HNSW, said; `flat` stays exact), the distances
//!   `cosine`, `l2`, `ip` and `l1` (Qdrant's `Cosine`, `Euclid`, `Dot`,
//!   `Manhattan`) and the quantizations `int8`, `binary` and `pq`. Qdrant
//!   stores a Cosine vector normalized, said: the search is the same, the
//!   values of one that wasn't of length 1 aren't. One index per vector: a
//!   vector without one gets Euclid, since Qdrant needs a distance, and
//!   Euclid stores the values as they come; said.
//! - **Payload indexes** are of one field: an index of several columns
//!   becomes one per field, a unique one plain.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{ColumnDef, IndexDef, KeyDef, TableSchema, VectorElement as E, VectorIndex};
use std::collections::BTreeMap;

/// Qdrant's payload index types: all the types a payload field can have.
const PAYLOAD_TYPES: &[&str] = &[
    "keyword", "integer", "float", "bool", "geo", "datetime", "text", "uuid",
];

/// The column a payload key named `id` is shown as (`id` is the point's).
const PAYLOAD_ID: &str = "payload.id";

pub struct Qdrant;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: Qdrant = Qdrant;
    (driver_id == "qdrant").then_some(&D as &dyn Dialect)
}

/// A payload field's type: its index's, or the JSON type a sample shows.
fn payload_type(t: &str) -> L {
    match t {
        "keyword" | "text" | "string" => L::Text { unicode: true },
        "integer" => L::int(8),
        "float" => L::Float { bytes: 8 },
        "bool" | "boolean" => L::Bool,
        // Qdrant keeps a datetime as microseconds since the epoch, in UTC.
        "datetime" => L::Timestamp {
            precision: Some(6),
            tz: true,
        },
        "uuid" => L::Uuid,
        "geo" => L::Geometry {
            kind: Some("point".into()),
            srid: Some(4326),
            geography: true,
        },
        "array" | "object" => L::Json { binary: true },
        _ => L::Other {
            native: t.to_string(),
        },
    }
}

/// A dense vector's element as the driver names it (float32 when none).
fn element(arg: Option<&String>) -> E {
    match arg.map(|a| a.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "float32") => E::F32,
        Some("float16") => E::F16,
        Some("uint8") => E::U8,
        Some(_) => E::Other,
    }
}

/// What storing `e` as float32 does to its values (`None`: nothing).
fn as_float32(e: E) -> Option<(Severity, IssueCode, &'static str)> {
    use IssueCode::*;
    use Severity::*;
    Some(match e {
        E::F32 | E::Other => return None,
        E::F64 => (Loss, PrecisionLoss, "Qdrant guarda los vectores en float32: los valores de 64 bits pierden precisión."),
        E::I32 => (Loss, PrecisionLoss, "Vector de enteros de 32 bits como float32: los valores pasados de 16777216 (2^24) se redondean."),
        E::I8 => (Info, TypeChanged, "Vector de enteros de 8 bits con signo como float32: Qdrant solo tiene uint8 (los valores no cambian)."),
        E::Bf16 => (Info, TypeChanged, "Vector bfloat16 como float32: Qdrant no tiene bfloat16 (los valores no cambian)."),
        E::F16 | E::U8 => (Info, TypeChanged, "Vector disperso con valores float32 (los valores no cambian)."),
        E::Bit => (Warning, TypeApproximated, "Vector de bits como float32, un 0 o un 1 por dimensión: Qdrant no tiene vectores de bits."),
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
        return Rendered::exact("float");
    };
    let with_element = |r: Rendered| match as_float32(*element) {
        Some((sev, code, msg)) => r.with(sev, code, msg),
        None => r,
    };
    if *sparse {
        let r = Rendered::exact("sparse_vector");
        let r = match dims {
            Some(n) => r.with(Info, TypeChanged, format!("Qdrant no fija la dimensión de los vectores dispersos: queda sparse_vector, sin la dimensión {n}.")),
            None => r,
        };
        return with_element(r);
    }
    let Some(n) = dims else {
        return Rendered::exact("float").with(
            Warning,
            TypeApproximated,
            format!(
                "{}: Qdrant necesita la dimensión del vector; queda una lista de números en el payload, sin índice vectorial.",
                t.describe()
            ),
        );
    };
    match element {
        E::F16 => Rendered::exact(format!("vector({n}, float16)")),
        E::U8 => Rendered::exact(format!("vector({n}, uint8)")),
        _ => with_element(Rendered::exact(format!("vector({n})"))),
    }
}

/// The payload index type a column of type `ty` takes, if any.
fn payload_index_type(ty: &str) -> Option<&'static str> {
    let t = ty.trim().to_ascii_lowercase();
    PAYLOAD_TYPES
        .iter()
        .copied()
        .find(|p| *p == t)
        .or(match t.as_str() {
            "string" => Some("keyword"),
            "boolean" => Some("bool"),
            _ => None,
        })
}

/// What a column of the target is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Field {
    /// `id`, the point id.
    PointId,
    /// A dense vector or a multivector, with its size.
    Dense,
    Sparse,
    /// A payload field, with the index type its type takes.
    Payload(Option<&'static str>),
    /// Not a column of the table.
    Missing,
}

fn field(t: &TableSchema, col: &str) -> Field {
    if col == "id" {
        return Field::PointId;
    }
    let Some(c) = t.columns.iter().find(|c| c.name == col) else {
        return Field::Missing;
    };
    let ty = c.data_type.trim().to_ascii_lowercase();
    if ty == "sparse_vector" {
        Field::Sparse
    } else if ty.starts_with("vector(") || ty.starts_with("multivector(") {
        Field::Dense
    } else {
        Field::Payload(payload_index_type(&ty))
    }
}

/// Renames column `from` to `to`, and the indexes that name it.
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
}

/// A name Qdrant takes for a collection: no slashes or control characters.
fn collection_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    if s.trim().is_empty() {
        "coleccion".into()
    } else {
        s
    }
}

/// The point id: the key when it's one integer or UUID column (renamed
/// `id`); otherwise a new `uuid` column `id`, every point a new UUID, and
/// the key's fields returned to be indexed in the payload. A column named
/// `id` that isn't the point id moves to `payload.id`.
fn point_id(t: &mut TableSchema, table: &str, report: &mut Report) -> Vec<String> {
    use IssueCode::*;
    use Severity::*;
    let key = t.primary_key.take().map(|k| k.columns).unwrap_or_default();
    let id = match key.as_slice() {
        [c] => t
            .columns
            .iter()
            .find(|x| &x.name == c && matches!(x.data_type.trim(), "integer" | "uuid"))
            .map(|x| x.name.clone()),
        _ => None,
    };
    if id.as_deref() != Some("id") && t.columns.iter().any(|c| c.name == "id") {
        rename_column(t, "id", PAYLOAD_ID);
        report.push(
            Info,
            IdentifierRenamed,
            table,
            Some("id"),
            format!("«id» no es el id de los puntos: queda en el payload con ese nombre, como la columna «{PAYLOAD_ID}»."),
        );
    }
    let mut to_index = Vec::new();
    match id {
        Some(c) if c != "id" => {
            rename_column(t, &c, "id");
            report.push(
                Info,
                IdentifierRenamed,
                table,
                Some(&c),
                format!("La clave «{c}» es el id de cada punto: pasa a llamarse «id»."),
            );
        }
        Some(_) => {}
        None => {
            to_index = key
                .iter()
                .map(|c| {
                    if c == "id" {
                        PAYLOAD_ID.to_string()
                    } else {
                        c.clone()
                    }
                })
                .filter(|c| matches!(field(t, c), Field::Payload(Some(_))))
                .collect();
            if key.is_empty() {
                report.push(
                    Info,
                    PrimaryKeyAdded,
                    table,
                    None,
                    "Cada punto de Qdrant tiene un id: al copiar, cada fila recibe un UUID nuevo (copiar de nuevo duplica los puntos).",
                );
            } else {
                report.push(
                    Warning,
                    PrimaryKeyDropped,
                    table,
                    None,
                    format!(
                        "Qdrant identifica cada punto por un id entero sin signo o UUID, y la clave ({}) no lo es: queda en el payload{}, y al copiar cada punto recibe un UUID nuevo (copiar de nuevo duplica los puntos).",
                        key.join(", "),
                        if to_index.is_empty() { "" } else { ", con un índice por campo" }
                    ),
                );
            }
            t.columns.insert(
                0,
                ColumnDef {
                    name: "id".into(),
                    data_type: "uuid".into(),
                    ..Default::default()
                },
            );
        }
    }
    // Every point has its id.
    if let Some(c) = t.columns.iter_mut().find(|c| c.name == "id") {
        c.nullable = false;
    }
    t.primary_key = Some(KeyDef {
        name: None,
        columns: vec!["id".into()],
    });
    to_index
}

/// The indexes Qdrant makes: one vector index per dense vector, and
/// payload indexes of one typed field each.
fn indexes(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    super::couchdb::unique_to_plain(t, report, "Qdrant");
    let mut kept: Vec<IndexDef> = Vec::new();
    for ix in std::mem::take(&mut t.indexes) {
        let name = ix.name.clone();
        if let Some(v) = &ix.vector {
            let col = ix.columns.first().cloned().unwrap_or_default();
            let not_made = |why: String| format!("El índice vectorial «{name}» no se crea: {why}.");
            let left_out = match field(t, &col) {
                _ if ix.columns.len() != 1 => Some((
                    Dropped,
                    not_made("Qdrant lo crea sobre un vector solo".into()),
                )),
                // Qdrant searches a sparse vector by inner product, with
                // an inverted index of its own.
                Field::Sparse => Some(
                    match v
                        .metric
                        .as_deref()
                        .map(|m| m.trim().to_ascii_lowercase())
                        .filter(|m| !m.is_empty() && m != metric::IP)
                    {
                        None => (Info, format!("El índice «{name}» no hace falta: Qdrant busca cada vector disperso con su propio índice invertido, por producto interno.")),
                        Some(m) => (Warning, not_made(format!("Qdrant busca cada vector disperso con su propio índice invertido, por producto interno, no por «{m}»"))),
                    },
                ),
                Field::Dense
                    if kept
                        .iter()
                        .any(|k| k.vector.is_some() && k.columns == ix.columns) =>
                {
                    Some((
                        Dropped,
                        not_made(format!("«{col}» ya tiene su índice vectorial: Qdrant busca cada vector con una sola distancia")),
                    ))
                }
                Field::Dense => None,
                _ => Some((
                    Dropped,
                    not_made(format!(
                        "Qdrant lo crea sobre un vector, y «{col}» no lo es en el destino"
                    )),
                )),
            };
            match left_out {
                None => kept.push(IndexDef {
                    unique: false,
                    filter: None,
                    ..ix
                }),
                Some((sev, msg)) => report.push(sev, IndexDropped, table, Some(&name), msg),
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
                    "Qdrant indexa cada campo del payload por separado: el índice «{name}» queda como uno por campo ({}).",
                    ix.columns.join(", ")
                ),
            );
        }
        // The index's own type when it's Qdrant's (from Qdrant itself).
        let own = ix
            .kind
            .as_deref()
            .map(|k| k.trim().to_ascii_lowercase())
            .and_then(|k| PAYLOAD_TYPES.iter().copied().find(|p| *p == k));
        for col in &ix.columns {
            let indexed = kept
                .iter()
                .any(|k| k.vector.is_none() && k.columns == [col.clone()]);
            let ty = match field(t, col) {
                Field::PointId => Err((
                    Info,
                    "no hace falta: «id» es el id de cada punto, que Qdrant ya indexa".to_string(),
                )),
                Field::Dense | Field::Sparse => Err((
                    Dropped,
                    format!("«{col}» es un vector: Qdrant indexa campos del payload"),
                )),
                Field::Missing => Err((
                    Dropped,
                    format!("Qdrant indexa campos del payload, y «{col}» no es uno"),
                )),
                Field::Payload(_) if indexed => Err((
                    Info,
                    format!("no hace falta: «{col}» ya tiene su índice"),
                )),
                Field::Payload(ty) => own.or(ty).ok_or_else(|| {
                    let native = t
                        .columns
                        .iter()
                        .find(|c| &c.name == col)
                        .map(|c| c.data_type.as_str())
                        .unwrap_or_default();
                    (
                        Dropped,
                        format!("Qdrant no tiene índices de payload para «{col}» ({native}): solo de un campo keyword, integer, float, bool, geo, datetime, text o uuid"),
                    )
                }),
            };
            match ty {
                Ok(ty) => kept.push(IndexDef {
                    name: if ix.columns.len() > 1 {
                        format!("{name}_{col}")
                    } else {
                        name.clone()
                    },
                    columns: vec![col.clone()],
                    unique: false,
                    kind: Some(ty.to_string()),
                    filter: None,
                    include: Vec::new(),
                    options: ix.options.clone(),
                    vector: None,
                }),
                Err((sev, why)) => report.push(
                    sev,
                    IndexDropped,
                    table,
                    Some(&name),
                    format!("El índice «{name}» no se crea sobre «{col}»: {why}."),
                ),
            }
        }
    }
    t.indexes = kept;
}

impl Dialect for Qdrant {
    fn id(&self) -> &'static str {
        "qdrant"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        match t.name.as_str() {
            "vector" => L::Vector {
                dims: t.arg_u32(0),
                element: element(t.args.get(1)),
                sparse: false,
            },
            "sparse_vector" => L::Vector {
                dims: None,
                element: E::F32,
                sparse: true,
            },
            // Several vectors per point: no other engine has them, and as
            // JSON they're what they are, a list of lists.
            "multivector" => L::Json { binary: true },
            _ if t.raw.trim().is_empty() => L::Json { binary: true },
            _ => match super::mongodb::parse_list(&t.raw, payload_type) {
                L::Other { .. } => L::Other {
                    native: t.raw.clone(),
                },
                l => l,
            },
        }
    }

    fn render_type(&self, t: &L) -> Rendered {
        use IssueCode::*;
        use Severity::*;
        match t {
            L::Vector { .. } => render_vector(t),
            L::Bool => Rendered::exact("bool"),
            L::Int { bytes, unsigned } => match L::signed_bytes_for(*bytes, *unsigned) {
                1..=8 => Rendered::exact("integer"),
                _ if *unsigned && *bytes == 8 => Rendered::exact("integer").with(Warning, RangeLoss, "Entero sin signo de 8 bytes: los índices integer de Qdrant son de 64 bits con signo y no toman los valores pasados de 9223372036854775807 (como id de punto, sí)."),
                _ => Rendered::exact("float").with(Loss, RangeLoss, "Entero de más de 8 bytes como float: pierde precisión pasados los 15 dígitos."),
            },
            L::Decimal { precision: Some(p), scale: Some(0) } if *p <= 18 => Rendered::exact("integer"),
            L::Decimal { precision: Some(p), .. } if *p <= 15 => Rendered::exact("float").with(Info, TypeChanged, "Qdrant no tiene decimales exactos: float (coma flotante de 64 bits), exacto hasta 15 dígitos."),
            L::Decimal { .. } => Rendered::exact("float").with(Loss, PrecisionLoss, "Qdrant no tiene decimales exactos: float (coma flotante de 64 bits) pierde precisión pasados los 15 dígitos."),
            L::Float { .. } => Rendered::exact("float"),
            L::Money => Rendered::exact("float").with(Info, TypeChanged, "Moneda como float (coma flotante)."),
            // Exact match: what an ordinary index of the source serves.
            L::Char { .. } | L::Varchar { .. } | L::Text { .. } => Rendered::exact("keyword"),
            L::Binary { .. } | L::Varbinary { .. } | L::Blob => Rendered::exact("keyword").with(Warning, TypeApproximated, "El payload es JSON y no tiene binarios: el valor va como texto (hexadecimal o base64)."),
            L::Bit { .. } => Rendered::exact("keyword").with(Warning, TypeApproximated, "Cadena de bits como texto de 0 y 1."),
            L::Date => Rendered::exact("datetime").with(Info, TypeChanged, "Fecha como datetime, a las 00:00 UTC."),
            L::Time { .. } => Rendered::exact("keyword").with(Warning, TypeApproximated, "Qdrant no tiene hora del día: queda como texto."),
            L::Timestamp { precision, tz } => {
                let r = Rendered::exact("datetime");
                let r = match precision {
                    Some(p) if *p > 6 => r.with(Loss, PrecisionLoss, format!("datetime guarda microsegundos: se pierden {} decimales de segundo.", p - 6)),
                    _ => r,
                };
                if *tz {
                    r
                } else {
                    r.with(Warning, TimeZoneLoss, "datetime es un instante: la fecha y hora sin zona se toma como UTC.")
                }
            }
            L::Interval => Rendered::exact("keyword").with(Warning, TypeApproximated, "Qdrant no tiene intervalos: queda como texto."),
            L::Year => Rendered::exact("integer").with(Info, TypeChanged, "Año como integer."),
            L::Uuid => Rendered::exact("uuid"),
            // The payload is JSON: an object stays one.
            L::Json { .. } | L::Map { .. } => Rendered::exact("object"),
            L::Xml => Rendered::exact("keyword").with(Info, TypeApproximated, "XML como texto."),
            L::Enum { values } => Rendered::exact("keyword").with(Info, TypeApproximated, format!("Enumerado como keyword. Valores: {}.", values.join(", "))),
            L::Set { .. } => Rendered::exact("keyword").with(Info, TypeChanged, "Conjunto como lista de keyword: un índice encuentra cualquiera de sus valores."),
            L::Array { of } => {
                let inner = self.render_type(of);
                if PAYLOAD_TYPES.contains(&inner.native.as_str()) {
                    inner.with(Info, TypeChanged, "Arreglo: queda el tipo de sus elementos (un campo del payload admite una lista, y su índice encuentra cualquiera de sus valores).")
                } else {
                    Rendered::exact("array")
                }
            }
            L::Geometry { kind: Some(k), .. } if k == "point" => Rendered::exact("geo").with(Warning, TypeApproximated, "Punto como geo: los valores van como {\"lon\": …, \"lat\": …}."),
            L::Geometry { .. } => Rendered::exact("object").with(Warning, TypeApproximated, "Qdrant solo indexa puntos (geo): el dato espacial queda como objeto (GeoJSON), sin índice."),
            L::Inet | L::MacAddr => Rendered::exact("keyword"),
            L::RowVersion => Rendered::exact("keyword").with(Warning, TypeApproximated, "No hay versión de fila automática: el valor se copia como texto y no se actualiza solo."),
            L::Other { native } => Rendered::exact(native.clone()),
        }
    }

    /// Qdrant has no defaults: a point holds what it's given.
    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            // Vector indexes and payload indexes (see `finalize`).
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: false,
            comments: false,
            // A collection's name, in bytes.
            max_identifier: 255,
            // Qdrant keeps names as written. As in the other JSON engines,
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
                format!("Nombre de colección válido para Qdrant: «{name}»."),
            );
            t.name = name;
        }
        let key_fields = point_id(t, &table, report);
        indexes(t, &table, report);
        // The key's fields, when they aren't the point id: findable by
        // their old key.
        for col in key_fields {
            if t.indexes
                .iter()
                .any(|i| i.vector.is_none() && i.columns == [col.clone()])
            {
                continue;
            }
            if let Field::Payload(Some(ty)) = field(t, &col) {
                t.indexes.push(IndexDef {
                    name: col.clone(),
                    columns: vec![col],
                    kind: Some(ty.into()),
                    ..Default::default()
                });
            }
        }
        // Qdrant needs a distance for every dense vector: Euclid, which
        // stores the values as they come (Cosine would store them
        // normalized, and a vector with no index was searched by nothing).
        let bare: Vec<String> = t
            .columns
            .iter()
            .filter(|c| field(t, &c.name) == Field::Dense)
            .filter(|c| {
                !t.indexes
                    .iter()
                    .any(|i| i.vector.is_some() && i.columns == [c.name.clone()])
            })
            .map(|c| c.name.clone())
            .collect();
        for col in bare {
            report.push(
                Severity::Warning,
                IssueCode::IndexChanged,
                &table,
                Some(&col),
                format!("«{col}» no tiene índice vectorial: Qdrant pide una distancia para cada vector, queda Euclid (l2) con el HNSW por defecto, que guarda los valores como llegan (con Cosine, Qdrant los guardaría normalizados)."),
            );
            t.indexes.push(IndexDef {
                name: col.clone(),
                columns: vec![col],
                vector: Some(VectorIndex {
                    algorithm: Some("hnsw".into()),
                    metric: Some(metric::L2.into()),
                    params: BTreeMap::new(),
                }),
                ..Default::default()
            });
        }
        // What keeps no type: the payload fields without an index.
        let untyped: Vec<&str> = t
            .columns
            .iter()
            .filter(|c| matches!(field(t, &c.name), Field::Payload(_)))
            .filter(|c| {
                !t.indexes
                    .iter()
                    .any(|i| i.vector.is_none() && i.columns == [c.name.clone()])
            })
            .map(|c| c.name.as_str())
            .collect();
        if !untyped.is_empty() {
            report.push(
                Severity::Info,
                IssueCode::TypeChanged,
                &table,
                None,
                format!(
                    "Qdrant no tiene esquema de payload: los campos sin índice ({}) no guardan su tipo, que solo dice cómo van los valores; al leer la colección, su tipo sale de los valores. Los que tienen índice lo guardan en él.",
                    untyped.join(", ")
                ),
            );
        }
    }

    /// Another engine's vector index in Qdrant's terms (see the module's
    /// docs). With the column's type: a sparse vector's index is kept for
    /// `finalize`, which says Qdrant searches it on its own; a column that
    /// isn't a vector with a size here has none; Hamming is only for bits.
    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        match ctx.column {
            Some(L::Vector { sparse: true, .. }) => {
                return Ok(VectorIndexMapping::new(None, v.clone()))
            }
            Some(L::Vector { dims: None, .. }) => {
                return Err("Qdrant necesita la dimensión del vector".into())
            }
            Some(L::Vector { .. }) | None => {}
            Some(_) => return Err("su columna no es un vector en Qdrant".into()),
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
                notes.push("el origen no dice su distancia (la de su motor por defecto) y Qdrant pide una: queda cosine".to_string());
                metric::COSINE
            }
            Some(metric::COSINE) => metric::COSINE,
            Some(metric::L2) => metric::L2,
            Some(metric::IP) => metric::IP,
            Some(metric::L1) => metric::L1,
            Some(metric::HAMMING) if bits => {
                notes.push("la distancia hamming queda l1 (Manhattan): sobre los 0 y 1 de un vector de bits es la misma, la cantidad de bits que difieren".to_string());
                metric::L1
            }
            Some(m) => {
                return Err(format!(
                    "Qdrant no tiene la distancia «{m}» (tiene cosine, l2, ip y l1)"
                ))
            }
        };
        if distance == metric::COSINE {
            notes.push("con cosine, Qdrant guarda cada vector normalizado (de largo 1): la búsqueda da lo mismo, pero cambian los valores de los vectores que no tenían largo 1".to_string());
        }
        let algorithm = v
            .algorithm
            .as_deref()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty());
        let (algorithm, hnsw) = match algorithm.as_deref() {
            None => ("hnsw", true),
            // Exact search, no graph (`m` = 0).
            Some("flat") => ("flat", false),
            Some(a) if a.contains("hnsw") => ("hnsw", true),
            Some(a) => {
                notes.push(format!(
                    "el algoritmo «{a}» queda HNSW, sin sus parámetros: Qdrant indexa con HNSW"
                ));
                ("hnsw", false)
            }
        };
        let mut params = BTreeMap::new();
        if hnsw {
            for k in [param::M, param::EF_CONSTRUCTION] {
                let Some(x) = v.params.get(k).map(|x| x.trim()).filter(|x| !x.is_empty()) else {
                    continue;
                };
                if x.parse::<u64>().is_ok() {
                    params.insert(k.to_string(), x.to_string());
                } else {
                    notes.push(format!(
                        "«{k}» = «{x}» no es un número entero: queda el valor por defecto de Qdrant"
                    ));
                }
            }
        }
        if let Some(q) = v
            .params
            .get(param::QUANTIZATION)
            .map(|q| q.trim().to_ascii_lowercase())
            .filter(|q| !q.is_empty())
        {
            let (to, note) = match q.as_str() {
                "int8" | "scalar" | "i8" => (Some("int8"), None),
                "binary" => (Some("binary"), None),
                "pq" | "product" => (Some("pq"), None),
                "none" => (None, None),
                "int4" => (
                    Some("int8"),
                    Some("la cuantización int4 queda int8: Qdrant cuantiza escalares solo en int8".to_string()),
                ),
                "bbq" | "bq" | "b1" | "b1x8" => (
                    Some("binary"),
                    Some(format!("la cuantización «{q}» queda binary, la de un bit por dimensión de Qdrant")),
                ),
                other => (
                    None,
                    Some(format!(
                        "Qdrant no tiene la cuantización «{other}» (tiene int8, binary y pq): queda sin cuantizar"
                    )),
                ),
            };
            if let Some(to) = to {
                params.insert(param::QUANTIZATION.to_string(), to.to_string());
            }
            notes.extend(note);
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
    use crate::issue::{IssueCode, Severity};
    use crate::parse::parse;
    use dbine_driver::{VectorElement as E, VectorIndex};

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
        let p = |s: &str| Qdrant.parse_type(&parse(s));
        // Payload index types, and the JSON types a sample shows.
        for s in ["keyword", "text", "string"] {
            assert_eq!(p(s), L::Text { unicode: true }, "{s}");
        }
        assert_eq!(p("integer"), L::int(8));
        assert_eq!(p("float"), L::Float { bytes: 8 });
        assert_eq!(p("bool"), L::Bool);
        assert_eq!(p("boolean"), L::Bool);
        assert_eq!(
            p("datetime"),
            L::Timestamp {
                precision: Some(6),
                tz: true
            }
        );
        assert_eq!(p("uuid"), L::Uuid);
        assert_eq!(
            p("geo"),
            L::Geometry {
                kind: Some("point".into()),
                srid: Some(4326),
                geography: true
            }
        );
        assert_eq!(p("array"), L::Json { binary: true });
        assert_eq!(p("object"), L::Json { binary: true });
        // Only nulls seen: text, as in the other JSON engines.
        assert_eq!(p("null"), L::Text { unicode: true });
        assert_eq!(
            p("gizmo"),
            L::Other {
                native: "gizmo".into()
            }
        );
        // Vectors, as `database_schema` spells them.
        assert_eq!(p("vector(768)"), v(Some(768), E::F32));
        assert_eq!(p("vector(3, uint8)"), v(Some(3), E::U8));
        assert_eq!(p("vector(3, float16)"), v(Some(3), E::F16));
        assert_eq!(p("vector"), v(None, E::F32));
        assert_eq!(
            p("sparse_vector"),
            L::Vector {
                dims: None,
                element: E::F32,
                sparse: true
            }
        );
        // Several vectors per point are no vector elsewhere: a list of lists.
        assert_eq!(p("multivector(128)"), L::Json { binary: true });
        assert_eq!(p("multivector(4, uint8)"), L::Json { binary: true });
    }

    #[test]
    fn renders_every_variant() {
        let r = |t: L| Qdrant.render_type(&t).native;
        assert_eq!(r(L::Bool), "bool");
        assert_eq!(r(L::int(2)), "integer");
        assert_eq!(r(L::int(8)), "integer");
        // Beyond 64 bits signed: a float, with the loss said.
        let u64 = Qdrant.render_type(&L::Int {
            bytes: 8,
            unsigned: true,
        });
        assert_eq!(u64.native, "integer");
        assert_eq!(u64.notes[0].code, IssueCode::RangeLoss);
        let wide = Qdrant.render_type(&L::int(16));
        assert_eq!(
            (wide.native.as_str(), wide.notes[0].severity),
            ("float", Severity::Loss)
        );
        // Whole decimals are integers; others floats, exact up to 15 digits.
        assert_eq!(
            r(L::Decimal {
                precision: Some(10),
                scale: Some(0)
            }),
            "integer"
        );
        let d = Qdrant.render_type(&L::Decimal {
            precision: Some(10),
            scale: Some(2),
        });
        assert_eq!(
            (d.native.as_str(), d.notes[0].severity),
            ("float", Severity::Info)
        );
        let d = Qdrant.render_type(&L::Decimal {
            precision: Some(30),
            scale: Some(2),
        });
        assert_eq!(d.notes[0].severity, Severity::Loss);
        assert_eq!(r(L::Float { bytes: 4 }), "float");
        assert_eq!(r(L::Money), "float");
        assert_eq!(
            r(L::Varchar {
                len: Some(20),
                unicode: true
            }),
            "keyword"
        );
        assert_eq!(r(L::Text { unicode: false }), "keyword");
        assert_eq!(r(L::Blob), "keyword");
        assert_eq!(r(L::Bit { len: Some(3) }), "keyword");
        assert_eq!(r(L::Date), "datetime");
        let ts = Qdrant.render_type(&L::Timestamp {
            precision: Some(9),
            tz: false,
        });
        assert_eq!(ts.native, "datetime");
        let codes: Vec<IssueCode> = ts.notes.iter().map(|n| n.code).collect();
        assert_eq!(codes, [IssueCode::PrecisionLoss, IssueCode::TimeZoneLoss]);
        assert!(Qdrant
            .render_type(&L::Timestamp {
                precision: Some(6),
                tz: true
            })
            .notes
            .is_empty());
        assert_eq!(
            r(L::Time {
                precision: None,
                tz: false
            }),
            "keyword"
        );
        assert_eq!(r(L::Interval), "keyword");
        assert_eq!(r(L::Year), "integer");
        assert_eq!(r(L::Uuid), "uuid");
        assert_eq!(r(L::Json { binary: true }), "object");
        assert_eq!(
            r(L::Map {
                key: Box::new(L::Bool),
                value: Box::new(L::Bool)
            }),
            "object"
        );
        assert_eq!(r(L::Xml), "keyword");
        assert_eq!(
            r(L::Enum {
                values: vec!["a".into()]
            }),
            "keyword"
        );
        assert_eq!(r(L::Set { values: vec![] }), "keyword");
        // A list takes its elements' type (an index matches any of them);
        // a list of what has no payload type is an array.
        assert_eq!(
            r(L::Array {
                of: Box::new(L::int(4))
            }),
            "integer"
        );
        assert_eq!(
            r(L::Array {
                of: Box::new(L::Json { binary: true })
            }),
            "array"
        );
        assert_eq!(
            r(L::Geometry {
                kind: Some("point".into()),
                srid: Some(4326),
                geography: true
            }),
            "geo"
        );
        assert_eq!(
            r(L::Geometry {
                kind: Some("polygon".into()),
                srid: None,
                geography: false
            }),
            "object"
        );
        assert_eq!(r(L::Inet), "keyword");
        assert_eq!(r(L::MacAddr), "keyword");
        assert_eq!(r(L::RowVersion), "keyword");
        assert_eq!(r(L::Other { native: "x".into() }), "x");
        // What the driver's own spellings parse to renders back the same.
        for s in [
            "keyword", "integer", "float", "bool", "datetime", "uuid", "geo", "object",
        ] {
            assert_eq!(r(Qdrant.parse_type(&parse(s))), s, "{s}");
        }
        assert_eq!(
            Qdrant.render_default(&DefaultValue::Number("1".into()), &L::int(4)),
            None
        );
    }

    #[test]
    fn vectors_keep_size_and_element_where_qdrant_has_it() {
        let r = |t: L| Qdrant.render_type(&t);
        for s in ["vector(768)", "vector(3, uint8)", "vector(3, float16)"] {
            let out = r(Qdrant.parse_type(&parse(s)));
            assert_eq!((out.native.as_str(), out.notes.len()), (s, 0), "{s}");
        }
        assert_eq!(r(v(Some(4), E::F16)).native, "vector(4, float16)");
        assert_eq!(r(v(Some(4), E::Other)).native, "vector(4)");
        // Elements Qdrant lacks: float32, a loss only where values change.
        for (e, sev, code) in [
            (E::F64, Severity::Loss, IssueCode::PrecisionLoss),
            (E::I32, Severity::Loss, IssueCode::PrecisionLoss),
            (E::I8, Severity::Info, IssueCode::TypeChanged),
            (E::Bf16, Severity::Info, IssueCode::TypeChanged),
            (E::Bit, Severity::Warning, IssueCode::TypeApproximated),
        ] {
            let out = r(v(Some(8), e));
            assert_eq!(out.native, "vector(8)", "{e:?}");
            assert_eq!(
                (out.notes[0].severity, out.notes[0].code),
                (sev, code),
                "{e:?}"
            );
        }
        // No dimension: a list of numbers in the payload, said.
        let none = r(v(None, E::F32));
        assert_eq!(none.native, "float");
        assert!(none
            .notes
            .iter()
            .any(|n| n.code == IssueCode::TypeApproximated && n.message.contains("dimensión")));
        // Sparse: Qdrant's own, without a dimension.
        let sp = |dims, element| L::Vector {
            dims,
            element,
            sparse: true,
        };
        assert_eq!(r(sp(None, E::F32)).native, "sparse_vector");
        assert!(r(sp(None, E::F32)).notes.is_empty());
        let five = r(sp(Some(5), E::F32));
        assert_eq!(five.native, "sparse_vector");
        assert_eq!(five.notes[0].severity, Severity::Info);
        assert_eq!(r(sp(None, E::F64)).notes[0].severity, Severity::Loss);
    }

    #[test]
    fn vector_indexes_in_qdrant_terms() {
        let map = |i: VectorIndex| Qdrant.vector_index_pair(&i, None).unwrap().1;
        // HNSW with its parameters; every metric Qdrant has.
        let pg = ix(
            Some("hnsw"),
            Some("cosine"),
            &[("m", "24"), ("ef_construction", "64")],
        );
        assert_eq!(map(pg.clone()), pg);
        for m in ["cosine", "l2", "ip", "l1"] {
            assert_eq!(
                map(ix(Some("hnsw"), Some(m), &[])).metric.as_deref(),
                Some(m)
            );
        }
        // Other algorithms are HNSW without their parameters, said; a flat
        // index stays exact.
        let ctx = crate::dialect::VectorIndexCtx::default();
        let ivf = Qdrant
            .vector_index(&ix(Some("ivfflat"), Some("l2"), &[("lists", "100")]), &ctx)
            .unwrap();
        assert_eq!(ivf.index, ix(Some("hnsw"), Some("l2"), &[]));
        assert!(ivf.notes[0].contains("ivfflat"), "{:?}", ivf.notes);
        assert_eq!(
            map(ix(Some("flat"), Some("ip"), &[])),
            ix(Some("flat"), Some("ip"), &[])
        );
        // Qdrant stores a Cosine vector normalized (length 1): said, as
        // the values of one that wasn't change; no other distance does it.
        let cosine = Qdrant
            .vector_index(&ix(Some("hnsw"), Some("cosine"), &[]), &ctx)
            .unwrap();
        assert_eq!(cosine.notes.len(), 1, "{:?}", cosine.notes);
        assert!(
            cosine.notes[0].contains("normalizado"),
            "{:?}",
            cosine.notes
        );
        for m in ["l2", "ip", "l1"] {
            let other = Qdrant
                .vector_index(&ix(Some("hnsw"), Some(m), &[]), &ctx)
                .unwrap();
            assert!(other.notes.is_empty(), "{m}: {:?}", other.notes);
        }
        // No distance: Qdrant needs one; cosine, said (and so is what
        // cosine does to the values).
        let none = Qdrant.vector_index(&ix(None, None, &[]), &ctx).unwrap();
        assert_eq!(none.index, ix(Some("hnsw"), Some("cosine"), &[]));
        assert_eq!(none.notes.len(), 2);
        // Quantization: Qdrant's int8, binary and product.
        let q = |name: &str| {
            Qdrant
                .vector_index(
                    &ix(Some("hnsw"), Some("l2"), &[("quantization", name)]),
                    &ctx,
                )
                .unwrap()
        };
        for (from, to, notes) in [
            ("int8", Some("int8"), 0),
            ("scalar", Some("int8"), 0),
            ("binary", Some("binary"), 0),
            ("pq", Some("pq"), 0),
            ("int4", Some("int8"), 1),
            ("bbq", Some("binary"), 1),
            ("fp8", None, 1),
        ] {
            let m = q(from);
            assert_eq!(
                (
                    m.index.params.get("quantization").map(String::as_str),
                    m.notes.len()
                ),
                (to, notes),
                "{from}"
            );
        }
        // A parameter Qdrant can't take as a whole number is left out, said.
        let bad = Qdrant
            .vector_index(&ix(Some("hnsw"), Some("l2"), &[("m", "x")]), &ctx)
            .unwrap();
        assert!(!bad.index.params.contains_key("m"));
        assert_eq!(bad.notes.len(), 1);
        // Distances Qdrant doesn't have.
        for m in ["jaccard", "pearson", "hamming"] {
            assert!(Qdrant
                .vector_index_pair(&ix(Some("hnsw"), Some(m), &[]), None)
                .unwrap_err()
                .contains(m));
        }
    }

    #[test]
    fn vector_indexes_follow_the_column() {
        let on = |i: VectorIndex, c: L| Qdrant.vector_index_pair(&i, Some(&c));
        // Bits are 0 and 1 floats here: Hamming is their Manhattan distance.
        let bits = v(Some(16), E::Bit);
        let ctx = crate::dialect::VectorIndexCtx {
            column: Some(&bits),
            target_driver: Some("qdrant"),
        };
        let m = Qdrant
            .vector_index(&ix(Some("hnsw"), Some("hamming"), &[]), &ctx)
            .unwrap();
        assert_eq!(m.index.metric.as_deref(), Some("l1"));
        assert!(m.notes[0].contains("hamming"));
        assert!(on(ix(Some("hnsw"), Some("jaccard"), &[]), bits).is_err());
        // A sparse vector's index is kept for `finalize`, which says why
        // Qdrant needs none.
        let sparse = L::Vector {
            dims: Some(5),
            element: E::F32,
            sparse: true,
        };
        assert!(on(ix(Some("hnsw"), Some("ip"), &[]), sparse).is_ok());
        // No vector here: no index, and why.
        assert!(on(ix(Some("hnsw"), Some("l2"), &[]), v(None, E::F32))
            .unwrap_err()
            .contains("dimensión"));
        assert!(
            on(ix(Some("hnsw"), Some("l2"), &[]), L::Text { unicode: true })
                .unwrap_err()
                .contains("no es un vector")
        );
    }

    #[test]
    fn what_qdrant_holds() {
        let c = Qdrant.caps();
        assert!(c.indexes && c.vector_indexes && c.vectors);
        assert!(!c.foreign_keys && !c.defaults && !c.nullability && !c.comments);
        assert!(!c.auto_increment && !c.partial_indexes && !c.supports_include);
        assert!(Qdrant.target_refusal("qdrant").is_none());
        assert!(lookup("qdrant").is_some() && lookup("solr").is_none());
    }
}
