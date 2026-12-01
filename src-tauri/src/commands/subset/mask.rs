//! Masking of a subset's values, in DBine, before anything reaches the
//! target. Each column of the plan has a rule; the PII ones come
//! pre-selected by name and type ([`suggest`]).
//!
//! A rule's output depends only on the run's key, the rule (with its
//! settings) and the original value: the same customer email masked in two
//! tables comes out the same, so joins on masked columns still match. The
//! key is 256 random bits drawn for each run and never leaves it, and the
//! masks are HMAC-SHA256 under it: without the key, a mask can't be checked
//! against a guessed original.
//! NULLs stay NULL whatever the rule.
//!
//! A vector column stays a vector ([`VectorShape`]): a hash or a made-up
//! value is a random vector of the original's dimensions (seeded by the
//! HMAC, so the same original masks the same way), noise moves each number
//! of it, and a fixed value goes as written.

use crate::commands::datagen::{self, Rng};
use crate::commands::vectors::{self, Sparse, SparseText, TokenWeights};
use chrono::{Duration as Days, NaiveDate};
use dbine_driver::{vector, VectorElement};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// What happens to a column's values.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum MaskRule {
    #[default]
    Keep,
    /// A made-up value of a kind.
    Fake {
        kind: FakeKind,
    },
    /// The date moved up to `days` days either way.
    ShiftDate {
        days: i64,
    },
    /// The number moved up to `percent` % either way.
    Noise {
        percent: f64,
    },
    Fixed {
        value: String,
    },
    Null,
    /// A hash of the value (salted with the run's seed).
    Hash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FakeKind {
    Name,
    FirstName,
    LastName,
    Email,
    Phone,
    /// Same shape as the original (DNI, CUIT, IBAN, card…): every digit
    /// replaced.
    Document,
    Address,
    City,
    Company,
}

impl FakeKind {
    /// The datagen generator that makes it (none for `Document`).
    fn generator(self) -> Option<&'static str> {
        Some(match self {
            FakeKind::Name => "full_name",
            FakeKind::FirstName => "first_name",
            FakeKind::LastName => "last_name",
            FakeKind::Email => "email",
            FakeKind::Phone => "phone",
            FakeKind::Address => "address",
            FakeKind::City => "city",
            FakeKind::Company => "company",
            FakeKind::Document => return None,
        })
    }
}

impl MaskRule {
    pub fn is_keep(&self) -> bool {
        matches!(self, MaskRule::Keep)
    }

    /// The rule and its settings: what the output depends on besides the
    /// value and the seed.
    fn tag(&self) -> String {
        match self {
            MaskRule::Keep => "keep".into(),
            MaskRule::Fake { kind } => format!("fake:{kind:?}"),
            MaskRule::ShiftDate { days } => format!("shift:{days}"),
            MaskRule::Noise { percent } => format!("noise:{percent}"),
            MaskRule::Fixed { value } => format!("fixed:{value}"),
            MaskRule::Null => "null".into(),
            MaskRule::Hash => "hash".into(),
        }
    }
}

/// What masking needs to know of the target column.
#[derive(Debug, Clone, Copy, Default)]
pub struct Shape {
    /// The text length the column takes (`varchar(40)`).
    pub len: Option<usize>,
    /// A number column: the output stays a number.
    pub numeric: bool,
    /// A vector column: the output stays a vector.
    pub vector: Option<VectorShape>,
}

/// A vector column's values, as masks keep them vectors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VectorShape {
    /// JSON arrays of numbers of `element` (`dims` when the type says).
    Dense {
        dims: Option<u32>,
        element: VectorElement,
    },
    /// The engine's sparse text (`None`: one DBine doesn't read).
    Sparse {
        element: VectorElement,
        text: Option<SparseText>,
    },
}

impl Shape {
    pub fn of(data_type: &str) -> Shape {
        Shape {
            len: datagen::length(data_type),
            numeric: is_numeric(data_type),
            vector: None,
        }
    }

    /// The shape of a column of type `data_type` that holds the vectors
    /// `vector` says (its engine's classification; `None`: not a vector
    /// column).
    pub fn of_column(
        driver_id: &str,
        data_type: &str,
        vector: Option<&dbine_driver::VectorMeta>,
    ) -> Shape {
        match vector {
            None => Shape::of(data_type),
            Some(m) => Shape {
                len: None,
                numeric: false,
                vector: Some(if m.sparse {
                    VectorShape::Sparse {
                        element: m.element,
                        text: SparseText::of(driver_id, data_type),
                    }
                } else {
                    VectorShape::Dense {
                        dims: m.dims,
                        element: m.element,
                    }
                }),
            },
        }
    }
}

/// A number column's type; never a vector's (`VECTOR(3, FLOAT32)`).
pub fn is_numeric(data_type: &str) -> bool {
    if vectors::looks_like_vector_type(data_type) {
        return false;
    }
    let t = data_type.to_ascii_lowercase();
    [
        "int", "dec", "num", "money", "float", "real", "double", "serial",
    ]
    .iter()
    .any(|w| t.contains(w))
        && !t.contains("interval")
        && !t.contains("point")
}

fn is_dateish(data_type: &str) -> bool {
    let t = data_type.to_ascii_lowercase();
    t.contains("date") || t.contains("time")
}

fn is_texty(data_type: &str) -> bool {
    let t = data_type.to_ascii_lowercase();
    t.is_empty()
        || ["char", "text", "string", "clob", "str", "varchar"]
            .iter()
            .any(|w| t.contains(w))
}

/// A value as text, for hashing and comparing (`12` and `"12"` alike).
pub fn canonical(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn clip(s: String, len: Option<usize>) -> String {
    match len {
        Some(n) if n > 0 && s.chars().count() > n => s.chars().take(n).collect(),
        _ => s,
    }
}

/// Applies rules with one run's secret key.
pub struct Masker {
    key: [u8; 32],
}

impl Masker {
    /// A masker with a fresh random 256-bit key (one per run).
    pub fn random() -> Result<Self, getrandom::Error> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key)?;
        Ok(Masker { key })
    }

    /// A masker with a fixed key, for tests that need repeatable masks.
    #[cfg(test)]
    pub fn with_seed(seed: u64) -> Self {
        let mut key = [0u8; 32];
        key[..8].copy_from_slice(&seed.to_le_bytes());
        Masker { key }
    }

    /// HMAC-SHA256(key, tag || 0x00 || value).
    fn digest(&self, rule: &MaskRule, v: &Value) -> [u8; 32] {
        hmac_sha256(
            &self.key,
            &[rule.tag().as_bytes(), &[0u8], canonical(v).as_bytes()],
        )
    }

    /// The value's generator, seeded from the whole HMAC (its four 64-bit
    /// words folded together).
    fn rng(&self, rule: &MaskRule, v: &Value) -> Rng {
        let d = self.digest(rule, v);
        let seed = d
            .as_chunks::<8>()
            .0
            .iter()
            .fold(0u64, |acc, w| acc ^ u64::from_le_bytes(*w));
        Rng::new(Some(seed))
    }

    pub fn apply(&self, rule: &MaskRule, v: &Value, shape: Shape) -> Value {
        if v.is_null() {
            return Value::Null;
        }
        if let Some(vs) = shape.vector {
            return self.apply_vector(rule, v, vs);
        }
        match rule {
            MaskRule::Keep => v.clone(),
            MaskRule::Null => Value::Null,
            MaskRule::Fixed { value } => {
                if shape.numeric {
                    if let Ok(i) = value.trim().parse::<i64>() {
                        return json!(i);
                    }
                    if let Ok(f) = value.trim().parse::<f64>() {
                        return json!(f);
                    }
                }
                Value::String(clip(value.clone(), shape.len))
            }
            MaskRule::Hash => {
                let d = self.digest(rule, v);
                if shape.numeric || v.is_number() {
                    json!(u32::from_le_bytes([d[0], d[1], d[2], d[3]]) & 0x7fff_ffff)
                } else {
                    let hex: String = d.iter().map(|b| format!("{b:02x}")).collect();
                    Value::String(clip(hex, shape.len))
                }
            }
            MaskRule::ShiftDate { days } => shift_date(&mut self.rng(rule, v), v, days.abs()),
            MaskRule::Noise { percent } => noise(&mut self.rng(rule, v), v, percent.abs()),
            MaskRule::Fake { kind } => {
                let mut rng = self.rng(rule, v);
                if *kind == FakeKind::Document || shape.numeric || v.is_number() {
                    return document(&mut rng, v, shape.len);
                }
                // `row` keeps emails apart: two different originals rarely
                // land on the same one.
                let row = rng.next() % 1_000_000;
                kind.generator()
                    .and_then(|g| datagen::fake(g, &mut rng, row, shape.len))
                    .unwrap_or_else(|| v.clone())
            }
        }
    }
}

impl Masker {
    /// A rule on a vector column: the output stays a vector of the
    /// original's dimensions. A fixed value goes as written (the script
    /// sends it as a vector when it reads as one), a date shift keeps it.
    fn apply_vector(&self, rule: &MaskRule, v: &Value, shape: VectorShape) -> Value {
        match (rule, shape) {
            (MaskRule::Keep | MaskRule::ShiftDate { .. }, _) => v.clone(),
            (MaskRule::Null, _) => Value::Null,
            (MaskRule::Fixed { value }, _) => Value::String(value.clone()),
            (MaskRule::Hash | MaskRule::Fake { .. }, VectorShape::Dense { dims, element }) => {
                let n = vector::parse_value(v)
                    .map(|x| x.len())
                    .or(dims.map(|d| d as usize))
                    .unwrap_or(8)
                    .max(1);
                datagen::random_vector(&mut self.rng(rule, v), n, element)
            }
            (MaskRule::Noise { percent }, VectorShape::Dense { element, .. }) => {
                match vector::parse_value(v) {
                    Some(x) => vector_noise(&mut self.rng(rule, v), &x, percent.abs(), element),
                    // Not a vector: nothing to move, nothing kept.
                    None => Value::Null,
                }
            }
            (_, VectorShape::Sparse { element, text }) => {
                // A sparse text DBine doesn't read, or a value that isn't
                // in it: nothing of it kept.
                let (Some(text), Some(cell)) = (text, sparse_cell(v)) else {
                    return Value::Null;
                };
                let mut rng = self.rng(rule, v);
                let noise = match rule {
                    // A term weight moves less than all of it: it stays positive.
                    MaskRule::Noise { percent } if text.positive() => Some(percent.abs().min(99.0)),
                    MaskRule::Noise { percent } => Some(percent.abs()),
                    _ => None,
                };
                if text == SparseText::Tokens {
                    let Some(original) = TokenWeights::parse(&cell) else {
                        return Value::Null;
                    };
                    let masked = match noise {
                        Some(p) => TokenWeights(
                            original
                                .0
                                .into_iter()
                                .map(|(t, x)| (t, moved(&mut rng, x, p, element)))
                                .collect(),
                        ),
                        // The tokens are the document's own words: made-up ones.
                        None => datagen::random_tokens(&mut rng),
                    };
                    return Value::String(masked.text());
                }
                let Some(original) = Sparse::parse(&cell, text) else {
                    return Value::Null;
                };
                let masked = match noise {
                    Some(p) => Sparse {
                        dims: original.dims,
                        entries: original
                            .entries
                            .iter()
                            .map(|(i, x)| (*i, moved(&mut rng, *x, p, element)))
                            .collect(),
                    },
                    None => {
                        // The original's dimensions; where the engine keeps
                        // none, its extent or the default range, the larger.
                        let dims = if text.has_dims() {
                            original.dims
                        } else {
                            original.dims.max(datagen::SPARSE_DIMS as u64)
                        };
                        if dims < 3 {
                            return Value::Null;
                        }
                        datagen::random_sparse(&mut rng, dims as usize, element, text.positive())
                    }
                };
                Value::String(masked.text(text))
            }
        }
    }
}

/// A sparse vector cell's text: a string, or JSON (an object, a list) as
/// its text; `None` for anything else.
fn sparse_cell(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) | Value::Array(_) => Some(v.to_string()),
        _ => None,
    }
}

/// `x` moved up to `percent` % either way, as an element of `element` keeps it.
fn moved(rng: &mut Rng, x: f64, percent: f64, element: VectorElement) -> f64 {
    element_value(
        x * (1.0 + (rng.float() * 2.0 - 1.0) * percent / 100.0),
        element,
    )
}

/// `x` as an element of `element` keeps it: a float32, a byte in range.
fn element_value(x: f64, element: VectorElement) -> f64 {
    match element {
        VectorElement::F64 | VectorElement::Other => x,
        VectorElement::I8 => x.round().clamp(-128.0, 127.0),
        VectorElement::U8 => x.round().clamp(0.0, 255.0),
        VectorElement::I32 => x.round().clamp(i32::MIN as f64, i32::MAX as f64),
        VectorElement::Bit => x.round().clamp(0.0, 1.0),
        _ => format!("{}", x as f32).parse().unwrap_or(x),
    }
}

/// Each number of a vector moved up to `percent` % either way, on its own;
/// a binary vector's bits each flipped with that chance.
fn vector_noise(rng: &mut Rng, x: &[f64], percent: f64, element: VectorElement) -> Value {
    let out: Vec<f64> = x
        .iter()
        .map(|&n| {
            if element == VectorElement::Bit {
                let flip = rng.float() * 100.0 < percent.min(100.0);
                return if flip {
                    1.0 - n.round().clamp(0.0, 1.0)
                } else {
                    n
                };
            }
            moved(rng, n, percent, element)
        })
        .collect();
    Value::Array(out.into_iter().map(dbine_driver::model::json_f64).collect())
}

/// HMAC-SHA256 (RFC 2104) of the concatenation of `parts`, on the `sha2`
/// crate the app already uses.
fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    for p in parts {
        inner.update(p);
    }
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// Every digit replaced, the rest kept (`20-12345678-9` → `27-48291034-1`).
/// A number stays a number with as many digits.
fn document(rng: &mut Rng, v: &Value, len: Option<usize>) -> Value {
    let digit = |rng: &mut Rng, first: bool| {
        char::from(b'0' + rng.range(if first { 1 } else { 0 }, 9) as u8)
    };
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            let n_digits = n.to_string().trim_start_matches('-').len().clamp(1, 18);
            let s: String = (0..n_digits)
                .map(|i| digit(rng, i == 0 && n_digits > 1))
                .collect();
            json!(s.parse::<i64>().unwrap_or(0))
        }
        Value::Number(_) => json!(rng.range(1, 99_999_999)),
        other => {
            let s = canonical(other);
            if !s.chars().any(|c| c.is_ascii_digit()) {
                let fresh: String = (0..8).map(|i| digit(rng, i == 0)).collect();
                return Value::String(clip(fresh, len));
            }
            Value::String(
                s.chars()
                    .map(|c| {
                        if c.is_ascii_digit() {
                            digit(rng, false)
                        } else {
                            c
                        }
                    })
                    .collect(),
            )
        }
    }
}

/// `YYYY-MM-DD…` with the date moved; whatever follows (time, zone) kept.
fn shift_date(rng: &mut Rng, v: &Value, days: i64) -> Value {
    let Value::String(s) = v else {
        return v.clone();
    };
    let Some(head) = s.get(..10) else {
        return v.clone();
    };
    let Ok(d) = NaiveDate::parse_from_str(head, "%Y-%m-%d") else {
        return v.clone();
    };
    let mut by = rng.range(-days, days);
    if by == 0 && days > 0 {
        by = if rng.next().is_multiple_of(2) { 1 } else { -1 };
    }
    match d.checked_add_signed(Days::days(by)) {
        Some(n) => Value::String(format!("{}{}", n.format("%Y-%m-%d"), &s[10..])),
        None => v.clone(),
    }
}

/// The number times `1 ± percent/100`; integers stay integers and texts
/// keep their decimals.
fn noise(rng: &mut Rng, v: &Value, percent: f64) -> Value {
    let factor = 1.0 + (rng.float() * 2.0 - 1.0) * percent / 100.0;
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            json!((n.as_f64().unwrap_or(0.0) * factor).round() as i64)
        }
        Value::Number(n) => json!(n.as_f64().unwrap_or(0.0) * factor),
        Value::String(s) => match s.trim().parse::<f64>() {
            Ok(x) => {
                let decimals = s.trim().split_once('.').map_or(0, |(_, d)| d.len());
                Value::String(format!("{:.*}", decimals, x * factor))
            }
            Err(_) => v.clone(),
        },
        _ => v.clone(),
    }
}

// -- PII detection ----------------------------------------------------------------------

/// Lowercase words of a column name, accents removed: `FechaNacimiento` →
/// `fecha`, `nacimiento`; `e_mail2` → `e`, `mail`.
fn words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in name.chars() {
        let c = match ch {
            'á' | 'Á' => 'a',
            'é' | 'É' => 'e',
            'í' | 'Í' => 'i',
            'ó' | 'Ó' => 'o',
            'ú' | 'Ú' | 'ü' | 'Ü' => 'u',
            'ñ' | 'Ñ' => 'n',
            c => c,
        };
        if !c.is_ascii_alphabetic() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Who a `name` / `nombre` column belongs to when it's a person's.
const PERSONISH: &[&str] = &[
    "customer", "client", "cliente", "user", "usuario", "contact", "contacto", "employee",
    "empleado", "person", "persona", "owner", "titular", "full", "completo", "display", "patient",
    "paciente", "member", "socio", "alumno", "student",
];

/// The masking rule a column gets by default when its name and type say it
/// holds personal data; `None` for the rest. Keys are never suggested: the
/// caller leaves them out.
pub fn suggest(name: &str, data_type: &str) -> Option<MaskRule> {
    let w = words(name);
    if w.is_empty() {
        return None;
    }
    let joined: String = w.concat();
    let has = |list: &[&str]| w.iter().any(|x| list.contains(&x.as_str()));
    let contains = |list: &[&str]| list.iter().any(|x| joined.contains(x));
    let t = data_type.to_ascii_lowercase();
    if t.contains("bool") || t == "bit" {
        return None;
    }
    // An embedding isn't masked by its name: `name_embedding` is a
    // vector, not a name.
    if vectors::looks_like_vector_type(&t) {
        return None;
    }
    let numeric = is_numeric(&t);
    let date = is_dateish(&t) && !numeric;
    let text = is_texty(&t) && !date;
    let fake = |kind| Some(MaskRule::Fake { kind });

    // Birth dates: moved, not replaced.
    if contains(&["nacimiento", "birth", "fechanac", "fecnac"]) || has(&["dob"]) {
        return (date || text).then_some(MaskRule::ShiftDate { days: 180 });
    }
    if date {
        return None;
    }
    // Identity documents, bank accounts and cards: same shape, other digits.
    if has(&[
        "dni",
        "documento",
        "document",
        "passport",
        "pasaporte",
        "cuit",
        "cuil",
        "nif",
        "nie",
        "rut",
        "cpf",
        "ssn",
        "curp",
        "ruc",
        "iban",
        "cbu",
        "cvu",
        "card",
        "tarjeta",
        "ccnum",
    ]) || contains(&[
        "nrodoc",
        "numdoc",
        "taxid",
        "nationalid",
        "cardnumber",
        "creditcard",
        "accountnumber",
        "nrocuenta",
        "numerocuenta",
    ]) {
        return (text || numeric).then_some(MaskRule::Fake {
            kind: FakeKind::Document,
        });
    }
    if has(&[
        "phone", "telefono", "tel", "celular", "movil", "mobile", "cell", "fax", "whatsapp",
    ]) || contains(&["phone", "telefono"])
    {
        return if numeric {
            fake(FakeKind::Document)
        } else if text {
            fake(FakeKind::Phone)
        } else {
            None
        };
    }
    if !text {
        return None;
    }
    if has(&[
        "password",
        "passwd",
        "pwd",
        "clave",
        "contrasena",
        "secret",
        "token",
    ]) {
        return Some(MaskRule::Hash);
    }
    if has(&["email", "mail", "correo"]) || contains(&["email", "correo"]) {
        return fake(FakeKind::Email);
    }
    if contains(&["firstname", "givenname", "nombrepila"]) || has(&["nombres"]) {
        return fake(FakeKind::FirstName);
    }
    if contains(&["lastname", "surname", "apellido", "familyname"]) {
        return fake(FakeKind::LastName);
    }
    if has(&[
        "address",
        "addr",
        "direccion",
        "calle",
        "domicilio",
        "street",
    ]) || contains(&["address", "direccion", "domicilio"])
    {
        return fake(FakeKind::Address);
    }
    let named = has(&["name", "nombre"]);
    if contains(&["fullname", "nombrecompleto"]) || (named && (w.len() == 1 || has(PERSONISH))) {
        return fake(FakeKind::Name);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(len: usize) -> Shape {
        Shape {
            len: Some(len),
            numeric: false,
            vector: None,
        }
    }

    fn hex(d: [u8; 32]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 1.
        assert_eq!(
            hex(hmac_sha256(&[0x0b; 20], &[b"Hi There"])),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // Test case 2, the message split in parts.
        assert_eq!(
            hex(hmac_sha256(
                b"Jefe",
                &[b"what do ya want ", b"for nothing?"]
            )),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test case 6: a key longer than the block is hashed first.
        assert_eq!(
            hex(hmac_sha256(
                &[0xaa; 131],
                &[b"Test Using Larger Than Block-Size Key - Hash Key First"]
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn random_keys_differ_per_run() {
        let rule = MaskRule::Hash;
        let (a, b) = (Masker::random().unwrap(), Masker::random().unwrap());
        assert_ne!(a.key, b.key);
        let v = json!("ana@empresa.com");
        assert_eq!(
            a.apply(&rule, &v, text(100)),
            a.apply(&rule, &v, text(100)),
            "one run masks the same way"
        );
        assert_ne!(a.apply(&rule, &v, text(100)), b.apply(&rule, &v, text(100)));
    }

    #[test]
    fn same_value_same_mask_within_a_run() {
        let m = Masker::with_seed(42);
        let rule = MaskRule::Fake {
            kind: FakeKind::Email,
        };
        let a = m.apply(&rule, &json!("ana@empresa.com"), text(100));
        let b = m.apply(&rule, &json!("ana@empresa.com"), text(100));
        let c = m.apply(&rule, &json!("juan@empresa.com"), text(100));
        assert_eq!(a, b, "the same original masks the same way");
        assert_ne!(a, c);
        assert!(a.as_str().unwrap().contains('@'));
        // Another run, another mask.
        assert_ne!(
            Masker::with_seed(43).apply(&rule, &json!("ana@empresa.com"), text(100)),
            a
        );
        // `12` and `"12"` are the same value (a key read as text on one side).
        let h = MaskRule::Hash;
        assert_eq!(
            m.apply(
                &h,
                &json!(12),
                Shape {
                    len: None,
                    numeric: true,
                    vector: None,
                }
            ),
            m.apply(
                &h,
                &json!("12"),
                Shape {
                    len: None,
                    numeric: true,
                    vector: None,
                }
            )
        );
    }

    #[test]
    fn rules_keep_types_and_shapes() {
        let m = Masker::with_seed(7);
        let doc = m.apply(
            &MaskRule::Fake {
                kind: FakeKind::Document,
            },
            &json!("20-12345678-9"),
            text(20),
        );
        let s = doc.as_str().unwrap();
        assert_eq!(s.len(), 13);
        assert_eq!((&s[2..3], &s[11..12]), ("-", "-"));
        assert_ne!(s, "20-12345678-9");
        let n = m.apply(
            &MaskRule::Fake {
                kind: FakeKind::Document,
            },
            &json!(30123456),
            Shape {
                len: None,
                numeric: true,
                vector: None,
            },
        );
        assert_eq!(n.as_i64().unwrap().to_string().len(), 8);

        let d = m.apply(
            &MaskRule::ShiftDate { days: 10 },
            &json!("1990-05-17 08:30:00"),
            text(30),
        );
        let shifted = NaiveDate::parse_from_str(&d.as_str().unwrap()[..10], "%Y-%m-%d").unwrap();
        let by = (shifted - NaiveDate::from_ymd_opt(1990, 5, 17).unwrap()).num_days();
        assert!(by != 0 && by.abs() <= 10, "{by}");
        assert!(d.as_str().unwrap().ends_with(" 08:30:00"));

        let x = m
            .apply(
                &MaskRule::Noise { percent: 10.0 },
                &json!(1000),
                Shape::default(),
            )
            .as_i64()
            .unwrap();
        assert!((900..=1100).contains(&x));
        let y = m.apply(
            &MaskRule::Noise { percent: 10.0 },
            &json!("250.50"),
            text(20),
        );
        assert_eq!(y.as_str().unwrap().split_once('.').unwrap().1.len(), 2);

        assert_eq!(
            m.apply(
                &MaskRule::Fixed { value: "7".into() },
                &json!(3),
                Shape {
                    len: None,
                    numeric: true,
                    vector: None,
                }
            ),
            json!(7)
        );
        assert_eq!(
            m.apply(
                &MaskRule::Fixed {
                    value: "xxxxxx".into()
                },
                &json!("a"),
                text(3)
            ),
            json!("xxx")
        );
        assert_eq!(m.apply(&MaskRule::Null, &json!("a"), text(3)), Value::Null);
        assert_eq!(
            m.apply(
                &MaskRule::Fake {
                    kind: FakeKind::Name
                },
                &Value::Null,
                text(30)
            ),
            Value::Null,
            "NULL stays NULL"
        );
        assert_eq!(
            m.apply(&MaskRule::Hash, &json!("secreto"), text(8))
                .as_str()
                .unwrap()
                .len(),
            8
        );
        assert!(
            m.apply(
                &MaskRule::Fake {
                    kind: FakeKind::Name
                },
                &json!("María Pérez"),
                text(5)
            )
            .as_str()
            .unwrap()
            .chars()
            .count()
                <= 5
        );
    }

    #[test]
    fn pii_by_name_and_type() {
        let fake = |kind| Some(MaskRule::Fake { kind });
        let cases: &[(&str, &str, Option<MaskRule>)] = &[
            ("email", "varchar(100)", fake(FakeKind::Email)),
            ("CorreoElectronico", "nvarchar(80)", fake(FakeKind::Email)),
            ("nombre", "varchar(50)", fake(FakeKind::Name)),
            ("customer_name", "text", fake(FakeKind::Name)),
            ("first_name", "text", fake(FakeKind::FirstName)),
            ("apellido", "text", fake(FakeKind::LastName)),
            ("telefono", "varchar(20)", fake(FakeKind::Phone)),
            ("celular", "bigint", fake(FakeKind::Document)),
            ("dni", "int", fake(FakeKind::Document)),
            ("nro_cuit", "varchar(13)", fake(FakeKind::Document)),
            ("cbu", "char(22)", fake(FakeKind::Document)),
            ("card_number", "varchar(19)", fake(FakeKind::Document)),
            ("direccion", "varchar(200)", fake(FakeKind::Address)),
            (
                "FechaNacimiento",
                "date",
                Some(MaskRule::ShiftDate { days: 180 }),
            ),
            (
                "birth_date",
                "timestamp",
                Some(MaskRule::ShiftDate { days: 180 }),
            ),
            ("password", "varchar(64)", Some(MaskRule::Hash)),
            // Not personal data.
            ("product_name", "varchar(50)", None),
            ("table_name", "text", None),
            ("username", "text", None),
            ("total", "decimal(10,2)", None),
            ("creado", "datetime", None),
            ("email_verified", "boolean", None),
            ("hotel", "text", None),
        ];
        for (name, ty, want) in cases {
            assert_eq!(&suggest(name, ty), want, "{name} {ty}");
        }
    }

    /// A vector column stays a vector of the original's dimensions: a hash
    /// or a made-up value is a random unit vector (the same original masks
    /// the same way), noise moves each number, NULL and a fixed value go
    /// as given. Never text the engine rejects, never cut at the type's
    /// `(n)`.
    #[test]
    fn vector_columns_stay_vectors() {
        use dbine_driver::VectorMeta;
        let m = Masker::with_seed(11);
        let meta = VectorMeta::dense(Some(3), VectorElement::F32);
        let shape = Shape::of_column("postgres", "vector(3)", Some(&meta));
        assert_eq!((shape.len, shape.numeric), (None, false));
        let v = json!("[0.5,-0.25,1]");
        for rule in [
            MaskRule::Hash,
            MaskRule::Fake {
                kind: FakeKind::Name,
            },
            MaskRule::Fake {
                kind: FakeKind::Document,
            },
        ] {
            let out = m.apply(&rule, &v, shape);
            let x = vector::parse_value(&out).expect("a vector");
            assert_eq!(x.len(), 3, "{rule:?}");
            let norm: f64 = x.iter().map(|n| n * n).sum::<f64>().sqrt();
            assert!((norm - 1.0).abs() < 1e-5, "{rule:?} {norm}");
            assert_eq!(out, m.apply(&rule, &v, shape), "{rule:?}: repeatable");
            assert_ne!(out, m.apply(&rule, &json!("[0.5,-0.25,2]"), shape));
        }
        // Noise: each number on its own, within the percent.
        let out = m.apply(&MaskRule::Noise { percent: 10.0 }, &v, shape);
        let x = vector::parse_value(&out).unwrap();
        for (a, b) in x.iter().zip([0.5, -0.25, 1.0]) {
            assert!((a - b).abs() <= b.abs() * 0.1 + 1e-6, "{a} {b}");
        }
        assert_ne!(x, vec![0.5, -0.25, 1.0]);
        // A JSON array as the driver read it.
        let out = m.apply(&MaskRule::Hash, &json!([1.0, 2.0, 3.0, 4.0]), shape);
        assert_eq!(vector::parse_value(&out).unwrap().len(), 4);
        // As given: NULL, a fixed vector, the original (kept or a date shift).
        assert_eq!(m.apply(&MaskRule::Null, &v, shape), Value::Null);
        assert_eq!(
            m.apply(
                &MaskRule::Fixed {
                    value: "[0,0,1]".into()
                },
                &v,
                shape
            ),
            json!("[0,0,1]")
        );
        assert_eq!(m.apply(&MaskRule::ShiftDate { days: 3 }, &v, shape), v);
        // Bytes stay bytes; bits stay bits.
        let bytes = Shape::of_column(
            "oracle",
            "VECTOR(4, INT8)",
            Some(&VectorMeta::dense(Some(4), VectorElement::I8)),
        );
        let out = m.apply(
            &MaskRule::Noise { percent: 50.0 },
            &json!("[100,-100,127,0]"),
            bytes,
        );
        let x = vector::parse_value(&out).unwrap();
        assert!(
            x.iter()
                .all(|n| n.fract() == 0.0 && (-128.0..=127.0).contains(n)),
            "{x:?}"
        );
        let bits = Shape::of_column(
            "postgres",
            "bit(4)",
            Some(&VectorMeta::dense(Some(4), VectorElement::Bit)),
        );
        let out = m.apply(
            &MaskRule::Noise { percent: 100.0 },
            &json!("[1,0,1,0]"),
            bits,
        );
        assert_eq!(vector::parse_value(&out).unwrap(), vec![0.0, 1.0, 0.0, 1.0]);
        // A vector type is never numeric, nor suggested a mask by name.
        assert!(!is_numeric("VECTOR(768, FLOAT32)"));
        assert_eq!(suggest("name_embedding", "vector(1536)"), None);
        assert_eq!(suggest("dni", "VECTOR(3, FLOAT32)"), None);
        // Without the engine's word, the type alone: text, never cut.
        assert_eq!(Shape::of_column("postgres", "vector(3)", None).vector, None);
    }

    /// A sparse vector column keeps its engine's text: a hash is a random
    /// sparse vector of the same dimensions, noise moves its values.
    #[test]
    fn sparse_vector_columns_stay_sparse() {
        use dbine_driver::VectorMeta;
        let m = Masker::with_seed(3);
        let meta = VectorMeta {
            dims: Some(10),
            element: VectorElement::F32,
            sparse: true,
        };
        for (ty, v, text) in [
            ("sparsevec(10)", "{2:0.5,7:-1}/10", SparseText::Pg),
            (
                "VECTOR(10, FLOAT32, SPARSE)",
                "[10,[2,7],[0.5,-1]]",
                SparseText::Oracle,
            ),
        ] {
            let shape = Shape::of_column("", ty, Some(&meta));
            let out = m.apply(&MaskRule::Hash, &json!(v), shape);
            let s = Sparse::parse(out.as_str().unwrap(), text).expect(ty);
            assert_eq!(s.dims, 10);
            assert_ne!(out, json!(v));
            let out = m.apply(&MaskRule::Noise { percent: 10.0 }, &json!(v), shape);
            let s = Sparse::parse(out.as_str().unwrap(), text).expect(ty);
            assert_eq!(s.entries.iter().map(|e| e.0).collect::<Vec<_>>(), [2, 7]);
            assert!((s.entries[0].1 - 0.5).abs() <= 0.05 + 1e-6);
        }
        // A sparse text DBine doesn't read: nothing of it kept.
        let shape = Shape::of_column("", "sparse_vector", Some(&meta));
        assert_eq!(
            m.apply(&MaskRule::Hash, &json!({"a": 1}), shape),
            Value::Null
        );
    }

    /// The sparse vectors of the engines that keep no dimension stay in their engine's text:
    /// a hash or a made-up value is a random sparse vector (the same original masks the same
    /// way) with positive weights, its positions drawn from the original's extent or, when
    /// that's smaller, the default range; noise keeps the positions and moves each weight,
    /// never below zero. What doesn't read as that engine's text becomes NULL, never the
    /// original.
    #[test]
    fn sparse_vectors_of_every_engine_stay_sparse() {
        use dbine_driver::VectorMeta;
        let m = Masker::with_seed(5);
        let meta = VectorMeta::sparse(None, VectorElement::F32);
        let qdrant = r#"{"indices":[2,7],"values":[0.5,1]}"#;
        let milvus = r#"{"2":0.5,"7":1}"#;
        for (driver, ty, v, other, text) in [
            (
                "qdrant",
                "sparse_vector",
                qdrant,
                milvus,
                SparseText::Indices,
            ),
            (
                "pinecone",
                "sparse_vector",
                qdrant,
                milvus,
                SparseText::Indices,
            ),
            (
                "chroma",
                "sparse_vector",
                qdrant,
                milvus,
                SparseText::Indices,
            ),
            (
                "milvus",
                "SparseFloatVector",
                milvus,
                qdrant,
                SparseText::Keys,
            ),
            (
                "opensearch",
                "sparse_vector",
                milvus,
                qdrant,
                SparseText::Keys,
            ),
        ] {
            let shape = Shape::of_column(driver, ty, Some(&meta));
            let v = json!(v);
            for rule in [
                MaskRule::Hash,
                MaskRule::Fake {
                    kind: FakeKind::Name,
                },
            ] {
                let out = m.apply(&rule, &v, shape);
                let s = Sparse::parse(out.as_str().expect("text"), text).expect(driver);
                assert!(
                    !s.entries.is_empty() && s.entries.len() <= 8,
                    "{driver} {out}"
                );
                assert!(
                    s.entries
                        .iter()
                        .all(|(i, x)| (1..=998).contains(i) && *x > 0.0 && *x <= 1.0),
                    "{driver} {out}"
                );
                assert_ne!(out, v, "{driver} {rule:?}");
                assert_eq!(out, m.apply(&rule, &v, shape), "{driver}: repeatable");
            }
            // Positions past the default range: drawn from the original's extent.
            let far = Sparse {
                dims: 0,
                entries: vec![(5000, 0.5)],
            };
            let out = m.apply(&MaskRule::Hash, &json!(far.text(text)), shape);
            let s = Sparse::parse(out.as_str().unwrap(), text).unwrap();
            assert!(s.entries.iter().all(|(i, _)| *i <= 4999), "{out}");
            // Noise: the same positions, each weight moved within the percent.
            let out = m.apply(&MaskRule::Noise { percent: 10.0 }, &v, shape);
            let s = Sparse::parse(out.as_str().unwrap(), text).expect(driver);
            assert_eq!(s.entries.iter().map(|e| e.0).collect::<Vec<_>>(), [2, 7]);
            for ((_, x), was) in s.entries.iter().zip([0.5, 1.0]) {
                assert!((x - was).abs() <= was * 0.1 + 1e-6, "{driver} {x} {was}");
            }
            assert_ne!(out, v, "{driver}");
            // Past 100 %, a weight still stays above zero.
            for seed in 0..20 {
                let out =
                    Masker::with_seed(seed).apply(&MaskRule::Noise { percent: 400.0 }, &v, shape);
                let s = Sparse::parse(out.as_str().unwrap(), text).unwrap();
                assert!(s.entries.iter().all(|(_, x)| *x > 0.0), "{driver} {out}");
            }
            // Unreadable as this engine's text (another engine's among them): NULL.
            for bad in [json!("hola"), json!(other), json!("{2:0.5}/10"), json!(3)] {
                for rule in [MaskRule::Hash, MaskRule::Noise { percent: 10.0 }] {
                    assert_eq!(m.apply(&rule, &bad, shape), Value::Null, "{driver} {bad}");
                }
            }
        }

        // Elasticsearch's token map. A hash is a made-up map of the vocabulary's words, none of
        // the original's tokens, which are the document's own words; noise keeps the tokens and
        // moves each weight.
        {
            let driver = "elasticsearch";
            let shape = Shape::of_column(driver, "sparse_vector", Some(&meta));
            let v = json!(r#"{"diabetes":0.8,"insulina":0.4}"#);
            for rule in [
                MaskRule::Hash,
                MaskRule::Fake {
                    kind: FakeKind::Name,
                },
            ] {
                let out = m.apply(&rule, &v, shape);
                let t = TokenWeights::parse(out.as_str().expect("text")).expect(driver);
                assert!(!t.0.is_empty() && t.0.len() <= 8, "{out}");
                assert!(
                    t.0.iter()
                        .all(|(tok, x)| datagen::WORDS.contains(&tok.as_str())
                            && *x > 0.0
                            && *x <= 1.0),
                    "{out}"
                );
                assert_eq!(out, m.apply(&rule, &v, shape), "repeatable");
            }
            let out = m.apply(&MaskRule::Noise { percent: 10.0 }, &v, shape);
            let t = TokenWeights::parse(out.as_str().unwrap()).unwrap();
            assert_eq!(
                t.0.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
                ["diabetes", "insulina"]
            );
            for ((_, x), was) in t.0.iter().zip([0.8, 0.4]) {
                assert!((x - was).abs() <= was * 0.1 + 1e-6, "{x} {was}");
            }
            assert_ne!(out, v);
            let out = m.apply(&MaskRule::Noise { percent: 400.0 }, &v, shape);
            let t = TokenWeights::parse(out.as_str().unwrap()).unwrap();
            assert!(t.0.iter().all(|(_, x)| *x > 0.0), "{out}");
            for bad in [
                json!("hola"),
                json!(r#"{"a":"x"}"#),
                json!(qdrant),
                json!("[1,2]"),
            ] {
                for rule in [MaskRule::Hash, MaskRule::Noise { percent: 10.0 }] {
                    assert_eq!(m.apply(&rule, &bad, shape), Value::Null, "{bad}");
                }
            }
            // NULL and the original go as given.
            assert_eq!(m.apply(&MaskRule::Null, &v, shape), Value::Null);
            assert_eq!(m.apply(&MaskRule::Keep, &v, shape), v);
        }
    }
}
