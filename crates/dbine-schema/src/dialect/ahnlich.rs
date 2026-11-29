//! Ahnlich (`ahnlich-db`): a store is the table and an entry is a row, as
//! the driver reads one (`database_schema`) and writes one (`table_ddl`):
//!
//! - `key`, `vector(n)`: every entry is keyed by one vector of `n` float32
//!   numbers, the store's dimension. The vector is the entry's only
//!   identity: two entries never share one, and an entry is found by its
//!   exact numbers ([`Dialect::vector_is_key`]).
//! - The value is a map of fields with no schema: text (`string`), or bytes
//!   (`image`, `audio`).
//! - Predicate indexes, one field each, and up to two algorithm indexes on
//!   the key: `kdtree` (Euclidean) and `hnsw` (euclidean, cosine or dot
//!   product, with `m` and `ef_construction`).
//!
//! Decisions from other engines:
//!
//! - **The key** is one dense vector with a dimension: the one named `key`,
//!   else the source's key when it's a single vector, else the first vector
//!   with a vector index, else the first vector. It's renamed `key`. Each
//!   entry is that vector, so rows with the same vector become one entry
//!   (the last one copied), said. A table without such a vector can't be a
//!   store: said, and the driver refuses it.
//! - **The source's key**, when it isn't that vector, stays as fields with a
//!   predicate index each, findable as before; said. A second vector, a
//!   sparse vector or one without a dimension is a text field (its numbers
//!   or the source's notation), without a vector index; said.
//! - **Types:** everything else is text, as Ahnlich keeps it (numbers,
//!   dates, booleans and JSON as their text; predicates compare them as
//!   text, equal or not, with no ranges); binaries are `image` values (the
//!   DB server keeps their bytes). A vector of another element is float32
//!   (a loss for float64 and int32).
//! - **Vector indexes:** HNSW with `m` and `ef_construction` and the
//!   distances `l2`, `cosine` and `ip` (another algorithm becomes HNSW,
//!   said; `kdtree` stays; `flat` needs no index). An index that doesn't say
//!   its distance gets `l2`, the Euclid of four-drivers.md, which is also
//!   Ahnlich's HNSW default. A vector without an index gets none: Ahnlich
//!   has no distance per store, each search names its algorithm
//!   (`euclideandistance` the Euclidean one) over the values as they were
//!   stored, never normalized; said.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{ColumnDef, IndexDef, KeyDef, TableSchema, VectorElement as E, VectorIndex};
use std::collections::BTreeMap;

/// The column of every entry's vector.
pub(super) const KEY: &str = "key";
/// What the driver calls a ranked entry's score: never a field's column.
pub(super) const SIMILARITY: &str = "similarity";
/// How the driver shows a field named like one of those columns.
pub(super) const METADATA_PREFIX: &str = "metadata.";

pub struct Ahnlich;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: Ahnlich = Ahnlich;
    (driver_id == "ahnlich").then_some(&D as &dyn Dialect)
}

/// What storing `e` as float32 does to its values (`None`: nothing).
fn as_float32(e: E) -> Option<(Severity, IssueCode, &'static str)> {
    use IssueCode::*;
    use Severity::*;
    Some(match e {
        E::F32 | E::Other => return None,
        E::F64 => (Loss, PrecisionLoss, "Ahnlich guarda los vectores en float32: los valores de 64 bits pierden precisión."),
        E::I32 => (Loss, PrecisionLoss, "Vector de enteros de 32 bits como float32: los valores pasados de 16777216 (2^24) se redondean."),
        E::I8 | E::U8 => (Info, TypeChanged, "Vector de enteros de 8 bits como float32: Ahnlich guarda solo float32 (los valores no cambian)."),
        E::F16 | E::Bf16 => (Info, TypeChanged, "Vector de 16 bits como float32: Ahnlich guarda solo float32 (los valores no cambian)."),
        E::Bit => (Warning, TypeApproximated, "Vector de bits como float32, un 0 o un 1 por dimensión: Ahnlich no tiene vectores de bits."),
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
            "Ahnlich no tiene vectores dispersos: queda como campo de texto, en la notación del origen, sin índice vectorial.",
        );
    }
    let Some(n) = dims.filter(|n| *n > 0) else {
        return Rendered::exact("string").with(
            Warning,
            TypeApproximated,
            format!(
                "{}: Ahnlich necesita la dimensión del vector; queda como campo de texto, su lista de números, sin índice vectorial.",
                t.describe()
            ),
        );
    };
    let r = Rendered::exact(format!("vector({n})"));
    match as_float32(*element) {
        Some((sev, code, msg)) => r.with(sev, code, msg),
        None => r,
    }
}

/// `string`, said with `why` (Info).
fn text(why: &str) -> Rendered {
    Rendered::exact("string").with(Severity::Info, IssueCode::TypeChanged, why)
}

/// A store's dimension (`vector(n)`), when `ty` is the key's type.
fn dims_of(ty: &str) -> Option<u32> {
    let t = ty.trim().to_ascii_lowercase();
    let inner = t.strip_prefix("vector(")?.strip_suffix(')')?;
    inner.trim().parse().ok().filter(|n| *n > 0)
}

/// Renames column `from` to `to`, and the key and indexes that name it.
pub(super) fn rename_column(t: &mut TableSchema, from: &str, to: &str) {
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

/// A name Ahnlich takes for a store: no control characters.
pub(super) fn store_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    if s.trim().is_empty() {
        "almacen".into()
    } else {
        s
    }
}

/// The vector each entry is keyed by: one named `key`, the source's key
/// when it's one vector, the first vector with a vector index, the first
/// vector.
fn key_vector(t: &TableSchema) -> Option<String> {
    let vectors: Vec<&ColumnDef> = t
        .columns
        .iter()
        .filter(|c| dims_of(&c.data_type).is_some())
        .collect();
    let named = |n: &str| vectors.iter().find(|c| c.name == n).map(|c| c.name.clone());
    named(KEY)
        .or_else(
            || match t.primary_key.as_ref().map(|k| k.columns.as_slice()) {
                Some([c]) => named(c),
                _ => None,
            },
        )
        .or_else(|| {
            vectors
                .iter()
                .find(|c| {
                    t.indexes
                        .iter()
                        .any(|i| i.vector.is_some() && i.columns == [c.name.clone()])
                })
                .map(|c| c.name.clone())
        })
        .or_else(|| vectors.first().map(|c| c.name.clone()))
}

/// The fields named like the driver's own columns (`key`, `similarity`)
/// as the driver shows them (`metadata.key`), said.
pub(super) fn reserved_fields(
    t: &mut TableSchema,
    key: Option<&str>,
    table: &str,
    report: &mut Report,
) {
    for reserved in [KEY, SIMILARITY] {
        if key == Some(reserved) || !t.columns.iter().any(|c| c.name == reserved) {
            continue;
        }
        let shown = format!("{METADATA_PREFIX}{reserved}");
        rename_column(t, reserved, &shown);
        report.push(
            Severity::Info,
            IssueCode::IdentifierRenamed,
            table,
            Some(reserved),
            format!("«{reserved}» no es el vector de la clave: queda como el campo «{reserved}», que DBine muestra como la columna «{shown}»."),
        );
    }
}

/// The source's key, when it isn't the vector: the fields it leaves, to be
/// indexed. `key` is the vector already renamed (`None`: there's none).
fn identity(
    t: &mut TableSchema,
    key: Option<&str>,
    table: &str,
    report: &mut Report,
) -> Vec<String> {
    use IssueCode::*;
    use Severity::*;
    let old = t.primary_key.take().map(|k| k.columns).unwrap_or_default();
    let Some(key) = key else {
        return Vec::new();
    };
    if let Some(c) = t.columns.iter_mut().find(|c| c.name == key) {
        c.nullable = false;
    }
    t.primary_key = Some(KeyDef {
        name: None,
        columns: vec![key.to_string()],
    });
    if old == [key] {
        return Vec::new();
    }
    let fields: Vec<String> = old.into_iter().filter(|c| c != key).collect();
    if fields.is_empty() {
        report.push(
            Warning,
            PrimaryKeyAdded,
            table,
            None,
            "Ahnlich identifica cada entrada por su vector, «key»: las filas con el mismo vector quedan en una sola entrada (la última que se copia).",
        );
    } else {
        report.push(
            Warning,
            PrimaryKeyDropped,
            table,
            None,
            format!(
                "Ahnlich identifica cada entrada por su vector, «key», no por la clave del origen ({}): la clave queda como campos de texto, con un índice de predicado por campo, y las filas con el mismo vector quedan en una sola entrada (la última que se copia).",
                fields.join(", ")
            ),
        );
    }
    fields
}

/// The indexes Ahnlich makes: up to one KD-tree and one HNSW on the key,
/// and predicate indexes of one field each.
pub(super) fn indexes(t: &mut TableSchema, key: Option<&str>, table: &str, report: &mut Report) {
    use IssueCode::*;
    use Severity::*;
    super::couchdb::unique_to_plain(t, report, "Ahnlich");
    let mut kept: Vec<IndexDef> = Vec::new();
    for ix in std::mem::take(&mut t.indexes) {
        let name = ix.name.clone();
        if let Some(v) = &ix.vector {
            let algorithm = v.algorithm.as_deref().unwrap_or("hnsw").to_string();
            let not_made = |why: String| format!("El índice vectorial «{name}» no se crea: {why}.");
            let left_out = if ix.columns.len() != 1 || Some(ix.columns[0].as_str()) != key {
                Some((
                    Dropped,
                    not_made("Ahnlich indexa solo el vector de la clave de cada entrada".into()),
                ))
            } else if algorithm == "flat" {
                Some((Info, format!("El índice «{name}» no hace falta: es buscar en todas las entradas, lo que Ahnlich hace sin índice.")))
            } else if kept
                .iter()
                .any(|k| k.vector.as_ref().and_then(|v| v.algorithm.as_deref()) == Some(&algorithm))
            {
                Some((
                    Dropped,
                    not_made(format!(
                        "Ahnlich tiene un solo índice {algorithm} por almacén"
                    )),
                ))
            } else {
                None
            };
            match left_out {
                None => kept.push(IndexDef {
                    unique: false,
                    filter: None,
                    kind: None,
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
                    "Ahnlich indexa cada campo por separado: el índice «{name}» queda como uno por campo ({}).",
                    ix.columns.join(", ")
                ),
            );
        }
        for col in &ix.columns {
            let why = if Some(col.as_str()) == key {
                Some((Info, "no hace falta: el vector es la clave de cada entrada, que Ahnlich busca por similitud o por sus números".to_string()))
            } else if !t.columns.iter().any(|c| &c.name == col) {
                Some((
                    Dropped,
                    format!("Ahnlich indexa campos de los valores, y «{col}» no es uno"),
                ))
            } else if kept
                .iter()
                .any(|k| k.vector.is_none() && k.columns == [col.clone()])
            {
                Some((Info, format!("no hace falta: «{col}» ya tiene su índice")))
            } else {
                None
            };
            match why {
                Some((sev, why)) => report.push(
                    sev,
                    IndexDropped,
                    table,
                    Some(&name),
                    format!("El índice «{name}» no se crea sobre «{col}»: {why}."),
                ),
                None => kept.push(IndexDef {
                    name: if ix.columns.len() > 1 {
                        format!("{name}_{col}")
                    } else {
                        name.clone()
                    },
                    columns: vec![col.clone()],
                    unique: false,
                    kind: None,
                    filter: ix.filter.clone(),
                    include: Vec::new(),
                    options: BTreeMap::new(),
                    vector: None,
                }),
            }
        }
    }
    t.indexes = kept;
}

impl Dialect for Ahnlich {
    fn id(&self) -> &'static str {
        "ahnlich"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        match t.name.as_str() {
            "vector" => L::Vector {
                dims: t.arg_u32(0),
                element: E::F32,
                sparse: false,
            },
            "string" | "" => L::Text { unicode: true },
            // The DB server keeps both as bytes (the AI proxy reads them).
            "image" | "audio" => L::Blob,
            _ => L::Other {
                native: t.raw.clone(),
            },
        }
    }

    fn render_type(&self, t: &L) -> Rendered {
        use IssueCode::*;
        use Severity::*;
        const NUMBER: &str = "Número como texto: Ahnlich guarda los valores como texto, y un predicado los compara como texto (iguales o no, sin rangos).";
        const WHEN: &str = "Fecha u hora como texto (ISO): Ahnlich guarda los valores como texto, y un predicado los compara como texto (iguales o no, sin rangos).";
        match t {
            L::Vector { .. } => render_vector(t),
            L::Char { .. } | L::Varchar { .. } | L::Text { .. } => Rendered::exact("string"),
            L::Bool => text("Booleano como texto (true o false)."),
            L::Int { .. } | L::Decimal { .. } | L::Float { .. } | L::Money | L::Year => {
                text(NUMBER)
            }
            L::Date | L::Time { .. } | L::Timestamp { .. } | L::Interval => text(WHEN),
            L::Uuid => text("UUID como texto."),
            L::Json { .. } | L::Map { .. } | L::Array { .. } | L::Set { .. } => {
                text("Ahnlich guarda los valores como texto: queda su JSON.")
            }
            L::Enum { values } => text(&format!(
                "Enumerado como texto. Valores: {}.",
                values.join(", ")
            )),
            L::Xml => text("XML como texto."),
            L::Inet | L::MacAddr => text("Dirección como texto."),
            L::Binary { .. } | L::Varbinary { .. } | L::Blob => Rendered::exact("image").with(
                Info,
                TypeChanged,
                "Ahnlich guarda los binarios como valores de bytes (los de tipo image): se copian tal cual.",
            ),
            L::Bit { .. } => Rendered::exact("string").with(
                Warning,
                TypeApproximated,
                "Cadena de bits como texto de 0 y 1.",
            ),
            L::Geometry { .. } => Rendered::exact("string").with(
                Warning,
                TypeApproximated,
                "Ahnlich no tiene datos espaciales: el valor queda como texto, sin búsquedas espaciales.",
            ),
            L::RowVersion => Rendered::exact("string").with(
                Warning,
                TypeApproximated,
                "No hay versión de fila automática: el valor se copia como texto y no se actualiza solo.",
            ),
            L::Other { native } => text(&format!("«{native}» queda como texto.")),
        }
    }

    /// Ahnlich has no defaults: an entry holds what it's given.
    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            // Algorithm indexes on the key and predicate indexes.
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: false,
            comments: false,
            max_identifier: 255,
            // Names stay as written; as in the other JSON engines, the
            // upper-case names of Oracle or Db2 are folded.
            case: IdentCase::Lower,
            vector_indexes: true,
            vectors: true,
        }
    }

    /// An entry is its vector: `key` is the exact identity.
    fn vector_is_key(&self) -> bool {
        true
    }

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        use IssueCode::*;
        use Severity::*;
        let table = t.name.clone();
        t.kind = dbine_driver::kinds::COLLECTION.into();
        let name = store_name(&t.name);
        if name != t.name {
            report.push(
                Info,
                IdentifierRenamed,
                &table,
                Some(&table),
                format!("Nombre de almacén válido para Ahnlich: «{name}»."),
            );
            t.name = name;
        }
        let chosen = key_vector(t);
        // The key is never null: what the conversion said about the target
        // taking nulls doesn't hold for it; a source that allows them has
        // rows that can't be entries.
        if let Some(c) = chosen.as_deref() {
            let source = t
                .columns
                .iter()
                .find(|x| x.name == c)
                .and_then(|x| x.options.get(crate::convert::ORIGIN))
                .cloned()
                .unwrap_or_else(|| c.to_string());
            // The conversion says so of a source column that is NOT NULL.
            let said = |i: &crate::issue::Issue| {
                i.code == NullabilityChanged && i.object.as_deref() == Some(source.as_str())
            };
            let not_null = report.issues.iter().any(said);
            report.issues.retain(|i| !said(i));
            if !not_null {
                report.push(
                    Warning,
                    NullabilityChanged,
                    &table,
                    Some(&source),
                    format!("«{source}» admite nulos en el origen, y una fila sin vector no puede ser una entrada de Ahnlich: la copia se detiene en la primera. Completá esos vectores o dejá esas filas afuera antes de copiar."),
                );
            }
        }
        // A field named `key` that isn't the vector moves aside first.
        reserved_fields(t, chosen.as_deref().filter(|c| *c == KEY), &table, report);
        let key = match chosen {
            Some(c) if c != KEY => {
                rename_column(t, &c, KEY);
                report.push(
                    Info,
                    IdentifierRenamed,
                    &table,
                    Some(&c),
                    format!("«{c}» es el vector de cada entrada, su clave: pasa a llamarse «key»."),
                );
                Some(KEY)
            }
            Some(_) => Some(KEY),
            None => {
                report.push(
                    Dropped,
                    TableChanged,
                    &table,
                    None,
                    "Ahnlich identifica cada entrada por un vector con dimensión, y esta tabla no tiene ninguno: el almacén no se puede crear. Agregale al origen una columna vector(n) o elegí otro destino.",
                );
                None
            }
        };
        // The other vectors: text fields.
        let others: Vec<String> = t
            .columns
            .iter()
            .filter(|c| Some(c.name.as_str()) != key && dims_of(&c.data_type).is_some())
            .map(|c| c.name.clone())
            .collect();
        for col in &others {
            if let Some(c) = t.columns.iter_mut().find(|c| &c.name == col) {
                c.data_type = "string".into();
            }
            report.push(
                Warning,
                TypeApproximated,
                &table,
                Some(col),
                format!("Ahnlich guarda un solo vector por entrada, el de su clave: «{col}» queda como campo de texto, con su lista de números, sin índice vectorial."),
            );
        }
        let key_fields = identity(t, key, &table, report);
        indexes(t, key, &table, report);
        // The source's key, findable by its fields as before.
        for col in key_fields {
            if !t.columns.iter().any(|c| c.name == col)
                || t.indexes
                    .iter()
                    .any(|i| i.vector.is_none() && i.columns == [col.clone()])
            {
                continue;
            }
            t.indexes.push(IndexDef {
                name: col.clone(),
                columns: vec![col],
                ..Default::default()
            });
        }
        if key.is_some() && !t.indexes.iter().any(|i| i.vector.is_some()) {
            report.push(
                Info,
                IndexChanged,
                &table,
                Some(KEY),
                "«key» no tiene índice vectorial: Ahnlich no guarda una distancia por almacén, cada búsqueda nombra la suya y recorre todas las entradas (euclideandistance es la euclídea, Euclid); los valores se guardan como llegan, sin normalizar.",
            );
        }
        // Algorithm indexes first, as the driver reads them back.
        t.indexes.sort_by_key(|i| {
            match i
                .vector
                .as_ref()
                .map(|v| v.algorithm.as_deref().unwrap_or_default())
            {
                Some("kdtree") => 0,
                Some(_) => 1,
                None => 2,
            }
        });
    }

    /// Another engine's vector index in Ahnlich's terms (see the module's
    /// docs): on a dense vector with a dimension; `kdtree`, `hnsw` or
    /// `flat` (which `finalize` leaves out: no index needed).
    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        match ctx.column {
            Some(L::Vector { sparse: true, .. }) => {
                return Err("Ahnlich no tiene vectores dispersos".into())
            }
            Some(L::Vector { dims: None, .. }) => {
                return Err("Ahnlich necesita la dimensión del vector".into())
            }
            Some(L::Vector { .. }) | None => {}
            Some(_) => return Err("su columna no es un vector en Ahnlich".into()),
        }
        let mut notes = Vec::new();
        let algorithm = v
            .algorithm
            .as_deref()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty());
        let distance = v
            .metric
            .as_deref()
            .map(|m| m.trim().to_ascii_lowercase())
            .filter(|m| !m.is_empty());
        let (algorithm, hnsw) = match algorithm.as_deref() {
            None => ("hnsw", true),
            Some("flat") => {
                return Ok(VectorIndexMapping::new(
                    None,
                    VectorIndex {
                        algorithm: Some("flat".into()),
                        metric: distance,
                        params: BTreeMap::new(),
                    },
                ))
            }
            Some("kdtree" | "kd-tree" | "kd_tree") => ("kdtree", false),
            Some(a) if a.contains("hnsw") => ("hnsw", true),
            Some(a) => {
                notes.push(format!(
                    "el algoritmo «{a}» queda HNSW, sin sus parámetros: Ahnlich indexa con HNSW o KD-tree"
                ));
                ("hnsw", false)
            }
        };
        let distance = match (algorithm, distance.as_deref()) {
            ("kdtree", None | Some(metric::L2)) => metric::L2,
            ("kdtree", Some(m)) => {
                notes.push(format!(
                    "un KD-tree de Ahnlich compara por distancia euclídea: «{m}» queda l2"
                ));
                metric::L2
            }
            (_, None) => {
                notes.push("el origen no dice su distancia (la de su motor por defecto): queda l2 (euclídea), la de Ahnlich por defecto, que no normaliza los valores".to_string());
                metric::L2
            }
            (_, Some(metric::L2)) => metric::L2,
            (_, Some(metric::COSINE)) => metric::COSINE,
            (_, Some(metric::IP)) => metric::IP,
            (_, Some(m)) => {
                return Err(format!(
                    "Ahnlich no tiene la distancia «{m}» (tiene l2, cosine e ip)"
                ))
            }
        };
        let mut params = BTreeMap::new();
        if hnsw {
            for k in [param::M, param::EF_CONSTRUCTION] {
                let Some(x) = v.params.get(k).map(|x| x.trim()).filter(|x| !x.is_empty()) else {
                    continue;
                };
                if x.parse::<u32>().is_ok_and(|n| n > 0) {
                    params.insert(k.to_string(), x.to_string());
                } else {
                    notes.push(format!(
                        "«{k}» = «{x}» no es un número entero mayor que cero: queda el valor por defecto de Ahnlich"
                    ));
                }
            }
        }
        if v.params
            .get(param::QUANTIZATION)
            .map(|q| q.trim().to_ascii_lowercase())
            .is_some_and(|q| !q.is_empty() && q != "none")
        {
            notes.push("Ahnlich no cuantiza vectores: queda sin cuantizar".to_string());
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
        let p = |s: &str| Ahnlich.parse_type(&parse(s));
        assert_eq!(p("vector(3)"), v(Some(3), E::F32));
        assert_eq!(p("vector"), v(None, E::F32));
        assert_eq!(p("string"), L::Text { unicode: true });
        assert_eq!(p("image"), L::Blob);
        assert_eq!(p("audio"), L::Blob);
        assert_eq!(
            p("gizmo"),
            L::Other {
                native: "gizmo".into()
            }
        );
        assert!(Ahnlich.vector_is_key());
        assert!(crate::dialect::for_driver("ahnlich").is_some_and(|d| d.vector_is_key()));
        // Nowhere else is a vector the key.
        for d in [
            "postgres",
            "qdrant",
            "mysql",
            "oracle",
            "clickhouse",
            "duckdb",
        ] {
            assert!(
                !crate::dialect::for_driver(d).unwrap().vector_is_key(),
                "{d}"
            );
        }
    }

    #[test]
    fn renders_every_type_as_ahnlich_keeps_it() {
        let r = |t: L| Ahnlich.render_type(&t);
        assert_eq!(r(v(Some(768), E::F32)), Rendered::exact("vector(768)"));
        let f64 = r(v(Some(3), E::F64));
        assert_eq!(f64.native, "vector(3)");
        assert_eq!(f64.notes[0].code, IssueCode::PrecisionLoss);
        assert_eq!(r(v(Some(3), E::F16)).notes[0].severity, Severity::Info);
        // No dimension, or sparse: a text field.
        assert_eq!(r(v(None, E::F32)).native, "string");
        let sparse = r(L::Vector {
            dims: Some(9),
            element: E::F32,
            sparse: true,
        });
        assert_eq!(sparse.native, "string");
        assert_eq!(sparse.notes[0].severity, Severity::Warning);
        // Text stays; numbers, dates and JSON become their text, said.
        assert_eq!(r(L::Text { unicode: true }), Rendered::exact("string"));
        for t in [
            L::int(4),
            L::Float { bytes: 8 },
            L::Bool,
            L::Date,
            L::Json { binary: true },
            L::Uuid,
        ] {
            let x = r(t.clone());
            assert_eq!(x.native, "string", "{t:?}");
            assert_eq!(x.notes[0].severity, Severity::Info, "{t:?}");
        }
        assert_eq!(r(L::Blob).native, "image");
    }

    #[test]
    fn vector_indexes_in_ahnlich_s_terms() {
        let col = v(Some(3), E::F32);
        let m = |x: VectorIndex| Ahnlich.vector_index_pair(&x, Some(&col));
        let (_, h) = m(ix(
            Some("hnsw"),
            Some("cosine"),
            &[("m", "24"), ("ef_construction", "80")],
        ))
        .unwrap();
        assert_eq!(
            (h.algorithm.as_deref(), h.metric.as_deref()),
            (Some("hnsw"), Some("cosine"))
        );
        assert_eq!(h.params.get("m").map(String::as_str), Some("24"));
        // No distance: l2, Ahnlich's HNSW default (values not normalized).
        let (_, h) = m(ix(None, None, &[])).unwrap();
        assert_eq!(h.metric.as_deref(), Some("l2"));
        // Another algorithm: HNSW without its parameters.
        let (_, h) = m(ix(Some("ivfflat"), Some("ip"), &[("lists", "100")])).unwrap();
        assert_eq!(
            (h.algorithm.as_deref(), h.metric.as_deref()),
            (Some("hnsw"), Some("ip"))
        );
        assert!(h.params.is_empty());
        let (_, k) = m(ix(Some("kdtree"), None, &[])).unwrap();
        assert_eq!(
            (k.algorithm.as_deref(), k.metric.as_deref()),
            (Some("kdtree"), Some("l2"))
        );
        assert_eq!(
            m(ix(Some("flat"), Some("cosine"), &[]))
                .unwrap()
                .1
                .algorithm
                .as_deref(),
            Some("flat")
        );
        assert!(m(ix(Some("hnsw"), Some("l1"), &[]))
            .unwrap_err()
            .contains("l1"));
        let sparse = L::Vector {
            dims: None,
            element: E::F32,
            sparse: true,
        };
        assert!(Ahnlich
            .vector_index_pair(&ix(None, None, &[]), Some(&sparse))
            .is_err());
        assert!(Ahnlich
            .vector_index_pair(&ix(None, None, &[]), Some(&L::int(4)))
            .is_err());
    }
}
