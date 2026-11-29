//! LanceDB: a table is its Arrow schema, as the driver reads one
//! (`database_schema`) and writes one (`table_ddl`): SQL names for the Arrow
//! types (`BIGINT`, `VARCHAR`, `DOUBLE`, `TIMESTAMP`, `DECIMAL(p,s)`…), `T[]`
//! for a list, `STRUCT(…)` for a record and Arrow's own spelling for the
//! rest (`LargeUtf8`, `Timestamp(Nanosecond, None)`).
//!
//! - **Vectors** are fixed-size lists: `FLOAT[n]` (float32), `FLOAT16[n]`,
//!   `DOUBLE[n]` and `UTINYINT[n]` (bytes, searched by Hamming distance).
//!   bfloat16 and 8- and 32-bit integers become `FLOAT[n]` or `DOUBLE[n]`,
//!   which hold their values exactly; bits become a `UTINYINT[n]` of 0 and
//!   1, whose Hamming distance is the bits' own. A vector without a
//!   dimension is a list, and a sparse one its source's text.
//! - **Vector indexes** are LanceDB's IVF ones: HNSW becomes `IVF_HNSW_SQ`
//!   (the graph inside IVF partitions, with scalar quantization), keeping
//!   `m` and `ef_construction`; IVFFlat `IVF_FLAT` with its `lists` as
//!   partitions; LanceDB's own types stay. A vector of bytes (or bits) is
//!   indexed with `IVF_FLAT` and Hamming, the only index LanceDB builds on
//!   bytes (on bits Hamming ranks as L2 does). Metrics: L2, cosine, dot (the
//!   inner product) and Hamming; L1 has none. A vector without an index
//!   gets `IVF_HNSW_SQ` with L2, the four drivers' rule (so values are
//!   never normalized): a migration builds it after the rows, and a search
//!   that wants another distance says so (`distance(…, 'metric=cosine')`).
//! - **Scalar indexes** are of one column, and none is unique: an index of
//!   several columns becomes one per column, a unique one plain. Full-text
//!   indexes are LanceDB's `FTS`.
//! - **The key** is LanceDB's unenforced primary key: kept, never checked.
//! - No defaults, auto-increment, foreign keys, checks or comments.

use super::{Caps, Dialect, IdentCase, Rendered, VectorIndexCtx, VectorIndexMapping};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::vector::{metric, param};
use dbine_driver::{IndexDef, TableSchema, VectorElement as E, VectorIndex};

pub struct LanceDb;

pub fn lookup(driver_id: &str) -> Option<&'static dyn Dialect> {
    static D: LanceDb = LanceDb;
    (driver_id == "lancedb").then_some(&D as &dyn Dialect)
}

/// LanceDB's vector index types, as the driver's `USING` names them.
const VECTOR_TYPES: &[&str] = &[
    "ivf_hnsw_sq",
    "ivf_pq",
    "ivf_hnsw_pq",
    "ivf_hnsw_flat",
    "ivf_flat",
    "ivf_sq",
    "ivf_rq",
];

/// What a vector without a dimension becomes.
const NO_DIMS: &str = "El vector no tiene dimensión fija: queda como lista; la búsqueda vectorial y los índices de LanceDB piden un FLOAT[n].";

/// The element of a fixed-size list, as a vector.
fn vector_element(of: &L) -> Option<E> {
    Some(match of {
        L::Float { bytes: 4 } => E::F32,
        L::Float { bytes: 8 } => E::F64,
        L::Float { bytes: 2 } => E::F16,
        L::Int {
            bytes: 1,
            unsigned: true,
        } => E::U8,
        L::Int {
            bytes: 1,
            unsigned: false,
        } => E::I8,
        _ => return None,
    })
}

/// An Arrow time unit's digits of a second.
fn unit_precision(unit: &str) -> Option<u8> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "second" | "s" => Some(0),
        "millisecond" | "ms" => Some(3),
        "microsecond" | "us" | "µs" => Some(6),
        "nanosecond" | "ns" => Some(9),
        _ => None,
    }
}

impl Dialect for LanceDb {
    fn id(&self) -> &'static str {
        "lancedb"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        let raw = t.raw.trim();
        // `T[n]`: a fixed-size list (`T[]` lists are peeled by the parser).
        if let Some(open) = raw.strip_suffix(']').and_then(|r| r.rfind('[')) {
            let size = raw[open + 1..raw.len() - 1].trim();
            if !size.is_empty() && size.chars().all(|c| c.is_ascii_digit()) {
                let of = super::bigquery::nested(self, &raw[..open]);
                if let (Some(element), Ok(dims)) = (vector_element(&of), size.parse::<u32>()) {
                    return L::Vector {
                        dims: Some(dims),
                        element,
                        sparse: false,
                    };
                }
                return L::Array { of: Box::new(of) };
            }
        }
        let unsigned = |bytes| L::Int {
            bytes,
            unsigned: true,
        };
        match t.name.as_str() {
            "boolean" | "bool" => L::Bool,
            "tinyint" | "int8" => L::int(1),
            "smallint" | "int16" | "int2" => L::int(2),
            "int" | "integer" | "int32" | "int4" => L::int(4),
            "bigint" | "int64" => L::int(8),
            "utinyint" | "uint8" => unsigned(1),
            "usmallint" | "uint16" => unsigned(2),
            "uint" | "uinteger" | "uint32" => unsigned(4),
            "ubigint" | "uint64" => unsigned(8),
            "float16" | "half" => L::Float { bytes: 2 },
            "float" | "real" | "float32" | "float4" => L::Float { bytes: 4 },
            "double" | "float64" | "float8" | "double precision" => L::Float { bytes: 8 },
            "decimal" | "numeric" | "decimal128" => L::Decimal {
                precision: t.arg_u32(0).or(Some(38)),
                scale: t.arg_u32(1).or(Some(0)),
            },
            "varchar" | "text" | "string" | "char" | "character" | "nvarchar" | "utf8"
            | "largeutf8" | "utf8view" => L::Text { unicode: true },
            "binary" | "bytea" | "blob" | "varbinary" | "largebinary" | "binaryview" => L::Blob,
            "fixedsizebinary" => L::Binary { len: t.arg_u32(0) },
            "date" | "date32" | "date64" => L::Date,
            "time" | "time64" | "time32" => L::Time {
                precision: t.args.first().and_then(|u| unit_precision(u)).or(Some(6)),
                tz: false,
            },
            "timestamp" | "datetime" => {
                // Arrow's `Timestamp(Nanosecond, Some("UTC"))` or the SQL name.
                let tz = t.with_tz
                    || t.args
                        .get(1)
                        .is_some_and(|z| !z.trim().eq_ignore_ascii_case("none"));
                L::Timestamp {
                    precision: t.args.first().and_then(|u| unit_precision(u)).or(Some(6)),
                    tz,
                }
            }
            "timestamptz" => L::Timestamp {
                precision: Some(6),
                tz: true,
            },
            // Records and dictionaries: the closest neutral type is a document.
            "struct" | "map" | "dictionary" | "union" => L::Json { binary: true },
            _ => L::Other {
                native: t.raw.clone(),
            },
        }
    }

    fn render_type(&self, t: &L) -> Rendered {
        use IssueCode::*;
        use Severity::*;
        match t {
            L::Vector { sparse: true, .. } => Rendered::exact("VARCHAR").with(
                Warning,
                TypeApproximated,
                format!(
                    "{}: LanceDB no tiene vectores dispersos; queda como texto, en la notación del origen.",
                    t.describe()
                ),
            ),
            L::Vector { dims, element, .. } => {
                let (of, note) = match element {
                    E::F32 => ("FLOAT", None),
                    E::F16 => ("FLOAT16", None),
                    E::F64 => ("DOUBLE", None),
                    E::U8 => ("UTINYINT", None),
                    E::Bit => ("UTINYINT", Some("Vector binario: cada bit queda como un byte 0 o 1; la distancia Hamming es la misma.")),
                    E::I32 => ("DOUBLE", Some("Vector de enteros de 32 bits como DOUBLE, que los guarda exactos.")),
                    E::Bf16 | E::I8 | E::Other => ("FLOAT", None),
                };
                let r = match dims {
                    Some(n) => Rendered::exact(format!("{of}[{n}]")),
                    None => Rendered::exact(format!("{of}[]")).with(Warning, TypeApproximated, NO_DIMS),
                };
                match note {
                    Some(n) => r.with(Info, TypeChanged, n),
                    None => r,
                }
            }
            L::Bool => Rendered::exact("BOOLEAN"),
            L::Int { bytes, unsigned } => {
                let name = match (bytes, unsigned) {
                    (1, false) => "TINYINT",
                    (2, false) => "SMALLINT",
                    (3 | 4, false) => "INT",
                    (8, false) => "BIGINT",
                    (1, true) => "UTINYINT",
                    (2, true) => "USMALLINT",
                    (3 | 4, true) => "UINT",
                    (8, true) => "UBIGINT",
                    _ => {
                        return Rendered::exact("DECIMAL(38,0)").with(
                            Info,
                            TypeChanged,
                            "LanceDB no tiene enteros de 128 bits: queda DECIMAL(38,0).",
                        )
                    }
                };
                let r = Rendered::exact(name);
                if *bytes == 3 {
                    r.with(Info, TypeChanged, "Entero de 3 bytes como entero de 4.")
                } else {
                    r
                }
            }
            L::Decimal {
                precision: Some(p),
                scale,
            } if *p <= 38 => Rendered::exact(format!("DECIMAL({p},{})", scale.unwrap_or(0))),
            L::Decimal { precision, scale } => {
                Rendered::exact(format!("DECIMAL(38,{})", scale.unwrap_or(10).min(38))).with(
                    Loss,
                    PrecisionLoss,
                    match precision {
                        Some(p) => format!("LanceDB admite hasta 38 dígitos; el origen tiene {p}."),
                        None => "El origen no fija la precisión: queda DECIMAL(38,10).".into(),
                    },
                )
            }
            L::Float { bytes: 2 } => Rendered::exact("FLOAT16"),
            L::Float { bytes: 4 } => Rendered::exact("FLOAT"),
            L::Float { .. } => Rendered::exact("DOUBLE"),
            L::Money => {
                Rendered::exact("DECIMAL(19,4)").with(Info, TypeChanged, "Moneda como DECIMAL(19,4).")
            }
            L::Char { .. } | L::Varchar { len: Some(_), .. } => Rendered::exact("VARCHAR").with(
                Info,
                LengthLoss,
                "VARCHAR de LanceDB no limita el largo.",
            ),
            L::Varchar { len: None, .. } | L::Text { .. } => Rendered::exact("VARCHAR"),
            L::Binary { len: Some(_) } | L::Varbinary { len: Some(_) } => Rendered::exact("BINARY")
                .with(Info, LengthLoss, "BINARY de LanceDB no limita el largo."),
            L::Binary { len: None } | L::Varbinary { len: None } | L::Blob => {
                Rendered::exact("BINARY")
            }
            L::Bit { .. } => Rendered::exact("VARCHAR").with(
                Info,
                TypeApproximated,
                "Cadena de bits como texto de 0 y 1.",
            ),
            L::Date => Rendered::exact("DATE"),
            L::Time { precision, tz } => {
                let r = Rendered::exact("TIME").with_loss(super::postgres::precision_loss(*precision, 6));
                if *tz {
                    r.with(Warning, TimeZoneLoss, "LanceDB guarda la hora sin zona horaria.")
                } else {
                    r
                }
            }
            L::Timestamp { precision, tz } => {
                Rendered::exact(if *tz { "TIMESTAMPTZ" } else { "TIMESTAMP" })
                    .with_loss(super::postgres::precision_loss(*precision, 6))
            }
            L::Interval => Rendered::exact("VARCHAR").with(
                Info,
                TypeApproximated,
                "Intervalo como texto (LanceDB no guarda intervalos).",
            ),
            L::Year => Rendered::exact("SMALLINT").with(Info, TypeChanged, "Año como SMALLINT."),
            L::Uuid => Rendered::exact("VARCHAR").with(Info, TypeApproximated, "UUID como texto."),
            L::Json { .. } => Rendered::exact("VARCHAR").with(
                Info,
                TypeApproximated,
                "JSON como texto: LanceDB no tiene un tipo JSON en SQL.",
            ),
            L::Xml => Rendered::exact("VARCHAR").with(Info, TypeApproximated, "XML como texto."),
            L::Enum { values } => Rendered::exact("VARCHAR").with(
                Info,
                TypeApproximated,
                format!("Enumerado como texto. Valores: {}.", values.join(", ")),
            ),
            L::Set { values } => Rendered::exact("VARCHAR[]").with(
                Warning,
                TypeApproximated,
                format!("Conjunto como lista de texto. Valores: {}.", values.join(", ")),
            ),
            L::Array { of } => {
                let inner = self.render_type(of);
                Rendered {
                    native: format!("{}[]", inner.native),
                    notes: inner.notes,
                }
            }
            L::Map { .. } => Rendered::exact("VARCHAR").with(
                Warning,
                TypeApproximated,
                "Mapa como texto JSON.",
            ),
            L::Geometry { .. } => Rendered::exact("VARCHAR").with(
                Warning,
                TypeApproximated,
                "Dato espacial como texto (WKT).",
            ),
            L::Inet => {
                Rendered::exact("VARCHAR").with(Info, TypeApproximated, "Dirección IP como texto.")
            }
            L::MacAddr => {
                Rendered::exact("VARCHAR").with(Info, TypeApproximated, "Dirección MAC como texto.")
            }
            L::RowVersion => Rendered::exact("UBIGINT").with(
                Warning,
                TypeApproximated,
                "LanceDB no tiene versión de fila automática.",
            ),
            L::Other { native } => Rendered::exact(native.clone()),
        }
    }

    /// LanceDB has no column defaults.
    fn render_default(&self, _d: &DefaultValue, _ty: &L) -> Option<String> {
        None
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: false,
            on_delete: &[],
            on_update: &[],
            indexes: true,
            partial_indexes: false,
            supports_include: false,
            auto_increment: false,
            defaults: false,
            nullability: true,
            comments: false,
            max_identifier: 255,
            case: IdentCase::Preserve,
            vector_indexes: true,
            vectors: true,
        }
    }

    /// LanceDB's IVF indexes (see the module): the algorithm, its metric
    /// and the parameters it takes.
    fn vector_index(
        &self,
        v: &VectorIndex,
        ctx: &VectorIndexCtx<'_>,
    ) -> Result<VectorIndexMapping, String> {
        match ctx.column {
            Some(L::Vector { sparse: true, .. }) => {
                return Err("LanceDB indexa vectores densos, y un vector disperso queda como texto".into())
            }
            Some(L::Vector { dims: None, .. }) => {
                return Err("LanceDB indexa vectores de dimensión fija, y la columna queda como lista sin dimensión".into())
            }
            Some(L::Vector { .. }) | None => {}
            Some(_) => return Err("LanceDB indexa columnas vectoriales (FLOAT[n]…)".into()),
        }
        let binary = matches!(
            ctx.column,
            Some(L::Vector {
                element: E::Bit | E::U8,
                ..
            })
        );
        let mut notes = Vec::new();
        if binary {
            // LanceDB indexes bytes with IVF_FLAT and Hamming only.
            let metric = match v.metric.as_deref() {
                None | Some(metric::HAMMING) => metric::HAMMING,
                Some(metric::L2) => {
                    notes.push("Sobre bits, LanceDB indexa con Hamming, que ordena igual que L2 (la distancia L2 al cuadrado de dos vectores de 0 y 1 es su distancia Hamming).".to_string());
                    metric::HAMMING
                }
                Some(m) => {
                    return Err(format!(
                        "LanceDB indexa vectores de bytes con Hamming, y el índice usa «{m}»"
                    ))
                }
            };
            notes.push(
                "Un vector de bytes queda con IVF_FLAT, el índice que LanceDB arma sobre ellos."
                    .into(),
            );
            let mut m = VectorIndexMapping::new(
                Some("ivf_flat".into()),
                VectorIndex {
                    algorithm: Some("ivf_flat".into()),
                    metric: Some(metric.into()),
                    params: Default::default(),
                },
            );
            for n in notes {
                m = m.note(n);
            }
            return Ok(m);
        }
        let metric = match v.metric.as_deref() {
            None => None,
            Some(m) if [metric::L2, metric::COSINE, metric::IP].contains(&m) => Some(m.to_string()),
            Some(m) if m == metric::HAMMING => {
                return Err("LanceDB mide la distancia Hamming solo sobre vectores de bytes (UTINYINT[n])".into())
            }
            Some(m) => {
                return Err(format!(
                    "LanceDB mide distancia L2, coseno, producto interno (dot) o Hamming, y el índice usa «{m}»"
                ))
            }
        };
        let source = v.algorithm.as_deref().unwrap_or("").to_ascii_lowercase();
        let (algorithm, keeps): (&str, &[&str]) = match source.as_str() {
            a if VECTOR_TYPES.contains(&a) => (
                VECTOR_TYPES
                    .iter()
                    .find(|t| **t == a)
                    .copied()
                    .unwrap_or("ivf_hnsw_sq"),
                &[],
            ),
            "ivfflat" | "ivf" => ("ivf_flat", &[param::LISTS]),
            "flat" => return Err(
                "es una búsqueda exacta, sin índice: LanceDB la hace igual, recorriendo la tabla"
                    .into(),
            ),
            "hnsw" | "" => ("ivf_hnsw_sq", &[param::M, param::EF_CONSTRUCTION]),
            other => {
                notes.push(format!(
                    "«{other}» queda como IVF_HNSW_SQ, el índice vectorial de LanceDB más parecido."
                ));
                ("ivf_hnsw_sq", &[param::M, param::EF_CONSTRUCTION])
            }
        };
        if source == "hnsw" {
            notes.push("HNSW queda como IVF_HNSW_SQ: LanceDB arma el grafo dentro de particiones IVF, con cuantización escalar, y entrena las particiones con las filas.".into());
        }
        let params = if VECTOR_TYPES.contains(&source.as_str()) {
            // LanceDB's own index: its parameters as they are.
            v.params.clone()
        } else {
            v.params
                .iter()
                .filter(|(k, val)| keeps.contains(&k.as_str()) && val.trim().parse::<u32>().is_ok())
                .map(|(k, val)| (k.clone(), val.trim().to_string()))
                .collect()
        };
        let mut m = VectorIndexMapping::new(
            Some(algorithm.to_string()),
            VectorIndex {
                algorithm: Some(algorithm.to_string()),
                metric,
                params,
            },
        );
        for n in notes {
            m = m.note(n);
        }
        Ok(m)
    }

    /// A LanceDB table is already what LanceDB takes: a vector the source
    /// left without an index stays so.
    fn finalize_same_family(&self, _t: &mut TableSchema, _report: &mut Report) {}

    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        let table = t.name.clone();
        let mut out: Vec<IndexDef> = Vec::new();
        for mut ix in std::mem::take(&mut t.indexes) {
            if ix.unique {
                report.push(
                    Severity::Warning,
                    IssueCode::IndexChanged,
                    &table,
                    Some(&ix.name),
                    format!(
                        "LanceDB no tiene índices únicos: «{}» queda como un índice común, y la unicidad no se controla.",
                        ix.name
                    ),
                );
                ix.unique = false;
            }
            if ix.vector.is_none() && ix.columns.len() > 1 {
                report.push(
                    Severity::Info,
                    IssueCode::IndexChanged,
                    &table,
                    Some(&ix.name),
                    format!(
                        "Los índices escalares de LanceDB son de una columna: «{}» queda como uno por columna ({}).",
                        ix.name,
                        ix.columns.join(", ")
                    ),
                );
                for c in &ix.columns {
                    let name = format!("{}_{c}", ix.name);
                    if out
                        .iter()
                        .any(|o| o.columns == [c.clone()] && o.vector.is_none())
                    {
                        continue;
                    }
                    out.push(IndexDef {
                        name,
                        columns: vec![c.clone()],
                        kind: ix.kind.clone(),
                        ..Default::default()
                    });
                }
                continue;
            }
            if ix.vector.is_none()
                && out
                    .iter()
                    .any(|o| o.vector.is_none() && o.columns == ix.columns)
            {
                continue;
            }
            out.push(ix);
        }
        t.indexes = out;
        // A vector without an index gets L2 (see the module).
        let logical = |ty: &str| crate::convert::logical_of(self, &crate::parse::parse(ty));
        let bare: Vec<(String, bool)> = t
            .columns
            .iter()
            .filter(|c| matches!(logical(&c.data_type), L::Vector { .. }))
            .filter(|c| {
                !t.indexes
                    .iter()
                    .any(|i| i.vector.is_some() && i.columns == [c.name.clone()])
            })
            .map(|c| {
                let bytes = matches!(
                    logical(&c.data_type),
                    L::Vector {
                        element: E::U8 | E::Bit,
                        ..
                    }
                );
                (c.name.clone(), bytes)
            })
            .collect();
        for (col, bytes) in bare {
            // Bytes: IVF_FLAT with Hamming, the one LanceDB has for them,
            // which ranks bits as L2 does.
            let (kind, metric, text) = if bytes {
                ("ivf_flat", metric::HAMMING, format!("«{col}» no tiene índice vectorial: queda IVF_FLAT con distancia Hamming, la que LanceDB usa con bytes (sobre bits ordena igual que L2)."))
            } else {
                ("ivf_hnsw_sq", metric::L2, format!("«{col}» no tiene índice vectorial: queda IVF_HNSW_SQ con distancia L2, que no cambia los valores; una búsqueda con otra distancia la pide (distance(…, 'metric=cosine')) y recorre la tabla sin el índice."))
            };
            report.push(
                Severity::Warning,
                IssueCode::IndexChanged,
                &table,
                Some(&col),
                text,
            );
            t.indexes.push(IndexDef {
                name: format!("{col}_idx"),
                columns: vec![col],
                kind: Some(kind.into()),
                vector: Some(VectorIndex {
                    algorithm: Some(kind.into()),
                    metric: Some(metric.into()),
                    params: Default::default(),
                }),
                ..Default::default()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::logical_of;
    use crate::parse::parse;

    fn lt(s: &str) -> L {
        logical_of(&LanceDb, &parse(s))
    }

    #[test]
    fn its_own_types_read_back() {
        let vec = |dims, element| L::Vector {
            dims: Some(dims),
            element,
            sparse: false,
        };
        assert_eq!(lt("FLOAT[3]"), vec(3, E::F32));
        assert_eq!(lt("FLOAT16[8]"), vec(8, E::F16));
        assert_eq!(lt("DOUBLE[2]"), vec(2, E::F64));
        assert_eq!(lt("UTINYINT[16]"), vec(16, E::U8));
        assert!(matches!(lt("FLOAT[]"), L::Array { .. }));
        assert!(matches!(lt("INT[3]"), L::Array { .. }));
        for (t, native) in [
            ("BIGINT", "BIGINT"),
            ("UBIGINT", "UBIGINT"),
            ("VARCHAR", "VARCHAR"),
            ("DOUBLE", "DOUBLE"),
            ("FLOAT16", "FLOAT16"),
            ("BOOLEAN", "BOOLEAN"),
            ("DATE", "DATE"),
            ("TIMESTAMP", "TIMESTAMP"),
            ("DECIMAL(10,2)", "DECIMAL(10,2)"),
            ("BINARY", "BINARY"),
            ("VARCHAR[]", "VARCHAR[]"),
            ("FLOAT[768]", "FLOAT[768]"),
            ("UTINYINT[4]", "UTINYINT[4]"),
        ] {
            assert_eq!(LanceDb.render_type(&lt(t)).native, native, "{t}");
        }
        assert_eq!(
            lt("Timestamp(Nanosecond, None)"),
            L::Timestamp {
                precision: Some(9),
                tz: false
            }
        );
        assert!(matches!(lt("LargeUtf8"), L::Text { .. }));
    }
}
