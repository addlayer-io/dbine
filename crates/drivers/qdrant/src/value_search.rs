//! "Buscar en la base" › Datos on Qdrant (docs/search.md): one scroll per
//! collection whose `filter.should` holds a condition per candidate payload
//! key. Text is Qdrant's text match in every mode (a substring, with case,
//! on a key without a full-text index; words with one), and the points it
//! returns are checked in DBine ([`hits_from_rows`]), which keeps exact and
//! starts-with honest and case-insensitive mode as far as the server found.

use crate::browse::key_of;
use crate::collection::seg;
use crate::edit::point_id;
use dbine_driver::value_search::{
    date_range, hits_from_rows, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ObjectRef, ParamValue, QueryOutcome};
use dbine_driver_elasticsearch::json::J;
use serde_json::Value;

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn on_key(key: &str, cond: &str, v: J) -> J {
    obj(vec![("key", J::Str(key.into())), (cond, v)])
}

/// A bound of [`date_range`] as RFC 3339 (UTC).
fn rfc3339(v: &ParamValue) -> J {
    J::Str(match v {
        ParamValue::Date(d) => format!("{d}T00:00:00Z"),
        ParamValue::DateTime(dt) => format!("{dt}Z"),
        _ => String::new(),
    })
}

/// The condition on one column; `None` when it can't hold the value this
/// way (numbers and ids only match exactly; objects aren't searched).
fn condition(c: &ValueColumn, search: &ValueSearch) -> Option<J> {
    let v = search.value.as_str();
    let exact = search.mode.effective() == ValueMatch::Exact;
    if c.name == "id" {
        let id = point_id(&Value::String(v.trim().into())).ok()?;
        return exact.then(|| obj(vec![("has_id", J::Arr(vec![id]))]));
    }
    let key = key_of(&c.name).ok()?;
    Some(match c.kind {
        ValueKind::Number => {
            if !exact {
                return None;
            }
            let t = v.trim();
            match t.parse::<i64>() {
                Ok(i) => on_key(&key, "match", obj(vec![("value", J::Num(i.into()))])),
                Err(_) => {
                    let f = t.parse::<f64>().ok().filter(|f| f.is_finite())?;
                    ParamValue::number(t)?;
                    let n = J::Num(serde_json::Number::from_f64(f)?);
                    on_key(&key, "range", obj(vec![("gte", n.clone()), ("lte", n)]))
                }
            }
        }
        ValueKind::Date => {
            let (lo, hi) = date_range(v)?;
            on_key(
                &key,
                "range",
                obj(vec![("gte", rfc3339(&lo)), ("lt", rfc3339(&hi))]),
            )
        }
        ValueKind::Json => return None,
        _ => on_key(&key, "match", obj(vec![("text", J::Str(v.into()))])),
    })
}

/// The scroll, in the form of `browse_query` (without vectors); `None`
/// when no column can hold the value.
pub(crate) fn request(table: &ObjectRef, search: &ValueSearch) -> Option<String> {
    let should: Vec<J> = search
        .columns
        .iter()
        .filter_map(|c| condition(c, search))
        .collect();
    if should.is_empty() {
        return None;
    }
    let body = obj(vec![
        ("limit", J::Num(search.row_limit().into())),
        ("with_payload", J::Bool(true)),
        ("with_vector", J::Bool(false)),
        ("filter", obj(vec![("should", J::Arr(should))])),
    ]);
    Some(format!(
        "POST /collections/{}/points/scroll\n{}",
        seg(&table.name),
        body.pretty()
    ))
}

/// The hits in the points, keyed by `id` when the search has no key.
/// `truncated` also when as many points as asked for came back.
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    s.columns.retain(|c| c.kind != ValueKind::Json);
    if s.key_columns.is_empty() && result.columns.iter().any(|c| c.name == "id") {
        s.key_columns = vec!["id".into()];
    }
    let mut r = hits_from_rows(&s, result);
    r.truncated |= result.rows.len() >= search.row_limit() as usize;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn col(name: &str, data_type: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: data_type.into(),
            kind,
        }
    }

    fn table(name: &str) -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn search(value: &str, mode: ValueMatch, columns: Vec<ValueColumn>) -> ValueSearch {
        ValueSearch {
            columns,
            value: value.into(),
            mode,
            ..Default::default()
        }
    }

    fn body(text: &str) -> Value {
        serde_json::from_str(text.split_once('\n').unwrap().1).unwrap()
    }

    #[test]
    fn request_ors_the_fields() {
        let s = search(
            "42",
            ValueMatch::Exact,
            vec![
                col("title", "keyword", ValueKind::Text),
                col("qty", "integer", ValueKind::Number),
            ],
        );
        let text = request(&table("my docs"), &s).unwrap();
        assert!(
            text.starts_with("POST /collections/my%20docs/points/scroll\n"),
            "{text}"
        );
        assert_eq!(
            body(&text),
            json!({
                "limit": 100,
                "with_payload": true,
                "with_vector": false,
                "filter": {"should": [
                    {"key": "title", "match": {"text": "42"}},
                    {"key": "qty", "match": {"value": 42}}
                ]}
            })
        );
        // A float, a date, an id, a dotted key.
        let s = search(
            "4.5",
            ValueMatch::Exact,
            vec![col("price", "float", ValueKind::Number)],
        );
        assert_eq!(
            body(&request(&table("t"), &s).unwrap())["filter"]["should"][0],
            json!({"key": "price", "range": {"gte": 4.5, "lte": 4.5}})
        );
        let s = search(
            "2024-01-05",
            ValueMatch::Contains,
            vec![
                col("born", "datetime", ValueKind::Date),
                col("a.b", "keyword", ValueKind::Text),
            ],
        );
        assert_eq!(
            body(&request(&table("t"), &s).unwrap())["filter"]["should"],
            json!([
                {"key": "born", "range": {"gte": "2024-01-05T00:00:00Z", "lt": "2024-01-06T00:00:00Z"}},
                {"key": "\"a.b\"", "match": {"text": "2024-01-05"}}
            ])
        );
        let s = search(
            "7",
            ValueMatch::Exact,
            vec![col("id", "integer", ValueKind::Number)],
        );
        assert_eq!(
            body(&request(&table("t"), &s).unwrap())["filter"]["should"][0],
            json!({"has_id": [7]})
        );
        // Contains: numbers and ids are left out; nothing left, no request.
        let s = search(
            "7",
            ValueMatch::Contains,
            vec![
                col("id", "integer", ValueKind::Number),
                col("qty", "integer", ValueKind::Number),
            ],
        );
        assert!(request(&table("t"), &s).is_none());
    }

    #[test]
    fn values_stay_data() {
        let value = "x\"'\\*%_;";
        let s = search(
            value,
            ValueMatch::Contains,
            vec![col("title", "keyword", ValueKind::Text)],
        );
        let text = request(&table("c\";x"), &s).unwrap();
        assert!(
            text.starts_with("POST /collections/c%22%3Bx/points/scroll\n"),
            "{text}"
        );
        assert_eq!(
            body(&text)["filter"]["should"][0]["match"]["text"],
            json!(value)
        );
    }
}
