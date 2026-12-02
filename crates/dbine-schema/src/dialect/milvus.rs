//! Milvus: a collection is the table and an entity is a row, as the driver
//! reads one (`table_schema`) and writes one (`table_ddl`):
//!
//! - Fields with Milvus's types: `Bool`, `Int8` … `Int64`, `Float`,
//!   `Double`, `VarChar(n)` (n bytes, up to 65,535), `JSON`,
//!   `Array(VarChar(32), 8)` (its elements' type and how many, up to
//!   4,096), `Timestamptz` and `Geometry`; the vectors `FloatVector(n)`,
//!   `Float16Vector(n)`, `BFloat16Vector(n)`, `Int8Vector(n)`,
//!   `BinaryVector(n)` (n bits, a multiple of 8) and `SparseFloatVector`.
//! - One primary key, an `Int64` or `VarChar` field; auto-increment is
//!   `autoID`. A field may be the partition key or the clustering key
//!   (`partition_key`, `clustering_key`), one of each per collection.
//! - A collection has at least one vector, and every vector its index:
//!   Milvus loads no collection with an unindexed one.
//!
//! Decisions from other engines:
//!
//! - **Types.** Integers keep their size (an unsigned one takes the next
//!   signed size), whole decimals of up to 18 digits are `Int64` and other
//!   numbers `Double`. Text is `VarChar`, whose limit Milvus counts in
//!   bytes of UTF-8: n characters take `VarChar(4n)`, the most they can
//!   take, up to 65,535 (longer or unbounded text may not fit, said).
//!   Timestamps are `Timestamptz` (microseconds; one without a zone is
//!   taken in the collection's, UTC). Dates (`YYYY-MM-DD`), times,
//!   intervals, UUIDs, binaries (as `0x…` hex), enums and sets are text.
//!   JSON and maps are `JSON`; a list of what an `Array` holds is an
//!   `Array` of up to 4,096 elements, a list of anything else JSON.
//! - **The primary key.** A key of one integer column (or whole decimal)
//!   is an `Int64` key; of one text column (a UUID, a code) a `VarChar`
//!   key; both keep their names. An auto-increment key is `autoID`, and the
//!   collection takes given keys too (`allow_insert_auto_id`), so a copy
//!   keeps the source's and new entities get one from Milvus. Any other key
//!   (of several columns, or of another type), or none, gives way to a new
//!   `Int64` key Milvus makes (`autoID`), named `id` (`pk` when `id` is
//!   taken): the old key's columns stay as fields, indexed one by one, and
//!   copying again duplicates the entities. Milvus makes only the key: any
//!   other auto-increment column is a plain field.
//! - **Vectors** keep their size and element where Milvus has it (float32,
//!   float16, bfloat16, int8, bits); the rest are float32 (a loss for
//!   float64 and int32; uint8's values fit). Bits whose count isn't a
//!   multiple of 8 are a `FloatVector` of 0 and 1. A sparse vector is a
//!   `SparseFloatVector`, without its dimension; its positions count from
//!   0 (the copy renumbers pgvector's, which count from 1). A vector without
//!   a dimension is JSON. A collection left without a vector gets one,
//!   `vector`, a `FloatVector(768)` (the designer's default) that accepts
//!   nulls and stays empty in the copied entities.
//! - **Vector indexes**: HNSW (`m`, `ef_construction`), IVF_FLAT (`lists`),
//!   FLAT, DiskANN, ScaNN and AUTOINDEX, by `cosine`, `l2` or `ip`; bits by
//!   `hamming` or `jaccard` (BIN_FLAT, BIN_IVF_FLAT or AUTOINDEX, the binary
//!   indexes the driver writes); int8 vectors only with HNSW; sparse ones by
//!   `ip`, with SPARSE_INVERTED_INDEX. Quantization in 8 bits is HNSW_SQ or
//!   IVF_SQ8. Milvus keeps the vectors as they come with every distance
//!   (checked on 2.6 and 3.0: a cosine index doesn't normalize them). One
//!   index per vector: a vector without one gets AUTOINDEX with `l2`, as
//!   the driver does (`hamming` for bits, `ip` for sparse vectors), said.
//! - **Scalar indexes** are of one field, never unique: an index of several
//!   columns becomes one per field. A JSON field isn't indexed whole
//!   (Milvus indexes a path of it, cast to a type).
//! - **Names**: letters, digits and `_`, not starting with a digit, as
//!   Milvus takes them; any other character becomes `_`.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::{parse, TypeSpec};
use dbine_driver::vector::{metric, param};
use dbine_driver::{ColumnDef, IndexDef, KeyDef, TableSchema, VectorElement as E, VectorIndex};
use std::collections::{BTreeMap, HashSet};

/// The longest `VarChar`, in bytes.
const MAX_VARCHAR: u32 = 65_535;

/// The most elements an `Array` holds.
const MAX_CAPACITY: u32 = 4_096;

/// The longest name of a collection, field or index, in bytes.
const MAX_NAME: usize = 255;

/// What an `Array` holds.
const ARRAY_ELEMENTS: &[&str] = &[
    "Bool", "Int8", "Int16", "Int32", "Int64", "Float", "Double", "VarChar",
];

/// The dimension of the vector a collection without one gets: the
/// designer's default.
const PLACEHOLDER_DIMS: u32 = 768;

/// The collection property that lets an `autoID` collection take given
/// keys too.
const GIVEN_KEYS: &str = "allow_insert_auto_id";

/// Milvus's own names for the indexes of float vectors.
const DENSE_INDEXES: &[&str] = &[
    "autoindex",
    "flat",
    "ivf_flat",
    "ivf_sq8",
    "ivf_pq",
    "ivf_rabitq",
    "hnsw",
    "hnsw_sq",
    "hnsw_pq",
    "hnsw_prq",
    "diskann",
    "scann",
];

pub struct Milvus;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: Milvus = Milvus;
    (driver_id == "milvus").then_some(&D as &dyn Dialect)
}

/// A name Milvus takes for a collection, a field or an index: letters,
/// digits and `_`, not starting with a digit, up to 255; any other
/// character becomes `_`. `fallback` for an empty one.
fn milvus_name(name: &str, fallback: &str) -> String {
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
    if s.is_empty() {
        return fallback.to_string();
    }
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    s.truncate(MAX_NAME);
    s
}

/// `base`, or `base_2`, `base_3`… : the first that `taken` doesn't have
/// (without case).
fn free_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    let mut cut = base.len().min(MAX_NAME - 6);
    while !base.is_char_boundary(cut) {
        cut -= 1;
    }
    let stem = &base[..cut];
    (2..)
        .map(|i| format!("{stem}_{i}"))
        .find(|n| !taken(n))
        .unwrap_or_default()
}

fn free_index_name(indexes: &[IndexDef], base: &str) -> String {
    free_name(base, |n| {
        indexes.iter().any(|i| i.name.eq_ignore_ascii_case(n))
    })
}

fn free_column_name(t: &TableSchema, candidates: &[&str]) -> String {
    let taken = |n: &str| t.columns.iter().any(|c| c.name.eq_ignore_ascii_case(n));
    candidates
        .iter()
        .find(|n| !taken(n))
        .map(|n| n.to_string())
        .unwrap_or_else(|| free_name(candidates[candidates.len() - 1], taken))
}

/// What a vector of another engine is in Milvus.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Float,
    Half,
    BHalf,
    Int8,
    /// Bits, packed: a `BinaryVector`.
    Binary,
    /// Bits Milvus can't pack (not a multiple of 8): a `FloatVector` of 0
    /// and 1.
    BitsAsFloat,
    Sparse,
    /// No dimension: JSON.
    NoDims,
}

fn kind_of(t: &L) -> Option<Kind> {
    let L::Vector {
        dims,
        element,
        sparse,
    } = t
    else {
        return None;
    };
    Some(match (sparse, dims, element) {
        (true, _, _) => Kind::Sparse,
        (_, None, _) => Kind::NoDims,
        (_, _, E::F16) => Kind::Half,
        (_, _, E::Bf16) => Kind::BHalf,
        (_, _, E::I8) => Kind::Int8,
        (_, Some(n), E::Bit) if n % 8 == 0 => Kind::Binary,
        (_, _, E::Bit) => Kind::BitsAsFloat,
        _ => Kind::Float,
    })
}

/// What storing `e` as float32 does to its values (`None`: nothing, or
/// Milvus has the element).
fn as_float32(e: E, sparse: bool) -> Option<(Severity, IssueCode, &'static str)> {
    use IssueCode::*;
    use Severity::*;
    Some(match e {
        E::F32 | E::Other => return None,
        E::F64 => (Loss, PrecisionLoss, "Milvus guarda los vectores en float32: los valores de 64 bits pierden precisión."),
        E::I32 => (Loss, PrecisionLoss, "Vector de enteros de 32 bits como float32: los valores pasados de 16777216 (2^24) se redondean."),
        _ if sparse => (Info, TypeChanged, "Vector disperso con valores float32 (los valores no cambian)."),
        E::U8 => (Info, TypeChanged, "Vector de enteros de 8 bits sin signo como FloatVector: Milvus no tiene uint8 (Int8Vector va de -128 a 127); los valores no cambian."),
        _ => return None,
    })
}

fn render_vector(t: &L) -> Rendered {
    use IssueCode::*;
    use Severity::*;
    let L::Vector { dims, element, .. } = t else {
        return Rendered::exact("JSON");
    };
    let n = dims.unwrap_or_default();
    let with_element = |r: Rendered, sparse: bool| match as_float32(*element, sparse) {
        Some((sev, code, msg)) => r.with(sev, code, msg),
        None => r,
    };
    match kind_of(t).unwrap_or(Kind::NoDims) {
        Kind::Sparse => {
            let r = Rendered::exact("SparseFloatVector");
            let r = match dims {
                Some(n) => r.with(Info, TypeChanged, format!("Milvus no fija la dimensión de los vectores dispersos: queda SparseFloatVector, sin la dimensión {n}.")),
                None => r,
            };
            // What Milvus refuses, which other engines take.
            with_element(r, true).with(
                Warning,
                TypeChanged,
                "Milvus no acepta valores negativos en un vector disperso, ni posiciones desde 4294967295: si una fila tiene alguno, la copia se detiene ahí.",
            )
        }
        Kind::NoDims => Rendered::exact("JSON").with(
            Warning,
            TypeApproximated,
            format!(
                "{}: Milvus necesita la dimensión del vector; queda JSON (una lista de números), sin índice vectorial.",
                t.describe()
            ),
        ),
        Kind::Half => Rendered::exact(format!("Float16Vector({n})")),
        Kind::BHalf => Rendered::exact(format!("BFloat16Vector({n})")),
        Kind::Int8 => Rendered::exact(format!("Int8Vector({n})")),
        Kind::Binary => Rendered::exact(format!("BinaryVector({n})")),
        Kind::BitsAsFloat => Rendered::exact(format!("FloatVector({n})")).with(Warning, TypeApproximated, format!("Milvus guarda los vectores binarios de a 8 bits, y {n} no es múltiplo de 8: queda FloatVector({n}), con un 0 o un 1 por dimensión.")),
        Kind::Float => with_element(Rendered::exact(format!("FloatVector({n})")), false),
    }
}

/// `VarChar(n)` for text of `n` bytes at most (ASCII text: dates, UUIDs,
/// hex…).
fn varchar_bytes(n: u32) -> Rendered {
    Rendered::exact(format!("VarChar({})", n.clamp(1, MAX_VARCHAR)))
}

/// `VarChar` for text of up to `chars` characters (`None`: any length).
/// Milvus counts the limit in bytes of UTF-8: n characters take 4n at most.
fn varchar(chars: Option<u32>) -> Rendered {
    use IssueCode::*;
    use Severity::*;
    let widest = || varchar_bytes(MAX_VARCHAR);
    match chars.map(|n| n.max(1)) {
        Some(n) if n <= MAX_VARCHAR / 4 => {
            let b = n * 4;
            varchar_bytes(b).with(Info, TypeChanged, format!("Milvus cuenta el largo de VarChar en bytes (UTF-8): hasta {n} caracteres son VarChar({b}), lo que ocupan en el peor caso."))
        }
        Some(n) if n <= MAX_VARCHAR => widest().with(Warning, LengthLoss, format!("Milvus cuenta el largo de VarChar en bytes (UTF-8), hasta 65.535: un texto de {n} caracteres con letras de más de un byte puede no entrar.")),
        Some(n) => widest().with(Loss, LengthLoss, format!("Milvus guarda hasta 65.535 bytes en un VarChar; el origen admite {n} caracteres.")),
        None => widest().with(Loss, LengthLoss, "Milvus guarda hasta 65.535 bytes en un VarChar: un texto más largo no entra."),
    }
}

/// A binary value goes as its `0x…` hex text: two characters a byte.
fn binary(len: Option<u32>) -> Rendered {
    use IssueCode::*;
    use Severity::*;
    match len.map(|n| n.saturating_mul(2).saturating_add(2)) {
        Some(n) if n <= MAX_VARCHAR => varchar_bytes(n).with(Warning, TypeApproximated, "Milvus no tiene binarios: el valor va como texto hexadecimal (0x…)."),
        _ => varchar_bytes(MAX_VARCHAR).with(Loss, LengthLoss, "Milvus no tiene binarios: el valor va como texto hexadecimal (0x…), y un VarChar guarda hasta 65.535 bytes (32.766 del valor)."),
    }
}

/// The type's name without its parameters: `VarChar(200)` → `VarChar`.
fn head(native: &str) -> &str {
    native.split('(').next().unwrap_or_default().trim()
}

/// What a field of the target is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Field {
    /// `Int8` … `Int64`.
    Int,
    /// `VarChar(n)`.
    VarChar,
    Json,
    /// A float, float16, bfloat16 or int8 vector.
    Dense,
    Binary,
    Sparse,
    /// Any other type Milvus has (`Bool`, `Double`, `Array`, `Timestamptz`…).
    Scalar,
    /// A type Milvus doesn't have.
    Unknown,
    /// Not a field of the collection.
    Missing,
}

impl Field {
    fn is_vector(self) -> bool {
        matches!(self, Field::Dense | Field::Binary | Field::Sparse)
    }
}

fn field_kind(native: &str) -> Field {
    match Milvus.parse_type(&parse(native)) {
        L::Int { .. } => Field::Int,
        L::Varchar { .. } => Field::VarChar,
        L::Json { .. } => Field::Json,
        L::Vector { sparse: true, .. } => Field::Sparse,
        L::Vector {
            element: E::Bit, ..
        } => Field::Binary,
        L::Vector { .. } => Field::Dense,
        L::Other { .. } => Field::Unknown,
        _ => Field::Scalar,
    }
}

fn field(t: &TableSchema, col: &str) -> Field {
    t.columns
        .iter()
        .find(|c| c.name == col)
        .map_or(Field::Missing, |c| field_kind(&c.data_type))
}

/// Renames column `from` to `to`, and the key and indexes that name it.
fn rename_column(t: &mut TableSchema, from: &str, to: &str) {
    let is = |c: &mut String| {
        if c == from {
            *c = to.to_string();
        }
    };
    t.columns.iter_mut().for_each(|c| is(&mut c.name));
    if let Some(k) = &mut t.primary_key {
        k.columns.iter_mut().for_each(is);
    }
    for ix in &mut t.indexes {
        ix.columns
            .iter_mut()
            .chain(ix.include.iter_mut())
            .for_each(is);
    }
}

/// The collection's and its fields' names, as Milvus takes them.
fn names(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    let name = milvus_name(&t.name, "coleccion");
    if name != t.name {
        report.push(
            Info,
            IdentifierRenamed,
            table,
            Some(table),
            format!("Nombre de colección válido para Milvus: «{name}»."),
        );
        t.name = name;
    }
    // The valid names first: a renamed field doesn't take one of them.
    let mut taken: HashSet<String> = t
        .columns
        .iter()
        .filter(|c| milvus_name(&c.name, "campo") == c.name)
        .map(|c| c.name.to_ascii_lowercase())
        .collect();
    let mut renames = Vec::new();
    for c in &t.columns {
        let base = milvus_name(&c.name, "campo");
        if base == c.name {
            continue;
        }
        let to = free_name(&base, |n| taken.contains(&n.to_ascii_lowercase()));
        taken.insert(to.to_ascii_lowercase());
        renames.push((c.name.clone(), to));
    }
    for (from, to) in renames {
        rename_column(t, &from, &to);
        report.push(
            Info,
            IdentifierRenamed,
            table,
            Some(&from),
            format!("«{from}» no es un nombre de campo válido en Milvus (letras, dígitos y _, sin empezar con un dígito): pasa a llamarse «{to}»."),
        );
    }
}

/// The indexes' names, as Milvus takes them and unique.
fn index_names(t: &mut TableSchema, table: &str, report: &mut Report) {
    let mut taken: HashSet<String> = HashSet::new();
    for ix in &mut t.indexes {
        let fallback = ix.columns.first().map_or("indice", String::as_str);
        let base = milvus_name(&ix.name, fallback);
        let to = free_name(&base, |n| taken.contains(&n.to_ascii_lowercase()));
        taken.insert(to.to_ascii_lowercase());
        if to != ix.name {
            report.push(
                Severity::Info,
                IssueCode::IdentifierRenamed,
                table,
                Some(&ix.name),
                format!("Nombre de índice válido para Milvus: «{to}»."),
            );
            ix.name = to;
        }
    }
}

/// Lets an `autoID` collection take given keys too
/// (`allow_insert_auto_id`), so a copy keeps the source's.
fn take_given_keys(t: &mut TableSchema, table: &str, key: &str, report: &mut Report) {
    let mut props: serde_json::Map<String, serde_json::Value> = t
        .options
        .get("properties")
        .and_then(|p| serde_json::from_str(p).ok())
        .unwrap_or_default();
    if props.contains_key(GIVEN_KEYS) {
        return;
    }
    props.insert(GIVEN_KEYS.into(), "true".into());
    t.options.insert(
        "properties".into(),
        serde_json::Value::Object(props).to_string(),
    );
    report.push(
        Severity::Info,
        IssueCode::AutoIncrementChanged,
        table,
        Some(key),
        format!("«{key}» es autoID: Milvus genera la clave de cada entidad nueva, y la colección acepta además claves dadas (allow_insert_auto_id), así la copia guarda las del origen."),
    );
}

/// The primary key: one integer field (as `Int64`) or one `VarChar`
/// field; otherwise a new `Int64` key Milvus makes, and the old key's
/// fields returned, to be indexed.
fn primary_key(t: &mut TableSchema, table: &str, report: &mut Report) -> Vec<String> {
    use IssueCode::*;
    use Severity::*;
    let key = t.primary_key.take().map(|k| k.columns).unwrap_or_default();
    let kept = match key.as_slice() {
        [c] if matches!(field(t, c), Field::Int | Field::VarChar) => Some(c.clone()),
        _ => None,
    };
    let mut to_index = Vec::new();
    let name = match kept {
        Some(name) => {
            let col = t
                .columns
                .iter_mut()
                .find(|c| c.name == name)
                .expect("the key is a field");
            if head(&col.data_type).starts_with("Int") && col.data_type != "Int64" {
                report.push(
                    Info,
                    TypeChanged,
                    table,
                    Some(&name),
                    format!(
                        "La clave «{name}» pasa de {} a Int64: Milvus tiene claves Int64 o VarChar.",
                        col.data_type
                    ),
                );
                col.data_type = "Int64".into();
            }
            col.nullable = false;
            if let Some(d) = col.default_value.take() {
                report.push(
                    Warning,
                    DefaultDropped,
                    table,
                    Some(&name),
                    format!("Milvus no da valor por defecto a la clave primaria: «{d}» se deja."),
                );
            }
            if col.auto_increment {
                take_given_keys(t, table, &name, report);
            }
            name
        }
        None => {
            let name = free_column_name(t, &["id", "pk"]);
            to_index = key
                .iter()
                .filter(|c| matches!(field(t, c), Field::Int | Field::VarChar | Field::Scalar))
                .cloned()
                .collect();
            // Whole sentences per case, each translated as is.
            if key.is_empty() {
                report.push(
                    Info,
                    PrimaryKeyAdded,
                    table,
                    None,
                    format!("Milvus necesita una clave primaria: se agrega «{name}», Int64 que Milvus genera (autoID). Al copiar, cada fila recibe una clave nueva (copiar de nuevo duplica las entidades)."),
                );
            } else {
                let cols = key.join(", ");
                let note = if to_index.is_empty() {
                    format!("Milvus tiene una clave primaria de un solo campo, Int64 o VarChar, y la clave ({cols}) no lo es: sus columnas quedan como campos comunes. Se agrega «{name}», Int64 que Milvus genera (autoID). Al copiar, cada fila recibe una clave nueva (copiar de nuevo duplica las entidades).")
                } else {
                    format!("Milvus tiene una clave primaria de un solo campo, Int64 o VarChar, y la clave ({cols}) no lo es: sus columnas quedan como campos comunes, con un índice por campo. Se agrega «{name}», Int64 que Milvus genera (autoID). Al copiar, cada fila recibe una clave nueva (copiar de nuevo duplica las entidades).")
                };
                report.push(Warning, PrimaryKeyDropped, table, None, note);
            }
            t.columns.insert(
                0,
                ColumnDef {
                    name: name.clone(),
                    data_type: "Int64".into(),
                    nullable: false,
                    auto_increment: true,
                    ..Default::default()
                },
            );
            name
        }
    };
    // Milvus makes only the key.
    for c in t
        .columns
        .iter_mut()
        .filter(|c| c.auto_increment && c.name != name)
    {
        c.auto_increment = false;
        report.push(
            Warning,
            AutoIncrementDropped,
            table,
            Some(&c.name),
            format!(
                "Milvus genera solo la clave primaria (autoID): «{}» queda como campo común, y las entidades nuevas tienen que traer su valor.",
                c.name
            ),
        );
    }
    t.primary_key = Some(KeyDef {
        name: None,
        columns: vec![name],
    });
    to_index
}

/// The indexes Milvus makes: one vector index per vector, and scalar
/// indexes of one field each.
fn indexes(t: &mut TableSchema, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    super::couchdb::unique_to_plain(t, report, "Milvus");
    let mut kept: Vec<IndexDef> = Vec::new();
    for ix in std::mem::take(&mut t.indexes) {
        let name = ix.name.clone();
        if ix.vector.is_some() {
            let col = ix.columns.first().cloned().unwrap_or_default();
            // Each refusal a whole note, translated as is.
            let why = match field(t, &col) {
                _ if ix.columns.len() != 1 => Some(format!(
                    "El índice vectorial «{name}» no se crea: Milvus lo crea sobre un vector solo."
                )),
                f if f.is_vector()
                    && kept
                        .iter()
                        .any(|k| k.vector.is_some() && k.columns == ix.columns) =>
                {
                    Some(format!(
                        "El índice vectorial «{name}» no se crea: «{col}» ya tiene su índice vectorial, y Milvus crea uno por vector."
                    ))
                }
                f if f.is_vector() => None,
                _ => Some(format!(
                    "El índice vectorial «{name}» no se crea: Milvus lo crea sobre un vector, y «{col}» no lo es en el destino."
                )),
            };
            match why {
                None => kept.push(IndexDef {
                    unique: false,
                    filter: None,
                    include: Vec::new(),
                    ..ix
                }),
                Some(note) => report.push(Dropped, IndexDropped, table, Some(&name), note),
            }
            continue;
        }
        let several = ix.columns.len() > 1;
        if several {
            report.push(
                Info,
                IndexChanged,
                table,
                Some(&name),
                format!(
                    "Milvus indexa cada campo por separado: el índice «{name}» queda como uno por campo ({}).",
                    ix.columns.join(", ")
                ),
            );
        }
        for col in &ix.columns {
            let indexed = kept
                .iter()
                .any(|k| k.vector.is_none() && k.columns == [col.clone()]);
            let why = match field(t, col) {
                Field::Missing => Some((
                    Dropped,
                    format!("El índice «{name}» no se crea sobre «{col}»: «{col}» no es un campo de la colección."),
                )),
                f if f.is_vector() => Some((
                    Dropped,
                    format!("El índice «{name}» no se crea sobre «{col}»: «{col}» es un vector, y su índice es el vectorial."),
                )),
                // Milvus's own, with its path and type.
                Field::Json if ix.options.contains_key("json_cast_type") => None,
                Field::Json => Some((
                    Dropped,
                    format!("El índice «{name}» no se crea sobre «{col}»: Milvus indexa un campo JSON por una ruta y un tipo (json_path, json_cast_type), que el origen no dice."),
                )),
                _ if indexed => Some((
                    Info,
                    format!("El índice «{name}» no se crea sobre «{col}»: no hace falta, porque «{col}» ya tiene su índice."),
                )),
                _ => None,
            };
            match why {
                None => kept.push(IndexDef {
                    name: if several {
                        format!("{name}_{col}")
                    } else {
                        name.clone()
                    },
                    columns: vec![col.clone()],
                    unique: false,
                    filter: None,
                    include: Vec::new(),
                    vector: None,
                    ..ix.clone()
                }),
                Some((sev, note)) => report.push(sev, IndexDropped, table, Some(&name), note),
            }
        }
    }
    t.indexes = kept;
}

fn autoindex(name: String, column: String, metric: &str) -> IndexDef {
    IndexDef {
        name,
        columns: vec![column],
        vector: Some(VectorIndex {
            algorithm: Some("autoindex".into()),
            metric: Some(metric.into()),
            params: BTreeMap::new(),
        }),
        ..Default::default()
    }
}

/// The distance an index of a `kind` vector takes, from the one asked.
fn index_metric(
    kind: Kind,
    asked: Option<&str>,
    notes: &mut Vec<String>,
) -> Result<&'static str, String> {
    use metric::*;
    let unsaid = |to: &str| {
        format!("el origen no dice su distancia (la de su motor por defecto) y Milvus pide una: queda {to}")
    };
    Ok(match kind {
        Kind::Sparse => {
            if let Some(m) = asked.filter(|m| *m != IP) {
                notes.push(format!("Milvus busca los vectores dispersos por producto interno: la distancia «{m}» queda ip, y los vecinos pueden salir en otro orden"));
            }
            IP
        }
        Kind::Binary => match asked {
            Some(HAMMING) => HAMMING,
            Some(JACCARD) => JACCARD,
            Some(m @ (L2 | L1)) => {
                notes.push(format!(
                    "la distancia «{m}» queda hamming: entre bits ordena los vecinos igual"
                ));
                HAMMING
            }
            None => {
                notes.push(unsaid(HAMMING));
                HAMMING
            }
            Some(m) => {
                return Err(format!(
                    "Milvus compara los vectores binarios por hamming o jaccard, no por «{m}»"
                ))
            }
        },
        Kind::BitsAsFloat if matches!(asked, Some(HAMMING | L1)) => {
            notes.push(format!(
                "la distancia «{}» queda l2: entre los 0 y 1 de un vector de bits ordena los vecinos igual",
                asked.unwrap_or_default()
            ));
            L2
        }
        _ => match asked {
            Some(COSINE) => COSINE,
            Some(L2) => L2,
            Some(IP) => IP,
            None => {
                notes.push(unsaid(L2));
                L2
            }
            Some(m @ (HAMMING | JACCARD)) => {
                return Err(format!(
                    "Milvus tiene la distancia «{m}» solo para vectores binarios (de a 8 bits)"
                ))
            }
            Some(m) => {
                return Err(format!(
                    "Milvus no tiene la distancia «{m}» (tiene cosine, l2 e ip)"
                ))
            }
        },
    })
}

/// The index type of a `kind` vector, from the algorithm asked.
fn index_algorithm(kind: Kind, asked: Option<&str>, notes: &mut Vec<String>) -> String {
    let Some(a) = asked else {
        return "autoindex".into();
    };
    let to = |to: &str, note: Option<String>, notes: &mut Vec<String>| {
        notes.extend(note);
        to.to_string()
    };
    match kind {
        Kind::Sparse => match a {
            "autoindex" | "sparse_inverted_index" | "sparse_wand" => a.into(),
            _ => to("sparse_inverted_index", Some(format!("el algoritmo «{a}» queda SPARSE_INVERTED_INDEX, el índice de Milvus para vectores dispersos")), notes),
        },
        Kind::Binary => match a {
            "autoindex" | "bin_flat" | "bin_ivf_flat" | "hnsw" | "minhash_lsh" => a.into(),
            "flat" => "bin_flat".into(),
            _ if a.starts_with("ivf") => "bin_ivf_flat".into(),
            _ if a.contains("hnsw") => "hnsw".into(),
            _ => to("autoindex", Some(format!("el algoritmo «{a}» queda AUTOINDEX, sin sus parámetros: Milvus elige el índice de un vector binario")), notes),
        },
        Kind::Int8 => match a {
            "autoindex" | "hnsw" | "hnsw_sq" | "hnsw_pq" | "hnsw_prq" => a.into(),
            _ if a.contains("hnsw") => "hnsw".into(),
            _ => to("hnsw", Some(format!("el algoritmo «{a}» queda HNSW, sin sus parámetros: Milvus indexa los vectores Int8Vector con HNSW")), notes),
        },
        _ => match a {
            _ if DENSE_INDEXES.contains(&a) => a.into(),
            "ivfflat" | "ivf" => "ivf_flat".into(),
            _ if a.contains("hnsw") => "hnsw".into(),
            _ => to(
                "hnsw",
                Some(format!(
                    "el algoritmo «{a}» queda HNSW, sin sus parámetros"
                )),
                notes,
            ),
        },
    }
}

/// The index type with the quantization asked (`int8` and the like are
/// HNSW_SQ and IVF_SQ8, Milvus's 8-bit ones; it has no other).
fn quantize(kind: Kind, algorithm: String, asked: Option<&str>, notes: &mut Vec<String>) -> String {
    let Some(q) = asked.filter(|q| *q != "none") else {
        return algorithm;
    };
    let a = algorithm.as_str();
    // Quantized already.
    if a.ends_with("_sq") || a.ends_with("_pq") || a.ends_with("_prq") || a == "ivf_sq8" {
        return algorithm;
    }
    let eight = matches!(q, "int8" | "scalar" | "i8" | "sq8");
    let float = !matches!(kind, Kind::Binary | Kind::Sparse);
    let to = match a {
        _ if !(eight || q == "int4") || !float => None,
        "hnsw" => Some("hnsw_sq"),
        "ivf_flat" if kind != Kind::Int8 => Some("ivf_sq8"),
        _ => None,
    };
    match to {
        Some(to) => {
            if q == "int4" {
                notes.push("la cuantización int4 queda de 8 bits (SQ8): Milvus cuantiza los números en 8 bits".into());
            }
            to.into()
        }
        None => {
            notes.push(format!(
                "Milvus no tiene la cuantización «{q}» para este índice: queda sin cuantizar"
            ));
            algorithm
        }
    }
}

/// The build parameters `algorithm` takes from `v`: HNSW's `m` and
/// `ef_construction`, IVF's and ScaNN's `lists`.
fn index_params(
    algorithm: &str,
    v: &VectorIndex,
    notes: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let keys: &[&str] = if algorithm.starts_with("hnsw") {
        &[param::M, param::EF_CONSTRUCTION]
    } else if algorithm.starts_with("ivf") || algorithm == "bin_ivf_flat" || algorithm == "scann" {
        &[param::LISTS]
    } else {
        &[]
    };
    let mut out = BTreeMap::new();
    for k in keys {
        let Some(x) = v.params.get(*k).map(|x| x.trim()).filter(|x| !x.is_empty()) else {
            continue;
        };
        if x.parse::<u64>().is_ok() {
            out.insert(k.to_string(), x.to_string());
        } else {
            notes.push(format!(
                "«{k}» = «{x}» no es un número entero: queda el valor por defecto de Milvus"
            ));
        }
    }
    out
}

impl Dialect for Milvus {
    fn id(&self) -> &'static str {
        "milvus"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        let v = |element| L::Vector {
            dims: t.arg_u32(0),
            element,
            sparse: false,
        };
        match t.name.as_str() {
            "bool" => L::Bool,
            "int8" => L::int(1),
            "int16" => L::int(2),
            "int32" => L::int(4),
            "int64" => L::int(8),
            "float" => L::Float { bytes: 4 },
            "double" => L::Float { bytes: 8 },
            "varchar" => match t.arg_u32(0) {
                Some(n) => L::Varchar {
                    len: Some(n),
                    unicode: true,
                },
                // A dynamic key's type, as a sample shows it.
                None => L::Text { unicode: true },
            },
            // Milvus 3.0's long text.
            "text" | "string" => L::Text { unicode: true },
            "json" => L::Json { binary: true },
            "array" => L::Array {
                of: Box::new(match t.args.first() {
                    Some(e) => self.parse_type(&parse(e)),
                    None => L::Json { binary: true },
                }),
            },
            "timestamptz" => L::Timestamp {
                precision: Some(6),
                tz: true,
            },
            "geometry" => L::Geometry {
                kind: None,
                srid: None,
                geography: false,
            },
            "floatvector" => v(E::F32),
            "float16vector" => v(E::F16),
            "bfloat16vector" => v(E::Bf16),
            "int8vector" => v(E::I8),
            "binaryvector" => v(E::Bit),
            "sparsefloatvector" => L::Vector {
                dims: None,
                element: E::F32,
                sparse: true,
            },
            _ => L::Other {
                native: t.raw.clone(),
            },
        }
    }

    fn render_type(&self, t: &L) -> Rendered {
        use IssueCode::*;
        use Severity::*;
        let ex = Rendered::exact;
        match t {
            L::Vector { .. } => render_vector(t),
            L::Bool => ex("Bool"),
            L::Int { bytes, unsigned } => match L::signed_bytes_for(*bytes, *unsigned) {
                0..=1 => ex("Int8"),
                2 => ex("Int16"),
                3..=4 => ex("Int32"),
                5..=8 => ex("Int64"),
                _ if *unsigned && *bytes == 8 => ex("Int64").with(Loss, RangeLoss, "Entero sin signo de 8 bytes como Int64: los valores pasados de 9223372036854775807 no entran."),
                _ => ex("Double").with(Loss, RangeLoss, "Entero de más de 8 bytes como Double: pierde precisión pasados los 15 dígitos."),
            },
            L::Decimal { precision: Some(p), scale: Some(0) | None } if *p <= 18 => ex("Int64"),
            L::Decimal { precision: Some(p), .. } if *p <= 15 => ex("Double").with(Info, TypeChanged, "Milvus no tiene decimales exactos: Double (coma flotante de 64 bits), exacto hasta 15 dígitos."),
            L::Decimal { .. } => ex("Double").with(Loss, PrecisionLoss, "Milvus no tiene decimales exactos: Double (coma flotante de 64 bits) pierde precisión pasados los 15 dígitos."),
            L::Float { bytes } if *bytes <= 4 => ex("Float"),
            L::Float { .. } => ex("Double"),
            L::Money => ex("Double").with(Info, TypeChanged, "Moneda como Double (coma flotante)."),
            L::Char { len, .. } => varchar(Some(len.unwrap_or(1))),
            L::Varchar { len, .. } => varchar(*len),
            L::Text { .. } => varchar(None),
            L::Binary { len } | L::Varbinary { len } => binary(*len),
            L::Blob => binary(None),
            L::Bit { len } => varchar_bytes(len.unwrap_or(MAX_VARCHAR)).with(Warning, TypeApproximated, "Cadena de bits como texto de 0 y 1."),
            L::Date => ex("Timestamptz").with(Info, TypeChanged, "Milvus no tiene fechas sin hora: queda Timestamptz, con cada fecha a la medianoche UTC (2024-01-31 es 2024-01-31T00:00:00Z)."),
            L::Time { .. } => varchar_bytes(32).with(Warning, TypeApproximated, "Milvus no tiene hora del día: queda VarChar(32) con su texto (HH:MM:SS)."),
            L::Timestamp { precision, tz } => {
                let r = ex("Timestamptz");
                let r = match precision {
                    Some(p) if *p > 6 => r.with(Loss, PrecisionLoss, format!("Timestamptz guarda microsegundos: se pierden {} decimales de segundo.", p - 6)),
                    _ => r,
                };
                if *tz {
                    r
                } else {
                    r.with(Warning, TimeZoneLoss, "Timestamptz es un instante: la fecha y hora sin zona se toma en la zona de la colección (UTC, si no se cambia).")
                }
            }
            L::Interval => varchar_bytes(64).with(Warning, TypeApproximated, "Milvus no tiene intervalos: queda VarChar(64) con su texto."),
            L::Year => ex("Int16").with(Info, TypeChanged, "Año como Int16."),
            L::Uuid => varchar_bytes(36).with(Info, TypeChanged, "Milvus no tiene UUID: queda VarChar(36) con su texto."),
            L::Json { .. } | L::Map { .. } => ex("JSON"),
            L::Xml => varchar_bytes(MAX_VARCHAR).with(Loss, LengthLoss, "XML como VarChar(65535): Milvus guarda hasta 65.535 bytes, un documento más largo no entra."),
            L::Enum { values } => {
                let n = values.iter().map(|v| v.len() as u32).max().unwrap_or(1);
                varchar_bytes(n).with(Info, TypeApproximated, format!("Enumerado como VarChar. Valores: {}.", values.join(", ")))
            }
            L::Set { values } => {
                let n = values.iter().map(|v| v.len() as u32).sum::<u32>()
                    + (values.len() as u32).saturating_sub(1);
                varchar_bytes(n).with(Info, TypeChanged, "Conjunto como VarChar: sus valores separados por comas.")
            }
            L::Array { of } => {
                let inner = self.render_type(of);
                if ARRAY_ELEMENTS.contains(&head(&inner.native)) {
                    Rendered {
                        native: format!("Array({}, {MAX_CAPACITY})", inner.native),
                        notes: inner.notes,
                    }
                    .with(Warning, LengthLoss, "Milvus fija cuántos elementos lleva un Array: queda 4096, el máximo; un arreglo más largo no entra.")
                } else {
                    ex("JSON").with(Info, TypeChanged, format!("{}: Milvus no tiene Array de {}; queda JSON.", t.describe(), inner.native))
                }
            }
            L::Geometry { srid: Some(n), .. } if *n != 4326 => ex("Geometry").with(Warning, TypeApproximated, format!("Milvus guarda la geometría como WKT, sin SRID: se quita el SRID {n} y las coordenadas quedan en ese sistema, así que las distancias de ST_DWITHIN se miden en sus unidades.")),
            L::Geometry { .. } => ex("Geometry").with(Info, TypeApproximated, "Milvus guarda la geometría como WKT, sin SRID: los valores van como ese texto (POINT (1 2)), y el SRID 4326 se quita."),
            L::Inet => varchar_bytes(64),
            L::MacAddr => varchar_bytes(32),
            L::RowVersion => varchar_bytes(64).with(Warning, TypeApproximated, "No hay versión de fila automática: el valor se copia como texto y no se actualiza solo."),
            L::Other { native } => Rendered::exact(native.clone()),
        }
    }

    /// What the driver takes as a field's default: a number, a boolean or
    /// a quoted text, for a field of that type. Milvus has no functions as
    /// defaults (`now()`, a new UUID), nor defaults for JSON.
    fn render_default(&self, d: &DefaultValue, ty: &L) -> Option<String> {
        let native = self.render_type(ty).native;
        match (d, head(&native)) {
            (DefaultValue::Number(n), "Int8" | "Int16" | "Int32" | "Int64") => {
                n.parse::<i64>().ok().map(|_| n.clone())
            }
            (DefaultValue::Number(n), "Float" | "Double") => {
                serde_json::from_str::<serde_json::Number>(n)
                    .ok()
                    .map(|_| n.clone())
            }
            (DefaultValue::Number(s) | DefaultValue::Text(s), "VarChar") => Some(format!("'{s}'")),
            (DefaultValue::Bool(b), "Bool") => Some(b.to_string()),
            _ => None,
        }
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            // Vector indexes and scalar ones (see `finalize`).
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            // `autoID`, on the key (see `finalize`).
            auto_increment: true,
            defaults: true,
            nullability: true,
            // The collection's description (a field's, the REST API
            // doesn't take: see `finalize`).
            comments: true,
            max_identifier: MAX_NAME,
            // Milvus keeps names as written. As in the other JSON engines,
            // the upper-case names of Oracle or Db2 are folded; mixed case
            // stays.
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
        names(t, &table, report);
        // `collections/create` takes no field's description.
        for c in t.columns.iter_mut().filter(|c| c.comment.is_some()) {
            c.comment = None;
            report.push(
                Info,
                CommentDropped,
                &table,
                Some(&c.name),
                "La API REST de Milvus no guarda la descripción de un campo: se crea sin ella.",
            );
        }
        let key_fields = primary_key(t, &table, report);
        indexes(t, &table, report);
        // The old key's fields, when they aren't the key: findable by
        // their old key.
        for col in key_fields {
            if t.indexes
                .iter()
                .any(|i| i.vector.is_none() && i.columns == [col.clone()])
            {
                continue;
            }
            let name = free_index_name(&t.indexes, &col);
            t.indexes.push(IndexDef {
                name,
                columns: vec![col],
                ..Default::default()
            });
        }
        // Milvus loads no collection with a vector without an index:
        // AUTOINDEX with l2, as the driver writes it (hamming for bits,
        // inner product for sparse vectors).
        let bare: Vec<(String, Field)> = t
            .columns
            .iter()
            .map(|c| (c.name.clone(), field_kind(&c.data_type)))
            .filter(|(c, f)| {
                f.is_vector()
                    && !t
                        .indexes
                        .iter()
                        .any(|i| i.vector.is_some() && i.columns == [c.clone()])
            })
            .collect();
        for (col, f) in bare {
            // A whole note per metric, each translated as is.
            let (m, note) = match f {
                Field::Binary => (metric::HAMMING, format!("«{col}» no tiene índice vectorial, y Milvus no carga una colección con un vector sin índice: queda AUTOINDEX con hamming.")),
                Field::Sparse => (metric::IP, format!("«{col}» no tiene índice vectorial, y Milvus no carga una colección con un vector sin índice: queda AUTOINDEX con ip (producto interno, con el que Milvus busca los vectores dispersos).")),
                _ => (metric::L2, format!("«{col}» no tiene índice vectorial, y Milvus no carga una colección con un vector sin índice: queda AUTOINDEX con l2 (distancia euclídea).")),
            };
            report.push(Warning, IndexChanged, &table, Some(&col), note);
            let name = free_index_name(&t.indexes, &col);
            t.indexes.push(autoindex(name, col, m));
        }
        // Milvus needs a vector in every collection.
        if !t
            .columns
            .iter()
            .any(|c| field_kind(&c.data_type).is_vector())
        {
            let name = free_column_name(t, &["vector"]);
            let ty = format!("FloatVector({PLACEHOLDER_DIMS})");
            report.push(
                Warning,
                TableChanged,
                &table,
                None,
                format!("Milvus necesita al menos un vector por colección, y «{table}» no tiene ninguno: se agrega «{name}», {ty} que acepta nulos (las entidades copiadas lo dejan vacío), con AUTOINDEX y l2."),
            );
            t.columns.push(ColumnDef {
                name: name.clone(),
                data_type: ty,
                nullable: true,
                ..Default::default()
            });
            let ix = free_index_name(&t.indexes, &name);
            t.indexes.push(autoindex(ix, name, metric::L2));
        }
        index_names(t, &table, report);
    }

    /// Another engine's vector index in Milvus's terms (see the module's
    /// docs), by what its column is here: a float, int8, binary or sparse
    /// vector, or none (no dimension).
    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        let kind = match ctx.column {
            Some(c @ L::Vector { .. }) => kind_of(c).unwrap_or(Kind::Float),
            None => Kind::Float,
            Some(_) => return Err("su columna no es un vector en Milvus".into()),
        };
        if kind == Kind::NoDims {
            return Err("Milvus necesita la dimensión del vector".into());
        }
        let lower = |s: Option<&String>| {
            s.map(|x| x.trim().to_ascii_lowercase())
                .filter(|x| !x.is_empty())
        };
        let mut notes = Vec::new();
        let metric = index_metric(kind, lower(v.metric.as_ref()).as_deref(), &mut notes)?;
        let algorithm = index_algorithm(kind, lower(v.algorithm.as_ref()).as_deref(), &mut notes);
        let algorithm = quantize(
            kind,
            algorithm,
            lower(v.params.get(param::QUANTIZATION)).as_deref(),
            &mut notes,
        );
        let params = index_params(&algorithm, v, &mut notes);
        let mut m = VectorIndexMapping::new(
            None,
            VectorIndex {
                algorithm: Some(algorithm),
                metric: Some(metric.into()),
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

    fn sp(dims: Option<u32>, element: E) -> L {
        L::Vector {
            dims,
            element,
            sparse: true,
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

    fn on<'a>(column: &'a L) -> VectorIndexCtx<'a> {
        VectorIndexCtx {
            column: Some(column),
            target_driver: Some("milvus"),
        }
    }

    #[test]
    fn parses_the_driver_s_types() {
        let p = |s: &str| Milvus.parse_type(&parse(s));
        assert_eq!(p("Bool"), L::Bool);
        assert_eq!(p("Int8"), L::int(1));
        assert_eq!(p("Int16"), L::int(2));
        assert_eq!(p("Int32"), L::int(4));
        assert_eq!(p("Int64"), L::int(8));
        assert_eq!(p("Float"), L::Float { bytes: 4 });
        assert_eq!(p("Double"), L::Float { bytes: 8 });
        assert_eq!(
            p("VarChar(200)"),
            L::Varchar {
                len: Some(200),
                unicode: true
            }
        );
        // A dynamic key's type, as a sample shows it: text of any length.
        assert_eq!(p("VarChar"), L::Text { unicode: true });
        assert_eq!(p("Text"), L::Text { unicode: true });
        assert_eq!(p("JSON"), L::Json { binary: true });
        assert_eq!(
            p("Array(VarChar(32), 8)"),
            L::Array {
                of: Box::new(L::Varchar {
                    len: Some(32),
                    unicode: true
                })
            }
        );
        assert_eq!(
            p("Array(Int64, 16)"),
            L::Array {
                of: Box::new(L::int(8))
            }
        );
        assert_eq!(
            p("Timestamptz"),
            L::Timestamp {
                precision: Some(6),
                tz: true
            }
        );
        assert_eq!(
            p("Geometry"),
            L::Geometry {
                kind: None,
                srid: None,
                geography: false
            }
        );
        // Every vector, with its dimension (bits, for a binary one).
        assert_eq!(p("FloatVector(768)"), v(Some(768), E::F32));
        assert_eq!(p("Float16Vector(3)"), v(Some(3), E::F16));
        assert_eq!(p("BFloat16Vector(3)"), v(Some(3), E::Bf16));
        assert_eq!(p("Int8Vector(4)"), v(Some(4), E::I8));
        assert_eq!(p("BinaryVector(16)"), v(Some(16), E::Bit));
        assert_eq!(p("SparseFloatVector"), sp(None, E::F32));
        assert_eq!(
            p("gizmo"),
            L::Other {
                native: "gizmo".into()
            }
        );
    }

    #[test]
    fn renders_every_variant() {
        let r = |t: L| Milvus.render_type(&t).native;
        assert_eq!(r(L::Bool), "Bool");
        assert_eq!(r(L::int(1)), "Int8");
        assert_eq!(r(L::int(2)), "Int16");
        assert_eq!(r(L::int(3)), "Int32");
        assert_eq!(r(L::int(4)), "Int32");
        assert_eq!(r(L::int(8)), "Int64");
        // Unsigned: the next signed size; 64 bits don't fit, said.
        assert_eq!(
            r(L::Int {
                bytes: 4,
                unsigned: true
            }),
            "Int64"
        );
        let u64 = Milvus.render_type(&L::Int {
            bytes: 8,
            unsigned: true,
        });
        assert_eq!(
            (u64.native.as_str(), u64.notes[0].code),
            ("Int64", IssueCode::RangeLoss)
        );
        let wide = Milvus.render_type(&L::int(16));
        assert_eq!(
            (wide.native.as_str(), wide.notes[0].severity),
            ("Double", Severity::Loss)
        );
        // Whole decimals are Int64; others Double, exact up to 15 digits.
        for scale in [Some(0), None] {
            assert_eq!(
                r(L::Decimal {
                    precision: Some(10),
                    scale
                }),
                "Int64"
            );
        }
        let d = Milvus.render_type(&L::Decimal {
            precision: Some(10),
            scale: Some(2),
        });
        assert_eq!(
            (d.native.as_str(), d.notes[0].severity),
            ("Double", Severity::Info)
        );
        let d = Milvus.render_type(&L::Decimal {
            precision: Some(30),
            scale: Some(2),
        });
        assert_eq!(d.notes[0].severity, Severity::Loss);
        assert_eq!(r(L::Float { bytes: 4 }), "Float");
        assert_eq!(r(L::Float { bytes: 8 }), "Double");
        assert_eq!(r(L::Money), "Double");
        assert_eq!(r(L::Uuid), "VarChar(36)");
        // A date is its midnight in UTC: Milvus has no date without a time.
        assert_eq!(r(L::Date), "Timestamptz");
        let d = Milvus.render_type(&L::Date);
        assert!(d.notes[0].message.contains("medianoche"), "{:?}", d.notes);
        // Geometry as WKT: an SRID other than 4326 is said, as a warning.
        let g = |srid: Option<u32>| {
            Milvus.render_type(&L::Geometry {
                kind: None,
                srid,
                geography: false,
            })
        };
        assert_eq!(g(Some(4326)).notes[0].severity, Severity::Info);
        assert_eq!(g(None).notes[0].severity, Severity::Info);
        let other = g(Some(3857));
        assert_eq!(other.notes[0].severity, Severity::Warning);
        assert!(other.notes[0].message.contains("3857"), "{:?}", other.notes);
        assert_eq!(
            r(L::Time {
                precision: None,
                tz: false
            }),
            "VarChar(32)"
        );
        assert_eq!(r(L::Interval), "VarChar(64)");
        assert_eq!(r(L::Year), "Int16");
        assert_eq!(r(L::Inet), "VarChar(64)");
        assert_eq!(r(L::MacAddr), "VarChar(32)");
        assert_eq!(r(L::RowVersion), "VarChar(64)");
        assert_eq!(r(L::Json { binary: false }), "JSON");
        assert_eq!(
            r(L::Map {
                key: Box::new(L::Bool),
                value: Box::new(L::Bool)
            }),
            "JSON"
        );
        assert_eq!(r(L::Xml), "VarChar(65535)");
        // Binaries as `0x…` hex text: two characters a byte, plus `0x`.
        let b = Milvus.render_type(&L::Varbinary { len: Some(16) });
        assert_eq!(
            (b.native.as_str(), b.notes[0].code),
            ("VarChar(34)", IssueCode::TypeApproximated)
        );
        let blob = Milvus.render_type(&L::Blob);
        assert_eq!(
            (blob.native.as_str(), blob.notes[0].severity),
            ("VarChar(65535)", Severity::Loss)
        );
        assert_eq!(r(L::Bit { len: Some(3) }), "VarChar(3)");
        assert_eq!(
            r(L::Enum {
                values: vec!["alta".into(), "baja".into(), "media".into()]
            }),
            "VarChar(5)"
        );
        assert_eq!(
            r(L::Set {
                values: vec!["a".into(), "bb".into()]
            }),
            "VarChar(4)"
        );
        // Timestamps: microseconds, an instant.
        let ts = Milvus.render_type(&L::Timestamp {
            precision: Some(9),
            tz: false,
        });
        assert_eq!(ts.native, "Timestamptz");
        let codes: Vec<IssueCode> = ts.notes.iter().map(|n| n.code).collect();
        assert_eq!(codes, [IssueCode::PrecisionLoss, IssueCode::TimeZoneLoss]);
        assert!(Milvus
            .render_type(&L::Timestamp {
                precision: Some(6),
                tz: true
            })
            .notes
            .is_empty());
        assert_eq!(
            r(L::Geometry {
                kind: Some("point".into()),
                srid: Some(4326),
                geography: true
            }),
            "Geometry"
        );
        // A list of what an Array holds is one, of up to 4096 (said); a
        // list of anything else is JSON.
        let a = Milvus.render_type(&L::Array {
            of: Box::new(L::int(4)),
        });
        assert_eq!(a.native, "Array(Int32, 4096)");
        assert!(a.notes.iter().any(|n| n.message.contains("4096")));
        assert_eq!(
            r(L::Array {
                of: Box::new(L::Uuid)
            }),
            "Array(VarChar(36), 4096)"
        );
        for of in [
            L::Json { binary: true },
            L::Timestamp {
                precision: None,
                tz: true,
            },
            L::Array {
                of: Box::new(L::int(4)),
            },
        ] {
            assert_eq!(
                r(L::Array {
                    of: Box::new(of.clone())
                }),
                "JSON",
                "{of:?}"
            );
        }
        assert_eq!(r(L::Other { native: "x".into() }), "x");
        // What the driver's own spellings parse to renders back the same.
        for s in [
            "Bool",
            "Int8",
            "Int16",
            "Int32",
            "Int64",
            "Float",
            "Double",
            "JSON",
            "Timestamptz",
            "Geometry",
            "FloatVector(768)",
            "Float16Vector(3)",
            "BFloat16Vector(3)",
            "Int8Vector(4)",
            "BinaryVector(16)",
            "SparseFloatVector",
        ] {
            assert_eq!(r(Milvus.parse_type(&parse(s))), s, "{s}");
        }
    }

    /// Milvus counts a VarChar's limit in bytes of UTF-8: n characters take
    /// up to 4n, as far as 65,535.
    #[test]
    fn text_lengths_are_bytes() {
        let r = |t: L| Milvus.render_type(&t);
        let vc = |n| L::Varchar {
            len: Some(n),
            unicode: true,
        };
        let a = r(vc(200));
        assert_eq!(a.native, "VarChar(800)");
        assert_eq!(
            (a.notes[0].severity, a.notes[0].code),
            (Severity::Info, IssueCode::TypeChanged)
        );
        assert_eq!(
            r(L::Char {
                len: Some(2),
                unicode: false
            })
            .native,
            "VarChar(8)"
        );
        assert_eq!(
            r(L::Char {
                len: None,
                unicode: true
            })
            .native,
            "VarChar(4)"
        );
        // Past 16383 characters the bytes may not be enough; past 65535,
        // the characters aren't.
        let b = r(vc(20_000));
        assert_eq!(
            (b.native.as_str(), b.notes[0].severity, b.notes[0].code),
            ("VarChar(65535)", Severity::Warning, IssueCode::LengthLoss)
        );
        let c = r(vc(100_000));
        assert_eq!(
            (c.native.as_str(), c.notes[0].severity),
            ("VarChar(65535)", Severity::Loss)
        );
        let t = r(L::Text { unicode: true });
        assert_eq!(
            (t.native.as_str(), t.notes[0].severity, t.notes[0].code),
            ("VarChar(65535)", Severity::Loss, IssueCode::LengthLoss)
        );
        // Milvus's own VarChar is bytes already: back, the same.
        assert_eq!(Milvus.parse_type(&parse("VarChar(65535)")), vc(65_535));
    }

    #[test]
    fn vectors_keep_size_and_element_where_milvus_has_it() {
        let r = |t: L| Milvus.render_type(&t);
        for (e, native) in [
            (E::F32, "FloatVector(8)"),
            (E::F16, "Float16Vector(8)"),
            (E::Bf16, "BFloat16Vector(8)"),
            (E::I8, "Int8Vector(8)"),
            (E::Bit, "BinaryVector(8)"),
            (E::Other, "FloatVector(8)"),
        ] {
            let out = r(v(Some(8), e));
            assert_eq!((out.native.as_str(), out.notes.len()), (native, 0), "{e:?}");
        }
        // Elements Milvus lacks: float32, a loss only where values change.
        for (e, sev, code) in [
            (E::F64, Severity::Loss, IssueCode::PrecisionLoss),
            (E::I32, Severity::Loss, IssueCode::PrecisionLoss),
            (E::U8, Severity::Info, IssueCode::TypeChanged),
        ] {
            let out = r(v(Some(8), e));
            assert_eq!(out.native, "FloatVector(8)", "{e:?}");
            assert_eq!(
                (out.notes[0].severity, out.notes[0].code),
                (sev, code),
                "{e:?}"
            );
        }
        // Bits Milvus can't pack (not a multiple of 8): 0 and 1 floats.
        let odd = r(v(Some(12), E::Bit));
        assert_eq!(odd.native, "FloatVector(12)");
        assert_eq!(odd.notes[0].code, IssueCode::TypeApproximated);
        // No dimension: JSON, said.
        let none = r(v(None, E::F32));
        assert_eq!(none.native, "JSON");
        assert!(none
            .notes
            .iter()
            .any(|n| n.code == IssueCode::TypeApproximated && n.message.contains("dimensión")));
        // Sparse: Milvus's own, without a dimension.
        assert_eq!(r(sp(None, E::F32)).native, "SparseFloatVector");
        // Only what Milvus refuses in one.
        let plain = r(sp(None, E::F32));
        assert_eq!(plain.notes.len(), 1);
        assert_eq!(plain.notes[0].severity, Severity::Warning);
        assert!(plain.notes[0].message.contains("negativos"));
        let five = r(sp(Some(5), E::F32));
        assert_eq!(five.native, "SparseFloatVector");
        assert_eq!(five.notes[0].severity, Severity::Info);
        assert!(five.notes[0].message.contains("dimensión"));
        assert_eq!(r(sp(None, E::F64)).notes[0].severity, Severity::Loss);
        assert_eq!(r(sp(None, E::F16)).notes[0].severity, Severity::Info);
    }

    #[test]
    fn vector_indexes_in_milvus_terms() {
        let map = |i: VectorIndex| Milvus.vector_index_pair(&i, None).unwrap().1;
        let dense = v(Some(8), E::F32);
        let with = |i: VectorIndex| Milvus.vector_index(&i, &on(&dense)).unwrap();
        // HNSW with its parameters; every metric Milvus has.
        let pg = ix(
            Some("hnsw"),
            Some("cosine"),
            &[("m", "24"), ("ef_construction", "64")],
        );
        assert_eq!(map(pg.clone()), pg);
        assert!(with(pg).notes.is_empty());
        for m in ["cosine", "l2", "ip"] {
            assert_eq!(
                map(ix(Some("hnsw"), Some(m), &[])).metric.as_deref(),
                Some(m)
            );
        }
        // IVFFlat is IVF_FLAT with its lists; flat, DiskANN and ScaNN stay.
        assert_eq!(
            map(ix(Some("ivfflat"), Some("l2"), &[("lists", "100")])),
            ix(Some("ivf_flat"), Some("l2"), &[("lists", "100")])
        );
        for a in ["flat", "diskann", "ivf_flat", "autoindex"] {
            assert_eq!(
                map(ix(Some(a), Some("ip"), &[])).algorithm.as_deref(),
                Some(a)
            );
        }
        assert_eq!(
            map(ix(Some("scann"), Some("l2"), &[("lists", "64")])),
            ix(Some("scann"), Some("l2"), &[("lists", "64")])
        );
        // No algorithm: Milvus picks it.
        assert_eq!(
            map(ix(None, Some("l2"), &[])).algorithm.as_deref(),
            Some("autoindex")
        );
        // Another algorithm becomes HNSW without its parameters, said.
        let other = with(ix(Some("annoy"), Some("l2"), &[("lists", "9")]));
        assert_eq!(other.index, ix(Some("hnsw"), Some("l2"), &[]));
        assert!(other.notes[0].contains("annoy"), "{:?}", other.notes);
        // No distance: Milvus needs one; l2, said.
        let none = with(ix(Some("hnsw"), None, &[]));
        assert_eq!(none.index.metric.as_deref(), Some("l2"));
        assert_eq!(none.notes.len(), 1);
        // Scalar quantization in 8 bits: HNSW_SQ, IVF_SQ8; the rest none.
        let q = |alg: &str, name: &str| with(ix(Some(alg), Some("l2"), &[("quantization", name)]));
        for (alg, from, to, notes) in [
            ("hnsw", "int8", "hnsw_sq", 0),
            ("hnsw", "scalar", "hnsw_sq", 0),
            ("ivfflat", "int8", "ivf_sq8", 0),
            ("hnsw", "int4", "hnsw_sq", 1),
            ("hnsw", "binary", "hnsw", 1),
            ("hnsw", "pq", "hnsw", 1),
            ("flat", "int8", "flat", 1),
        ] {
            let m = q(alg, from);
            assert_eq!(
                (m.index.algorithm.as_deref(), m.notes.len()),
                (Some(to), notes),
                "{alg} {from}: {:?}",
                m.notes
            );
            assert!(!m.index.params.contains_key("quantization"));
        }
        // A parameter Milvus can't take as a whole number is left out, said.
        let bad = with(ix(Some("hnsw"), Some("l2"), &[("m", "x")]));
        assert!(!bad.index.params.contains_key("m"));
        assert_eq!(bad.notes.len(), 1);
        // Distances Milvus doesn't have for float vectors.
        for m in ["l1", "jaccard", "hamming", "pearson"] {
            assert!(Milvus
                .vector_index(&ix(Some("hnsw"), Some(m), &[]), &on(&dense))
                .unwrap_err()
                .contains(m));
        }
    }

    #[test]
    fn vector_indexes_follow_the_column() {
        let get = |i: VectorIndex, c: &L| Milvus.vector_index(&i, &on(c));
        // Bits Milvus packs: hamming and jaccard, with its binary indexes.
        let bits = v(Some(16), E::Bit);
        for m in ["hamming", "jaccard"] {
            let x = get(ix(Some("flat"), Some(m), &[]), &bits).unwrap();
            assert_eq!(x.index, ix(Some("bin_flat"), Some(m), &[]));
        }
        let ivf = get(
            ix(Some("ivfflat"), Some("hamming"), &[("lists", "8")]),
            &bits,
        )
        .unwrap();
        assert_eq!(
            ivf.index,
            ix(Some("bin_ivf_flat"), Some("hamming"), &[("lists", "8")])
        );
        // HNSW on bits: Milvus builds it, with its parameters.
        let hnsw = get(ix(Some("hnsw"), Some("hamming"), &[("m", "16")]), &bits).unwrap();
        assert_eq!(
            hnsw.index,
            ix(Some("hnsw"), Some("hamming"), &[("m", "16")])
        );
        assert!(hnsw.notes.is_empty(), "{:?}", hnsw.notes);
        // Another graph index of bits: AUTOINDEX, Milvus's pick, said.
        let other = get(ix(Some("vamana"), Some("hamming"), &[]), &bits).unwrap();
        assert_eq!(other.index, ix(Some("autoindex"), Some("hamming"), &[]));
        assert!(other.notes[0].contains("vamana"));
        // l2 between bits ranks as hamming does; cosine has no meaning.
        let l2 = get(ix(Some("flat"), Some("l2"), &[]), &bits).unwrap();
        assert_eq!(l2.index.metric.as_deref(), Some("hamming"));
        assert_eq!(l2.notes.len(), 1);
        assert!(get(ix(Some("flat"), Some("cosine"), &[]), &bits).is_err());
        // Bits as 0 and 1 floats: hamming ranks as l2; jaccard has none.
        let odd = v(Some(12), E::Bit);
        let h = get(ix(Some("hnsw"), Some("hamming"), &[]), &odd).unwrap();
        assert_eq!(h.index, ix(Some("hnsw"), Some("l2"), &[]));
        assert!(h.notes[0].contains("hamming"));
        assert!(get(ix(Some("hnsw"), Some("jaccard"), &[]), &odd).is_err());
        // Int8 vectors: HNSW only.
        let i8v = v(Some(4), E::I8);
        let x = get(ix(Some("ivfflat"), Some("l2"), &[("lists", "4")]), &i8v).unwrap();
        assert_eq!(x.index, ix(Some("hnsw"), Some("l2"), &[]));
        assert!(x.notes[0].contains("Int8Vector"));
        let x = get(ix(Some("hnsw"), Some("ip"), &[("m", "8")]), &i8v).unwrap();
        assert_eq!(x.index, ix(Some("hnsw"), Some("ip"), &[("m", "8")]));
        assert!(x.notes.is_empty());
        // Sparse vectors: SPARSE_INVERTED_INDEX by inner product; another
        // distance becomes ip, said.
        let sparse = sp(Some(5), E::F32);
        let x = get(ix(Some("hnsw"), Some("ip"), &[("m", "16")]), &sparse).unwrap();
        assert_eq!(x.index, ix(Some("sparse_inverted_index"), Some("ip"), &[]));
        assert_eq!(x.notes.len(), 1);
        let x = get(ix(Some("hnsw"), Some("l2"), &[]), &sparse).unwrap();
        assert_eq!(x.index.metric.as_deref(), Some("ip"));
        assert!(x.notes.iter().any(|n| n.contains("l2")));
        let x = get(ix(None, None, &[]), &sparse).unwrap();
        assert_eq!(x.index, ix(Some("autoindex"), Some("ip"), &[]));
        assert!(x.notes.is_empty());
        // No vector here: no index, and why.
        assert!(get(ix(Some("hnsw"), Some("l2"), &[]), &v(None, E::F32))
            .unwrap_err()
            .contains("dimensión"));
        assert!(get(
            ix(Some("hnsw"), Some("l2"), &[]),
            &L::Text { unicode: true }
        )
        .unwrap_err()
        .contains("no es un vector"));
    }

    #[test]
    fn defaults_milvus_takes() {
        let d = |v: DefaultValue, t: L| Milvus.render_default(&v, &t);
        assert_eq!(
            d(DefaultValue::Number("7".into()), L::int(4)).as_deref(),
            Some("7")
        );
        assert_eq!(
            d(DefaultValue::Number("1.5".into()), L::Float { bytes: 8 }).as_deref(),
            Some("1.5")
        );
        assert_eq!(
            d(DefaultValue::Bool(true), L::Bool).as_deref(),
            Some("true")
        );
        assert_eq!(
            d(
                DefaultValue::Text("it's".into()),
                L::Varchar {
                    len: Some(10),
                    unicode: true
                }
            )
            .as_deref(),
            Some("'it's'")
        );
        // What Milvus can't take as the field's value: none.
        assert_eq!(d(DefaultValue::Number("1.5".into()), L::int(4)), None);
        assert_eq!(d(DefaultValue::Text("x".into()), L::int(4)), None);
        assert_eq!(d(DefaultValue::Null, L::int(4)), None);
        assert_eq!(
            d(
                DefaultValue::CurrentTimestamp,
                L::Timestamp {
                    precision: None,
                    tz: true
                }
            ),
            None
        );
        assert_eq!(d(DefaultValue::NewUuid, L::Uuid), None);
        assert_eq!(
            d(DefaultValue::Text("{}".into()), L::Json { binary: true }),
            None
        );
    }

    #[test]
    fn names_milvus_takes() {
        assert_eq!(milvus_name("docs", "x"), "docs");
        assert_eq!(milvus_name("payload.text", "x"), "payload_text");
        assert_eq!(milvus_name("año fiscal", "x"), "a_o_fiscal");
        assert_eq!(milvus_name("2024_ventas", "x"), "_2024_ventas");
        assert_eq!(milvus_name("", "campo"), "campo");
        assert_eq!(milvus_name(&"a".repeat(300), "x").len(), 255);
    }

    #[test]
    fn what_milvus_holds() {
        let c = Milvus.caps();
        assert!(c.indexes && c.vector_indexes && c.vectors);
        assert!(c.auto_increment && c.defaults && c.nullability && c.comments);
        assert!(!c.foreign_keys && !c.partial_indexes && !c.supports_include);
        assert_eq!(c.max_identifier, 255);
        assert!(Milvus.target_refusal("milvus").is_none());
        assert!(lookup("milvus").is_some() && lookup("qdrant").is_none());
    }
}
