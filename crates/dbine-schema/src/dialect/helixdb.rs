//! HelixDB: a node label is the table and a node is a row, as the driver
//! reads one (`database_schema`) and writes one (`table_ddl`):
//!
//! - `$id` is the node's id, an unsigned integer HelixDB assigns (`id`),
//!   never written; an edge label also has `$from` and `$to`.
//! - Properties aren't declared: their types are what a sample shows
//!   (`string`, `integer`, `float`, `boolean`, `date_time`, `array`,
//!   `object`), and a vector property with a vector index is
//!   `vector(768)`.
//! - Indexes are on one property each: equality (unique on node labels),
//!   range, text and vector (HNSW with fixed settings, by cosine,
//!   Euclidean or Manhattan distance).
//!
//! Decisions from other engines:
//!
//! - **The key** stays as properties: HelixDB numbers each node itself, so
//!   a table becomes a node label whose `$id` is new. A key of one column
//!   gets a unique equality index, to find a node by it; a key of several
//!   gets an equality index per column. Foreign keys are left out: they
//!   would be edges, which a table's rows don't carry.
//! - **Types**: strings, booleans, 64-bit integers and floats as they are;
//!   decimals as floats (HelixDB has no exact decimals); dates and
//!   timestamps as date-times (milliseconds, UTC); binaries as bytes
//!   (Cypher and SQL don't read them); JSON as objects; lists as arrays;
//!   the rest as text.
//! - **Vectors** keep their size and are float32 (a loss for float64 and
//!   int32). A vector without a size becomes a list without an index; a
//!   sparse vector, its source's text.
//! - **Vector indexes**: HNSW (another algorithm becomes HNSW, and its
//!   parameters give way to HelixDB's fixed m 16 and ef_construction 200,
//!   said); cosine, Euclidean (l2) and Manhattan (l1); inner product
//!   becomes cosine (the same order for vectors of length 1, said),
//!   Hamming over bits Manhattan (the same distance on 0 and 1), and
//!   Jaccard is left out. A vector without an index gets a Euclidean one:
//!   without it HelixDB keeps the numbers as a list it can't search.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{IndexDef, TableSchema, VectorElement as E, VectorIndex};
use std::collections::BTreeMap;

pub struct HelixDb;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: HelixDb = HelixDb;
    (driver_id == "helixdb").then_some(&D as &dyn Dialect)
}

/// HelixDB's fixed HNSW settings.
const M: &str = "16";
const EF_CONSTRUCTION: &str = "200";

fn hnsw(metric: &str) -> VectorIndex {
    let mut params = BTreeMap::new();
    params.insert(param::M.to_string(), M.to_string());
    params.insert(
        param::EF_CONSTRUCTION.to_string(),
        EF_CONSTRUCTION.to_string(),
    );
    VectorIndex {
        algorithm: Some("hnsw".into()),
        metric: Some(metric.into()),
        params,
    }
}

/// What storing `e` as float32 does to its values (`None`: nothing).
fn as_float32(e: E) -> Option<(Severity, IssueCode, &'static str)> {
    use IssueCode::*;
    use Severity::*;
    Some(match e {
        E::F32 | E::Other => return None,
        E::F64 => (Loss, PrecisionLoss, "HelixDB indexa los vectores en float32: los valores de 64 bits pierden precisión."),
        E::I32 => (Loss, PrecisionLoss, "Vector de enteros de 32 bits como float32: los valores pasados de 16777216 (2^24) se redondean."),
        E::I8 | E::U8 => (Info, TypeChanged, "Vector de enteros de 8 bits como float32: HelixDB indexa en float32 (los valores no cambian)."),
        E::F16 | E::Bf16 => (Info, TypeChanged, "Vector de media precisión como float32: HelixDB indexa en float32 (los valores no cambian)."),
        E::Bit => (Warning, TypeApproximated, "Vector de bits como float32, un 0 o un 1 por dimensión: HelixDB no tiene vectores de bits."),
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
        return Rendered::exact("array");
    };
    if *sparse {
        return Rendered::exact("string").with(
            Warning,
            TypeApproximated,
            format!(
                "{}: HelixDB no tiene vectores dispersos; queda el texto del origen, sin índice vectorial.",
                t.describe()
            ),
        );
    }
    let Some(n) = dims else {
        return Rendered::exact("array").with(
            Warning,
            TypeApproximated,
            format!(
                "{}: HelixDB necesita la dimensión del vector para indexarlo; queda una lista de números, sin índice vectorial.",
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

/// The dimension of a `vector(n)` column.
fn vector_dims(ty: &str) -> Option<u32> {
    let t = ty.trim().to_ascii_lowercase();
    t.strip_prefix("vector(")?
        .strip_suffix(')')?
        .trim()
        .parse()
        .ok()
}

/// A property name HelixDB takes: `$` starts its own names (`$id`,
/// `$label`).
fn property_name(name: &str) -> String {
    let s = name.trim_start_matches('$');
    if s.is_empty() {
        "propiedad".into()
    } else {
        s.to_string()
    }
}

fn rename_column(t: &mut TableSchema, from: &str, to: &str) {
    for c in t.columns.iter_mut().filter(|c| c.name == from) {
        c.name = to.to_string();
    }
    for ix in &mut t.indexes {
        for c in ix.columns.iter_mut() {
            if c == from {
                *c = to.to_string();
            }
        }
    }
    if let Some(k) = &mut t.primary_key {
        for c in k.columns.iter_mut() {
            if c == from {
                *c = to.to_string();
            }
        }
    }
}

impl Dialect for HelixDb {
    fn id(&self) -> &'static str {
        "helixdb"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        match t.name.as_str() {
            "vector" => L::Vector {
                dims: t.arg_u32(0),
                element: E::F32,
                sparse: false,
            },
            "id" => L::Int {
                bytes: 8,
                unsigned: true,
            },
            "integer" => L::int(8),
            "float" => L::Float { bytes: 8 },
            "boolean" => L::Bool,
            "string" => L::Text { unicode: true },
            // Milliseconds, in UTC.
            "date_time" => L::Timestamp {
                precision: Some(3),
                tz: true,
            },
            "bytes" => L::Blob,
            "array" | "object" | "" => L::Json { binary: true },
            _ => L::Other {
                native: t.raw.clone(),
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
                1..=8 => Rendered::exact("integer"),
                _ if *unsigned && *bytes == 8 => Rendered::exact("integer").with(Warning, RangeLoss, "Entero sin signo de 8 bytes: HelixDB guarda enteros de 64 bits con signo y no toma los valores pasados de 9223372036854775807."),
                _ => Rendered::exact("float").with(Loss, RangeLoss, "Entero de más de 8 bytes como float: pierde precisión pasados los 15 dígitos."),
            },
            L::Decimal { precision: Some(p), scale: Some(0) } if *p <= 18 => Rendered::exact("integer"),
            L::Decimal { precision: Some(p), .. } if *p <= 15 => Rendered::exact("float").with(Info, TypeChanged, "HelixDB no tiene decimales exactos: float (coma flotante de 64 bits), exacto hasta 15 dígitos."),
            L::Decimal { .. } => Rendered::exact("float").with(Loss, PrecisionLoss, "HelixDB no tiene decimales exactos: float (coma flotante de 64 bits) pierde precisión pasados los 15 dígitos."),
            L::Float { .. } => Rendered::exact("float"),
            L::Money => Rendered::exact("float").with(Info, TypeChanged, "Moneda como float (coma flotante)."),
            L::Char { .. } | L::Varchar { .. } | L::Text { .. } | L::Enum { .. } => Rendered::exact("string"),
            L::Binary { .. } | L::Varbinary { .. } | L::Blob => Rendered::exact("bytes").with(Info, TypeChanged, "HelixDB guarda los bytes, pero sus consultas Cypher y SQL no los leen: se leen con consultas nativas."),
            L::Date => Rendered::exact("date_time").with(Info, TypeChanged, "Fecha como date_time de HelixDB: la medianoche de ese día, en UTC."),
            L::Timestamp { precision, tz } => {
                let r = Rendered::exact("date_time");
                let r = if precision.is_none_or(|p| p > 3) {
                    r.with(Loss, PrecisionLoss, "HelixDB guarda las fechas con hora en milisegundos: se pierden los micro y nanosegundos.")
                } else {
                    r
                };
                if *tz {
                    r
                } else {
                    r.with(Info, TimeZoneLoss, "Fecha con hora sin zona: HelixDB la guarda como UTC.")
                }
            }
            L::Year => Rendered::exact("integer"),
            L::Json { .. } | L::Map { .. } => Rendered::exact("object"),
            L::Array { .. } | L::Set { .. } => Rendered::exact("array"),
            L::Time { .. } | L::Interval | L::Uuid | L::Xml | L::Inet | L::MacAddr | L::RowVersion | L::Bit { .. } => {
                Rendered::exact("string").with(Info, TypeChanged, format!("{}: HelixDB no tiene ese tipo; queda como texto.", t.describe()))
            }
            L::Geometry { .. } => Rendered::exact("string").with(Warning, TypeApproximated, "HelixDB no tiene tipos geográficos: el valor queda como texto."),
            L::Other { native } => Rendered::exact("string").with(Warning, TypeUnknown, format!("Tipo «{native}» sin equivalente en HelixDB: queda como texto.")),
        }
    }

    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            // An edge joins nodes: a table's foreign keys don't become one.
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: false,
            comments: false,
            max_identifier: 1024,
            case: IdentCase::Preserve,
            vector_indexes: true,
            vectors: true,
        }
    }

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        use IssueCode::*;
        use Severity::*;
        let table = t.name.clone();
        let edge = t.kind == "edge";
        if !edge {
            t.kind = "label".into();
        }
        // HelixDB's own names.
        let own: Vec<String> = t
            .columns
            .iter()
            .map(|c| c.name.clone())
            .filter(|n| n.starts_with('$') && !matches!(n.as_str(), "$id" | "$from" | "$to"))
            .collect();
        for from in own {
            let to = property_name(&from);
            rename_column(t, &from, &to);
            report.push(Info, IdentifierRenamed, &table, Some(&from), format!("HelixDB reserva los nombres que empiezan con $: «{from}» pasa a llamarse «{to}»."));
        }
        // The key stays as properties, found by its index.
        if let Some(key) = t.primary_key.take() {
            let props: Vec<String> = key
                .columns
                .iter()
                .filter(|c| !c.starts_with('$'))
                .cloned()
                .collect();
            if !props.is_empty() {
                let unique = props.len() == 1 && !edge;
                for c in &props {
                    if !t
                        .indexes
                        .iter()
                        .any(|i| i.vector.is_none() && i.columns == [c.clone()])
                    {
                        t.indexes.push(IndexDef {
                            name: format!("{table}_{c}_key"),
                            columns: vec![c.clone()],
                            unique,
                            kind: Some("equality".into()),
                            ..Default::default()
                        });
                    }
                }
                report.push(
                    Info,
                    PrimaryKeyDropped,
                    &table,
                    None,
                    if unique {
                        format!("HelixDB numera cada nodo con su $id: la clave ({}) queda como propiedad, con un índice de igualdad único para encontrar cada nodo por ella.", props.join(", "))
                    } else {
                        format!("HelixDB numera cada elemento con su $id: la clave ({}) queda como propiedades, con un índice de igualdad en cada una.", props.join(", "))
                    },
                );
            }
        }
        t.foreign_keys.clear();
        // One property per index; unique only on node labels.
        let mut kept: Vec<IndexDef> = Vec::new();
        for ix in std::mem::take(&mut t.indexes) {
            let name = ix.name.clone();
            if ix.vector.is_some() {
                let col = ix.columns.first().cloned().unwrap_or_default();
                let is_vector = t
                    .columns
                    .iter()
                    .any(|c| c.name == col && vector_dims(&c.data_type).is_some());
                let why = if ix.columns.len() != 1 {
                    Some("HelixDB lo crea sobre un vector solo".to_string())
                } else if !is_vector {
                    Some(format!(
                        "«{col}» no es un vector con dimensión en el destino"
                    ))
                } else if kept
                    .iter()
                    .any(|k| k.vector.is_some() && k.columns == ix.columns)
                {
                    Some(format!("«{col}» ya tiene su índice vectorial: HelixDB busca cada vector con una sola distancia"))
                } else {
                    None
                };
                match why {
                    None => kept.push(IndexDef {
                        unique: false,
                        filter: None,
                        ..ix
                    }),
                    Some(w) => report.push(
                        Dropped,
                        IndexDropped,
                        &table,
                        Some(&name),
                        format!("El índice vectorial «{name}» no se crea: {w}."),
                    ),
                }
                continue;
            }
            let kind = match ix.kind.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("range") => "range",
                Some("text") => "text",
                _ => "equality",
            };
            if ix.columns.len() > 1 {
                report.push(Info, IndexChanged, &table, Some(&name), format!("HelixDB indexa una propiedad por índice: el índice «{name}» queda como uno por propiedad ({}), y una consulta las cruza.", ix.columns.join(", ")));
            }
            let unique = ix.unique && ix.columns.len() == 1 && !edge && kind == "equality";
            if ix.unique && !unique {
                report.push(Info, IndexChanged, &table, Some(&name), format!("HelixDB tiene índices únicos solo de una propiedad de un nodo: el índice «{name}» se crea sin unicidad."));
            }
            for col in &ix.columns {
                if col.starts_with('$') {
                    continue;
                }
                if kept.iter().any(|k| {
                    k.vector.is_none()
                        && k.columns == [col.clone()]
                        && k.kind.as_deref() == Some(kind)
                }) {
                    continue;
                }
                kept.push(IndexDef {
                    name: if ix.columns.len() > 1 {
                        format!("{name}_{col}")
                    } else {
                        name.clone()
                    },
                    columns: vec![col.clone()],
                    unique,
                    kind: Some(kind.into()),
                    filter: None,
                    include: Vec::new(),
                    options: ix.options.clone(),
                    vector: None,
                });
            }
        }
        // A vector without an index gets a Euclidean one.
        let vectors: Vec<String> = t
            .columns
            .iter()
            .filter(|c| vector_dims(&c.data_type).is_some())
            .map(|c| c.name.clone())
            .collect();
        for v in vectors {
            if !kept
                .iter()
                .any(|k| k.vector.is_some() && k.columns == [v.clone()])
            {
                kept.push(IndexDef {
                    name: format!("{table}_{v}_vector"),
                    columns: vec![v.clone()],
                    kind: Some("vector".into()),
                    vector: Some(hnsw(metric::L2)),
                    ..Default::default()
                });
                report.push(Info, IndexChanged, &table, Some(&v), format!("El vector «{v}» no tenía índice: se crea uno euclidiano (l2), porque sin índice HelixDB guarda los números como una lista y no puede buscarlos."));
            }
        }
        t.indexes = kept;
    }

    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        let dims = match ctx.column {
            Some(L::Vector { sparse: true, .. }) => {
                return Err("HelixDB no tiene vectores dispersos".into())
            }
            Some(L::Vector { dims, .. }) => *dims,
            _ => None,
        };
        if dims.is_none() {
            return Err("HelixDB necesita la dimensión del vector para indexarlo".into());
        }
        let bits = matches!(
            ctx.column,
            Some(L::Vector {
                element: E::Bit,
                ..
            })
        );
        let asked = v.metric.as_deref().map(|m| m.trim().to_ascii_lowercase());
        let mut notes = Vec::new();
        let m = match asked.as_deref() {
            None | Some("") => metric::L2,
            Some(metric::COSINE) => metric::COSINE,
            Some(metric::L2) => metric::L2,
            Some(metric::L1) => metric::L1,
            Some(metric::IP) => {
                notes.push("HelixDB no tiene producto interno: el índice busca por coseno, que ordena igual los vectores de largo 1 (con otros largos, el orden puede cambiar).".to_string());
                metric::COSINE
            }
            Some(metric::HAMMING) if bits => {
                notes.push("Hamming sobre bits como Manhattan (l1): sobre ceros y unos es la misma distancia.".to_string());
                metric::L1
            }
            Some(other) => {
                return Err(format!(
                "HelixDB no tiene la distancia «{other}»: busca por coseno, euclidiana o Manhattan"
            ))
            }
        };
        if let Some(a) = v
            .algorithm
            .as_deref()
            .filter(|a| !a.eq_ignore_ascii_case("hnsw"))
        {
            notes.push(format!(
                "HelixDB indexa los vectores con HNSW: el algoritmo «{a}» se cambia por HNSW."
            ));
        }
        let fixed = [(param::M, M), (param::EF_CONSTRUCTION, EF_CONSTRUCTION)];
        if v.params.iter().any(|(k, val)| {
            !val.trim().is_empty()
                && fixed
                    .iter()
                    .find(|(n, _)| n == k)
                    .is_none_or(|(_, f)| *f != val.trim())
        }) {
            notes.push("HelixDB fija m en 16 y ef_construction en 200: los parámetros del índice no se usan.".to_string());
        }
        let mut mapping = VectorIndexMapping::new(Some("vector".into()), hnsw(m));
        for n in notes {
            mapping = mapping.note(n);
        }
        Ok(mapping)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(t: &str) -> L {
        HelixDb.parse_type(&crate::parse::parse(t))
    }

    #[test]
    fn parses_the_driver_s_types() {
        assert_eq!(
            parse("vector(3)"),
            L::Vector {
                dims: Some(3),
                element: E::F32,
                sparse: false
            }
        );
        assert_eq!(
            parse("id"),
            L::Int {
                bytes: 8,
                unsigned: true
            }
        );
        assert_eq!(parse("integer"), L::int(8));
        assert_eq!(parse("float"), L::Float { bytes: 8 });
        assert_eq!(parse("string"), L::Text { unicode: true });
        assert_eq!(
            parse("date_time"),
            L::Timestamp {
                precision: Some(3),
                tz: true
            }
        );
        assert_eq!(parse("object"), L::Json { binary: true });
        assert_eq!(parse("boolean"), L::Bool);
    }

    #[test]
    fn renders_vectors_and_dates() {
        let v = |dims, element| L::Vector {
            dims,
            element,
            sparse: false,
        };
        assert_eq!(HelixDb.render_type(&v(Some(4), E::F32)).native, "vector(4)");
        let r = HelixDb.render_type(&v(Some(4), E::F64));
        assert_eq!(r.native, "vector(4)");
        assert_eq!(r.notes[0].severity, Severity::Loss);
        assert_eq!(HelixDb.render_type(&v(None, E::F32)).native, "array");
        let sparse = HelixDb.render_type(&L::Vector {
            dims: Some(9),
            element: E::F32,
            sparse: true,
        });
        assert_eq!(sparse.native, "string");
        let ts = HelixDb.render_type(&L::Timestamp {
            precision: Some(6),
            tz: true,
        });
        assert_eq!(ts.native, "date_time");
        assert_eq!(ts.notes[0].code, IssueCode::PrecisionLoss);
    }

    #[test]
    fn vector_indexes_in_helixdb_terms() {
        let col = L::Vector {
            dims: Some(3),
            element: E::F32,
            sparse: false,
        };
        let ctx = VectorIndexCtx {
            column: Some(&col),
            target_driver: Some("helixdb"),
        };
        let ix = |a: Option<&str>, m: Option<&str>| VectorIndex {
            algorithm: a.map(str::to_string),
            metric: m.map(str::to_string),
            params: BTreeMap::new(),
        };
        let m = HelixDb
            .vector_index(&ix(Some("hnsw"), Some("cosine")), &ctx)
            .unwrap();
        assert_eq!(m.index.metric.as_deref(), Some("cosine"));
        assert!(m.notes.is_empty());
        let m = HelixDb
            .vector_index(&ix(Some("ivfflat"), Some("ip")), &ctx)
            .unwrap();
        assert_eq!(m.index.metric.as_deref(), Some("cosine"));
        assert_eq!(m.notes.len(), 2);
        assert!(HelixDb
            .vector_index(&ix(None, Some("jaccard")), &ctx)
            .is_err());
        assert_eq!(
            HelixDb
                .vector_index(&ix(None, None), &ctx)
                .unwrap()
                .index
                .metric
                .as_deref(),
            Some("l2")
        );
        let no_dims = L::Vector {
            dims: None,
            element: E::F32,
            sparse: false,
        };
        assert!(HelixDb
            .vector_index(
                &ix(None, None),
                &VectorIndexCtx {
                    column: Some(&no_dims),
                    target_driver: None
                }
            )
            .is_err());
        let bits = L::Vector {
            dims: Some(8),
            element: E::Bit,
            sparse: false,
        };
        let m = HelixDb
            .vector_index(
                &ix(None, Some("hamming")),
                &VectorIndexCtx {
                    column: Some(&bits),
                    target_driver: None,
                },
            )
            .unwrap();
        assert_eq!(m.index.metric.as_deref(), Some("l1"));
    }

    #[test]
    fn what_helixdb_holds() {
        assert!(lookup("helixdb").is_some() && lookup("neo4j").is_none());
        assert!(HelixDb.target_refusal("helixdb").is_none());
        let c = HelixDb.caps();
        assert!(c.vectors && c.vector_indexes && !c.foreign_keys);
    }
}
