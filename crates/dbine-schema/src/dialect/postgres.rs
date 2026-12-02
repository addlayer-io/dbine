//! PostgreSQL and the engines that speak its type system (TimescaleDB,
//! YugabyteDB, CockroachDB, Aurora/AlloyDB/Cloud SQL, Redshift…).
//!
//! Types arrive as `format_type(atttypid, atttypmod)` spells them:
//! `character varying(20)`, `numeric(10,2)`, `timestamp(3) with time zone`,
//! `time without time zone`, `bit varying(5)`, `interval day to second(3)`,
//! `integer[]`, `"char"`; generated columns carry
//! `… GENERATED ALWAYS AS (expr) STORED` after the type.

use super::{standard_default, Caps, Dialect, IdentCase, Rendered, ALL_ACTIONS};
use crate::default::DefaultValue;
use crate::issue::{IssueCode, Report, Severity};
use crate::logical::LogicalType as L;
use crate::parse::TypeSpec;
use dbine_driver::TableSchema;

pub struct Postgres;

/// Longest `varchar(n)` PostgreSQL accepts.
const MAX_VARCHAR: u32 = 10_485_760;
/// Largest declared `numeric` precision.
const MAX_NUMERIC: u32 = 1000;

impl Dialect for Postgres {
    fn id(&self) -> &'static str {
        "postgres"
    }

    fn parse_type(&self, t: &TypeSpec) -> L {
        let p = |i| t.arg_u32(i);
        let frac = || p(0).map(|x| x.min(255) as u8);
        match t.name.as_str() {
            "bool" | "boolean" => L::Bool,
            "smallint" | "int2" | "smallserial" | "serial2" => L::int(2),
            "integer" | "int" | "int4" | "serial" | "serial4" => L::int(4),
            "bigint" | "int8" | "bigserial" | "serial8" => L::int(8),
            // Object identifiers: unsigned 4-byte.
            "oid" | "regclass" | "regtype" | "regproc" | "xid" => L::Int {
                bytes: 4,
                unsigned: true,
            },
            "numeric" | "decimal" => L::Decimal {
                precision: p(0),
                scale: p(1).or(p(0).map(|_| 0)),
            },
            "real" | "float4" => L::Float { bytes: 4 },
            "double precision" | "float8" => L::Float { bytes: 8 },
            "float" => L::Float {
                bytes: if p(0).is_some_and(|b| b <= 24) { 4 } else { 8 },
            },
            // 8-byte count of cents: up to 92 233 720 368 547 758.07, which
            // doesn't fit the (19, 4) of other engines' money.
            "money" => L::Decimal {
                precision: Some(19),
                scale: Some(2),
            },
            // `"char"` (quoted) is the internal one-byte type.
            "\"char\"" => L::Char {
                len: Some(1),
                unicode: false,
            },
            "char" | "character" | "bpchar" => L::Char {
                len: p(0).or(Some(1)),
                unicode: true,
            },
            "varchar" | "character varying" => match p(0) {
                Some(n) => L::Varchar {
                    len: Some(n),
                    unicode: true,
                },
                None => L::Text { unicode: true },
            },
            "name" => L::Varchar {
                len: Some(63),
                unicode: true,
            },
            "text" | "citext" => L::Text { unicode: true },
            "bytea" => L::Blob,
            "bit" => L::Bit {
                len: p(0).or(Some(1)),
            },
            "varbit" | "bit varying" => L::Bit { len: p(0) },
            "date" => L::Date,
            "time" => L::Time {
                precision: frac(),
                tz: t.with_tz,
            },
            "timetz" => L::Time {
                precision: frac(),
                tz: true,
            },
            "timestamp" => L::Timestamp {
                precision: frac(),
                tz: t.with_tz,
            },
            "timestamptz" => L::Timestamp {
                precision: frac(),
                tz: true,
            },
            // `interval`, `interval(3)`, `interval year to month`,
            // `interval day to second(3)`.
            n if n == "interval" || n.starts_with("interval ") => L::Interval,
            "uuid" => L::Uuid,
            "json" => L::Json { binary: false },
            "jsonb" => L::Json { binary: true },
            "xml" => L::Xml,
            "inet" | "cidr" => L::Inet,
            "macaddr" | "macaddr8" => L::MacAddr,
            "hstore" => L::Map {
                key: Box::new(L::Text { unicode: true }),
                value: Box::new(L::Text { unicode: true }),
            },
            "geometry" | "geography" => L::Geometry {
                kind: t.args.first().map(|k| k.to_ascii_lowercase()),
                srid: p(1),
                geography: t.name == "geography",
            },
            "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle" => L::Geometry {
                kind: Some(t.name.clone()),
                srid: None,
                geography: false,
            },
            // pgvector (also schema-qualified, `extensions.vector(3)`), and
            // the vectors of CockroachDB (`VECTOR(3)`) and CrateDB
            // (`FLOAT_VECTOR(3)`), which share this dialect.
            n => match vector_kind(n) {
                Some((element, sparse)) => L::Vector {
                    dims: p(0),
                    element,
                    sparse,
                },
                None => L::Other {
                    native: t.raw.clone(),
                },
            },
        }
    }

    /// pgvector's index for another family's: HNSW, or IVFFlat for an IVF
    /// one (with its `lists`), with the standard distances; the build
    /// parameters pgvector has no use for are left out. `column` (the
    /// vector it searches) says the pgvector type it becomes
    /// ([`render_vector`]), whose operator classes decide: binary vectors
    /// (`bit(n)`) take Hamming and Jaccard (L2 and L1 between zeros and
    /// ones are Hamming), the others not; and IVFFlat doesn't index
    /// `sparsevec`. Those hold on every engine of this dialect that indexes
    /// vectors. A distance that changes on the way (a squared euclidean as
    /// L2, L2 or L1 over bits as Hamming) is said in the notes.
    ///
    /// The dimension limit holds only where the target builds pgvector's
    /// indexes ([`PGVECTOR_BUILDS`]): HNSW and IVFFlat index up to 2000
    /// dimensions of `vector`, 4000 of `halfvec` and 64000 of `bit`; past
    /// it the index is left out with the reason. YugabyteDB's ybhnsw,
    /// CockroachDB's C-SPANN and KingbaseES' own build take more.
    fn vector_index(
        &self,
        v: &dbine_driver::VectorIndex,
        ctx: &super::VectorIndexCtx<'_>,
    ) -> Result<super::VectorIndexMapping, String> {
        let column = ctx.column;
        use dbine_driver::vector::{metric as m, param};
        let target = column.and_then(|c| match c {
            L::Vector {
                element, sparse, ..
            } => Some(pgvector_type(*element, *sparse)),
            _ => None,
        });
        let mut notes = Vec::new();
        let metric = match v.metric.as_deref().map(|x| x.trim().to_ascii_lowercase()) {
            None => None,
            Some(x) => Some(match x.as_str() {
                "" => return Err("el índice no dice su distancia".into()),
                m::COSINE | m::L2 | m::IP | m::L1 | m::HAMMING | m::JACCARD => x,
                // Squared or not, the nearest are the same: pgvector's L2.
                "euclidean" | "euclidean_distance" | "l2_distance" | "l2distance" | "l2_norm"
                | "l2norm" => m::L2.into(),
                "euclidean_squared" | "squared_euclidean" | "sqeuclidean" | "l2_squared"
                | "squared_l2" | "l2sq" => {
                    notes.push(format!(
                        "la distancia {x} queda l2: los vecinos más cercanos son los mismos, y la distancia que devuelve es su raíz"
                    ));
                    m::L2.into()
                }
                "dot"
                | "dot_product"
                | "dotproduct"
                | "inner_product"
                | "innerproduct"
                | "max_inner_product"
                | "negative_dot_product" => m::IP.into(),
                "manhattan" | "taxicab" | "l1_distance" | "l1distance" => m::L1.into(),
                "cosine_distance" | "cosinedistance" | "cosine_similarity" | "cosinesimil"
                | "angular" => m::COSINE.into(),
                "hamming_distance" => m::HAMMING.into(),
                "jaccard_distance" => m::JACCARD.into(),
                other => return Err(format!("pgvector no tiene la distancia «{other}»")),
            }),
        };
        let metric = match (target, metric) {
            // Between zeros and ones, squared L2 and L1 count the bits that
            // differ: Hamming, the same nearest.
            (Some("bit"), Some(x)) if x == m::L2 || x == m::L1 => {
                notes.push(format!(
                    "la distancia {x} queda hamming: sobre vectores binarios (bit) los vecinos más cercanos son los mismos"
                ));
                Some(m::HAMMING.into())
            }
            (Some("bit"), Some(x)) if x != m::HAMMING && x != m::JACCARD => {
                return Err(format!(
                    "pgvector no tiene la distancia «{x}» para vectores binarios (bit): tiene hamming y jaccard"
                ))
            }
            (Some(ty), Some(x)) if ty != "bit" && (x == m::HAMMING || x == m::JACCARD) => {
                return Err(format!(
                    "pgvector tiene la distancia «{x}» solo para vectores binarios (bit), no para {ty}"
                ))
            }
            (_, metric) => metric,
        };
        let asked = v.algorithm.as_deref().unwrap_or("").to_ascii_lowercase();
        // IVFFlat has no L1 or Jaccard, and doesn't index sparsevec.
        // LanceDB's IVF_HNSW_* are HNSW graphs inside IVF partitions: HNSW.
        let ivf = asked.starts_with("ivf")
            && !asked.contains("hnsw")
            && !matches!(metric.as_deref(), Some(m::L1) | Some(m::JACCARD))
            && target != Some("sparsevec");
        let algorithm = if ivf { "ivfflat" } else { "hnsw" };
        if let (Some(id), Some(ty), Some(L::Vector { dims: Some(n), .. })) =
            (ctx.target_driver, target, column)
        {
            let max = match ty {
                "vector" => Some(2_000),
                "halfvec" => Some(4_000),
                "bit" => Some(64_000),
                _ => None,
            };
            if let (true, Some(max)) = (PGVECTOR_BUILDS.contains(&id), max) {
                if *n > max {
                    return Err(format!(
                        "{} de pgvector indexa hasta {max} dimensiones de {ty} y la columna tiene {n}{}",
                        if ivf { "IVFFlat" } else { "HNSW" },
                        if ty == "vector" && *n <= 4_000 {
                            " (un índice sobre la columna convertida a halfvec llega a 4000)"
                        } else {
                            ""
                        }
                    ));
                }
            }
        }
        let keep: &[&str] = if ivf {
            &[param::LISTS]
        } else {
            &[param::M, param::EF_CONSTRUCTION]
        };
        let params = v
            .params
            .iter()
            .filter(|(k, val)| keep.contains(&k.as_str()) && val.trim().parse::<u32>().is_ok())
            .map(|(k, val)| (k.clone(), val.trim().to_string()))
            .collect();
        Ok(super::VectorIndexMapping {
            kind: Some(algorithm.into()),
            index: dbine_driver::VectorIndex {
                algorithm: Some(algorithm.into()),
                metric,
                params,
            },
            notes,
        })
    }

    fn render_type(&self, t: &L) -> Rendered {
        use IssueCode::*;
        use Severity::*;
        match t {
            L::Vector { dims, element, sparse } => render_vector(*dims, *element, *sparse),
            L::Bool => Rendered::exact("boolean"),
            L::Int { bytes, unsigned } => {
                let b = L::signed_bytes_for(*bytes, *unsigned);
                let r = match b {
                    1 | 2 => Rendered::exact("smallint"),
                    3 | 4 => Rendered::exact("integer"),
                    8 => Rendered::exact("bigint"),
                    _ => Rendered::exact("numeric(39, 0)"),
                };
                if *unsigned {
                    r.with(Info, TypeChanged, "PostgreSQL no tiene enteros sin signo: se usa un tipo más grande con signo.")
                } else {
                    r
                }
            }
            L::Decimal { precision: Some(p), scale } => {
                let s = scale.unwrap_or(0);
                if (*p).max(s) <= MAX_NUMERIC {
                    Rendered::exact(format!("numeric({}, {s})", (*p).max(s)))
                } else {
                    Rendered::exact("numeric")
                        .with(Info, TypeChanged, format!("numeric({p}, {s}) supera la precisión declarable de PostgreSQL (1000): queda numeric sin límite."))
                }
            }
            L::Decimal { precision: None, .. } => Rendered::exact("numeric"),
            L::Float { bytes: 4 } => Rendered::exact("real"),
            L::Float { .. } => Rendered::exact("double precision"),
            L::Money => Rendered::exact("numeric(19, 4)").with(Info, TypeChanged, "Moneda como numeric(19, 4): el tipo money de PostgreSQL depende de la configuración regional."),
            L::Char { len, .. } => match len.unwrap_or(1) {
                n if n <= MAX_VARCHAR => Rendered::exact(format!("char({n})")),
                _ => Rendered::exact("text"),
            },
            L::Varchar { len: Some(n), .. } if *n <= MAX_VARCHAR => Rendered::exact(format!("varchar({n})")),
            L::Varchar { .. } | L::Text { .. } => Rendered::exact("text"),
            L::Binary { len } | L::Varbinary { len } => {
                let r = Rendered::exact("bytea");
                if len.is_some() {
                    r.with(Info, TypeChanged, "bytea no limita el largo.")
                } else {
                    r
                }
            }
            L::Blob => Rendered::exact("bytea"),
            L::Bit { len: Some(n) } => Rendered::exact(format!("bit({n})")),
            L::Bit { len: None } => Rendered::exact("bit varying"),
            L::Date => Rendered::exact("date"),
            L::Time { precision, tz } => Rendered::exact(format!("time{}{}", prec(*precision, 6), if *tz { " with time zone" } else { "" }))
                .with_loss(precision_loss(*precision, 6)),
            L::Timestamp { precision, tz } => {
                Rendered::exact(format!("timestamp{}{}", prec(*precision, 6), if *tz { " with time zone" } else { "" }))
                    .with_loss(precision_loss(*precision, 6))
            }
            L::Interval => Rendered::exact("interval"),
            L::Year => Rendered::exact("smallint").with(Info, TypeChanged, "Año como smallint."),
            L::Uuid => Rendered::exact("uuid"),
            L::Json { binary } => Rendered::exact(if *binary { "jsonb" } else { "json" }),
            L::Xml => Rendered::exact("xml"),
            L::Enum { values } => Rendered::exact(format!("varchar({})", longest(values)))
                .with(Warning, TypeApproximated, format!("PostgreSQL necesita CREATE TYPE para un enumerado: queda como texto. Valores: {}.", values.join(", "))),
            L::Set { values } => Rendered::exact("text[]")
                .with(Warning, TypeApproximated, format!("Conjunto como arreglo de texto. Valores: {}.", values.join(", "))),
            L::Array { of } => {
                let inner = self.render_type(of);
                Rendered { native: format!("{}[]", inner.native), notes: inner.notes }
            }
            L::Map { .. } => Rendered::exact("jsonb").with(Warning, TypeApproximated, "Mapa como jsonb."),
            L::Geometry { kind, srid, geography } => {
                let base = if *geography { "geography" } else { "geometry" };
                let native = match (kind, srid) {
                    (Some(k), Some(s)) => format!("{base}({k}, {s})"),
                    (Some(k), None) => format!("{base}({k})"),
                    _ => base.to_string(),
                };
                Rendered::exact(native).with(Info, TypeChanged, "Requiere la extensión PostGIS.")
            }
            L::Inet => Rendered::exact("inet"),
            L::MacAddr => Rendered::exact("macaddr"),
            L::RowVersion => Rendered::exact("bytea").with(Warning, TypeApproximated, "PostgreSQL no tiene versión de fila automática: queda como bytea y no se actualiza sola."),
            L::Other { native } => Rendered::exact(native.clone()),
        }
    }

    fn render_default(&self, d: &DefaultValue, ty: &L) -> Option<String> {
        match (d, uuid_slot(ty)) {
            (DefaultValue::NewUuid, UuidSlot::Native) => Some("gen_random_uuid()".into()),
            (DefaultValue::NewUuid, UuidSlot::Text) => Some("(gen_random_uuid())::text".into()),
            (DefaultValue::NewUuid, UuidSlot::Binary) => {
                Some("decode(replace((gen_random_uuid())::text, '-', ''), 'hex')".into())
            }
            (DefaultValue::NewUuid, UuidSlot::None) => None,
            (DefaultValue::CurrentTimestamp, _) if matches!(ty, L::Date) => {
                Some("CURRENT_DATE".into())
            }
            (DefaultValue::CurrentTimestamp, _) if matches!(ty, L::Time { .. }) => {
                Some("CURRENT_TIME".into())
            }
            _ => standard_default(d, ty, "CURRENT_TIMESTAMP", Some("gen_random_uuid()"), false),
        }
    }

    fn caps(&self) -> Caps {
        Caps {
            foreign_keys: true,
            on_delete: ALL_ACTIONS,
            on_update: ALL_ACTIONS,
            indexes: true,
            partial_indexes: true,
            supports_include: true,
            auto_increment: true,
            defaults: true,
            nullability: true,
            comments: true,
            max_identifier: 63,
            case: IdentCase::Lower,
            vector_indexes: true,
            vectors: true,
        }
    }

    fn implies_auto_increment(&self, t: &TypeSpec) -> bool {
        matches!(
            t.name.as_str(),
            "serial" | "serial2" | "serial4" | "serial8" | "smallserial" | "bigserial"
        )
    }

    /// Identity columns must be `smallint`, `integer` or `bigint`.
    fn finalize(&self, t: &mut TableSchema, report: &mut Report) {
        for c in t.columns.iter_mut().filter(|c| c.auto_increment) {
            let ok = matches!(
                self.parse_type(&crate::parse::parse(&c.data_type)),
                L::Int {
                    bytes: 1..=8,
                    unsigned: false
                }
            );
            if !ok {
                report.push(
                    Severity::Loss,
                    IssueCode::RangeLoss,
                    &t.name,
                    Some(&c.name),
                    format!("Una columna de identidad de PostgreSQL tiene que ser entera: «{}» pasa a bigint.", c.data_type),
                );
                c.data_type = "bigint".into();
            }
        }
    }
}

/// A vector type's name as this dialect reads it: pgvector's `vector`,
/// `halfvec` and `sparsevec`, CrateDB's `float_vector` (a schema in front
/// is ignored). The element and whether it is sparse.
fn vector_kind(name: &str) -> Option<(dbine_driver::VectorElement, bool)> {
    use dbine_driver::VectorElement as E;
    let base = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
    Some(match base {
        "vector" | "float_vector" => (E::F32, false),
        "halfvec" => (E::F16, false),
        "sparsevec" => (E::F32, true),
        _ => return None,
    })
}

/// The driver ids whose HNSW and IVFFlat indexes are pgvector's (or
/// openGauss' DataVec, with the same limits), as the PostgreSQL driver
/// checks them: not YugabyteDB (ybhnsw), CockroachDB (C-SPANN),
/// KingbaseES (its own build) nor the engines without pgvector.
const PGVECTOR_BUILDS: &[&str] = &[
    "postgres",
    "timescaledb",
    "alloydb",
    "cloudsql_postgres",
    "aurora_postgres",
    "edb",
    "fujitsu",
    "opengauss",
    "greenplum",
    "cloudberry",
    "greengage",
];

/// Largest dimension of pgvector's `vector` and `halfvec` columns.
const MAX_VECTOR_DIMS: u32 = 16_000;

/// The pgvector type a vector becomes ([`render_vector`]): `sparsevec`,
/// `bit` for binary vectors, `halfvec` for half and brain floats, else
/// `vector`.
fn pgvector_type(element: dbine_driver::VectorElement, sparse: bool) -> &'static str {
    use dbine_driver::VectorElement as E;
    match (element, sparse) {
        (_, true) => "sparsevec",
        (E::Bit, false) => "bit",
        (E::F16 | E::Bf16, false) => "halfvec",
        _ => "vector",
    }
}

/// A vector in pgvector's types: `vector(n)` for 32-bit floats, `halfvec(n)`
/// for half floats, `sparsevec(n)` for sparse ones, `bit(n)` for binary
/// vectors; the other elements as `vector(n)`, which holds them.
fn render_vector(
    dims: Option<u32>,
    element: dbine_driver::VectorElement,
    sparse: bool,
) -> Rendered {
    use dbine_driver::VectorElement as E;
    use IssueCode::*;
    use Severity::*;
    let with_dims = |base: &str| match dims {
        Some(n) => format!("{base}({n})"),
        None => base.to_string(),
    };
    let r = if sparse {
        Rendered::exact(with_dims("sparsevec"))
    } else {
        match element {
            E::F32 => Rendered::exact(with_dims("vector")),
            E::F16 => Rendered::exact(with_dims("halfvec")),
            E::Bit => match dims {
                Some(n) => Rendered::exact(format!("bit({n})")),
                None => Rendered::exact("bit varying"),
            },
            E::Bf16 => Rendered::exact(with_dims("halfvec")).with(
                Loss,
                PrecisionLoss,
                "pgvector no tiene bfloat16: queda halfvec (media precisión IEEE), con menos rango.",
            ),
            E::F64 => Rendered::exact(with_dims("vector")).with(
                Loss,
                PrecisionLoss,
                "pgvector guarda los vectores en float32: los valores de 64 bits se redondean.",
            ),
            E::I8 | E::U8 => Rendered::exact(with_dims("vector")).with(
                Info,
                TypeChanged,
                "Vector de enteros de 8 bits como vector de float32: los valores se conservan.",
            ),
            E::I32 => Rendered::exact(with_dims("vector")).with(
                Loss,
                PrecisionLoss,
                "Vector de enteros de 32 bits como vector de float32: los valores pasados de 16777216 (2^24) se redondean.",
            ),
            E::Other => Rendered::exact(with_dims("vector")).with(
                Warning,
                TypeApproximated,
                "Tipo de elemento desconocido: queda vector de float32.",
            ),
        }
    };
    let r = if element == E::Bit && !sparse {
        r
    } else {
        r.with(Info, TypeChanged, "Requiere la extensión pgvector.")
    };
    match dims {
        Some(n) if n > MAX_VECTOR_DIMS && !sparse && element != E::Bit => r.with(
            Warning,
            RangeLoss,
            format!(
                "pgvector admite hasta {MAX_VECTOR_DIMS} dimensiones en un vector: {n} no entra."
            ),
        ),
        _ => r,
    }
}

/// `(p)` when the precision isn't the engine's default.
pub(crate) fn prec(p: Option<u8>, max: u8) -> String {
    match p {
        Some(p) => format!("({})", p.min(max)),
        None => String::new(),
    }
}

pub(crate) fn precision_loss(p: Option<u8>, max: u8) -> Option<String> {
    p.filter(|p| *p > max)
        .map(|p| format!("Precisión de {p} decimales de segundo reducida a {max}."))
}

pub(crate) fn longest(values: &[String]) -> usize {
    values
        .iter()
        .map(|v| v.chars().count())
        .max()
        .unwrap_or(1)
        .max(1)
}

/// Longest value of a SET: every member, comma-separated.
pub(crate) fn set_len(values: &[String]) -> usize {
    (values.iter().map(|v| v.chars().count()).sum::<usize>() + values.len().saturating_sub(1))
        .max(1)
}

/// `decimal(p, s)` fitted to an engine's limits, keeping the integer digits
/// first (a value that doesn't fit is an error; lost decimals only round).
/// Returns `(precision, scale, lossy)`.
pub(crate) fn fit_decimal(p: u32, s: u32, max_p: u32, max_s: u32) -> (u32, u32, bool) {
    // A scale above the precision (Oracle NUMBER(3, 5)) is 0.00ddd: the
    // same values fit in (s, s).
    let p = p.max(s);
    let int = p - s;
    let int_fit = int.min(max_p);
    let scale = s.min(max_s).min(max_p - int_fit);
    ((int_fit + scale).max(1), scale, int_fit < int || scale < s)
}

/// Where a "new UUID" default can go, by the column's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UuidSlot {
    /// A UUID type.
    Native,
    /// Text of at least 36 characters: the canonical spelling.
    Text,
    /// Bytes of at least 16: the raw value.
    Binary,
    None,
}

pub(crate) fn uuid_slot(ty: &L) -> UuidSlot {
    let fits = |len: &Option<u32>, min: u32| len.is_none_or(|n| n >= min);
    match ty {
        L::Uuid => UuidSlot::Native,
        L::Char { len, .. } | L::Varchar { len, .. } if fits(len, 36) => UuidSlot::Text,
        L::Text { .. } => UuidSlot::Text,
        L::Binary { len } | L::Varbinary { len } if fits(len, 16) => UuidSlot::Binary,
        L::Blob => UuidSlot::Binary,
        _ => UuidSlot::None,
    }
}

/// Keep one auto-increment column (the key's, else the first): engines with
/// one identity per table (SQL Server, Oracle, MySQL).
pub(crate) fn single_auto_increment(t: &mut TableSchema, report: &mut Report, engine: &str) {
    let pk: Vec<String> = t
        .primary_key
        .as_ref()
        .map(|k| k.columns.clone())
        .unwrap_or_default();
    let keep = t
        .columns
        .iter()
        .find(|c| c.auto_increment && pk.contains(&c.name))
        .or_else(|| t.columns.iter().find(|c| c.auto_increment))
        .map(|c| c.name.clone());
    for c in t
        .columns
        .iter_mut()
        .filter(|c| c.auto_increment && Some(&c.name) != keep.as_ref())
    {
        c.auto_increment = false;
        report.push(
            Severity::Loss,
            IssueCode::AutoIncrementDropped,
            &t.name,
            Some(&c.name),
            format!(
                "{engine} admite una sola columna autoincremental por tabla: esta deja de serlo."
            ),
        );
    }
}

impl Rendered {
    /// Add a precision-loss note when there is one.
    pub(crate) fn with_loss(self, loss: Option<String>) -> Self {
        match loss {
            Some(m) => self.with(Severity::Loss, IssueCode::PrecisionLoss, m),
            None => self,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::VectorIndexPair as _;
    use crate::parse::parse;

    fn ty(s: &str) -> L {
        Postgres.parse_type(&parse(s))
    }

    #[test]
    fn parses_format_type_spellings() {
        assert_eq!(
            ty("character varying(20)"),
            L::Varchar {
                len: Some(20),
                unicode: true
            }
        );
        assert_eq!(ty("character varying"), L::Text { unicode: true });
        assert_eq!(
            ty("character(10)"),
            L::Char {
                len: Some(10),
                unicode: true
            }
        );
        assert_eq!(
            ty("numeric(10,2)"),
            L::Decimal {
                precision: Some(10),
                scale: Some(2)
            }
        );
        assert_eq!(
            ty("numeric"),
            L::Decimal {
                precision: None,
                scale: None
            }
        );
        assert_eq!(
            ty("timestamp(3) with time zone"),
            L::Timestamp {
                precision: Some(3),
                tz: true
            }
        );
        assert_eq!(
            ty("timestamp without time zone"),
            L::Timestamp {
                precision: None,
                tz: false
            }
        );
        assert_eq!(
            ty("time(6) without time zone"),
            L::Time {
                precision: Some(6),
                tz: false
            }
        );
        assert_eq!(
            ty("time with time zone"),
            L::Time {
                precision: None,
                tz: true
            }
        );
        assert_eq!(ty("double precision"), L::Float { bytes: 8 });
        assert_eq!(ty("bit varying(5)"), L::Bit { len: Some(5) });
        assert_eq!(ty("interval"), L::Interval);
        assert_eq!(ty("interval year to month"), L::Interval);
        assert_eq!(ty("interval day to second(3)"), L::Interval);
        assert_eq!(
            ty("\"char\""),
            L::Char {
                len: Some(1),
                unicode: false
            }
        );
        assert_eq!(
            ty("integer GENERATED ALWAYS AS ((a + 1)) STORED"),
            L::int(4)
        );
        assert_eq!(
            ty("oid"),
            L::Int {
                bytes: 4,
                unsigned: true
            }
        );
        assert!(matches!(ty("mood"), L::Other { .. }));
    }

    #[test]
    fn renders_limits() {
        assert_eq!(
            Postgres
                .render_type(&L::Decimal {
                    precision: Some(3),
                    scale: Some(5)
                })
                .native,
            "numeric(5, 5)"
        );
        assert_eq!(
            Postgres
                .render_type(&L::Decimal {
                    precision: Some(2000),
                    scale: Some(2)
                })
                .native,
            "numeric"
        );
        assert_eq!(
            Postgres
                .render_type(&L::Varchar {
                    len: Some(20_000_000),
                    unicode: true
                })
                .native,
            "text"
        );
    }

    #[test]
    fn uuid_defaults_follow_the_column() {
        let d = DefaultValue::NewUuid;
        assert_eq!(
            Postgres.render_default(&d, &L::Uuid).as_deref(),
            Some("gen_random_uuid()")
        );
        assert_eq!(
            Postgres
                .render_default(
                    &d,
                    &L::Varchar {
                        len: Some(36),
                        unicode: true
                    }
                )
                .as_deref(),
            Some("(gen_random_uuid())::text")
        );
        assert!(Postgres
            .render_default(&d, &L::Blob)
            .unwrap()
            .starts_with("decode("));
        assert_eq!(Postgres.render_default(&d, &L::int(4)), None);
    }

    #[test]
    fn fits_decimals_keeping_integer_digits() {
        assert_eq!(fit_decimal(65, 30, 38, 38), (38, 3, true));
        assert_eq!(fit_decimal(10, 2, 38, 38), (10, 2, false));
        assert_eq!(fit_decimal(40, 35, 65, 30), (35, 30, true));
        assert_eq!(fit_decimal(3, 5, 38, 38), (5, 5, false));
        assert_eq!(fit_decimal(50, 0, 38, 38), (38, 0, true));
    }

    #[test]
    fn vectors_round_trip() {
        use dbine_driver::VectorElement as E;
        let v = |dims, element, sparse| L::Vector {
            dims,
            element,
            sparse,
        };
        for (native, logical) in [
            ("vector(3)", v(Some(3), E::F32, false)),
            ("vector", v(None, E::F32, false)),
            ("halfvec(1536)", v(Some(1536), E::F16, false)),
            ("sparsevec(5)", v(Some(5), E::F32, true)),
        ] {
            assert_eq!(ty(native), logical, "{native}");
            assert_eq!(Postgres.render_type(&logical).native, native);
        }
        // Schema-qualified, CockroachDB's and CrateDB's spellings.
        assert_eq!(ty("extensions.vector(3)"), v(Some(3), E::F32, false));
        assert_eq!(ty("VECTOR(3)"), v(Some(3), E::F32, false));
        assert_eq!(ty("FLOAT_VECTOR(3)"), v(Some(3), E::F32, false));
        // bit(n) stays a bit string; a binary vector renders as one.
        assert_eq!(ty("bit(4)"), L::Bit { len: Some(4) });
        assert_eq!(
            Postgres.render_type(&v(Some(8), E::Bit, false)).native,
            "bit(8)"
        );
        // Other elements.
        let f64v = Postgres.render_type(&v(Some(3), E::F64, false));
        assert_eq!(f64v.native, "vector(3)");
        assert!(f64v.notes.iter().any(|n| n.severity == Severity::Loss));
        assert_eq!(
            Postgres.render_type(&v(Some(3), E::I8, false)).native,
            "vector(3)"
        );
        assert_eq!(
            Postgres.render_type(&v(Some(3), E::Bf16, false)).native,
            "halfvec(3)"
        );
        let big = Postgres.render_type(&v(Some(20_000), E::F32, false));
        assert!(big.notes.iter().any(|n| n.code == IssueCode::RangeLoss));
    }

    #[test]
    fn vector_indexes_from_other_families() {
        use dbine_driver::VectorIndex;
        let vi = |alg: &str, m: &str, params: &[(&str, &str)]| VectorIndex {
            algorithm: Some(alg.into()),
            metric: Some(m.into()),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let (kind, v) = Postgres
            .vector_index_pair(
                &vi(
                    "hnsw",
                    "cosine",
                    &[
                        ("m", "32"),
                        ("ef_construction", "200"),
                        ("quantization", "int8"),
                    ],
                ),
                None,
            )
            .unwrap();
        assert_eq!(kind.as_deref(), Some("hnsw"));
        assert_eq!(
            v,
            vi("hnsw", "cosine", &[("m", "32"), ("ef_construction", "200")])
        );
        let (kind, v) = Postgres
            .vector_index_pair(&vi("IVF_FLAT", "euclidean", &[("lists", "100")]), None)
            .unwrap();
        assert_eq!(kind.as_deref(), Some("ivfflat"));
        assert_eq!(v, vi("ivfflat", "l2", &[("lists", "100")]));
        // LanceDB's IVF_HNSW_* are HNSW graphs (inside IVF partitions):
        // HNSW, with their `m` and `ef_construction`.
        let (kind, v) = Postgres
            .vector_index_pair(
                &vi(
                    "ivf_hnsw_sq",
                    "cosine",
                    &[("m", "24"), ("ef_construction", "80"), ("lists", "4")],
                ),
                None,
            )
            .unwrap();
        assert_eq!(kind.as_deref(), Some("hnsw"));
        assert_eq!(
            v,
            vi("hnsw", "cosine", &[("m", "24"), ("ef_construction", "80")])
        );
        // DiskANN, C-SPANN, a flat index…: HNSW.
        let (_, v) = Postgres
            .vector_index_pair(
                &vi("diskann", "dot_product", &[("num_neighbors", "50")]),
                None,
            )
            .unwrap();
        assert_eq!(v, vi("hnsw", "ip", &[]));
        let (_, v) = Postgres
            .vector_index_pair(&dbine_driver::VectorIndex::default(), None)
            .unwrap();
        assert_eq!(v.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(v.metric, None);
        assert!(Postgres
            .vector_index_pair(&vi("hnsw", "chebyshev", &[]), None)
            .is_err());
        // Other families' spellings: Oracle's, Elasticsearch's, OpenSearch's…
        for (from, to) in [
            ("EUCLIDEAN_SQUARED", "l2"),
            ("l2_norm", "l2"),
            ("squared_l2", "l2"),
            ("L2Distance", "l2"),
            ("cosinesimil", "cosine"),
            ("innerproduct", "ip"),
            ("dotProduct", "ip"),
            ("MANHATTAN", "l1"),
            ("hamming_distance", "hamming"),
        ] {
            let (_, v) = Postgres
                .vector_index_pair(&vi("hnsw", from, &[]), None)
                .unwrap();
            assert_eq!(v.metric.as_deref(), Some(to), "{from}");
        }
    }

    /// The column the index searches decides the pgvector type and so the
    /// operator classes: binary vectors (`bit(n)`) take Hamming and
    /// Jaccard, and sparse ones no IVFFlat. Without a target driver the
    /// dimension doesn't refuse anything (see
    /// `pgvector_limits_follow_the_target_driver`).
    #[test]
    fn vector_indexes_follow_their_column() {
        use dbine_driver::{VectorElement as E, VectorIndex};
        let vi = |alg: &str, m: &str| VectorIndex {
            algorithm: Some(alg.into()),
            metric: Some(m.into()),
            params: [("lists".to_string(), "10".to_string())].into(),
        };
        let col = |dims: u32, element, sparse| L::Vector {
            dims: Some(dims),
            element,
            sparse,
        };
        let bits = col(64, E::Bit, false);
        // Squared L2 and L1 between zeros and ones are Hamming.
        for m in ["euclidean", "l2", "manhattan"] {
            let (_, v) = Postgres
                .vector_index_pair(&vi("hnsw", m), Some(&bits))
                .unwrap();
            assert_eq!(v.metric.as_deref(), Some("hamming"), "{m}");
        }
        let (kind, v) = Postgres
            .vector_index_pair(&vi("ivf", "hamming"), Some(&bits))
            .unwrap();
        assert_eq!(
            (kind.as_deref(), v.metric.as_deref()),
            (Some("ivfflat"), Some("hamming"))
        );
        let (_, v) = Postgres
            .vector_index_pair(&vi("hnsw", "jaccard"), Some(&bits))
            .unwrap();
        assert_eq!(v.metric.as_deref(), Some("jaccard"));
        let why = Postgres
            .vector_index_pair(&vi("hnsw", "cosine"), Some(&bits))
            .unwrap_err();
        assert!(why.contains("bit") && why.contains("hamming"), "{why}");
        // Hamming on a float vector: none.
        for c in [
            col(3, E::F32, false),
            col(3, E::F16, false),
            col(3, E::F32, true),
        ] {
            assert!(
                Postgres
                    .vector_index_pair(&vi("hnsw", "hamming"), Some(&c))
                    .is_err(),
                "{c:?}"
            );
        }
        // IVFFlat doesn't index sparsevec: HNSW.
        let (kind, v) = Postgres
            .vector_index_pair(&vi("ivf_flat", "ip"), Some(&col(30_000, E::F32, true)))
            .unwrap();
        assert_eq!(kind.as_deref(), Some("hnsw"));
        assert!(v.params.is_empty());
        // Past pgvector's 2000 dimensions (4000 of halfvec), with no target
        // driver: kept.
        for (alg, c) in [
            ("hnsw", col(3072, E::F32, false)),
            ("ivf", col(3072, E::F32, false)),
            ("hnsw", col(3072, E::F16, false)),
            ("hnsw", col(3072, E::Bf16, false)),
            ("ivf", col(4001, E::F16, false)),
            ("hnsw", col(2000, E::F64, false)),
        ] {
            let (kind, v) = Postgres
                .vector_index_pair(&vi(alg, "cosine"), Some(&c))
                .unwrap_or_else(|e| panic!("{alg} {c:?}: {e}"));
            let want = if alg == "ivf" { "ivfflat" } else { "hnsw" };
            assert_eq!(kind.as_deref(), Some(want), "{c:?}");
            assert_eq!(v.metric.as_deref(), Some("cosine"), "{c:?}");
        }
        // Without the column: as before.
        assert!(Postgres
            .vector_index_pair(&vi("hnsw", "hamming"), None)
            .is_ok());
    }

    /// pgvector's HNSW and IVFFlat take up to 2000 dimensions of `vector`,
    /// 4000 of `halfvec` and 64000 of `bit` on the engines that build
    /// them; YugabyteDB, CockroachDB and KingbaseES take more. A distance
    /// that changes is said.
    #[test]
    fn pgvector_limits_follow_the_target_driver() {
        use crate::dialect::VectorIndexCtx;
        use dbine_driver::{VectorElement as E, VectorIndex};
        let vi = |alg: &str, m: &str| VectorIndex {
            algorithm: Some(alg.into()),
            metric: Some(m.into()),
            ..Default::default()
        };
        let col = |dims: u32, element| L::Vector {
            dims: Some(dims),
            element,
            sparse: false,
        };
        let map = |v: &VectorIndex, c: &L, to: &str| {
            let ctx = VectorIndexCtx {
                column: Some(c),
                target_driver: Some(to),
            };
            Postgres.vector_index(v, &ctx)
        };
        for (c, max, ty) in [
            (col(2001, E::F32), 2000, "vector"),
            (col(4001, E::F16), 4000, "halfvec"),
            (col(64_001, E::Bit), 64_000, "bit"),
        ] {
            let m = if ty == "bit" { "hamming" } else { "cosine" };
            for to in [
                "postgres",
                "timescaledb",
                "alloydb",
                "aurora_postgres",
                "opengauss",
            ] {
                for alg in ["hnsw", "ivfflat"] {
                    let e = map(&vi(alg, m), &c, to).unwrap_err();
                    assert!(
                        e.contains(&format!("hasta {max} dimensiones de {ty}")),
                        "{to} {alg}: {e}"
                    );
                }
            }
            for to in ["yugabytedb", "cockroachdb", "kingbase"] {
                assert!(map(&vi("hnsw", m), &c, to).is_ok(), "{to} {ty}");
            }
        }
        for c in [col(2000, E::F32), col(4000, E::F16), col(64_000, E::Bit)] {
            let m = if matches!(
                c,
                L::Vector {
                    element: E::Bit,
                    ..
                }
            ) {
                "hamming"
            } else {
                "cosine"
            };
            let out = map(&vi("hnsw", m), &c, "postgres").unwrap();
            assert!(out.notes.is_empty(), "{:?}", out.notes);
        }
        // A vector a halfvec index could take says so.
        let e = map(&vi("hnsw", "cosine"), &col(3072, E::F32), "postgres").unwrap_err();
        assert!(e.contains("halfvec llega a 4000"), "{e}");
        // Distances that change, said.
        let out = map(&vi("hnsw", "l2_squared"), &col(3, E::F32), "postgres").unwrap();
        assert_eq!(out.index.metric.as_deref(), Some("l2"));
        assert!(
            out.notes[0].contains("l2_squared queda l2"),
            "{:?}",
            out.notes
        );
        for from in ["l2", "l1"] {
            let out = map(&vi("hnsw", from), &col(16, E::Bit), "postgres").unwrap();
            assert_eq!(out.index.metric.as_deref(), Some("hamming"));
            assert!(
                out.notes[0].contains(&format!("{from} queda hamming")),
                "{:?}",
                out.notes
            );
        }
        let out = map(&vi("hnsw", "euclidean"), &col(3, E::F32), "postgres").unwrap();
        assert!(out.notes.is_empty(), "{:?}", out.notes);
    }

    /// From another family: a binary vector becomes `bit(n)` with a Hamming
    /// index (Oracle's euclidean over bits, said), and a vector wider than
    /// pgvector's index (3072 dimensions) keeps its index where the engine
    /// builds it (YugabyteDB's ybhnsw, CockroachDB's C-SPANN, KingbaseES)
    /// and loses it, with the reason, where pgvector's HNSW would refuse
    /// it (PostgreSQL, openGauss' DataVec).
    #[test]
    fn vector_indexes_from_oracle_follow_their_column() {
        let mut t = vector_table();
        t.columns[1].data_type = "VECTOR(64, BINARY)".into();
        t.columns.push(dbine_driver::ColumnDef {
            name: "w".into(),
            data_type: "VECTOR(3072, FLOAT32)".into(),
            nullable: true,
            ..Default::default()
        });
        t.indexes[0].kind = None;
        t.indexes[0].vector = Some(dbine_driver::VectorIndex {
            algorithm: Some("hnsw".into()),
            metric: Some("euclidean".into()),
            params: Default::default(),
        });
        let mut wide = t.indexes[0].clone();
        wide.name = "ix_w".into();
        wide.columns = vec!["w".into()];
        wide.vector.as_mut().unwrap().metric = Some("cosine".into());
        t.indexes.push(wide);
        for to in [
            "postgres",
            "cockroachdb",
            "yugabytedb",
            "risingwave",
            "opengauss",
            "kingbase",
        ] {
            let c = crate::convert::convert(
                &[t.clone()],
                "oracle",
                to,
                &crate::convert::Options::default(),
            )
            .unwrap();
            let out = &c.tables[0];
            assert_eq!(out.columns[1].data_type, "bit(64)", "{to}");
            assert_eq!(out.columns[2].data_type, "vector(3072)", "{to}");
            assert_eq!(
                out.indexes[0].vector.as_ref().unwrap().metric.as_deref(),
                Some("hamming"),
                "{to}"
            );
            assert!(
                c.issues.iter().any(|i| i.code == IssueCode::IndexChanged
                    && i.object.as_deref() == Some("ix_v")
                    && i.message.contains("l2 queda hamming")),
                "{to}: {:?}",
                c.issues
            );
            if matches!(to, "postgres" | "opengauss") {
                assert_eq!(out.indexes.len(), 1, "{to}: {:?}", c.issues);
                assert!(
                    c.issues.iter().any(|i| i.code == IssueCode::IndexDropped
                        && i.object.as_deref() == Some("ix_w")
                        && i.message.contains("hasta 2000 dimensiones")
                        && i.message.contains("3072")),
                    "{to}: {:?}",
                    c.issues
                );
                continue;
            }
            assert_eq!(out.indexes.len(), 2, "{to}: {:?}", c.issues);
            let w = &out.indexes[1];
            assert_eq!(w.columns, ["w"], "{to}");
            assert_eq!(w.kind.as_deref(), Some("hnsw"), "{to}");
            assert_eq!(
                w.vector.as_ref().unwrap().metric.as_deref(),
                Some("cosine"),
                "{to}"
            );
            assert!(
                !c.issues.iter().any(|i| i.code == IssueCode::IndexDropped),
                "{to}: {:?}",
                c.issues
            );
        }
    }

    fn vector_table() -> TableSchema {
        TableSchema {
            kind: "table".into(),
            name: "items".into(),
            columns: vec![
                dbine_driver::ColumnDef {
                    name: "id".into(),
                    data_type: "integer".into(),
                    ..Default::default()
                },
                dbine_driver::ColumnDef {
                    name: "v".into(),
                    data_type: "vector(3)".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            primary_key: Some(dbine_driver::KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            indexes: vec![dbine_driver::IndexDef {
                name: "ix_v".into(),
                columns: vec!["v".into()],
                kind: Some("hnsw".into()),
                vector: Some(dbine_driver::VectorIndex {
                    algorithm: Some("hnsw".into()),
                    metric: Some("cosine".into()),
                    params: [("m".to_string(), "16".to_string())].into(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_pgvector_table_converts() {
        let opts = crate::convert::Options::default();
        // Within the family (CockroachDB too): the type and the index as
        // they are; each driver writes its own index syntax.
        for to in ["postgres", "timescaledb", "cockroachdb"] {
            let c = crate::convert::convert(&[vector_table()], "postgres", to, &opts).unwrap();
            assert_eq!(c.tables[0].columns[1].data_type, "vector(3)", "{to}");
            assert_eq!(
                c.tables[0].indexes[0].vector,
                vector_table().indexes[0].vector
            );
        }
        // To a family without vectors: a list of floats, and the vector
        // index left out with its reason.
        let c = crate::convert::convert(&[vector_table()], "postgres", "firebird", &opts).unwrap();
        assert!(c.tables[0].indexes.is_empty());
        assert!(c
            .issues
            .iter()
            .any(|i| i.code == IssueCode::IndexDropped && i.message.contains("índice vectorial")));
        assert!(c
            .issues
            .iter()
            .any(|i| i.code == IssueCode::TypeApproximated && i.object.as_deref() == Some("v")));
    }

    #[test]
    fn identity_must_be_an_integer() {
        let mut t = TableSchema {
            name: "t".into(),
            columns: vec![dbine_driver::ColumnDef {
                name: "id".into(),
                data_type: "numeric(39, 0)".into(),
                auto_increment: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut r = Report::default();
        Postgres.finalize(&mut t, &mut r);
        assert_eq!(t.columns[0].data_type, "bigint");
        assert_eq!(r.issues[0].code, IssueCode::RangeLoss);
    }
}
