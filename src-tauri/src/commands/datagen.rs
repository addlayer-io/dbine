//! "Generar datos de prueba…" on a table (docs/test-data.md): rows of
//! made-up but plausible values, inserted in batches through the driver's
//! `insert_script` on a session of its own, like an import. Works on every
//! engine that inserts from DBine; the generators live here, not in the
//! drivers.
//!
//! Each column gets a generator: chosen by the user, or "auto" from its
//! name and type. Identity / auto-increment columns are skipped, primary
//! keys stay unique, foreign keys take values the parent table already has,
//! and texts respect the column's length.

use crate::commands::schema::driver_of;
use crate::commands::vectors;
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use chrono::{Duration as Days, NaiveDate};
use dbine_driver::{ColumnInfo, ObjectRef, QueryOutcome, ResultColumn, VectorElement, VectorMeta};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

const PROGRESS_EVERY: Duration = Duration::from_millis(300);
/// Values read from a parent table for a foreign key.
const FK_SAMPLE: u32 = 1000;
/// Rows at most per run.
const MAX_ROWS: u64 = 10_000_000;

// -- random numbers --------------------------------------------------------------------

/// xorshift64*: fast, good enough for test data, no dependency. Masking
/// (`subset`) seeds it from each original value.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: Option<u64>) -> Self {
        let s = seed.unwrap_or_else(|| uuid::Uuid::new_v4().as_u64_pair().0);
        Rng(s | 1)
    }
    pub(crate) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// In `[lo, hi]`.
    pub(crate) fn range(&mut self, lo: i64, hi: i64) -> i64 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next() % ((hi - lo) as u64 + 1)) as i64
    }
    pub(crate) fn float(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[(self.next() % items.len() as u64) as usize]
    }
    fn percent(&mut self, p: u8) -> bool {
        p > 0 && (self.next() % 100) < p as u64
    }
}

const FIRST: &[&str] = &[
    "Ana",
    "Juan",
    "María",
    "Lucas",
    "Sofía",
    "Mateo",
    "Valentina",
    "Martín",
    "Camila",
    "Diego",
    "Lucía",
    "Tomás",
    "Julieta",
    "Nicolás",
    "Emma",
    "Liam",
    "Olivia",
    "Noah",
    "Mia",
    "James",
    "Laura",
    "Pedro",
    "Carla",
    "Pablo",
    "Elena",
    "Andrés",
    "Paula",
    "Bruno",
];
const LAST: &[&str] = &[
    "García",
    "Fernández",
    "González",
    "Rodríguez",
    "López",
    "Martínez",
    "Pérez",
    "Gómez",
    "Díaz",
    "Romero",
    "Sosa",
    "Torres",
    "Álvarez",
    "Ruiz",
    "Smith",
    "Johnson",
    "Brown",
    "Rossi",
    "Silva",
    "Costa",
    "Moreau",
    "Bianchi",
    "Müller",
    "Navarro",
];
const CITIES: &[&str] = &[
    "Buenos Aires",
    "Córdoba",
    "Rosario",
    "Montevideo",
    "Santiago",
    "Lima",
    "Bogotá",
    "Ciudad de México",
    "Madrid",
    "Barcelona",
    "São Paulo",
    "Lisboa",
    "Roma",
    "París",
    "Nueva York",
    "Londres",
];
const COUNTRIES: &[&str] = &[
    "Argentina",
    "Uruguay",
    "Chile",
    "Perú",
    "Colombia",
    "México",
    "España",
    "Brasil",
    "Portugal",
    "Italia",
    "Francia",
    "Estados Unidos",
];
const COMPANIES: &[&str] = &[
    "Acme",
    "Globex",
    "Initech",
    "Umbrella",
    "Stark",
    "Wayne",
    "Hooli",
    "Vandelay",
    "Soylent",
    "Tyrell",
    "Cyberdyne",
    "Wonka",
];
const STREETS: &[&str] = &[
    "San Martín",
    "Belgrano",
    "Rivadavia",
    "Sarmiento",
    "Mitre",
    "Corrientes",
    "Main St",
    "Oak Ave",
    "Gran Vía",
    "Rua Augusta",
];
pub(crate) const WORDS: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "datos",
    "prueba",
    "cliente",
    "venta",
    "pedido",
    "rápido",
    "nuevo",
    "estado",
    "valor",
    "total",
    "nota",
    "general",
    "activo",
    "pendiente",
    "servicio",
    "producto",
    "detalle",
    "orden",
    "registro",
];
const DOMAINS: &[&str] = &["ejemplo.com", "example.org", "correo.test", "mail.test"];

// -- generators ------------------------------------------------------------------------

/// A column's generator as the user set it ("auto" when not).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ColumnGen {
    pub name: String,
    #[serde(default)]
    pub generator: String,
    /// Generator settings: `min`, `max`, `start`, `step`, `values`, `value`,
    /// `scale`, `words`…
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// Share of NULLs (nullable columns only).
    #[serde(default)]
    pub null_percent: u8,
}

/// What a column becomes once its generator is resolved.
#[derive(Debug, Clone)]
enum Gen {
    /// Left out of the INSERT (identity, defaults).
    Skip,
    Null,
    Fixed(String),
    Seq {
        next: i64,
        step: i64,
    },
    Int {
        min: i64,
        max: i64,
    },
    Dec {
        min: f64,
        max: f64,
        scale: u32,
    },
    Bool,
    Date {
        from: NaiveDate,
        days: i64,
        time: bool,
    },
    Uuid,
    Text {
        min: usize,
        max: usize,
    },
    First,
    Last,
    Full,
    Email,
    Phone,
    City,
    Country,
    Company,
    Address,
    List(Vec<String>),
    /// Values taken from the parent of a foreign key.
    Pool(Vec<Value>),
    /// A random vector of `dims` numbers of `element` (floats of length 1,
    /// bytes, bits), as the array an insert script takes.
    Vector {
        dims: usize,
        element: VectorElement,
    },
    /// A random sparse vector in its engine's text ([`vectors::SparseText`],
    /// [`random_sparse_text`]): of `dims` dimensions, the range its positions
    /// come from where the engine keeps none (a token map has neither).
    Sparse {
        dims: usize,
        element: VectorElement,
        text: vectors::SparseText,
    },
}

/// Numbers in a generated vector when its column doesn't say.
const VECTOR_DIMS: usize = 8;
/// The dimensions a generated sparse vector's positions come from when its
/// column declares none (Qdrant's, Milvus's, Pinecone's, Chroma's and
/// OpenSearch's sparse vectors, a `sparsevec` without one) and the
/// generator's setting is empty: positions 1 to 998 ([`random_sparse`]).
pub(crate) const SPARSE_DIMS: usize = 1000;

/// The generator ids the dialog offers (besides "auto").
pub const GENERATORS: &[&str] = &[
    "skip",
    "null",
    "fixed",
    "sequence",
    "integer",
    "decimal",
    "boolean",
    "date",
    "datetime",
    "uuid",
    "text",
    "first_name",
    "last_name",
    "full_name",
    "email",
    "phone",
    "city",
    "country",
    "company",
    "address",
    "list",
    "foreign_key",
    "vector",
];

/// The generators the dialog offers for a table's columns: the vector one
/// only where the table has a vector column.
fn offered(metas: &[Meta]) -> Vec<&'static str> {
    let has_vectors = metas.iter().any(|m| m.vector.is_some());
    GENERATORS
        .iter()
        .copied()
        .filter(|g| *g != "vector" || has_vectors)
        .collect()
}

/// A column, with what the catalog says about it.
#[derive(Debug, Clone)]
struct Meta {
    info: ColumnInfo,
    /// The parent's values when it's a foreign key.
    pool: Option<Vec<Value>>,
    /// Single-column primary key or unique: values may not repeat.
    unique: bool,
    /// The column holds vectors (its type, on its engine), dense or sparse.
    vector: Option<VectorMeta>,
    /// Its engine (the driver's id).
    driver: &'static str,
}

impl Meta {
    /// Column `info` of a table on `driver`'s engine, with the vectors its
    /// type holds there (Elasticsearch's and OpenSearch's sparse ones too).
    fn on(driver: &'static str, info: ColumnInfo, pool: Option<Vec<Value>>, unique: bool) -> Meta {
        let vector = vectors::of_type_with_tokens(driver, &info.data_type);
        Meta {
            info,
            pool,
            unique,
            vector,
            driver,
        }
    }

    /// A sparse vector column's text, when DBine writes that engine's.
    fn sparse_text(&self) -> Option<vectors::SparseText> {
        self.vector
            .as_ref()
            .filter(|v| v.sparse)
            .and_then(|_| vectors::SparseText::of(self.driver, &self.info.data_type))
    }

    /// Random sparse vectors of `dims` dimensions in the column's engine's
    /// text (a token map has none); `None` when DBine doesn't write that
    /// text, or `dims` hold no sparse vector (fewer than 3, see
    /// [`random_sparse`]).
    fn sparse_gen(&self, dims: usize, element: VectorElement) -> Option<Gen> {
        let text = self.sparse_text()?;
        (dims >= 3 || text == vectors::SparseText::Tokens).then_some(Gen::Sparse {
            dims,
            element,
            text,
        })
    }
}

/// The length in `varchar(40)` / `nvarchar(max)` (None for max or none).
pub(crate) fn length(ty: &str) -> Option<usize> {
    let open = ty.find('(')?;
    let inner = &ty[open + 1..ty[open..].find(')').map(|c| open + c)?];
    inner.split(',').next()?.trim().parse().ok()
}

/// `numeric(p, s)`'s scale.
fn scale(ty: &str) -> Option<u32> {
    let open = ty.find('(')?;
    let inner = &ty[open + 1..ty[open..].find(')').map(|c| open + c)?];
    inner.split(',').nth(1)?.trim().parse().ok()
}

/// The largest value an integer type holds (roughly, by name).
fn int_max(ty: &str) -> i64 {
    let t = ty.to_ascii_lowercase();
    if t.contains("tinyint") {
        127
    } else if t.contains("smallint") || t == "int2" {
        32_767
    } else if t.contains("bigint") || t == "int8" || t.contains("long") {
        9_000_000_000_000
    } else {
        2_000_000_000
    }
}

fn has(name: &str, words: &[&str]) -> bool {
    words.iter().any(|w| name.contains(w))
}

/// The generator "auto" picks: by name first (email, nombre…), then type.
fn auto(m: &Meta, rng: &mut Rng) -> Gen {
    if m.info.auto_increment {
        return Gen::Skip;
    }
    if let Some(pool) = &m.pool {
        return Gen::Pool(pool.clone());
    }
    if let Some(v) = &m.vector {
        if !v.sparse {
            return Gen::Vector {
                dims: v.dims.map_or(VECTOR_DIMS, |d| d as usize),
                element: v.element,
            };
        }
        // A sparse vector in its engine's text; one whose text DBine
        // doesn't write is left to the engine (NULL, or its default).
        let dims = v.dims.map_or(SPARSE_DIMS, |d| d as usize);
        return match m.sparse_gen(dims, v.element) {
            Some(g) => g,
            None if m.info.nullable => Gen::Null,
            None => Gen::Skip,
        };
    }
    let n = m.info.name.to_lowercase();
    let t = m.info.data_type.to_lowercase();
    let texty = t.contains("char")
        || t.contains("text")
        || t.contains("string")
        || t.is_empty()
        || t.contains("clob")
        || t == "str";
    if texty {
        if has(&n, &["email", "mail", "correo"]) {
            return Gen::Email;
        }
        if has(&n, &["first", "nombre_pila", "firstname", "given"]) {
            return Gen::First;
        }
        if has(&n, &["last", "apellido", "surname"]) {
            return Gen::Last;
        }
        if has(&n, &["phone", "tel", "celular", "movil", "móvil"]) {
            return Gen::Phone;
        }
        if has(&n, &["city", "ciudad", "localidad"]) {
            return Gen::City;
        }
        if has(&n, &["country", "pais", "país", "nacion"]) {
            return Gen::Country;
        }
        if has(&n, &["company", "empresa", "compania", "compañia", "razon"]) {
            return Gen::Company;
        }
        if has(
            &n,
            &["address", "direccion", "dirección", "calle", "domicilio"],
        ) {
            return Gen::Address;
        }
        if has(&n, &["uuid", "guid"]) {
            return Gen::Uuid;
        }
        if has(&n, &["name", "nombre"]) {
            return Gen::Full;
        }
        if m.unique {
            return Gen::Uuid;
        }
        return Gen::Text { min: 1, max: 4 };
    }
    if t.contains("uuid") || t.contains("uniqueidentifier") {
        return Gen::Uuid;
    }
    if t.contains("bool") || t == "bit" {
        return Gen::Bool;
    }
    if t.contains("date") || t.contains("time") {
        let today = chrono::Local::now().date_naive();
        return Gen::Date {
            from: today - Days::days(3 * 365),
            days: 3 * 365,
            time: t.contains("time"),
        };
    }
    if t.contains("int")
        || t.contains("serial")
        || t == "number" && scale(&t).unwrap_or(0) == 0 && !t.contains(',')
    {
        if m.unique {
            let max = int_max(&t);
            // A random high start keeps clear of the ids a table usually has.
            let start = rng.range(max / 4, max / 2);
            return Gen::Seq {
                next: start,
                step: 1,
            };
        }
        let max = int_max(&t).min(100_000);
        return Gen::Int { min: 1, max };
    }
    if t.contains("dec")
        || t.contains("num")
        || t.contains("money")
        || t.contains("float")
        || t.contains("real")
        || t.contains("double")
    {
        return Gen::Dec {
            min: 0.0,
            max: 10_000.0,
            scale: scale(&t).unwrap_or(2).min(6),
        };
    }
    if t.contains("json") || t.contains("object") || t.contains("map") || t.contains("document") {
        return Gen::Fixed("{}".into());
    }
    Gen::Text { min: 1, max: 3 }
}

fn param<T: std::str::FromStr>(g: &ColumnGen, k: &str) -> Option<T> {
    g.params.get(k).and_then(|v| v.trim().parse().ok())
}

/// The user's choice, with its settings.
fn chosen(g: &ColumnGen, m: &Meta, rng: &mut Rng) -> CommandResult<Gen> {
    let today = chrono::Local::now().date_naive();
    let date = |k: &str| {
        g.params
            .get(k)
            .and_then(|v| NaiveDate::parse_from_str(v.trim(), "%Y-%m-%d").ok())
    };
    Ok(match g.generator.as_str() {
        "" | "auto" => auto(m, rng),
        "skip" => Gen::Skip,
        "null" => Gen::Null,
        "fixed" => Gen::Fixed(g.params.get("value").cloned().unwrap_or_default()),
        "sequence" => Gen::Seq {
            next: param(g, "start").unwrap_or(1),
            step: param(g, "step").unwrap_or(1),
        },
        "integer" => Gen::Int {
            min: param(g, "min").unwrap_or(1),
            max: param(g, "max").unwrap_or(1000),
        },
        "decimal" => Gen::Dec {
            min: param(g, "min").unwrap_or(0.0),
            max: param(g, "max").unwrap_or(1000.0),
            scale: param(g, "scale").unwrap_or(2),
        },
        "boolean" => Gen::Bool,
        "date" | "datetime" => {
            let from = date("from").unwrap_or(today - Days::days(365));
            let to = date("to").unwrap_or(today);
            Gen::Date {
                from,
                days: (to - from).num_days().max(0),
                time: g.generator == "datetime",
            }
        }
        "uuid" => Gen::Uuid,
        "text" => Gen::Text {
            min: param(g, "min").unwrap_or(1),
            max: param(g, "max").unwrap_or(5),
        },
        "first_name" => Gen::First,
        "last_name" => Gen::Last,
        "full_name" => Gen::Full,
        "email" => Gen::Email,
        "phone" => Gen::Phone,
        "city" => Gen::City,
        "country" => Gen::Country,
        "company" => Gen::Company,
        "address" => Gen::Address,
        "list" => {
            let values: Vec<String> = g
                .params
                .get("values")
                .map(|v| {
                    v.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if values.is_empty() {
                return Err(CommandError::BadRequest(format!(
                    "«{}»: la lista de valores está vacía",
                    g.name
                )));
            }
            Gen::List(values)
        }
        "vector" => {
            let dims = |default: usize| {
                param(g, "dims")
                    .or(m.vector.as_ref().and_then(|v| v.dims.map(|d| d as usize)))
                    .unwrap_or(default)
                    .clamp(1, 65_536)
            };
            let element = m.vector.as_ref().map_or(VectorElement::F32, |v| v.element);
            m.sparse_gen(dims(SPARSE_DIMS), element)
                .unwrap_or(Gen::Vector {
                    dims: dims(VECTOR_DIMS),
                    element,
                })
        }
        "foreign_key" => match &m.pool {
            Some(p) if !p.is_empty() => Gen::Pool(p.clone()),
            _ => {
                return Err(CommandError::BadRequest(format!(
                    "«{}»: la tabla referenciada no tiene filas para tomar valores",
                    g.name
                )))
            }
        },
        other => {
            return Err(CommandError::BadRequest(format!(
                "«{}»: generador desconocido «{other}»",
                g.name
            )))
        }
    })
}

/// The auto generator's id, for the dialog to show what "auto" means.
fn id_of(g: &Gen) -> &'static str {
    match g {
        Gen::Skip => "skip",
        Gen::Null => "null",
        Gen::Fixed(_) => "fixed",
        Gen::Seq { .. } => "sequence",
        Gen::Int { .. } => "integer",
        Gen::Dec { .. } => "decimal",
        Gen::Bool => "boolean",
        Gen::Date { time: false, .. } => "date",
        Gen::Date { time: true, .. } => "datetime",
        Gen::Uuid => "uuid",
        Gen::Text { .. } => "text",
        Gen::First => "first_name",
        Gen::Last => "last_name",
        Gen::Full => "full_name",
        Gen::Email => "email",
        Gen::Phone => "phone",
        Gen::City => "city",
        Gen::Country => "country",
        Gen::Company => "company",
        Gen::Address => "address",
        Gen::List(_) => "list",
        Gen::Pool(_) => "foreign_key",
        Gen::Vector { .. } | Gen::Sparse { .. } => "vector",
    }
}

fn clip(s: String, max: Option<usize>) -> String {
    match max {
        Some(n) if s.chars().count() > n => s.chars().take(n).collect(),
        _ => s,
    }
}

/// One value; `row` makes unique texts (emails) distinct.
fn value(g: &mut Gen, rng: &mut Rng, row: u64, len: Option<usize>) -> Value {
    let s = |v: String| Value::String(clip(v, len));
    match g {
        Gen::Skip | Gen::Null => Value::Null,
        Gen::Fixed(v) => s(v.clone()),
        Gen::Seq { next, step } => {
            let v = *next;
            *next += *step;
            json!(v)
        }
        Gen::Int { min, max } => json!(rng.range(*min, *max)),
        Gen::Dec { min, max, scale } => {
            let v = *min + rng.float() * (*max - *min);
            let f = 10f64.powi(*scale as i32);
            json!((v * f).round() / f)
        }
        Gen::Bool => json!(rng.next().is_multiple_of(2)),
        Gen::Date { from, days, time } => {
            let d = *from + Days::days(rng.range(0, *days));
            if *time {
                Value::String(format!(
                    "{} {:02}:{:02}:{:02}",
                    d.format("%Y-%m-%d"),
                    rng.range(0, 23),
                    rng.range(0, 59),
                    rng.range(0, 59)
                ))
            } else {
                Value::String(d.format("%Y-%m-%d").to_string())
            }
        }
        Gen::Uuid => Value::String(uuid::Uuid::from_u64_pair(rng.next(), rng.next()).to_string()),
        Gen::Text { min, max } => {
            let n = rng.range(*min as i64, (*max).max(*min) as i64) as usize;
            let words: Vec<&str> = (0..n.max(1)).map(|_| *rng.pick(WORDS)).collect();
            let mut t = words.join(" ");
            if let Some(c) = t.get_mut(0..1) {
                c.make_ascii_uppercase();
            }
            s(t)
        }
        Gen::First => s(rng.pick(FIRST).to_string()),
        Gen::Last => s(rng.pick(LAST).to_string()),
        Gen::Full => s(format!("{} {}", rng.pick(FIRST), rng.pick(LAST))),
        Gen::Email => {
            let user = format!("{}.{}{}", rng.pick(FIRST), rng.pick(LAST), row);
            let user: String = user
                .to_lowercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
                .collect();
            s(format!("{user}@{}", rng.pick(DOMAINS)))
        }
        Gen::Phone => s(format!(
            "+54 11 {:04}-{:04}",
            rng.range(1000, 9999),
            rng.range(0, 9999)
        )),
        Gen::City => s(rng.pick(CITIES).to_string()),
        Gen::Country => s(rng.pick(COUNTRIES).to_string()),
        Gen::Company => s(format!(
            "{} {}",
            rng.pick(COMPANIES),
            rng.pick(&["S.A.", "SRL", "Inc.", "Ltd."])
        )),
        Gen::Address => s(format!("{} {}", rng.pick(STREETS), rng.range(1, 9999))),
        Gen::List(v) => s(rng.pick(v).clone()),
        Gen::Pool(v) => rng.pick(v).clone(),
        Gen::Vector { dims, element } => random_vector(rng, *dims, *element),
        Gen::Sparse {
            dims,
            element,
            text,
        } => Value::String(random_sparse_text(rng, *dims, *element, *text)),
    }
}

/// A random sparse vector as the engine's text `text`: [`random_sparse`]'s,
/// its values positive where they are term weights
/// ([`vectors::SparseText::positive`]), or, for a token map, [`random_tokens`]'s.
pub(crate) fn random_sparse_text(
    rng: &mut Rng,
    dims: usize,
    element: VectorElement,
    text: vectors::SparseText,
) -> String {
    match text {
        vectors::SparseText::Tokens => random_tokens(rng).text(),
        _ => random_sparse(rng, dims, element, text.positive()).text(text),
    }
}

/// A random sparse vector of `dims` dimensions (at least 3): one to eight
/// non-zero positions between 1 and `dims - 2`, valid whether the engine
/// counts positions from 0 or from 1, each a float32 in -1..1 (in 0..1, never
/// 0, when `positive`), or a whole number for an INT8 (UINT8) one.
pub(crate) fn random_sparse(
    rng: &mut Rng,
    dims: usize,
    element: VectorElement,
    positive: bool,
) -> vectors::Sparse {
    let last = dims.saturating_sub(2).max(1) as i64;
    let k = rng.range(1, last.min(8));
    let mut at: Vec<u64> = Vec::new();
    while (at.len() as i64) < k {
        let i = rng.range(1, last) as u64;
        if !at.contains(&i) {
            at.push(i);
        }
    }
    at.sort_unstable();
    let entries = at
        .into_iter()
        .map(|i| {
            let x = match element {
                VectorElement::I8 => {
                    let b = rng.range(1, 127) as f64;
                    if positive || rng.next().is_multiple_of(2) {
                        b
                    } else {
                        -b
                    }
                }
                VectorElement::U8 => rng.range(1, 255) as f64,
                _ if positive => weight(rng),
                _ => {
                    let x = (rng.float() * 2.0 - 1.0) as f32;
                    let x = if x == 0.0 { 0.5 } else { x };
                    format!("{x}").parse().unwrap_or(0.5)
                }
            };
            (i, x)
        })
        .collect();
    vectors::Sparse {
        dims: dims as u64,
        entries,
    }
}

/// A random float32 weight above 0, up to 1, written the shortest way.
fn weight(rng: &mut Rng) -> f64 {
    let x = (1.0 - rng.float()) as f32;
    format!("{x}").parse().unwrap_or(0.5)
}

/// A random token map, Elasticsearch's sparse vector: one to eight words of
/// [`WORDS`], by word, each with a [`weight`].
pub(crate) fn random_tokens(rng: &mut Rng) -> vectors::TokenWeights {
    let k = rng.range(1, 8) as usize;
    let mut words: Vec<&str> = Vec::new();
    while words.len() < k {
        let w = *rng.pick(WORDS);
        if !words.contains(&w) {
            words.push(w);
        }
    }
    words.sort_unstable();
    vectors::TokenWeights(
        words
            .into_iter()
            .map(|w| (w.to_string(), weight(rng)))
            .collect(),
    )
}

/// A random vector as a JSON array: floats on the unit sphere (rounded to
/// what the column keeps), or bytes and bits in their range.
pub(crate) fn random_vector(rng: &mut Rng, dims: usize, element: VectorElement) -> Value {
    let nums: Vec<f64> = match element {
        VectorElement::I8 => (0..dims).map(|_| rng.range(-128, 127) as f64).collect(),
        VectorElement::U8 => (0..dims).map(|_| rng.range(0, 255) as f64).collect(),
        // 32-bit integers: small ones, as integer embeddings hold.
        VectorElement::I32 => (0..dims).map(|_| rng.range(-1000, 1000) as f64).collect(),
        VectorElement::Bit => (0..dims).map(|_| rng.range(0, 1) as f64).collect(),
        _ => {
            let raw: Vec<f64> = (0..dims).map(|_| rng.float() * 2.0 - 1.0).collect();
            let norm = raw
                .iter()
                .map(|x| x * x)
                .sum::<f64>()
                .sqrt()
                .max(f64::MIN_POSITIVE);
            raw.into_iter()
                .map(|x| {
                    let x = x / norm;
                    if element == VectorElement::F64 {
                        x
                    } else {
                        // The float32 a column keeps, written the shortest way.
                        format!("{}", x as f32).parse().unwrap_or(x)
                    }
                })
                .collect()
        }
    };
    Value::Array(
        nums.into_iter()
            .map(dbine_driver::model::json_f64)
            .collect(),
    )
}

/// A made-up value of one of the person / place generators (`first_name`,
/// `last_name`, `full_name`, `email`, `phone`, `city`, `country`,
/// `company`, `address`, `uuid`), exactly as that generator makes it;
/// `None` for other ids. Masking (`subset`) uses it.
pub(crate) fn fake(id: &str, rng: &mut Rng, row: u64, len: Option<usize>) -> Option<Value> {
    let mut g = match id {
        "first_name" => Gen::First,
        "last_name" => Gen::Last,
        "full_name" => Gen::Full,
        "email" => Gen::Email,
        "phone" => Gen::Phone,
        "city" => Gen::City,
        "country" => Gen::Country,
        "company" => Gen::Company,
        "address" => Gen::Address,
        "uuid" => Gen::Uuid,
        _ => return None,
    };
    Some(value(&mut g, rng, row, len))
}

/// Resolved generators, in column order, with the columns that go in the INSERT.
struct Plan {
    columns: Vec<String>,
    /// `columns` with their types (the table's describe, and the vector it
    /// holds): the insert script writes each value as its column takes it.
    types: Vec<ResultColumn>,
    gens: Vec<(Gen, Option<usize>, u8, bool)>,
    /// What "auto" picked per column (all columns), for the dialog.
    auto: BTreeMap<String, String>,
}

impl Plan {
    /// A batch of generated rows as `driver`'s insert script into `table`,
    /// typed by the plan's columns: what the command runs, and what its
    /// live test runs.
    fn script(
        &self,
        driver: &dyn dbine_driver::Driver,
        table: &ObjectRef,
        rows: &[Vec<Value>],
    ) -> dbine_driver::Result<String> {
        driver.insert_script_typed(table, &self.types, rows)
    }
}

fn plan(metas: &[Meta], specs: &[ColumnGen], rng: &mut Rng) -> CommandResult<Plan> {
    let mut out = Plan {
        columns: Vec::new(),
        types: Vec::new(),
        gens: Vec::new(),
        auto: BTreeMap::new(),
    };
    for m in metas {
        let auto_gen = auto(m, rng);
        out.auto
            .insert(m.info.name.clone(), id_of(&auto_gen).to_string());
        let spec = specs.iter().find(|s| s.name == m.info.name);
        let g = match spec {
            Some(s) => chosen(s, m, rng)?,
            None => auto_gen,
        };
        if matches!(g, Gen::Skip) {
            continue;
        }
        if matches!(g, Gen::Null) && !m.info.nullable {
            return Err(CommandError::BadRequest(format!(
                "«{}» no acepta nulos",
                m.info.name
            )));
        }
        let nulls = if m.info.nullable && !m.unique {
            spec.map_or(0, |s| s.null_percent.min(100))
        } else {
            0
        };
        let texty = !matches!(
            g,
            Gen::Seq { .. }
                | Gen::Int { .. }
                | Gen::Dec { .. }
                | Gen::Bool
                | Gen::Pool(_)
                | Gen::Vector { .. }
                | Gen::Sparse { .. }
        );
        let len = if texty {
            length(&m.info.data_type)
        } else {
            None
        };
        out.columns.push(m.info.name.clone());
        out.types.push(ResultColumn {
            name: m.info.name.clone(),
            type_name: m.info.data_type.clone(),
            vector: m.vector.clone(),
        });
        out.gens.push((g, len, nulls, m.unique));
    }
    if out.columns.is_empty() {
        return Err(CommandError::BadRequest(
            "no queda ninguna columna para llenar".into(),
        ));
    }
    Ok(out)
}

/// `n` rows; unique columns get distinct values (retried a few times).
fn rows(
    plan: &mut Plan,
    rng: &mut Rng,
    from_row: u64,
    n: u64,
    seen: &mut [HashSet<String>],
) -> Vec<Vec<Value>> {
    (0..n)
        .map(|i| {
            let row = from_row + i;
            plan.gens
                .iter_mut()
                .enumerate()
                .map(|(c, (g, len, nulls, unique))| {
                    if rng.percent(*nulls) {
                        return Value::Null;
                    }
                    let mut v = value(g, rng, row, *len);
                    if *unique {
                        for _ in 0..20 {
                            if seen[c].insert(v.to_string()) {
                                break;
                            }
                            v = value(g, rng, row, *len);
                        }
                    }
                    v
                })
                .collect()
        })
        .collect()
}

// -- commands --------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct DataGenArgs {
    pub connection_id: String,
    pub database: String,
    pub table: ObjectRef,
    #[serde(default)]
    pub columns: Vec<ColumnGen>,
    pub rows: u64,
    #[serde(default)]
    pub seed: Option<u64>,
    /// The run's id (events and `cancel_query` on `datagen:<id>`).
    #[serde(default)]
    pub gen_id: String,
    #[serde(default = "default_batch")]
    pub batch: usize,
}

fn default_batch() -> usize {
    500
}

#[derive(Serialize)]
pub struct Preview {
    /// Every column of the table, with what the catalog says and what "auto" picks.
    pub table_columns: Vec<PreviewColumn>,
    pub generators: Vec<&'static str>,
    /// The columns that go in the INSERT, and sample rows.
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Serialize)]
pub struct PreviewColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    pub auto_increment: bool,
    pub foreign_key: Option<String>,
    pub auto: String,
    /// The vectors the column holds (dense or sparse), as its type reads on
    /// the table's engine; the dialog goes by it before the type's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<VectorMeta>,
}

impl PreviewColumn {
    /// A column as the dialog gets it: what the catalog says, its foreign
    /// key's label, what "auto" picks and its vectors.
    fn of(m: &Meta, p: &Plan, fk_labels: &BTreeMap<String, String>) -> Self {
        PreviewColumn {
            name: m.info.name.clone(),
            data_type: m.info.data_type.clone(),
            nullable: m.info.nullable,
            primary_key: m.info.primary_key,
            auto_increment: m.info.auto_increment,
            foreign_key: fk_labels.get(&m.info.name).cloned(),
            auto: p.auto.get(&m.info.name).cloned().unwrap_or_default(),
            vector: m.vector.clone(),
        }
    }
}

/// The table's columns, its single-column unique keys, and each foreign
/// key's parent values (a sample).
async fn metas(
    s: &mut Box<dyn dbine_driver::Session>,
    driver: &dyn dbine_driver::Driver,
    table: &ObjectRef,
) -> CommandResult<(Vec<Meta>, BTreeMap<String, String>)> {
    let cols = s.columns(table).await?;
    if cols.is_empty() {
        return Err(CommandError::BadRequest(format!(
            "«{}» no tiene columnas conocidas",
            table.name
        )));
    }
    let mut fks: BTreeMap<String, (ObjectRef, String)> = BTreeMap::new();
    let mut unique: HashSet<String> = cols
        .iter()
        .filter(|c| c.primary_key)
        .map(|c| c.name.clone())
        .collect();
    if cols.iter().filter(|c| c.primary_key).count() > 1 {
        unique.clear();
    }
    if driver.capabilities().foreign_keys {
        if let Ok(schema) = s.database_schema().await {
            if let Some(t) = schema.iter().find(|t| {
                t.name == table.name && (table.schema.is_none() || t.schema == table.schema)
            }) {
                for fk in t.foreign_keys.iter().filter(|f| f.columns.len() == 1) {
                    let parent = ObjectRef {
                        kind: "table".into(),
                        schema: fk.ref_schema.clone().or(t.schema.clone()),
                        name: fk.ref_table.clone(),
                    };
                    fks.insert(fk.columns[0].clone(), (parent, fk.ref_columns[0].clone()));
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut labels = BTreeMap::new();
    for c in cols {
        let pool = match fks.get(&c.name) {
            Some((parent, col)) => {
                labels.insert(c.name.clone(), format!("{}.{col}", parent.name));
                let mut o = QueryOutcome::default();
                let sql = s.browse_query(parent, FK_SAMPLE);
                s.execute(&sql, FK_SAMPLE as usize, &mut o).await?;
                let values: Vec<Value> = o
                    .results
                    .first()
                    .and_then(|r| {
                        r.columns
                            .iter()
                            .position(|x| x.name.eq_ignore_ascii_case(col))
                            .map(|i| {
                                r.rows
                                    .iter()
                                    .map(|row| row[i].clone())
                                    .filter(|v| !v.is_null())
                                    .collect()
                            })
                    })
                    .unwrap_or_default();
                Some(values)
            }
            None => None,
        };
        let is_unique = unique.contains(&c.name);
        out.push(Meta::on(driver.info().id, c, pool, is_unique));
    }
    Ok((out, labels))
}

#[tauri::command(rename_all = "camelCase")]
pub async fn datagen_preview(
    state: State<'_, AppState>,
    args: DataGenArgs,
) -> CommandResult<Preview> {
    let driver = driver_of(&state, &args.connection_id)?;
    let key = format!("datagen-preview:{}", uuid::Uuid::new_v4());
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await?;
    let res = async {
        let mut s = entry.session.lock().await;
        let (metas, fk_labels) = metas(&mut s, driver.as_ref(), &args.table).await?;
        let mut rng = Rng::new(args.seed);
        let mut p = plan(&metas, &args.columns, &mut rng)?;
        let mut seen = vec![HashSet::new(); p.columns.len()];
        let sample = rows(&mut p, &mut rng, 1, args.rows.clamp(1, 20), &mut seen);
        let table_columns = metas
            .iter()
            .map(|m| PreviewColumn::of(m, &p, &fk_labels))
            .collect();
        Ok(Preview {
            table_columns,
            generators: offered(&metas),
            columns: p.columns.clone(),
            rows: sample,
        })
    }
    .await;
    state.sessions.remove(&key);
    res
}

#[derive(Serialize, Clone)]
struct GenProgress<'a> {
    id: &'a str,
    rows: u64,
    total: u64,
}

#[derive(Serialize)]
pub struct GenResult {
    pub rows: u64,
    pub elapsed_ms: u64,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn datagen_run(
    app: AppHandle,
    state: State<'_, AppState>,
    args: DataGenArgs,
) -> CommandResult<GenResult> {
    let (id, total) = (args.gen_id.clone(), args.rows);
    run_generation(&state, args, |rows| {
        let _ = app.emit(
            "datagen-progress",
            GenProgress {
                id: &id,
                rows,
                total,
            },
        );
    })
    .await
}

/// [`datagen_run`]'s work, the rows inserted so far through `emit`.
pub(crate) async fn run_generation(
    state: &AppState,
    args: DataGenArgs,
    emit: impl Fn(u64),
) -> CommandResult<GenResult> {
    let started = Instant::now();
    if args.rows == 0 || args.rows > MAX_ROWS {
        return Err(CommandError::BadRequest(format!(
            "la cantidad de filas tiene que estar entre 1 y {MAX_ROWS}"
        )));
    }
    let conn = state
        .store
        .get_connection(&args.connection_id)?
        .ok_or_else(|| CommandError::NotFound("conexión inexistente".into()))?;
    if conn.config.read_only {
        return Err(CommandError::BadRequest(format!(
            "«{}» es de solo lectura: no se pueden insertar datos",
            conn.name
        )));
    }
    let driver = driver_of(state, &args.connection_id)?;
    let key = format!("datagen:{}", args.gen_id);
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, false)
        .await?;
    let run = async {
        let mut s = entry.session.lock().await;
        let (metas, _) = metas(&mut s, driver.as_ref(), &args.table).await?;
        let mut rng = Rng::new(args.seed);
        let mut p = plan(&metas, &args.columns, &mut rng)?;
        let mut seen = vec![HashSet::new(); p.columns.len()];
        let batch = args.batch.clamp(1, 5000) as u64;
        let mut done = 0u64;
        let mut last = Instant::now();
        emit(0);
        while done < args.rows {
            if entry.cancelled.load(Ordering::SeqCst) {
                return Err(CommandError::Cancelled);
            }
            let n = batch.min(args.rows - done);
            let chunk = rows(&mut p, &mut rng, done + 1, n, &mut seen);
            let script = p.script(driver.as_ref(), &args.table, &chunk)?;
            let mut out = QueryOutcome::default();
            let r = tokio::select! {
                r = s.execute(&script, 1, &mut out) => r.map_err(CommandError::from),
                _ = entry.cancel.notified() => Err(CommandError::Cancelled),
            };
            r.map_err(|e| CommandError::Sql(format!("filas {}–{}: {e}", done + 1, done + n)))?;
            if let Some(e) = out.error.take() {
                return Err(CommandError::Sql(format!(
                    "filas {}–{}: {e}",
                    done + 1,
                    done + n
                )));
            }
            done += n;
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                emit(done);
            }
        }
        emit(done);
        Ok(done)
    };
    let res = run.await;
    state.sessions.remove(&key);
    Ok(GenResult {
        rows: res?,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::panic::AssertUnwindSafe;

    /// Against a real SQL Server (`DBINE_TEST_SQLSERVER_URL`,
    /// `mssql://user:pass@host:port`): a child table with a primary key, a
    /// foreign key, a short text and dates gets 1000 rows through the same
    /// plan → rows → typed insert script path the command runs
    /// ([`Plan::script`]).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn sqlserver_end_to_end() {
        let Ok(url) = std::env::var("DBINE_TEST_SQLSERVER_URL") else {
            eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
            return;
        };
        let rest = url.split_once("://").unwrap().1;
        let (auth, hostport) = rest.rsplit_once('@').unwrap();
        let (user, pass) = auth.split_once(':').unwrap();
        let (host, port) = hostport.split_once(':').unwrap();
        let cfg = dbine_driver::ConnectionConfig {
            driver: "sqlserver".into(),
            host: host.into(),
            port: port.trim_end_matches('/').parse().unwrap(),
            database: "master".into(),
            username: Some(user.into()),
            password: Some(pass.into()),
            trust_server_certificate: true,
            ..Default::default()
        };
        let driver = dbine_drivers::find("sqlserver").unwrap();
        // Its own database, dropped at the end even when the test fails.
        let db = format!("dbine_e2e_datagen_{}", std::process::id());
        let mut m = dbine_drivers::open_session(&cfg, Some("master"))
            .await
            .unwrap();
        let _ = m.drop_database(&db).await;
        m.create_database(&db).await.unwrap();
        let res = AssertUnwindSafe(async {
            let mut s = dbine_drivers::open_session(&cfg, Some(db.as_str()))
                .await
                .unwrap();
            let mut out = QueryOutcome::default();
            s.execute(
                "CREATE TABLE dbo.clientes (id int PRIMARY KEY, nombre nvarchar(60));
                 INSERT INTO dbo.clientes VALUES (1, 'a'), (2, 'b'), (3, 'c');
                 CREATE TABLE dbo.pedidos (id int PRIMARY KEY, cliente_id int NOT NULL REFERENCES dbo.clientes(id),
                                           email varchar(30), total decimal(10,2), creado datetime2, nota nvarchar(8) NULL);",
                10,
                &mut out,
            )
            .await
            .unwrap();
            assert!(out.error.is_none(), "{:?}", out.error);

            let table = ObjectRef {
                kind: "table".into(),
                schema: Some("dbo".into()),
                name: "pedidos".into(),
            };
            let (metas, labels) = metas(&mut s, driver.as_ref(), &table).await.unwrap();
            assert_eq!(
                labels.get("cliente_id").map(String::as_str),
                Some("clientes.id")
            );
            let mut rng = Rng::new(Some(42));
            let specs = [ColumnGen {
                name: "nota".into(),
                null_percent: 30,
                ..Default::default()
            }];
            let mut p = plan(&metas, &specs, &mut rng).unwrap();
            assert!(p.types.iter().all(|c| !c.type_name.is_empty()));
            let mut seen = vec![HashSet::new(); p.columns.len()];
            let mut done = 0;
            while done < 1000 {
                let chunk = rows(&mut p, &mut rng, done + 1, 250, &mut seen);
                let mut o = QueryOutcome::default();
                s.execute(
                    &p.script(driver.as_ref(), &table, &chunk).unwrap(),
                    1,
                    &mut o,
                )
                .await
                .unwrap();
                assert!(o.error.is_none(), "{:?}", o.error);
                done += 250;
            }
            let mut o = QueryOutcome::default();
            s.execute(
                "SELECT COUNT(*), COUNT(DISTINCT id), SUM(CASE WHEN cliente_id IN (1, 2, 3) THEN 1 ELSE 0 END),
                        SUM(CASE WHEN nota IS NULL THEN 1 ELSE 0 END), MAX(LEN(email))
                 FROM dbo.pedidos",
                1,
                &mut o,
            )
            .await
            .unwrap();
            let r = &o.results[0].rows[0];
            let n = |i: usize| {
                r[i].as_i64()
                    .or_else(|| r[i].as_str().and_then(|v| v.parse().ok()))
                    .unwrap()
            };
            assert_eq!(
                (n(0), n(1), n(2)),
                (1000, 1000, 1000),
                "count, distinct ids, valid foreign keys"
            );
            assert!((200..400).contains(&n(3)), "about 30% NULL notes: {}", n(3));
            assert!(n(4) <= 30, "emails fit varchar(30)");
        })
        .catch_unwind()
        .await;
        m.drop_database(&db).await.unwrap();
        if let Err(panic) = res {
            std::panic::resume_unwind(panic);
        }
    }

    fn meta(name: &str, ty: &str, pk: bool) -> Meta {
        Meta {
            info: ColumnInfo {
                name: name.into(),
                data_type: ty.into(),
                nullable: !pk,
                primary_key: pk,
                auto_increment: false,
                default_value: None,
            },
            pool: None,
            unique: pk,
            vector: None,
            driver: "",
        }
    }

    /// A column of type `ty` on `driver`'s engine, as [`metas`] reads it ([`Meta::on`]).
    fn meta_on(driver: &'static str, name: &str, ty: &str) -> Meta {
        Meta::on(driver, meta(name, ty, false).info, None, false)
    }

    #[test]
    fn auto_by_name_and_type() {
        let mut rng = Rng::new(Some(7));
        let ids: Vec<&str> = [
            meta("email", "varchar(100)", false),
            meta("nombre", "nvarchar(50)", false),
            meta("apellido", "text", false),
            meta("total", "decimal(10,2)", false),
            meta("activo", "bit", false),
            meta("creado", "datetime2", false),
            meta("id", "int", true),
            meta("codigo", "varchar(20)", true),
        ]
        .iter()
        .map(|m| id_of(&auto(m, &mut rng)))
        .collect();
        assert_eq!(
            ids,
            [
                "email",
                "full_name",
                "last_name",
                "decimal",
                "boolean",
                "datetime",
                "sequence",
                "uuid"
            ]
        );
        let mut ai = meta("id", "int", true);
        ai.info.auto_increment = true;
        assert!(matches!(auto(&ai, &mut rng), Gen::Skip));
    }

    /// A vector column gets random vectors of its dimension, as arrays the
    /// insert script writes as the engine's literal: unit floats, or bytes
    /// and bits in their range.
    #[test]
    fn vector_columns_get_random_vectors() {
        let mut rng = Rng::new(Some(3));
        let mut m = meta("embedding", "vector(4)", false);
        m.vector = Some(VectorMeta::dense(Some(4), VectorElement::F32));
        let mut g = auto(&m, &mut rng);
        assert_eq!(id_of(&g), "vector");
        let v = value(&mut g, &mut rng, 1, Some(4));
        let nums = dbine_driver::vector::parse_value(&v).expect("a vector");
        assert_eq!(nums.len(), 4);
        let norm: f64 = nums.iter().map(|x| x * x).sum::<f64>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "{norm}");
        // Each number is a float32's, written the shortest way.
        assert!(nums
            .iter()
            .all(|x| format!("{}", *x as f32).parse::<f64>().ok() == Some(*x)));
        // Without a dimension, the default; the dialog's own dimension wins.
        m.vector = Some(VectorMeta::dense(None, VectorElement::F32));
        let mut g = auto(&m, &mut rng);
        let n = dbine_driver::vector::parse_value(&value(&mut g, &mut rng, 1, None)).unwrap();
        assert_eq!(n.len(), VECTOR_DIMS);
        let spec = ColumnGen {
            name: "embedding".into(),
            generator: "vector".into(),
            params: BTreeMap::from([("dims".to_string(), "16".to_string())]),
            ..Default::default()
        };
        let mut g = chosen(&spec, &m, &mut rng).unwrap();
        let n = dbine_driver::vector::parse_value(&value(&mut g, &mut rng, 1, None)).unwrap();
        assert_eq!(n.len(), 16);
        // Bytes, 32-bit integers and bits.
        for (element, lo, hi) in [
            (VectorElement::I8, -128.0, 127.0),
            (VectorElement::U8, 0.0, 255.0),
            (VectorElement::I32, -1000.0, 1000.0),
            (VectorElement::Bit, 0.0, 1.0),
        ] {
            m.vector = Some(VectorMeta::dense(Some(64), element));
            let mut g = auto(&m, &mut rng);
            let n = dbine_driver::vector::parse_value(&value(&mut g, &mut rng, 1, None)).unwrap();
            assert_eq!(n.len(), 64);
            assert!(
                n.iter().all(|x| x.fract() == 0.0 && (lo..=hi).contains(x)),
                "{element:?} {n:?}"
            );
        }
        assert!(GENERATORS.contains(&"vector"));
        // Offered where the table has a vector column only.
        let plain = meta("name", "varchar(10)", false);
        assert!(!offered(std::slice::from_ref(&plain)).contains(&"vector"));
        assert!(offered(&[plain, m]).contains(&"vector"));
    }

    /// Each column goes to the dialog with its vector, as its type reads on
    /// the engine (dims and numbers); the others go without one.
    #[test]
    fn the_dialog_gets_each_columns_vector() {
        let mut rng = Rng::new(Some(13));
        let mut e8 = meta("e8", "VECTOR(16, INT8)", false);
        e8.vector = Some(VectorMeta::dense(Some(16), VectorElement::I8));
        let mut s = meta("terms", "sparsevec(5)", false);
        s.vector = Some(VectorMeta::sparse(Some(5), VectorElement::F32));
        let metas = [meta("id", "int", true), meta("title", "text", false), e8, s];
        let p = plan(&metas, &[], &mut rng).unwrap();
        let cols: Vec<Value> = metas
            .iter()
            .map(|m| serde_json::to_value(PreviewColumn::of(m, &p, &BTreeMap::new())).unwrap())
            .collect();
        assert_eq!(cols[2]["vector"], json!({"dims": 16, "element": "i8"}));
        assert_eq!(cols[2]["auto"], json!("vector"));
        assert_eq!(
            cols[3]["vector"],
            json!({"dims": 5, "element": "f32", "sparse": true})
        );
        assert!(cols[0].get("vector").is_none() && cols[1].get("vector").is_none());
        assert_eq!(cols[1]["auto"], json!("text"));
    }

    /// A Redis (Valkey, Dragonfly) search index's vector field, read as
    /// the app reads it on those engines: "auto" fills it with vectors of
    /// its dimension and numbers (INT8 and UINT8 ones as integers in their
    /// range, never floats rounded to -1, 0 or 1), and the dialog is
    /// offered the vector generator.
    #[test]
    fn redis_vector_fields_get_vectors_of_their_type() {
        for driver in ["redis", "valkey", "dragonfly"] {
            let mut rng = Rng::new(Some(11));
            let metas: Vec<Meta> = [
                ("id", "key", true),
                ("title", "TEXT", false),
                ("e8", "VECTOR(16, INT8)", false),
                ("u8", "VECTOR(16, UINT8)", false),
                ("h", "VECTOR(4, FLOAT16)", false),
            ]
            .into_iter()
            .map(|(name, ty, pk)| {
                let mut m = meta(name, ty, pk);
                m.vector = vectors::of_type(driver, ty);
                m
            })
            .collect();
            for (at, dims, element) in [
                (2, 16, VectorElement::I8),
                (3, 16, VectorElement::U8),
                (4, 4, VectorElement::F16),
            ] {
                assert_eq!(
                    metas[at].vector,
                    Some(VectorMeta::dense(Some(dims), element))
                );
            }
            assert_eq!((&metas[0].vector, &metas[1].vector), (&None, &None));
            assert!(offered(&metas).contains(&"vector"), "{driver}");
            let mut p = plan(&metas, &[], &mut rng).unwrap();
            for name in ["e8", "u8", "h"] {
                assert_eq!(p.auto[name], "vector", "{driver} {name}");
            }
            assert_eq!(p.auto["title"], "text");
            let at = |n: &str| p.columns.iter().position(|c| c == n).unwrap();
            let (ie8, iu8, ih) = (at("e8"), at("u8"), at("h"));
            let mut seen = vec![HashSet::new(); p.columns.len()];
            let sample = rows(&mut p, &mut rng, 1, 20, &mut seen);
            let nums = |r: &Vec<Value>, i: usize| dbine_driver::vector::parse_value(&r[i]).unwrap();
            for r in &sample {
                let (e8, u8, h) = (nums(r, ie8), nums(r, iu8), nums(r, ih));
                assert_eq!((e8.len(), u8.len(), h.len()), (16, 16, 4));
                assert!(
                    e8.iter()
                        .all(|x| x.fract() == 0.0 && (-128.0..=127.0).contains(x)),
                    "{e8:?}"
                );
                assert!(
                    u8.iter()
                        .all(|x| x.fract() == 0.0 && (0.0..=255.0).contains(x)),
                    "{u8:?}"
                );
                assert!(h.iter().all(|x| x.abs() <= 1.0), "{h:?}");
            }
            // Bytes, not unit floats rounded: some of each go past ±1.
            assert!(sample
                .iter()
                .any(|r| nums(r, ie8).iter().any(|x| x.abs() > 1.0)));
            assert!(sample.iter().any(|r| nums(r, iu8).iter().any(|x| *x > 1.0)));
        }
    }

    /// The insert script knows each column's type from the describe: a
    /// vector column's carries its vector (a `halfvec` is written as one).
    #[test]
    fn the_plan_types_its_columns() {
        let mut rng = Rng::new(Some(5));
        let mut v = meta("embedding", "halfvec(4)", false);
        v.vector = Some(VectorMeta::dense(Some(4), VectorElement::F16));
        let p = plan(&[meta("id", "integer", true), v], &[], &mut rng).unwrap();
        assert_eq!(p.columns, ["id", "embedding"]);
        let types: Vec<(&str, &str)> = p
            .types
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(types, [("id", "integer"), ("embedding", "halfvec(4)")]);
        assert!(p.types[0].vector.is_none());
        assert_eq!(
            p.types[1].vector,
            Some(VectorMeta::dense(Some(4), VectorElement::F16))
        );
        // The script is the driver's typed one, with the plan's types:
        // PostgreSQL writes the vector.
        let pg = dbine_drivers::find("postgres").unwrap();
        let table = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "t".into(),
        };
        let rows = vec![vec![json!(1), json!([0.5, 0.5, 0.5, 0.5])]];
        let script = p.script(pg.as_ref(), &table, &rows).unwrap();
        assert!(script.contains("0.5"), "{script}");
        let rec = crate::commands::typed_scripts::tests::Recorder::default();
        p.script(&rec, &table, &rows).unwrap();
        let calls = rec.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "insert_typed");
        assert_eq!(calls[0].1[1].vector, p.types[1].vector);
    }

    /// A sparse vector column gets sparse vectors in its engine's text
    /// (pgvector's `sparsevec`, Oracle's SPARSE), never text or decimals
    /// the engine rejects; one whose text DBine doesn't write is left to
    /// the engine (NULL where it takes one, else left out).
    #[test]
    fn sparse_vector_columns_get_sparse_vectors_or_are_left_alone() {
        use vectors::{Sparse, SparseText};
        let mut rng = Rng::new(Some(5));
        for (ty, text, element) in [
            ("sparsevec(30)", SparseText::Pg, VectorElement::F32),
            (
                "VECTOR(30, FLOAT32, SPARSE)",
                SparseText::Oracle,
                VectorElement::F32,
            ),
            (
                "VECTOR(30, INT8, SPARSE)",
                SparseText::Oracle,
                VectorElement::I8,
            ),
        ] {
            let mut m = meta("terms", ty, false);
            m.vector = Some(VectorMeta {
                dims: Some(30),
                element,
                sparse: true,
            });
            for mut g in [
                auto(&m, &mut rng),
                chosen(
                    &ColumnGen {
                        name: "terms".into(),
                        generator: "vector".into(),
                        ..Default::default()
                    },
                    &m,
                    &mut rng,
                )
                .unwrap(),
            ] {
                assert_eq!(id_of(&g), "vector", "{ty}");
                for row in 0..50 {
                    let v = value(&mut g, &mut rng, row, Some(30));
                    let s = Sparse::parse(v.as_str().expect("text"), text).expect(ty);
                    assert_eq!(s.dims, 30);
                    assert!(!s.entries.is_empty() && s.entries.len() <= 8, "{ty} {v}");
                    assert!(s.entries.windows(2).all(|w| w[0].0 < w[1].0), "{v}");
                    assert!(s
                        .entries
                        .iter()
                        .all(|(i, x)| (1..=28).contains(i) && *x != 0.0));
                    if element == VectorElement::I8 {
                        assert!(s.entries.iter().all(|(_, x)| x.fract() == 0.0));
                    }
                }
            }
        }
        // A sparse type whose text DBine doesn't know (`sparse_vector` of no engine it
        // knows): NULL, or left out.
        let mut m = meta("terms", "sparse_vector", false);
        m.vector = Some(VectorMeta {
            dims: None,
            element: VectorElement::F32,
            sparse: true,
        });
        assert!(matches!(auto(&m, &mut rng), Gen::Null));
        m.info.nullable = false;
        assert!(matches!(auto(&m, &mut rng), Gen::Skip));
    }

    /// The sparse vectors of the engines that keep no dimension, or no positions, get sparse
    /// vectors in each one's own text, with positive weights up to 1: Qdrant's, Pinecone's and
    /// Chroma's `{"indices":[…],"values":[…]}`, Milvus's `{"3": 0.5}` and OpenSearch's token ids,
    /// as Milvus's (positions from 0, drawn from the dimensions setting, else [`SPARSE_DIMS`]),
    /// and Elasticsearch's token map, words of a small vocabulary ([`WORDS`]). Each engine's
    /// insert script takes them.
    #[test]
    fn sparse_vectors_of_every_engine_in_its_own_text() {
        use vectors::{Sparse, SparseText, TokenWeights};
        let mut rng = Rng::new(Some(9));
        let table = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "dbine_it_sparse".into(),
        };
        let vector = |dims: Option<&str>| ColumnGen {
            name: "terms".into(),
            generator: "vector".into(),
            params: dims
                .map(|d| [("dims".to_string(), d.to_string())].into())
                .unwrap_or_default(),
            ..Default::default()
        };
        // Each engine with how its insert script writes one (as JSON, not as text).
        for (driver, ty, text, written) in [
            (
                "qdrant",
                "sparse_vector",
                SparseText::Indices,
                r#""terms":{"indices":["#,
            ),
            (
                "pinecone",
                "sparse_vector",
                SparseText::Indices,
                r#""sparseValues":{"indices":["#,
            ),
            (
                "chroma",
                "sparse_vector",
                SparseText::Indices,
                r##""terms":{"#type":"sparse_vector","indices":["##,
            ),
            (
                "milvus",
                "SparseFloatVector",
                SparseText::Keys,
                r#""terms":{""#,
            ),
            (
                "elasticsearch",
                "sparse_vector",
                SparseText::Tokens,
                r#""terms":{""#,
            ),
            (
                "opensearch",
                "sparse_vector",
                SparseText::Keys,
                r#""terms":{""#,
            ),
        ] {
            let m = meta_on(driver, "terms", ty);
            assert!(
                m.vector
                    .as_ref()
                    .is_some_and(|v| v.sparse && v.dims.is_none()),
                "{driver}"
            );
            let most = SPARSE_DIMS as u64 - 2;
            for (mut g, most) in [
                (auto(&m, &mut rng), most),
                (chosen(&vector(None), &m, &mut rng).unwrap(), most),
                (chosen(&vector(Some("50")), &m, &mut rng).unwrap(), 48),
            ] {
                assert_eq!(id_of(&g), "vector", "{driver}");
                for row in 0..50 {
                    let v = value(&mut g, &mut rng, row, None);
                    let t = v.as_str().expect("text");
                    let weights: Vec<f64> = if text == SparseText::Tokens {
                        let w = TokenWeights::parse(t).expect(driver);
                        assert!(
                            w.0.iter().all(|(tok, _)| WORDS.contains(&tok.as_str())),
                            "{driver} {t}"
                        );
                        assert!(w.0.windows(2).all(|p| p[0].0 < p[1].0), "{t}");
                        w.0.iter().map(|e| e.1).collect()
                    } else {
                        let s = Sparse::parse(t, text).expect(driver);
                        assert!(s.entries.windows(2).all(|w| w[0].0 < w[1].0), "{t}");
                        assert!(
                            s.entries.iter().all(|(i, _)| (1..=most).contains(i)),
                            "{driver} {t}"
                        );
                        s.entries.iter().map(|e| e.1).collect()
                    };
                    assert!(!weights.is_empty() && weights.len() <= 8, "{driver} {t}");
                    assert!(
                        weights.iter().all(|x| *x > 0.0 && *x <= 1.0),
                        "{driver} {t}"
                    );
                }
            }
            // The engine's insert script takes them (Chroma's, with each record's embedding).
            let mut metas = vec![meta("id", "varchar(36)", true), m];
            if driver == "chroma" {
                metas.push(meta_on(driver, "embedding", "vector(4)"));
            }
            let mut p = plan(&metas, &[], &mut rng).unwrap();
            assert_eq!(p.columns[..2], ["id", "terms"], "{driver}");
            let mut seen = vec![HashSet::new(); p.columns.len()];
            let rs = rows(&mut p, &mut rng, 1, 5, &mut seen);
            let d = dbine_drivers::find(driver).unwrap();
            let script = p
                .script(d.as_ref(), &table, &rs)
                .unwrap_or_else(|e| panic!("{driver}: {e}"));
            assert!(
                script.replace([' ', '\n'], "").contains(written),
                "{driver}: {script}"
            );
        }
        // A Qdrant sparse vector of bytes (`uint8`) gets whole numbers in range.
        let mut m = meta_on("qdrant", "terms", "sparse_vector");
        m.vector = Some(VectorMeta::sparse(None, VectorElement::U8));
        let mut g = auto(&m, &mut rng);
        for row in 0..20 {
            let v = value(&mut g, &mut rng, row, None);
            let s = Sparse::parse(v.as_str().unwrap(), SparseText::Indices).unwrap();
            assert!(
                s.entries
                    .iter()
                    .all(|(_, x)| x.fract() == 0.0 && (1.0..=255.0).contains(x)),
                "{v}"
            );
        }
    }

    /// Against a real Qdrant (`DBINE_TEST_QDRANT_URL`, `http://127.0.0.1:25061`): a collection
    /// with a dense and a sparse vector gets 20 points through the same metas → plan → rows →
    /// typed insert script path the command runs, each with its sparse vector in Qdrant's
    /// form. The collection is dropped before and after, also when a check fails.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn qdrant_sparse_vectors_end_to_end() {
        use vectors::{Sparse, SparseText};
        let Ok(url) = std::env::var("DBINE_TEST_QDRANT_URL") else {
            eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
            return;
        };
        let cfg = dbine_driver::ConnectionConfig {
            driver: "qdrant".into(),
            host: url,
            ..Default::default()
        };
        let driver = dbine_drivers::find("qdrant").unwrap();
        let name = format!("dbine_it_datagen_sparse_{}", std::process::id());
        let run = |text: String| {
            let cfg = cfg.clone();
            async move {
                let mut s = dbine_drivers::open_session(&cfg, None).await.unwrap();
                let mut out = QueryOutcome::default();
                s.execute(&text, 10_000, &mut out).await.map(|_| out)
            }
        };
        let drop = || run(format!("DELETE /collections/{name}"));
        let _ = drop().await;
        let res = AssertUnwindSafe(async {
            let out = run(format!(
                "PUT /collections/{name}\n{{\"vectors\":{{\"text\":{{\"size\":4,\"distance\":\"Cosine\"}}}},\"sparse_vectors\":{{\"bm25\":{{}}}}}}"
            ))
            .await
            .unwrap();
            assert!(out.error.is_none(), "{:?}", out.error);
            let table = ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: name.clone(),
            };
            let mut s = dbine_drivers::open_session(&cfg, None).await.unwrap();
            let (metas, _) = metas(&mut s, driver.as_ref(), &table).await.unwrap();
            let bm25 = metas.iter().find(|m| m.info.name == "bm25").expect("bm25");
            assert_eq!(bm25.sparse_text(), Some(SparseText::Indices));
            let mut rng = Rng::new(Some(3));
            let mut p = plan(&metas, &[], &mut rng).unwrap();
            assert_eq!(p.auto["bm25"], "vector");
            let at = p.columns.iter().position(|c| c == "bm25").expect("bm25 filled");
            let mut seen = vec![HashSet::new(); p.columns.len()];
            let rs = rows(&mut p, &mut rng, 1, 20, &mut seen);
            let script = p.script(driver.as_ref(), &table, &rs).unwrap();
            let mut out = QueryOutcome::default();
            s.execute(&script, 1, &mut out).await.unwrap();
            assert!(out.error.is_none(), "{:?}", out.error);
            // Read back: each point's sparse vector is the one generated for it.
            let key = |v: &Value| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let id_at = p.columns.iter().position(|c| c == "id").expect("id");
            let want: BTreeMap<String, &str> = rs
                .iter()
                .map(|row| (key(&row[id_at]), row[at].as_str().unwrap()))
                .collect();
            let out = run(format!(
                "POST /collections/{name}/points/scroll\n{{\"limit\":100,\"with_payload\":true,\"with_vector\":true}}"
            ))
            .await
            .unwrap();
            let r = &out.results[0];
            let col = |n: &str| r.columns.iter().position(|c| c.name == n).expect(n);
            let (id_col, bm25_col) = (col("id"), col("bm25"));
            assert_eq!(r.rows.len(), 20);
            for row in &r.rows {
                let g = row[bm25_col].as_str().expect("a sparse vector");
                let w = want[&key(&row[id_col])];
                let (g, w) = (
                    Sparse::parse(g, SparseText::Indices).expect(g),
                    Sparse::parse(w, SparseText::Indices).unwrap(),
                );
                assert!(!g.entries.is_empty());
                assert_eq!(g.entries.len(), w.entries.len());
                for ((gi, gx), (wi, wx)) in g.entries.iter().zip(&w.entries) {
                    assert_eq!(gi, wi);
                    assert!((gx - wx).abs() < 1e-6, "{gx} {wx}");
                }
            }
        })
        .catch_unwind()
        .await;
        let cleaned = drop().await;
        if let Err(panic) = res {
            std::panic::resume_unwind(panic);
        }
        cleaned.expect("dropped at the end");
    }

    #[test]
    fn rows_respect_length_uniqueness_and_nulls() {
        let mut rng = Rng::new(Some(1));
        let metas = [
            meta("id", "int", true),
            meta("nombre", "varchar(5)", false),
            meta("nota", "varchar(50)", false),
        ];
        let specs = [ColumnGen {
            name: "nota".into(),
            generator: "null".into(),
            ..Default::default()
        }];
        let mut p = plan(&metas, &specs, &mut rng).unwrap();
        assert_eq!(p.columns, ["id", "nombre", "nota"]);
        let mut seen = vec![HashSet::new(); 3];
        let rs = rows(&mut p, &mut rng, 1, 200, &mut seen);
        let ids: HashSet<String> = rs.iter().map(|r| r[0].to_string()).collect();
        assert_eq!(ids.len(), 200, "the primary key doesn't repeat");
        assert!(rs
            .iter()
            .all(|r| r[1].as_str().unwrap().chars().count() <= 5));
        assert!(rs.iter().all(|r| r[2].is_null()));
    }

    #[test]
    fn bad_settings_are_refused() {
        let mut rng = Rng::new(Some(1));
        let metas = [meta("id", "int", true)];
        let null_pk = [ColumnGen {
            name: "id".into(),
            generator: "null".into(),
            ..Default::default()
        }];
        assert!(plan(&metas, &null_pk, &mut rng).is_err());
        let empty_list = [ColumnGen {
            name: "id".into(),
            generator: "list".into(),
            ..Default::default()
        }];
        assert!(plan(&metas, &empty_list, &mut rng).is_err());
        assert_eq!(length("nvarchar(40)"), Some(40));
        assert_eq!(length("nvarchar(max)"), None);
        assert_eq!(scale("numeric(12, 4)"), Some(4));
    }
}
