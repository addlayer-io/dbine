//! Milvus's values both ways, by the field they belong to.
//!
//! **Read.** A float vector comes as a JSON array; float16, bfloat16 and
//! int8 vectors and binary vectors as base64 of their bytes (little-endian
//! halves, signed bytes, bits packed most significant first, as
//! `numpy.packbits` does): each becomes the canonical JSON array text of
//! its numbers (a binary vector one 0 or 1 per dimension). A sparse vector
//! keeps Milvus's own text, `{"3":0.5,"7":0.25}` (positions from 0). A
//! `JSON` field comes as its JSON text, and an `Array` as a JSON array (or,
//! on some 3.0 builds, wrapped as `{"Data":{"StringData":{"data":[…]}}}`,
//! unwrapped here).
//!
//! **Write.** A value goes as the field takes it: numbers for integers
//! (a string of digits too: big ids reach the grid as text), JSON for
//! `JSON` and `Array` fields, numbers for float, float16 and bfloat16
//! vectors, whole numbers for int8 ones, bytes for binary ones (from one 0
//! or 1 per dimension), and Milvus's dict for sparse ones (from its own
//! text, `{"indices": […], "values": […]}`, pgvector's `{1:0.5}/5`, which
//! numbers positions from 1, or Oracle's `[5,[0],[0.5]]`).

use crate::collection::Field;
use base64::Engine;
use dbine_driver::transfer::Cell;
use dbine_driver::{vector, Error, Result};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

fn b64(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .ok()
}

fn numbers(a: &[J]) -> Option<Vec<f64>> {
    a.iter()
        .map(|x| match x {
            J::Num(n) => n.as_f64(),
            _ => None,
        })
        .collect()
}

/// A dense vector's numbers, as Milvus sent them for field `f`.
pub fn dense_numbers(v: &J, f: &Field) -> Option<Vec<f64>> {
    match (f.ty.as_str(), v) {
        (_, J::Arr(a)) if f.ty == "BinaryVector" => {
            let bytes: Option<Vec<u8>> = a
                .iter()
                .map(|x| x.as_u64().and_then(|b| u8::try_from(b).ok()))
                .collect();
            Some(bits(&bytes?, f.dims()))
        }
        (_, J::Arr(a)) => numbers(a),
        ("Float16Vector", J::Str(s)) => Some(widen(vector::from_f16_le(&b64(s)?)?)),
        ("BFloat16Vector", J::Str(s)) => Some(widen(vector::from_bf16_le(&b64(s)?)?)),
        ("Int8Vector", J::Str(s)) => Some(widen(vector::from_i8(&b64(s)?))),
        ("BinaryVector", J::Str(s)) => Some(bits(&b64(s)?, f.dims())),
        ("FloatVector", J::Str(s)) => Some(widen(vector::from_f32_le(&b64(s)?)?)),
        _ => None,
    }
}

fn widen(v: Vec<f32>) -> Vec<f64> {
    v.into_iter().map(f64::from).collect()
}

fn bits(bytes: &[u8], dims: Option<u32>) -> Vec<f64> {
    vector::from_bits(bytes, dims.map(|d| d as usize))
        .into_iter()
        .map(f64::from)
        .collect()
}

/// A dense vector's canonical text: its numbers, as `f32` where Milvus
/// keeps them as `f32` (so `0.1` reads `0.1`, not `0.10000000149011612`).
fn vector_text(nums: Vec<f64>, f: &Field) -> String {
    match f.ty.as_str() {
        "BinaryVector" | "Int8Vector" => vector::text(nums),
        _ => vector::text(nums.into_iter().map(|x| x as f32)),
    }
}

/// An `Array` field's value: the array, unwrapping what some 3.0 builds
/// send (`{"Data":{"LongData":{"data":[…]}}}`; an empty one has no `data`).
pub fn array_of(v: &J) -> J {
    if let J::Obj(o) = v {
        if let Some((_, J::Obj(inner))) = o.iter().find(|(k, _)| k == "Data") {
            if let Some((_, typed)) = inner.first() {
                return match typed.get("data") {
                    Some(a @ J::Arr(_)) => a.clone(),
                    _ => J::Arr(Vec::new()),
                };
            }
        }
    }
    v.clone()
}

/// A `JSON` field's text: Milvus sends it as text already.
fn json_text(v: &J) -> String {
    match v {
        J::Str(s) => s.clone(),
        other => other.compact(),
    }
}

/// A value of field `f` (`None`: a dynamic key) as a result cell.
pub fn cell(v: &J, f: Option<&Field>) -> Value {
    let Some(f) = f else {
        return v.cell();
    };
    if matches!(v, J::Null) {
        return Value::Null;
    }
    if f.is_sparse() {
        return Value::String(v.compact());
    }
    if f.is_vector() {
        return match dense_numbers(v, f) {
            Some(n) => Value::String(vector_text(n, f)),
            None => v.cell(),
        };
    }
    match f.ty.as_str() {
        "JSON" => Value::String(json_text(v)),
        "Array" => Value::String(array_of(v).compact()),
        _ => v.cell(),
    }
}

/// A value of field `f` (`None`: a dynamic key) as a transfer cell.
pub fn transfer_cell(v: Option<&J>, f: Option<&Field>) -> Cell {
    let Some(v) = v else {
        return Cell::Null;
    };
    let Some(f) = f else {
        // A dynamic key: its JSON type; an explicit null stays JSON.
        return match v {
            J::Null => Cell::Json("null".into()),
            J::Bool(b) => Cell::Bool(*b),
            J::Num(n) => num_cell(n),
            J::Str(s) => Cell::Text(s.clone()),
            other => Cell::Json(other.compact()),
        };
    };
    if matches!(v, J::Null) {
        return Cell::Null;
    }
    if f.is_sparse() {
        return Cell::Json(v.compact());
    }
    if f.is_vector() {
        return match dense_numbers(v, f) {
            Some(n) => Cell::Text(vector_text(n, f)),
            None => Cell::Json(v.compact()),
        };
    }
    match (f.ty.as_str(), v) {
        ("JSON", v) => Cell::Json(json_text(v)),
        ("Array", v) => Cell::Json(array_of(v).compact()),
        (_, J::Bool(b)) => Cell::Bool(*b),
        ("Float", J::Num(n)) => Cell::Float(n.as_f64().map_or(f64::NAN, |x| x as f32 as f64)),
        (_, J::Num(n)) => num_cell(n),
        ("Timestamptz", J::Str(s)) => Cell::DateTimeTz(s.clone()),
        (_, J::Str(s)) => Cell::Text(s.clone()),
        (_, other) => Cell::Json(other.compact()),
    }
}

fn num_cell(n: &serde_json::Number) -> Cell {
    if let Some(i) = n.as_i64() {
        Cell::Int(i)
    } else if let Some(u) = n.as_u64() {
        Cell::UInt(u)
    } else {
        Cell::Float(n.as_f64().unwrap_or(f64::NAN))
    }
}

pub const INT_TYPES: &[&str] = &["Int8", "Int16", "Int32", "Int64"];

/// An integer from a JSON number or a string of digits.
fn integer(v: &Value) -> Option<J> {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(J::Num(n.clone())),
        Value::Number(n) => n
            .as_f64()
            .filter(|x| x.fract() == 0.0 && x.abs() < 9.0e15)
            .map(|x| J::Num((x as i64).into())),
        Value::String(s) => {
            let t = s.trim();
            let digits = t.strip_prefix('-').unwrap_or(t);
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                .then(|| t.parse::<i64>().ok().map(|i| J::Num(i.into())))
                .flatten()
        }
        _ => None,
    }
}

fn bad(column: &str, what: &str) -> Error {
    Error::Query(format!("«{column}»: {what}"))
}

/// A value for field `f` as Milvus takes it in an insert or upsert.
/// `None`: null.
pub fn to_milvus(v: &Value, f: &Field) -> Result<Option<J>> {
    if v.is_null() {
        return Ok(None);
    }
    let column = f.name.as_str();
    if f.is_sparse() {
        let s = sparse(&J::from_cell(v))
            .ok_or_else(|| bad(column, "un vector disperso de Milvus se escribe {\"3\": 0.5, \"7\": 0.25} (posiciones desde 0)."))?;
        // What Milvus refuses, said before the whole batch is.
        if let J::Obj(pairs) = &s {
            for (at, x) in pairs {
                if num_of(x).is_some_and(|x| x < 0.0) {
                    return Err(bad(
                        column,
                        &format!("Milvus no acepta valores negativos en un vector disperso, y este tiene {} en la posición {at}.", x.compact()),
                    ));
                }
                if at.parse::<u64>().is_ok_and(|i| i >= u64::from(u32::MAX)) {
                    return Err(bad(
                        column,
                        &format!("Milvus acepta posiciones de un vector disperso hasta 4294967294, y este tiene {at}."),
                    ));
                }
            }
        }
        return Ok(Some(s));
    }
    if f.is_vector() {
        let nums = vector::parse_value(v).ok_or_else(|| {
            bad(
                column,
                "un vector se escribe como una lista de números, por ejemplo [0.1, 0.2].",
            )
        })?;
        return Ok(Some(dense_json(&nums, f)?));
    }
    let ty = f.ty.as_str();
    Ok(Some(match ty {
        t if INT_TYPES.contains(&t) => {
            integer(v).ok_or_else(|| bad(column, &format!("{t} espera un número entero.")))?
        }
        "Float" | "Double" => match v {
            Value::Number(n) => J::Num(n.clone()),
            Value::String(s) => serde_json::from_str::<serde_json::Number>(s.trim())
                .map(J::Num)
                .map_err(|_| bad(column, &format!("{ty} espera un número.")))?,
            _ => return Err(bad(column, &format!("{ty} espera un número."))),
        },
        "Bool" => match v {
            Value::Bool(b) => J::Bool(*b),
            Value::String(s) if s.eq_ignore_ascii_case("true") => J::Bool(true),
            Value::String(s) if s.eq_ignore_ascii_case("false") => J::Bool(false),
            _ => return Err(bad(column, "Bool espera true o false.")),
        },
        "JSON" => match v {
            Value::String(s) => J::parse(s.trim()).unwrap_or_else(|_| J::Str(s.clone())),
            other => J::from_cell(other),
        },
        "Array" => match J::from_cell(v) {
            J::Arr(items) => {
                if f.element.as_deref() == Some("VarChar") {
                    for item in &items {
                        if let J::Str(t) = item {
                            fits(column, t, f.param("max_length"))?;
                        }
                    }
                }
                J::Arr(items)
            }
            _ => {
                return Err(bad(
                    column,
                    "un Array se escribe como una lista JSON, por ejemplo [\"a\", \"b\"].",
                ))
            }
        },
        "Timestamptz" => J::Str(midnight(&text_of(v))),
        "Geometry" => J::Str(wkt(&text_of(v))),
        "VarChar" => {
            let t = text_of(v);
            fits(column, &t, f.param("max_length"))?;
            J::Str(t)
        }
        _ => J::Str(text_of(v)),
    }))
}

/// A value as text.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => J::from_cell(other).compact(),
    }
}

/// Milvus counts a VarChar's `max_length` in bytes (UTF-8): text past it
/// is refused here, with the column and the limit.
fn fits(column: &str, t: &str, max_length: Option<&str>) -> Result<()> {
    let Some(max) = max_length.and_then(|m| m.trim().parse::<usize>().ok()) else {
        return Ok(());
    };
    if t.len() > max {
        return Err(bad(
            column,
            &format!(
                "el texto tiene {} bytes en UTF-8 y el campo admite {max} bytes: Milvus cuenta el largo de un VarChar en bytes, y una letra con tilde o una ñ ocupa 2.",
                t.len()
            ),
        ));
    }
    Ok(())
}

/// A date without its time (`2024-01-31`) as its midnight in UTC, the way
/// a Timestamptz takes it; anything else as it is.
pub fn midnight(t: &str) -> String {
    let t = t.trim();
    let b = t.as_bytes();
    let date = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if date {
        format!("{t}T00:00:00Z")
    } else {
        t.to_string()
    }
}

/// Geometry as Milvus takes it, WKT: an EWKT's `SRID=<n>;` is left out.
pub fn wkt(t: &str) -> String {
    let t = t.trim();
    match t.split_once(';') {
        Some((srid, rest))
            if srid.len() > 5
                && srid[..5].eq_ignore_ascii_case("SRID=")
                && srid[5..].trim().chars().all(|c| c.is_ascii_digit()) =>
        {
            rest.trim().to_string()
        }
        _ => t.to_string(),
    }
}

/// A transfer cell for field `f` as Milvus takes it. `None`: null.
pub fn cell_to_milvus(c: &Cell, f: &Field) -> Result<Option<J>> {
    let v = match c {
        Cell::Null => return Ok(None),
        // A vector or a nested value travels as its JSON text.
        Cell::Json(s) if !matches!(f.ty.as_str(), "VarChar" | "Text" | "Geometry") => J::parse(s)
            .map(|j| j.cell())
            .unwrap_or(Value::String(s.clone())),
        Cell::Bytes(_) if f.ty == "BinaryVector" => {
            return Err(bad(
                &f.name,
                "un vector binario llega como una lista de 0 y 1.",
            ))
        }
        other => other.to_json(),
    };
    match (f.ty.as_str(), c) {
        // JSON fields keep a nested value as it came.
        ("JSON", Cell::Json(s)) => Ok(Some(J::parse(s).unwrap_or_else(|_| J::Str(s.clone())))),
        _ => to_milvus(&v, f),
    }
}

/// A dense vector's numbers as field `f` takes them.
fn dense_json(nums: &[f64], f: &Field) -> Result<J> {
    let num = |x: f64| {
        if x.fract() == 0.0 && x.abs() < 9.0e15 {
            J::Num((x as i64).into())
        } else {
            serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
        }
    };
    let dims = f.dims().map(|d| d as usize);
    match f.ty.as_str() {
        "BinaryVector" => {
            // One 0 or 1 per dimension; or the packed bytes themselves.
            let as_bits =
                nums.iter().all(|x| *x == 0.0 || *x == 1.0) && dims.is_none_or(|d| nums.len() == d);
            let bytes = if as_bits {
                vector::to_bits(nums)
            } else if nums
                .iter()
                .all(|x| x.fract() == 0.0 && (0.0..=255.0).contains(x))
                && dims.is_none_or(|d| nums.len() * 8 == d)
            {
                nums.iter().map(|x| *x as u8).collect()
            } else {
                return Err(bad(
                    &f.name,
                    "un vector binario se escribe con un 0 o un 1 por dimensión.",
                ));
            };
            Ok(J::Arr(
                bytes.into_iter().map(|b| J::Num(b.into())).collect(),
            ))
        }
        "Int8Vector" => {
            if nums
                .iter()
                .any(|x| x.fract() != 0.0 || !(-128.0..=127.0).contains(x))
            {
                return Err(bad(
                    &f.name,
                    "un vector Int8Vector lleva enteros entre -128 y 127.",
                ));
            }
            Ok(J::Arr(nums.iter().map(|x| num(*x)).collect()))
        }
        _ => Ok(J::Arr(nums.iter().map(|x| num(*x)).collect())),
    }
}

/// A sparse vector as Milvus's dict (`{"3": 0.5}`, positions from 0), from
/// its own form, `{"indices": […], "values": […]}`, pgvector's text
/// (`{1:0.5,3:2}/5`, positions from 1) or Oracle's (`[5,[0,2],[0.5,2]]`).
/// `None` when it's none of these.
pub fn sparse(j: &J) -> Option<J> {
    let pairs: Vec<(u64, f64)> = match j {
        J::Obj(_) if j.get("indices").is_some() => {
            let at = j.get("indices")?.as_arr()?;
            let vals = j.get("values")?.as_arr()?;
            if at.len() != vals.len() {
                return None;
            }
            at.iter()
                .zip(vals)
                .map(|(i, x)| Some((i.as_u64()?, num_of(x)?)))
                .collect::<Option<_>>()?
        }
        J::Obj(o) => o
            .iter()
            .map(|(k, x)| Some((k.trim().parse::<u64>().ok()?, num_of(x)?)))
            .collect::<Option<_>>()?,
        J::Str(s) => pg_sparse(s)?,
        J::Arr(parts) => oracle_sparse(parts)?,
        _ => return None,
    };
    let mut pairs = pairs;
    pairs.sort_by_key(|(i, _)| *i);
    Some(J::Obj(
        pairs
            .into_iter()
            .map(|(i, x)| {
                (
                    i.to_string(),
                    serde_json::Number::from_f64(x).map_or(J::Null, J::Num),
                )
            })
            .collect::<Obj>(),
    ))
}

fn num_of(x: &J) -> Option<f64> {
    match x {
        J::Num(n) => n.as_f64().filter(|v| v.is_finite()),
        _ => None,
    }
}

/// pgvector's `sparsevec` text as `(position from 0, value)` pairs.
fn pg_sparse(text: &str) -> Option<Vec<(u64, f64)>> {
    let (body, dims) = text.trim().rsplit_once('/')?;
    let dims: u64 = dims.trim().parse().ok()?;
    let inner = body.trim().strip_prefix('{')?.strip_suffix('}')?;
    inner
        .split(',')
        .filter(|e| !e.trim().is_empty())
        .map(|e| {
            let (i, x) = e.split_once(':')?;
            let i: u64 = i.trim().parse().ok().filter(|i| (1..=dims).contains(i))?;
            let x: f64 = x.trim().parse().ok().filter(|x: &f64| x.is_finite())?;
            Some((i - 1, x))
        })
        .collect()
}

/// Oracle's SPARSE vector (`[dims, [indices from 0], [values]]`).
fn oracle_sparse(parts: &[J]) -> Option<Vec<(u64, f64)>> {
    let [J::Num(dims), J::Arr(at), J::Arr(values)] = parts else {
        return None;
    };
    let dims = dims.as_u64()?;
    if at.len() != values.len() {
        return None;
    }
    at.iter()
        .zip(values)
        .map(|(i, x)| Some((i.as_u64().filter(|i| *i < dims)?, num_of(x)?)))
        .collect()
}

/// A literal of field `f` (`None`: of unknown type) in a filter
/// expression: numbers and booleans as they are, text in double quotes.
pub fn literal(v: &Value, f: Option<&Field>) -> Result<String> {
    let text = |s: &str| serde_json::to_string(s).unwrap_or_default();
    Ok(match (v, f.map(|f| f.ty.as_str())) {
        (Value::Null, _) => "null".into(),
        (Value::String(_), Some(t)) if INT_TYPES.contains(&t) => {
            integer(v).map(|j| j.text()).ok_or_else(|| {
                bad(
                    &f.map(|f| f.name.clone()).unwrap_or_default(),
                    &format!("{t} espera un número entero."),
                )
            })?
        }
        (Value::String(s), Some("Float" | "Double")) => {
            serde_json::from_str::<serde_json::Number>(s.trim())
                .map(|n| n.to_string())
                .unwrap_or_else(|_| text(s))
        }
        (Value::Number(n), Some("VarChar")) => text(&n.to_string()),
        (Value::String(s), _) => text(s),
        (Value::Number(n), _) => n.to_string(),
        (Value::Bool(b), _) => b.to_string(),
        (other, _) => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::tests::{j, probe};
    use serde_json::json;

    #[test]
    fn vectors_come_back_as_their_numbers() {
        let c = probe();
        let f = |n: &str| c.field(n).unwrap().clone();
        // As Milvus 3.0 sent the probe's first row.
        assert_eq!(
            cell(&j("[0.1,0.2,0.3,0.4]"), Some(&f("emb"))),
            json!("[0.1,0.2,0.3,0.4]")
        );
        assert_eq!(
            cell(&J::Str("ADgANAA8".into()), Some(&f("half"))),
            json!("[0.5,0.25,1]")
        );
        assert_eq!(
            cell(&J::Str("gD8AQEBA".into()), Some(&f("bf"))),
            json!("[1,2,3]")
        );
        assert_eq!(
            cell(&J::Str("Af4Dfw==".into()), Some(&f("i8"))),
            json!("[1,-2,3,127]")
        );
        assert_eq!(
            cell(&J::Str("/wA=".into()), Some(&f("bin"))),
            json!("[1,1,1,1,1,1,1,1,0,0,0,0,0,0,0,0]")
        );
        assert_eq!(
            cell(&j(r#"{"1":0.5,"7":0.25}"#), Some(&f("sp"))),
            json!(r#"{"1":0.5,"7":0.25}"#)
        );
        assert_eq!(cell(&J::Null, Some(&f("emb"))), Value::Null);
    }

    #[test]
    fn json_arrays_and_big_ids() {
        let c = probe();
        let f = |n: &str| c.field(n).unwrap().clone();
        assert_eq!(
            cell(&J::Str(r#"{"k":1}"#.into()), Some(&f("meta"))),
            json!(r#"{"k":1}"#)
        );
        assert_eq!(
            cell(
                &j(r#"{"Data":{"StringData":{"data":["x","y"]}}}"#),
                Some(&f("tags"))
            ),
            json!(r#"["x","y"]"#)
        );
        assert_eq!(
            cell(&j(r#"{"Data":{"StringData":{}}}"#), Some(&f("tags"))),
            json!("[]")
        );
        assert_eq!(cell(&j(r#"["x"]"#), Some(&f("tags"))), json!(r#"["x"]"#));
        assert_eq!(
            cell(&j("9007199254740993"), Some(&f("id"))),
            json!("9007199254740993")
        );
        assert_eq!(cell(&j("7"), Some(&f("id"))), json!(7));
        assert_eq!(cell(&j(r#"{"a":1}"#), None), json!(r#"{"a":1}"#));
    }

    #[test]
    fn transfer_cells_keep_their_types() {
        let c = probe();
        let f = |n: &str| c.field(n).unwrap().clone();
        assert_eq!(
            transfer_cell(Some(&j("9007199254740993")), Some(&f("id"))),
            Cell::Int(9007199254740993)
        );
        assert_eq!(
            transfer_cell(Some(&j("3.5")), Some(&f("price"))),
            Cell::Float(3.5)
        );
        assert_eq!(
            transfer_cell(Some(&J::Str("ADgANAA8".into())), Some(&f("half"))),
            Cell::Text("[0.5,0.25,1]".into())
        );
        assert_eq!(
            transfer_cell(Some(&J::Str(r#"{"k":1}"#.into())), Some(&f("meta"))),
            Cell::Json(r#"{"k":1}"#.into())
        );
        assert_eq!(transfer_cell(None, Some(&f("price"))), Cell::Null);
        assert_eq!(
            transfer_cell(Some(&J::Null), None),
            Cell::Json("null".into())
        );
        assert_eq!(transfer_cell(Some(&J::Null), Some(&f("price"))), Cell::Null);
    }

    #[test]
    fn values_go_as_each_field_takes_them() {
        let c = probe();
        let f = |n: &str| c.field(n).unwrap().clone();
        let w = |v: Value, n: &str| to_milvus(&v, &f(n)).unwrap().map(|j| j.compact());
        assert_eq!(
            w(json!("9007199254740993"), "id"),
            Some("9007199254740993".into())
        );
        assert_eq!(w(json!(5), "n"), Some("5".into()));
        assert_eq!(w(json!("7"), "price"), Some("7".into()));
        assert_eq!(w(json!("true"), "title"), Some("\"true\"".into()));
        assert_eq!(w(json!(12), "title"), Some("\"12\"".into()));
        assert_eq!(
            w(json!(r#"{"k":[1]}"#), "meta"),
            Some(r#"{"k":[1]}"#.into())
        );
        assert_eq!(w(json!("plain"), "meta"), Some(r#""plain""#.into()));
        assert_eq!(w(json!(r#"["a"]"#), "tags"), Some(r#"["a"]"#.into()));
        assert_eq!(
            w(json!("[0.5,0.25,1]"), "half"),
            Some("[0.5,0.25,1]".into())
        );
        assert_eq!(w(json!([1, -2, 3, 127]), "i8"), Some("[1,-2,3,127]".into()));
        assert_eq!(
            w(json!("[1,1,1,1,1,1,1,1,0,0,0,0,0,0,0,1]"), "bin"),
            Some("[255,1]".into())
        );
        assert_eq!(w(json!([255, 1]), "bin"), Some("[255,1]".into()));
        assert_eq!(w(Value::Null, "emb"), None);
        assert!(to_milvus(&json!([1, 2, 300, 4]), &f("i8")).is_err());
        assert!(to_milvus(&json!("x"), &f("n")).is_err());
        assert!(to_milvus(&json!([0.5, 2]), &f("bin")).is_err());
        assert!(to_milvus(&json!("not a vector"), &f("emb")).is_err());
    }

    #[test]
    fn sparse_vectors_from_every_spelling() {
        let s = |t: &str| sparse(&j(t)).map(|j| j.compact());
        assert_eq!(
            s(r#"{"7":0.25,"1":0.5}"#),
            Some(r#"{"1":0.5,"7":0.25}"#.into())
        );
        assert_eq!(
            s(r#"{"indices":[0,2],"values":[0.5,0.25]}"#),
            Some(r#"{"0":0.5,"2":0.25}"#.into())
        );
        assert_eq!(
            s(r#"[10,[0,2],[0.5,0.25]]"#),
            Some(r#"{"0":0.5,"2":0.25}"#.into())
        );
        assert_eq!(
            sparse(&J::Str("{1:0.5,3:0.25}/10".into())).map(|j| j.compact()),
            Some(r#"{"0":0.5,"2":0.25}"#.into())
        );
        assert_eq!(s(r#"{"x":1}"#), None);
        assert_eq!(s("[1,2]"), None);
        assert_eq!(sparse(&J::Str("{0:1}/3".into())), None);
    }

    /// What Milvus refuses in a sparse vector, said before it's sent:
    /// negative values and positions from 2^32 - 1.
    #[test]
    fn sparse_values_milvus_refuses() {
        let c = probe();
        let f = |n: &str| c.field(n).unwrap().clone();
        let e = to_milvus(&json!(r#"{"1": 0.5, "6": -1.5}"#), &f("sp"))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("negativos") && e.contains("-1.5") && e.contains("6"),
            "{e}"
        );
        let e = to_milvus(&json!({"4294967295": 1}), &f("sp"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("4294967294"), "{e}");
        assert!(to_milvus(&json!({"4294967294": 0}), &f("sp")).is_ok());
        assert!(to_milvus(&json!("{2:-1}/5"), &f("sp")).is_err());
    }

    fn field(name: &str, ty: &str, params: &[(&str, &str)]) -> Field {
        Field {
            name: name.into(),
            ty: ty.into(),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    /// A date without its time goes into a Timestamptz as its midnight in
    /// UTC: Milvus refuses a bare date.
    #[test]
    fn a_date_into_a_timestamptz_is_its_midnight_utc() {
        let ts = field("ts", "Timestamptz", &[]);
        let w = |v: Value| to_milvus(&v, &ts).unwrap().map(|j| j.compact());
        assert_eq!(
            w(json!("2024-01-31")),
            Some(r#""2024-01-31T00:00:00Z""#.into())
        );
        assert_eq!(
            w(json!(" 2024-01-31 ")),
            Some(r#""2024-01-31T00:00:00Z""#.into())
        );
        // With its time, as it came.
        assert_eq!(
            w(json!("2024-01-31 10:00:00")),
            Some(r#""2024-01-31 10:00:00""#.into())
        );
        assert_eq!(
            cell_to_milvus(&Cell::Date("2024-01-31".into()), &ts)
                .unwrap()
                .map(|j| j.compact()),
            Some(r#""2024-01-31T00:00:00Z""#.into())
        );
    }

    /// Milvus counts a VarChar's length in bytes: a value past it says so,
    /// with the column and the limit, before the batch is sent.
    #[test]
    fn a_varchar_past_its_bytes_says_so() {
        let s = field("nombre", "VarChar", &[("max_length", "4")]);
        assert!(to_milvus(&json!("abcd"), &s).is_ok());
        assert!(to_milvus(&json!("ññ"), &s).is_ok());
        let e = to_milvus(&json!("ñññ"), &s).unwrap_err().to_string();
        assert!(
            e.contains("«nombre»") && e.contains("6 bytes") && e.contains("4 bytes"),
            "{e}"
        );
        let e = cell_to_milvus(&Cell::Text("abcde".into()), &s)
            .unwrap_err()
            .to_string();
        assert!(e.contains("5 bytes"), "{e}");
        // An Array of VarChar, each element.
        let mut a = field(
            "tags",
            "Array",
            &[("max_length", "2"), ("max_capacity", "4")],
        );
        a.element = Some("VarChar".into());
        assert!(to_milvus(&json!(["ab", "c"]), &a).is_ok());
        let e = to_milvus(&json!(["ab", "ñx"]), &a).unwrap_err().to_string();
        assert!(e.contains("«tags»") && e.contains("3 bytes"), "{e}");
    }

    /// Milvus takes geometry as WKT: an EWKT's SRID is left out.
    #[test]
    fn geometry_goes_as_wkt() {
        let g = field("g", "Geometry", &[]);
        let w = |v: Value| to_milvus(&v, &g).unwrap().map(|j| j.compact());
        assert_eq!(
            w(json!("SRID=4326;POINT (1 2)")),
            Some(r#""POINT (1 2)""#.into())
        );
        assert_eq!(
            w(json!("srid=3857; POINT(1 2)")),
            Some(r#""POINT(1 2)""#.into())
        );
        assert_eq!(w(json!("POINT (1 2)")), Some(r#""POINT (1 2)""#.into()));
        assert_eq!(
            cell_to_milvus(&Cell::Json("SRID=4326;POINT(1 2)".into()), &g)
                .unwrap()
                .map(|j| j.compact()),
            Some(r#""POINT(1 2)""#.into())
        );
    }

    #[test]
    fn transfer_cells_written_back() {
        let c = probe();
        let f = |n: &str| c.field(n).unwrap().clone();
        let w = |cell: Cell, n: &str| cell_to_milvus(&cell, &f(n)).unwrap().map(|j| j.compact());
        assert_eq!(
            w(Cell::Text("[0.1,0.2,0.3,0.4]".into()), "emb"),
            Some("[0.1,0.2,0.3,0.4]".into())
        );
        assert_eq!(
            w(Cell::Json(r#"{"1":0.5}"#.into()), "sp"),
            Some(r#"{"1":0.5}"#.into())
        );
        assert_eq!(
            w(Cell::Text("{1:0.5}/4".into()), "sp"),
            Some(r#"{"0":0.5}"#.into())
        );
        assert_eq!(
            w(Cell::Json(r#"{"k":1}"#.into()), "meta"),
            Some(r#"{"k":1}"#.into())
        );
        assert_eq!(
            w(Cell::Json(r#"["x"]"#.into()), "tags"),
            Some(r#"["x"]"#.into())
        );
        assert_eq!(
            w(Cell::Int(9007199254740993), "id"),
            Some("9007199254740993".into())
        );
        assert_eq!(
            w(Cell::Text("hola".into()), "title"),
            Some("\"hola\"".into())
        );
        assert_eq!(w(Cell::Null, "title"), None);
    }

    #[test]
    fn filter_literals() {
        let c = probe();
        let f = |n: &str| c.field(n).cloned();
        assert_eq!(
            literal(&json!("a\"b"), f("title").as_ref()).unwrap(),
            r#""a\"b""#
        );
        assert_eq!(literal(&json!("12"), f("id").as_ref()).unwrap(), "12");
        assert_eq!(literal(&json!(12), f("title").as_ref()).unwrap(), "\"12\"");
        assert_eq!(literal(&json!(1.5), None).unwrap(), "1.5");
        assert_eq!(literal(&json!(true), None).unwrap(), "true");
        assert!(literal(&json!("x"), f("id").as_ref()).is_err());
    }
}
