//! HelixDB's values: the tagged form its native queries write
//! (`{"string": "a"}`, `{"i64": 1}`, `{"f32_array": […]}`), from DBine's
//! cells, and the plain JSON its answers read back as cells.

use dbine_driver::vector;
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::J;
use serde_json::Value;

/// How a cell is written: as HelixDB would store what it holds, or as the
/// kind its column says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum As {
    /// From the value itself (a JSON array or object in a text cell is
    /// that array or object).
    Plain,
    /// A vector: `f32_array`.
    Vector,
    /// An RFC 3339 text is a `date_time`.
    DateTime,
    /// Text stays text, even when it holds JSON.
    Text,
}

fn tag(name: &str, v: J) -> J {
    J::Obj(vec![(name.to_string(), v)])
}

fn num_f64(x: f64) -> J {
    serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
}

/// The tagged HelixDB value of `v` (a `PropertyValue`).
pub fn tagged(v: &Value, how: As) -> Result<J> {
    if v.is_null() {
        return Ok(J::Str("null".into()));
    }
    match how {
        As::Vector => {
            let Some(numbers) = vector::parse_value(v) else {
                return Err(Error::Query(format!(
                    "El valor no es un vector: se esperaba un arreglo JSON de números, por ejemplo [0.1, 0.2], y llegó {v}."
                )));
            };
            Ok(tag(
                "f32_array",
                J::Arr(numbers.into_iter().map(num_f64).collect()),
            ))
        }
        As::DateTime => match v.as_str().and_then(date_millis) {
            Some(ms) => Ok(tag("date_time", J::Num(ms.into()))),
            None => tagged(v, As::Text),
        },
        As::Text => match v {
            Value::String(s) => Ok(tag("string", J::Str(s.clone()))),
            other => tagged(other, As::Plain),
        },
        As::Plain => plain(&J::from_cell(v)),
    }
}

/// A value read as JSON (a text cell holding JSON already parsed).
fn plain(j: &J) -> Result<J> {
    Ok(match j {
        J::Null => J::Str("null".into()),
        J::Bool(b) => tag("bool", J::Bool(*b)),
        J::Num(n) => number(n)?,
        J::Str(s) => tag("string", J::Str(s.clone())),
        J::Arr(items) => array(items)?,
        J::Obj(fields) => tag(
            "object",
            J::Obj(
                fields
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), plain(v)?)))
                    .collect::<Result<_>>()?,
            ),
        ),
    })
}

fn number(n: &serde_json::Number) -> Result<J> {
    if let Some(i) = n.as_i64() {
        return Ok(tag("i64", J::Num(i.into())));
    }
    if n.as_u64().is_some() {
        return Err(Error::Query(format!(
            "HelixDB guarda enteros de 64 bits con signo: {n} no entra."
        )));
    }
    Ok(tag("f64", num_f64(n.as_f64().unwrap_or(f64::NAN))))
}

/// A typed array where all the items are of one kind, a generic one
/// otherwise.
fn array(items: &[J]) -> Result<J> {
    if !items.is_empty() {
        if items
            .iter()
            .all(|x| matches!(x, J::Num(n) if n.as_i64().is_some()))
        {
            return Ok(tag("i64_array", J::Arr(items.to_vec())));
        }
        if items.iter().all(|x| matches!(x, J::Num(_))) {
            let floats = items
                .iter()
                .map(|x| match x {
                    J::Num(n) => num_f64(n.as_f64().unwrap_or(f64::NAN)),
                    _ => J::Null,
                })
                .collect();
            return Ok(tag("f64_array", J::Arr(floats)));
        }
        if items.iter().all(|x| matches!(x, J::Str(_))) {
            return Ok(tag("string_array", J::Arr(items.to_vec())));
        }
    }
    Ok(tag(
        "array",
        J::Arr(items.iter().map(plain).collect::<Result<_>>()?),
    ))
}

/// `{"value": <tagged>}`: a constant where a native query takes a
/// `PropertyInput`.
pub fn input(v: &Value, how: As) -> Result<J> {
    Ok(tag("value", tagged(v, how)?))
}

/// An RFC 3339 date-time as HelixDB's milliseconds since the epoch.
pub fn date_millis(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp_millis());
    }
    // With a zone, as PostgreSQL and the transfers write it
    // (`2024-01-31 10:00:00+00`, `…+05:30`).
    for f in ["%Y-%m-%d %H:%M:%S%.f%#z", "%Y-%m-%dT%H:%M:%S%.f%#z"] {
        if let Ok(d) = chrono::DateTime::parse_from_str(s, f) {
            return Some(d.timestamp_millis());
        }
    }
    for f in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return Some(d.and_utc().timestamp_millis());
        }
    }
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(v: Value, how: As) -> String {
        tagged(&v, how).unwrap().compact()
    }

    #[test]
    fn scalars() {
        assert_eq!(t(json!(null), As::Plain), r#""null""#);
        assert_eq!(t(json!(true), As::Plain), r#"{"bool":true}"#);
        assert_eq!(t(json!(-3), As::Plain), r#"{"i64":-3}"#);
        assert_eq!(t(json!(2.5), As::Plain), r#"{"f64":2.5}"#);
        assert_eq!(t(json!("hola"), As::Plain), r#"{"string":"hola"}"#);
        // Big integers come as text from the grid and stay numbers.
        assert_eq!(
            t(json!(9007199254740993u64), As::Plain),
            r#"{"i64":9007199254740993}"#
        );
        assert!(tagged(&json!(u64::MAX), As::Plain).is_err());
    }

    #[test]
    fn json_text_becomes_arrays_and_objects() {
        assert_eq!(t(json!("[1, 2]"), As::Plain), r#"{"i64_array":[1,2]}"#);
        assert_eq!(
            t(json!("[1, 2.5]"), As::Plain),
            r#"{"f64_array":[1.0,2.5]}"#
        );
        assert_eq!(
            t(json!("[\"a\",\"b\"]"), As::Plain),
            r#"{"string_array":["a","b"]}"#
        );
        assert_eq!(
            t(json!("[1, \"x\", null]"), As::Plain),
            r#"{"array":[{"i64":1},{"string":"x"},"null"]}"#
        );
        assert_eq!(
            t(json!("{\"k\": 1, \"z\": [true]}"), As::Plain),
            r#"{"object":{"k":{"i64":1},"z":{"array":[{"bool":true}]}}}"#
        );
        assert_eq!(t(json!("[]"), As::Plain), r#"{"array":[]}"#);
        assert_eq!(t(json!("[1, 2]"), As::Text), r#"{"string":"[1, 2]"}"#);
        assert_eq!(
            t(json!("not [json"), As::Plain),
            r#"{"string":"not [json"}"#
        );
    }

    #[test]
    fn vectors_are_f32_arrays() {
        assert_eq!(
            t(json!([0.1, 2, -3e-2]), As::Vector),
            r#"{"f32_array":[0.1,2.0,-0.03]}"#
        );
        assert_eq!(
            t(json!("[0.5,1]"), As::Vector),
            r#"{"f32_array":[0.5,1.0]}"#
        );
        assert_eq!(t(json!(null), As::Vector), r#""null""#);
        let e = tagged(&json!("[1, \"a\"]"), As::Vector)
            .unwrap_err()
            .to_string();
        assert!(e.contains("vector"), "{e}");
    }

    #[test]
    fn date_times_as_milliseconds() {
        assert_eq!(
            date_millis("2023-11-14T22:13:20.000Z"),
            Some(1_700_000_000_000)
        );
        assert_eq!(date_millis("2023-11-14 22:13:20"), Some(1_700_000_000_000));
        assert_eq!(date_millis("hola"), None);
        assert_eq!(
            date_millis("2023-11-14 22:13:20+00"),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            date_millis("2023-11-14 23:13:20.000+01:00"),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            t(json!("2023-11-14T22:13:20Z"), As::DateTime),
            r#"{"date_time":1700000000000}"#
        );
        // Not a date: kept as text.
        assert_eq!(t(json!("ayer"), As::DateTime), r#"{"string":"ayer"}"#);
    }

    #[test]
    fn inputs_wrap_the_value() {
        assert_eq!(
            input(&json!(1), As::Plain).unwrap().compact(),
            r#"{"value":{"i64":1}}"#
        );
    }
}
