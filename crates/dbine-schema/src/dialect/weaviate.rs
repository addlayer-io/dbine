//! Weaviate: a collection is the table and an object is a row, as the
//! driver reads one (`database_schema`) and writes one (`table_ddl`):
//!
//! - `id` is the object's UUID. Every object has one, and it's the only key
//!   Weaviate has.
//! - Properties are typed: `text`, `int` (64 bits), `number` (a double),
//!   `boolean`, `date` (RFC 3339, nanoseconds and a zone), `uuid`, `blob`
//!   (base64), `geoCoordinates`, `phoneNumber`, `object` (with declared
//!   nested properties) and the lists `text[]`, `int[]`, `number[]`,
//!   `boolean[]`, `date[]`, `uuid[]`, `object[]`; or a cross-reference: the
//!   collections it points at (`Author, Editor`).
//! - One column per vector: `vector(768)`, or `vector` before any object
//!   brought one (Weaviate's schema has no sizes: an index takes the size of
//!   its first vector), `multivector(128)` with several per object. Each is
//!   a named vector of the collection, with its vector index.
//!
//! Decisions from other engines:
//!
//! - **Types** keep what Weaviate keeps: whole numbers `int`, other numbers
//!   `number` (exact up to 15 digits), strings `text` (tokenized by word, as
//!   Weaviate does by default: BM25 and filters by word), bytes `blob`, dates
//!   and timestamps `date` (a timestamp without a zone as UTC), points
//!   `geoCoordinates`, lists their elements' list. JSON has no free-form type
//!   in Weaviate (an `object` declares its nested properties): it's `text`,
//!   its JSON, said; so are other spatial data and what Weaviate lacks.
//! - **The object id**: a key of one UUID column is the id (renamed `id`).
//!   Any other key stays a property, and each object gets a new UUID when
//!   copied (copying again duplicates the objects), said. `id` is a name
//!   Weaviate reserves for properties: a column `id` that isn't the object id
//!   becomes `source_id`.
//! - **Names**: a collection's starts with a capital letter and a
//!   property's with a lower-case one, as Weaviate writes them, both GraphQL
//!   names (letters, digits and `_`); a change is said.
//! - **Vectors** keep their size, as float32 (Weaviate's only element: a
//!   loss for float64 and int32). Bits become 0 and 1, searched by Hamming
//!   as before. A vector without a size is still a vector (its index takes
//!   the first one's). Sparse vectors aren't Weaviate's (its keyword search
//!   is BM25 on text): their text, said. A multivector is JSON anywhere
//!   else.
//! - **Vector indexes**: `hnsw` with `m` and `ef_construction`, `flat` and
//!   `dynamic` stay (another algorithm becomes HNSW, said); the distances
//!   `cosine`, `l2`, `ip`, `l1` and `hamming` (Weaviate's `cosine`,
//!   `l2-squared`, `dot`, `manhattan`, `hamming`: `l2-squared` ranks as the
//!   Euclidean distance does); the quantizations `pq`, `bq`, `sq` and `rq`
//!   (int8 is `sq`, binary `bq`). One index per vector: a vector without one
//!   gets `l2-squared`, as on the other vector engines (the values aren't
//!   assumed normalized), said; Weaviate's own default would be cosine.
//! - **Other indexes** are a property's inverted indexes: filterable for
//!   any, range (`indexRangeFilters`) for a number or a date, which an
//!   ordinary index of the source served. Unique and partial ones are plain,
//!   one per property.
//! - **Cross-references** are notes both ways: a foreign key of another
//!   engine stays the column with the key's value (Weaviate's references are
//!   properties typed by a collection, pointing at an object's id), and a
//!   Weaviate reference going to another engine is the column with its
//!   beacons (JSON), without a foreign key.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    ColumnDef, ForeignKeyDef, IndexDef, KeyDef, TableSchema, VectorElement as E, VectorIndex,
};
use std::collections::BTreeMap;

/// Weaviate's scalar data types, which take a `[]` list.
const LISTABLE: &[&str] = &["text", "int", "number", "boolean", "date", "uuid", "object"];

/// The name Weaviate reserves for the object's id, and what a column with
/// it becomes.
const SOURCE_ID: &str = "source_id";

pub struct Weaviate;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: Weaviate = Weaviate;
    (driver_id == "weaviate").then_some(&D as &dyn Dialect)
}

/// A cross-reference's type: collection names, each with a capital first
/// letter.
fn is_reference(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty()
        && t.split(',').map(str::trim).all(|x| {
            x.starts_with(|c: char| c.is_ascii_uppercase())
                && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn scalar(name: &str) -> L {
    match name {
        "text" | "string" => L::Text { unicode: true },
        "int" => L::int(8),
        "number" => L::Float { bytes: 8 },
        "boolean" => L::Bool,
        // RFC 3339 with nanoseconds and a zone.
        "date" => L::Timestamp {
            precision: Some(9),
            tz: true,
        },
        "uuid" => L::Uuid,
        "blob" => L::Blob,
        "geocoordinates" => L::Geometry {
            kind: Some("point".into()),
            srid: Some(4326),
            geography: true,
        },
        // Objects with their nested properties, a phone number's parts.
        "object" | "phonenumber" => L::Json { binary: true },
        other => L::Other {
            native: other.to_string(),
        },
    }
}

/// What storing `e` as float32 does to its values (`None`: nothing).
fn as_float32(e: E) -> Option<(Severity, IssueCode, &'static str)> {
    use IssueCode::*;
    use Severity::*;
    Some(match e {
        E::F32 | E::Other => return None,
        E::F64 => (Loss, PrecisionLoss, "Weaviate guarda los vectores en float32: los valores de 64 bits pierden precisión."),
        E::I32 => (Loss, PrecisionLoss, "Vector de enteros de 32 bits como float32: los valores pasados de 16777216 (2^24) se redondean."),
        E::I8 | E::U8 => (Info, TypeChanged, "Vector de enteros de 8 bits como float32: Weaviate guarda sus vectores en float32 (los valores no cambian)."),
        E::F16 | E::Bf16 => (Info, TypeChanged, "Vector de media precisión como float32: Weaviate guarda sus vectores en float32 (los valores no cambian)."),
        E::Bit => (Warning, TypeApproximated, "Vector de bits como float32, un 0 o un 1 por dimensión: Weaviate no tiene vectores de bits (la distancia hamming los compara igual)."),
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
        return Rendered::exact("text");
    };
    if *sparse {
        return Rendered::exact("text").with(
            Warning,
            TypeApproximated,
            "Weaviate no tiene vectores dispersos (su búsqueda por palabras es BM25 sobre los textos): el vector queda como su texto, sin índice vectorial.",
        );
    }
    let r = match dims {
        Some(n) => Rendered::exact(format!("vector({n})")),
        // An index takes the size of the first vector it gets.
        None => Rendered::exact("vector"),
    };
    match as_float32(*element) {
        Some((sev, code, msg)) => r.with(sev, code, msg),
        None => r,
    }
}

/// A name Weaviate takes: letters, digits and `_`, not starting with a
/// digit; `first` sets the first letter's case (upper for a collection,
/// lower for a property). `fallback`, for a name with nothing Weaviate
/// keeps, is an identifier (with a `_`, so the message extractor doesn't
/// take it for a UI label).
fn graphql_name(name: &str, upper: bool, fallback: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.trim_matches('_').is_empty() {
        return fallback.to_string();
    }
    if s.starts_with(|c: char| c.is_ascii_digit()) || (upper && s.starts_with('_')) {
        s.insert(0, if upper { 'C' } else { '_' });
    }
    let mut chars = s.chars();
    let first = chars.next().unwrap_or_default();
    let first = if upper {
        first.to_ascii_uppercase()
    } else {
        first.to_ascii_lowercase()
    };
    std::iter::once(first).chain(chars).collect()
}

/// Renames column `from` to `to`, and the key and indexes that name it.
fn rename_column(t: &mut TableSchema, from: &str, to: &str) {
    for c in t.columns.iter_mut().filter(|c| c.name == from) {
        c.name = to.to_string();
    }
    if let Some(k) = &mut t.primary_key {
        for c in k.columns.iter_mut().filter(|c| *c == from) {
            *c = to.to_string();
        }
    }
    for ix in &mut t.indexes {
        for c in ix.columns.iter_mut().chain(ix.include.iter_mut()) {
            if c == from {
                *c = to.to_string();
            }
        }
    }
}

fn is_vector_type(ty: &str) -> bool {
    let t = ty.trim().to_ascii_lowercase();
    t == "vector" || t.starts_with("vector(") || t.starts_with("multivector")
}

/// The object id: the key when it's one UUID column (renamed `id`);
/// otherwise a new `uuid` column `id`, every object a new UUID. A column
/// named `id` that isn't the object id becomes `source_id`.
fn object_id(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    let key = t.primary_key.take().map(|k| k.columns).unwrap_or_default();
    let id = match key.as_slice() {
        [c] => t
            .columns
            .iter()
            .find(|x| &x.name == c && x.data_type.trim() == "uuid")
            .map(|x| x.name.clone()),
        _ => None,
    };
    if id.as_deref() != Some("id") && t.columns.iter().any(|c| c.name == "id") {
        let mut to = SOURCE_ID.to_string();
        let mut n = 2;
        while t.columns.iter().any(|c| c.name == to) {
            to = format!("{SOURCE_ID}_{n}");
            n += 1;
        }
        rename_column(t, "id", &to);
        report.push(
            Info,
            IdentifierRenamed,
            table,
            Some("id"),
            format!("«id» no es el id de los objetos, y Weaviate reserva ese nombre: la propiedad se llama «{to}»."),
        );
    }
    match id {
        Some(c) if c != "id" => {
            rename_column(t, &c, "id");
            report.push(
                Info,
                IdentifierRenamed,
                table,
                Some(&c),
                format!("La clave «{c}» es el id de cada objeto: pasa a llamarse «id»."),
            );
        }
        Some(_) => {}
        None => {
            if key.is_empty() {
                report.push(
                    Info,
                    PrimaryKeyAdded,
                    table,
                    None,
                    "Cada objeto de Weaviate tiene un UUID: al copiar, cada fila recibe uno nuevo (copiar de nuevo duplica los objetos).",
                );
            } else {
                report.push(
                    Warning,
                    PrimaryKeyDropped,
                    table,
                    None,
                    "Weaviate identifica cada objeto por un UUID, y la clave no es una columna UUID: queda como propiedades (filtrables), y al copiar cada objeto recibe un UUID nuevo (copiar de nuevo duplica los objetos).",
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
    if let Some(c) = t.columns.iter_mut().find(|c| c.name == "id") {
        c.nullable = false;
    }
    t.primary_key = Some(KeyDef {
        name: None,
        columns: vec!["id".into()],
    });
}

/// The type of a property column (`None`: a vector or not there).
fn property_type(t: &TableSchema, col: &str) -> Option<String> {
    t.columns
        .iter()
        .find(|c| c.name == col && c.name != "id" && !is_vector_type(&c.data_type))
        .map(|c| c.data_type.trim().to_string())
}

/// The inverted indexes Weaviate makes: one per property (range for a
/// number or a date), one vector index per vector.
fn indexes(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    let mut kept: Vec<IndexDef> = Vec::new();
    for ix in std::mem::take(&mut t.indexes) {
        let name = ix.name.clone();
        if ix.vector.is_some() {
            let col = ix.columns.first().cloned().unwrap_or_default();
            let vector = t
                .columns
                .iter()
                .any(|c| c.name == col && is_vector_type(&c.data_type));
            // Why it isn't made, each case its own sentence.
            let why = if ix.columns.len() != 1 {
                Some(format!(
                    "El índice vectorial «{name}» no se crea: Weaviate lo crea sobre un vector solo."
                ))
            } else if !vector {
                Some(format!(
                    "El índice vectorial «{name}» no se crea: Weaviate lo crea sobre un vector, y «{col}» no lo es en el destino."
                ))
            } else if kept
                .iter()
                .any(|k| k.vector.is_some() && k.columns == ix.columns)
            {
                Some(format!(
                    "El índice vectorial «{name}» no se crea: «{col}» ya tiene su índice vectorial, y Weaviate busca cada vector con uno."
                ))
            } else {
                None
            };
            match why {
                None => kept.push(IndexDef {
                    unique: false,
                    filter: None,
                    ..ix
                }),
                Some(w) => report.push(Dropped, IndexDropped, table, Some(&name), w),
            }
            continue;
        }
        if ix.unique || ix.filter.is_some() || ix.columns.len() > 1 {
            report.push(
                Info,
                IndexChanged,
                table,
                Some(&name),
                format!(
                    "Weaviate indexa cada propiedad por separado y no tiene índices únicos ni parciales: «{name}» queda como un índice común por propiedad ({}).",
                    ix.columns.join(", ")
                ),
            );
        }
        for col in &ix.columns {
            if col == "id" {
                continue;
            }
            let Some(ty) = property_type(t, col) else {
                report.push(
                    Dropped,
                    IndexDropped,
                    table,
                    Some(&name),
                    format!("El índice «{name}» no se crea sobre «{col}»: Weaviate indexa propiedades, y «{col}» no lo es."),
                );
                continue;
            };
            if kept
                .iter()
                .any(|k| k.vector.is_none() && k.columns == [col.clone()])
            {
                continue;
            }
            let base = ty.trim_end_matches("[]");
            // What an ordinary index served: equality, and ranges on
            // numbers and dates.
            let kind = matches!(base, "int" | "number" | "date").then(|| "range".to_string());
            kept.push(IndexDef {
                name: if ix.columns.len() > 1 {
                    format!("{name}_{col}")
                } else {
                    name.clone()
                },
                columns: vec![col.clone()],
                kind,
                ..Default::default()
            });
        }
    }
    t.indexes = kept;
}

impl Dialect for Weaviate {
    fn id(&self) -> &'static str {
        "weaviate"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        if is_reference(&t.raw) {
            // A cross-reference's value: the beacons of the objects it
            // points at.
            return L::Json { binary: true };
        }
        match t.name.as_str() {
            "vector" => L::Vector {
                dims: t.arg_u32(0),
                element: E::F32,
                sparse: false,
            },
            // Several vectors per object: as JSON, a list of lists.
            "multivector" => L::Json { binary: true },
            name if t.array_dims > 0 => match scalar(name) {
                L::Other { .. } => L::Other {
                    native: t.raw.clone(),
                },
                of => L::Array { of: Box::new(of) },
            },
            name => match scalar(name) {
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
            L::Bool => Rendered::exact("boolean"),
            L::Int { bytes, unsigned } => match L::signed_bytes_for(*bytes, *unsigned) {
                1..=8 => Rendered::exact("int"),
                _ if *unsigned && *bytes == 8 => Rendered::exact("int").with(Warning, RangeLoss, "Entero sin signo de 8 bytes: int de Weaviate es de 64 bits con signo y no toma los valores pasados de 9223372036854775807."),
                _ => Rendered::exact("number").with(Loss, RangeLoss, "Entero de más de 8 bytes como number: pierde precisión pasados los 15 dígitos."),
            },
            L::Decimal { precision: Some(p), scale: Some(0) } if *p <= 18 => Rendered::exact("int"),
            L::Decimal { precision: Some(p), .. } if *p <= 15 => Rendered::exact("number").with(Info, TypeChanged, "Weaviate no tiene decimales exactos: number (coma flotante de 64 bits), exacto hasta 15 dígitos."),
            L::Decimal { .. } => Rendered::exact("number").with(Loss, PrecisionLoss, "Weaviate no tiene decimales exactos: number (coma flotante de 64 bits) pierde precisión pasados los 15 dígitos."),
            L::Float { .. } => Rendered::exact("number"),
            L::Money => Rendered::exact("number").with(Info, TypeChanged, "Moneda como number (coma flotante)."),
            L::Char { .. } | L::Varchar { .. } | L::Text { .. } => Rendered::exact("text"),
            L::Binary { .. } | L::Varbinary { .. } | L::Blob => Rendered::exact("blob"),
            L::Bit { .. } => Rendered::exact("text").with(Warning, TypeApproximated, "Cadena de bits como texto de 0 y 1."),
            L::Date => Rendered::exact("date").with(Info, TypeChanged, "Fecha como date, a las 00:00 UTC."),
            L::Time { .. } => Rendered::exact("text").with(Warning, TypeApproximated, "Weaviate no tiene hora del día: queda como texto."),
            L::Timestamp { tz, .. } => {
                let r = Rendered::exact("date");
                if *tz {
                    r
                } else {
                    r.with(Warning, TimeZoneLoss, "date es un instante: la fecha y hora sin zona se toma como UTC.")
                }
            }
            L::Interval => Rendered::exact("text").with(Warning, TypeApproximated, "Weaviate no tiene intervalos: queda como texto."),
            L::Year => Rendered::exact("int").with(Info, TypeChanged, "Año como int."),
            L::Uuid => Rendered::exact("uuid"),
            L::Json { .. } | L::Map { .. } => Rendered::exact("text").with(Warning, TypeApproximated, "Weaviate no tiene JSON libre (un object declara sus propiedades): queda como su texto JSON."),
            L::Xml => Rendered::exact("text").with(Info, TypeApproximated, "XML como texto."),
            L::Enum { values } => Rendered::exact("text").with(Info, TypeApproximated, format!("Enumerado como text. Valores: {}.", values.join(", "))),
            L::Set { .. } => Rendered::exact("text[]").with(Info, TypeChanged, "Conjunto como lista de text."),
            L::Array { of } => {
                let inner = self.render_type(of);
                let base = inner.native.as_str();
                // A list of what a property holds as it is; anything
                // approximated goes whole, as its JSON.
                let as_is = inner.notes.iter().all(|n| n.severity == Severity::Info);
                if LISTABLE.contains(&base) && base != "object" && as_is {
                    let mut r = Rendered::exact(format!("{base}[]"));
                    r.notes = inner.notes;
                    r
                } else {
                    // Each case its own sentence: a type Weaviate has no
                    // lists of (by its name), or elements that change.
                    let note = if LISTABLE.contains(&base) && base != "object" {
                        "Los elementos del arreglo no quedan tal cual en Weaviate: el arreglo queda como su texto JSON.".to_string()
                    } else {
                        format!("Weaviate no tiene listas de {base}: el arreglo queda como su texto JSON.")
                    };
                    Rendered::exact("text").with(Warning, TypeApproximated, note)
                }
            }
            L::Geometry { kind: Some(k), .. } if k == "point" => Rendered::exact("geoCoordinates").with(Info, TypeChanged, "Punto como geoCoordinates: los valores van como {\"latitude\": …, \"longitude\": …}."),
            L::Geometry { .. } => Rendered::exact("text").with(Warning, TypeApproximated, "Weaviate solo tiene puntos (geoCoordinates): el dato espacial queda como texto (GeoJSON)."),
            L::Inet | L::MacAddr => Rendered::exact("text"),
            L::RowVersion => Rendered::exact("text").with(Warning, TypeApproximated, "No hay versión de fila automática: el valor se copia como texto y no se actualiza solo."),
            L::Other { native } => Rendered::exact("text").with(Warning, TypeApproximated, format!("Weaviate no tiene el tipo «{native}»: queda como texto.")),
        }
    }

    /// Weaviate has no defaults: an object holds what it's given.
    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            // A reference is a property typed by a collection, not a key
            // over columns (see `source_foreign_key_note`).
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            // The properties' inverted indexes and the vector indexes.
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: false,
            // A collection's and a property's description.
            comments: true,
            max_identifier: 230,
            // As the other JSON engines: the upper-case names of Oracle or
            // Db2 are folded; mixed case stays (the first letter is
            // Weaviate's, see `finalize`).
            case: IdentCase::Lower,
            vector_indexes: true,
            vectors: true,
        }
    }

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        let table = t.name.clone();
        t.kind = dbine_driver::kinds::COLLECTION.into();
        t.schema = None;
        let name = graphql_name(&t.name, true, "Unnamed_collection");
        if name != t.name {
            report.push(
                Severity::Info,
                IssueCode::IdentifierRenamed,
                &table,
                Some(&table),
                format!("Weaviate escribe el nombre de una colección con mayúscula inicial y solo letras, números y _: «{name}»."),
            );
            t.name = name;
        }
        object_id(t, &table, report);
        // Property names as Weaviate writes them.
        let renames: Vec<(String, String)> = t
            .columns
            .iter()
            .filter(|c| c.name != "id")
            .map(|c| {
                (
                    c.name.clone(),
                    graphql_name(&c.name, false, "unnamed_property"),
                )
            })
            .filter(|(a, b)| a != b)
            .collect();
        for (from, to) in renames {
            rename_column(t, &from, &to);
            report.push(
                Severity::Info,
                IssueCode::IdentifierRenamed,
                &table,
                Some(&from),
                format!("Weaviate escribe los nombres de las propiedades con minúscula inicial y solo letras, números y _: «{to}»."),
            );
        }
        indexes(t, &table, report);
        // A vector without an index: l2-squared, as on the other vector
        // engines (Weaviate's own default is cosine).
        let bare: Vec<String> = t
            .columns
            .iter()
            .filter(|c| {
                is_vector_type(&c.data_type)
                    && !c.data_type.to_ascii_lowercase().starts_with("multivector")
            })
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
                format!("«{col}» no tiene índice vectorial: queda un HNSW con l2-squared (el cuadrado de la distancia euclidiana, que ordena igual que ella), como en los demás motores vectoriales, que no supone vectores normalizados; el de Weaviate por defecto sería cosine."),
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
    }

    /// A Weaviate reference doesn't become a foreign key elsewhere: its
    /// column holds the beacons (JSON) of the objects it points at, not a
    /// key's value.
    fn source_foreign_key_note(&self, fk: &ForeignKeyDef) -> Option<String> {
        Some(format!(
            "«{}» es una referencia de Weaviate a {}: en el destino es la columna con los beacons de los objetos a los que apunta (JSON), sin clave foránea.",
            fk.columns.join(", "),
            fk.ref_table
        ))
    }

    /// Another engine's vector index in Weaviate's terms (see the module's
    /// docs).
    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        match ctx.column {
            Some(L::Vector { sparse: true, .. }) => {
                return Err("Weaviate no tiene vectores dispersos".into())
            }
            Some(L::Vector { .. }) | None => {}
            Some(_) => return Err("su columna no es un vector en Weaviate".into()),
        }
        let mut notes = Vec::new();
        let distance = v
            .metric
            .as_deref()
            .map(|m| m.trim().to_ascii_lowercase())
            .filter(|m| !m.is_empty());
        let distance = match distance.as_deref() {
            None => {
                notes.push("el origen no dice su distancia (la de su motor por defecto): queda cosine, la de Weaviate".to_string());
                metric::COSINE
            }
            Some(metric::COSINE) => metric::COSINE,
            Some(metric::L2) => {
                notes.push("l2 queda l2-squared, el cuadrado de la distancia euclidiana: ordena los vecinos igual".to_string());
                metric::L2
            }
            Some(metric::IP) => metric::IP,
            Some(metric::L1) => metric::L1,
            Some(metric::HAMMING) => metric::HAMMING,
            Some(m) => {
                return Err(format!(
                    "Weaviate no tiene la distancia «{m}» (tiene cosine, l2-squared, dot, manhattan y hamming)"
                ))
            }
        };
        let algorithm = v
            .algorithm
            .as_deref()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty());
        let (algorithm, graph) = match algorithm.as_deref() {
            None => ("hnsw", true),
            Some("flat") => ("flat", false),
            Some("dynamic") => ("dynamic", true),
            Some(a) if a.contains("hnsw") => ("hnsw", true),
            Some(a) => {
                notes.push(format!(
                    "el algoritmo «{a}» queda HNSW, sin sus parámetros: Weaviate indexa con HNSW, flat o dynamic"
                ));
                ("hnsw", false)
            }
        };
        let mut params = BTreeMap::new();
        if graph {
            for k in [param::M, param::EF_CONSTRUCTION] {
                let Some(x) = v.params.get(k).map(|x| x.trim()).filter(|x| !x.is_empty()) else {
                    continue;
                };
                if x.parse::<u64>().is_ok() {
                    params.insert(k.to_string(), x.to_string());
                } else {
                    notes.push(format!(
                        "«{k}» = «{x}» no es un número entero: queda el valor por defecto de Weaviate"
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
                "pq" | "product" => (Some("pq"), None),
                "bq" | "binary" => (Some("bq"), None),
                "sq" | "int8" | "scalar" | "i8" => (Some("sq"), None),
                "rq" => (Some("rq"), None),
                "none" => (None, None),
                "int4" => (
                    Some("sq"),
                    Some("la cuantización int4 queda sq (8 bits): Weaviate no cuantiza en 4 bits".to_string()),
                ),
                other => (
                    None,
                    Some(format!(
                        "Weaviate no tiene la cuantización «{other}» (tiene pq, bq, sq y rq): queda sin comprimir"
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
    use crate::parse::parse;

    fn v(dims: Option<u32>, element: E) -> L {
        L::Vector {
            dims,
            element,
            sparse: false,
        }
    }

    #[test]
    fn parses_the_drivers_types() {
        let d = Weaviate;
        let p = |s: &str| d.parse_type(&parse(s));
        assert_eq!(p("text"), L::Text { unicode: true });
        assert_eq!(p("int"), L::int(8));
        assert_eq!(p("number"), L::Float { bytes: 8 });
        assert_eq!(p("boolean"), L::Bool);
        assert_eq!(
            p("date"),
            L::Timestamp {
                precision: Some(9),
                tz: true
            }
        );
        assert_eq!(p("uuid"), L::Uuid);
        assert_eq!(p("blob"), L::Blob);
        assert!(matches!(p("geoCoordinates"), L::Geometry { .. }));
        assert_eq!(p("phoneNumber"), L::Json { binary: true });
        assert_eq!(
            p("object[]"),
            L::Array {
                of: Box::new(L::Json { binary: true })
            }
        );
        assert_eq!(
            p("text[]"),
            L::Array {
                of: Box::new(L::Text { unicode: true })
            }
        );
        assert_eq!(
            p("int[]"),
            L::Array {
                of: Box::new(L::int(8))
            }
        );
        assert_eq!(p("vector(768)"), v(Some(768), E::F32));
        assert_eq!(p("vector"), v(None, E::F32));
        assert_eq!(p("multivector(128)"), L::Json { binary: true });
        // A cross-reference: its beacons.
        assert_eq!(p("Author"), L::Json { binary: true });
        assert_eq!(p("Author, Editor"), L::Json { binary: true });
    }

    #[test]
    fn renders_what_weaviate_keeps() {
        let d = Weaviate;
        let r = |l: L| d.render_type(&l);
        assert_eq!(r(L::int(4)).native, "int");
        assert!(r(L::int(4)).notes.is_empty());
        assert_eq!(
            r(L::Decimal {
                precision: Some(10),
                scale: Some(2)
            })
            .native,
            "number"
        );
        assert_eq!(
            r(L::Varchar {
                len: Some(20),
                unicode: true
            })
            .native,
            "text"
        );
        assert_eq!(r(L::Blob).native, "blob");
        assert_eq!(
            r(L::Timestamp {
                precision: Some(6),
                tz: false
            })
            .notes[0]
                .code,
            IssueCode::TimeZoneLoss
        );
        assert_eq!(r(L::Json { binary: true }).native, "text");
        assert_eq!(
            r(L::Array {
                of: Box::new(L::Text { unicode: true })
            })
            .native,
            "text[]"
        );
        assert_eq!(
            r(L::Array {
                of: Box::new(L::Json { binary: true })
            })
            .native,
            "text"
        );
        // Why a list becomes its JSON text: whole sentences, names only in
        // their placeholders.
        let note = |l: L| r(L::Array { of: Box::new(l) }).notes[0].message.clone();
        assert_eq!(
            note(L::Json { binary: true }),
            "Los elementos del arreglo no quedan tal cual en Weaviate: el arreglo queda como su texto JSON."
        );
        assert_eq!(
            note(L::Blob),
            "Weaviate no tiene listas de blob: el arreglo queda como su texto JSON."
        );
        assert_eq!(r(v(Some(4), E::F32)).native, "vector(4)");
        assert_eq!(r(v(None, E::F32)).native, "vector");
        let half = r(v(Some(3), E::F16));
        assert_eq!(
            (half.native.as_str(), half.notes[0].severity),
            ("vector(3)", Severity::Info)
        );
        assert_eq!(r(v(Some(3), E::F64)).notes[0].severity, Severity::Loss);
        let sparse = r(L::Vector {
            dims: Some(10),
            element: E::F32,
            sparse: true,
        });
        assert_eq!(
            (sparse.native.as_str(), sparse.notes[0].severity),
            ("text", Severity::Warning)
        );
        assert_eq!(
            r(L::Other {
                native: "hstore".into()
            })
            .native,
            "text"
        );
    }

    #[test]
    fn names_as_weaviate_writes_them() {
        assert_eq!(graphql_name("zz_docs", true, "C"), "Zz_docs");
        assert_eq!(graphql_name("my-docs 2", true, "C"), "My_docs_2");
        assert_eq!(graphql_name("2024_sales", true, "C"), "C2024_sales");
        assert_eq!(graphql_name("_x", true, "C"), "C_x");
        assert_eq!(graphql_name("Title", false, "p"), "title");
        assert_eq!(graphql_name("unit price", false, "p"), "unit_price");
        assert_eq!(graphql_name("1st", false, "p"), "_1st");
        assert_eq!(graphql_name("ñ", false, "p"), "p");
    }

    #[test]
    fn vector_indexes_in_weaviates_terms() {
        let d = Weaviate;
        let ix =
            |algorithm: Option<&str>, metric: Option<&str>, params: &[(&str, &str)]| VectorIndex {
                algorithm: algorithm.map(str::to_string),
                metric: metric.map(str::to_string),
                params: params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            };
        let ctx = VectorIndexCtx {
            column: Some(&v(Some(4), E::F32)),
            target_driver: Some("weaviate"),
        };
        let m = d
            .vector_index(
                &ix(
                    Some("hnsw"),
                    Some("cosine"),
                    &[
                        ("m", "24"),
                        ("ef_construction", "80"),
                        ("quantization", "int8"),
                    ],
                ),
                &ctx,
            )
            .unwrap();
        assert_eq!(m.index.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(m.index.metric.as_deref(), Some("cosine"));
        assert_eq!(m.index.params.get("m").map(String::as_str), Some("24"));
        assert_eq!(
            m.index.params.get("quantization").map(String::as_str),
            Some("sq")
        );
        assert!(m.notes.is_empty(), "{:?}", m.notes);
        let m = d
            .vector_index(&ix(Some("ivfflat"), Some("l2"), &[("lists", "100")]), &ctx)
            .unwrap();
        assert_eq!(m.index.algorithm.as_deref(), Some("hnsw"));
        assert!(
            m.notes.iter().any(|n| n.contains("ivfflat"))
                && m.notes.iter().any(|n| n.contains("l2-squared"))
        );
        assert_eq!(
            d.vector_index(&ix(Some("flat"), Some("ip"), &[("m", "8")]), &ctx)
                .unwrap()
                .index
                .params
                .len(),
            0
        );
        assert_eq!(
            d.vector_index(&ix(Some("dynamic"), Some("hamming"), &[]), &ctx)
                .unwrap()
                .index
                .algorithm
                .as_deref(),
            Some("dynamic")
        );
        assert!(d
            .vector_index(&ix(None, Some("jaccard"), &[]), &ctx)
            .is_err());
        let sparse = VectorIndexCtx {
            column: Some(&L::Vector {
                dims: Some(10),
                element: E::F32,
                sparse: true,
            }),
            target_driver: Some("weaviate"),
        };
        assert!(d.vector_index(&ix(None, None, &[]), &sparse).is_err());
    }
}
