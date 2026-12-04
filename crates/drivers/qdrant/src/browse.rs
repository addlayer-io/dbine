//! The data grid's column filters and sort on the browse request
//! (`POST /collections/<c>/points/scroll`).
//!
//! - **Filters** become Qdrant's `filter`, one `must` condition per column
//!   (a negation is a nested `must_not`): `match` for text, integers and
//!   booleans, `range` for floats (equality too: `match` takes no floats),
//!   numbers and dates (RFC 3339 text), `match.any` / `match.except` for
//!   lists, `is_empty` for null (a missing key, a null or an empty list:
//!   Qdrant tells none of them apart), `has_id` for the `id` column. Qdrant
//!   matches whole words or values, never a piece of a text, so "contains",
//!   "starts with" and "ends with" are refused (the grid filters the rows it
//!   loaded), and so are SQL conditions.
//! - **Sort** is `order_by`, which needs a range index (integer, float or
//!   datetime) on that payload key and takes one key only. The scroll
//!   already goes by id, ascending (integers, then UUIDs), so that order
//!   leaves the request as it is; Qdrant has no other order by id. A key
//!   without a range index is refused by the server: [`explain`] says why in
//!   Spanish, and the grid then sorts the rows it loaded. `order_by` can't
//!   go with `offset` (Qdrant refuses it) and gives no next page.

use dbine_driver::{ColumnFilter, Error, FilterOp, Result, SortKey};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// The browse request's head line and its body as an object.
fn split(browse: &str, what: &str) -> Result<(String, Obj)> {
    let (head, body) = browse.split_once('\n').unwrap_or((browse, "{}"));
    let body = if body.trim().is_empty() { "{}" } else { body };
    match J::parse(body) {
        Ok(J::Obj(o)) if head.trim_start().to_ascii_uppercase().starts_with("POST ") => {
            Ok((head.to_string(), o))
        }
        _ => Err(Error::Unsupported(format!(
            "no se pudo agregar {what} a la consulta de este objeto"
        ))),
    }
}

fn join(head: &str, body: Obj) -> String {
    format!("{head}\n{}", J::Obj(body).pretty())
}

/// The payload key a column is: `payload.<key>` is the key a browse renamed.
/// A top-level key with a dot or brackets is quoted, so Qdrant doesn't read
/// it as a nested path.
pub(crate) fn key_of(column: &str) -> Result<String> {
    let key = column.strip_prefix("payload.").unwrap_or(column);
    if key.contains('"') {
        return Err(Error::Unsupported(format!(
            "Qdrant no filtra ni ordena por una clave con comillas («{key}»): se hace en la grilla"
        )));
    }
    if key.contains(['.', '[', ']']) {
        Ok(format!("\"{key}\""))
    } else {
        Ok(key.to_string())
    }
}

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn not(c: J) -> J {
    obj(vec![("must_not", J::Arr(vec![c]))])
}

fn any_of(cs: Vec<J>) -> J {
    obj(vec![("should", J::Arr(cs))])
}

fn on_key(key: &str, cond: &str, v: J) -> J {
    obj(vec![("key", J::Str(key.to_string())), (cond, v)])
}

fn is_empty(key: &str) -> J {
    obj(vec![(
        "is_empty",
        obj(vec![("key", J::Str(key.to_string()))]),
    )])
}

/// A float that isn't a whole number (`match` takes none).
fn is_float(v: &Value) -> bool {
    v.as_f64().is_some() && v.as_i64().is_none() && v.as_u64().is_none()
}

/// Text that reads as a date (`2024-01-31`, `2024-01-31T10:00:00Z`…):
/// Qdrant compares those as datetimes.
fn is_date(s: &str) -> bool {
    let b = s.trim().as_bytes();
    b.len() >= 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

/// `key == v`.
fn equals(key: &str, v: &Value) -> J {
    match v {
        Value::Null => is_empty(key),
        _ if is_float(v) => {
            let n = J::from_cell(v);
            on_key(key, "range", obj(vec![("gte", n.clone()), ("lte", n)]))
        }
        _ => on_key(key, "match", obj(vec![("value", J::from_cell(v))])),
    }
}

/// `key` is one of `vs`: `match.any` (or `except` when `negated`) for text
/// and integers alone, a `should` of equalities otherwise.
fn one_of(key: &str, vs: &[Value], negated: bool) -> J {
    let all_text = vs.iter().all(Value::is_string);
    let all_ints = vs
        .iter()
        .all(|v| v.as_i64().is_some() || v.as_u64().is_some());
    if all_text || all_ints {
        let vals = J::Arr(vs.iter().map(J::from_cell).collect());
        let m = if negated { "except" } else { "any" };
        return on_key(key, "match", obj(vec![(m, vals)]));
    }
    let any = any_of(vs.iter().map(|v| equals(key, v)).collect());
    if negated {
        not(any)
    } else {
        any
    }
}

fn range(key: &str, op: &str, v: &Value, column: &str) -> Result<J> {
    let ok = match v {
        Value::Number(_) => true,
        Value::String(s) => is_date(s),
        _ => false,
    };
    if !ok {
        return Err(Error::Unsupported(format!(
            "Qdrant compara con mayor y menor solo números y fechas: el filtro de «{column}» se aplica en la grilla"
        )));
    }
    Ok(on_key(key, "range", obj(vec![(op, J::from_cell(v))])))
}

fn values(f: &ColumnFilter) -> Result<&[Value]> {
    if f.values.is_empty() {
        return Err(Error::Query(format!(
            "el filtro de «{}» necesita al menos un valor",
            f.column
        )));
    }
    Ok(&f.values)
}

fn first(f: &ColumnFilter) -> Result<&Value> {
    f.values
        .first()
        .ok_or_else(|| Error::Query(format!("el filtro de «{}» necesita un valor", f.column)))
}

fn has_id(ids: Vec<J>) -> J {
    obj(vec![("has_id", J::Arr(ids))])
}

/// A filter on the `id` column. `None`: no condition (every point has one).
fn id_condition(f: &ColumnFilter) -> Result<Option<J>> {
    let ids = |vs: &[Value]| -> Result<Vec<J>> { vs.iter().map(crate::edit::point_id).collect() };
    Ok(Some(match f.op {
        FilterOp::Eq => has_id(ids(std::slice::from_ref(first(f)?))?),
        FilterOp::Ne => not(has_id(ids(std::slice::from_ref(first(f)?))?)),
        FilterOp::In => has_id(ids(values(f)?)?),
        FilterOp::NotIn => not(has_id(ids(values(f)?)?)),
        // Every point has an id.
        FilterOp::IsNull | FilterOp::IsEmpty => has_id(Vec::new()),
        FilterOp::NotNull | FilterOp::NotEmpty => return Ok(None),
        _ => {
            return Err(Error::Unsupported(
                "Qdrant filtra el id solo por igualdad o por una lista de ids: el filtro se aplica en la grilla".into(),
            ))
        }
    }))
}

/// One column's filter as a Qdrant condition.
fn condition(f: &ColumnFilter) -> Result<Option<J>> {
    if f.column == "id" {
        return id_condition(f);
    }
    let key = key_of(&f.column)?;
    let k = key.as_str();
    let words = || {
        Error::Unsupported(
            "Qdrant compara palabras o valores enteros, no busca un texto dentro de otro: el filtro se aplica en la grilla".into(),
        )
    };
    Ok(Some(match f.op {
        FilterOp::Eq => equals(k, first(f)?),
        FilterOp::Ne => not(equals(k, first(f)?)),
        FilterOp::Gt => range(k, "gt", first(f)?, &f.column)?,
        FilterOp::Ge => range(k, "gte", first(f)?, &f.column)?,
        FilterOp::Lt => range(k, "lt", first(f)?, &f.column)?,
        FilterOp::Le => range(k, "lte", first(f)?, &f.column)?,
        FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith => {
            return Err(words())
        }
        FilterOp::IsNull => is_empty(k),
        FilterOp::NotNull => not(is_empty(k)),
        FilterOp::IsEmpty => equals(k, &Value::String(String::new())),
        FilterOp::NotEmpty => obj(vec![(
            "must_not",
            J::Arr(vec![is_empty(k), equals(k, &Value::String(String::new()))]),
        )]),
        FilterOp::In => one_of(k, values(f)?, false),
        FilterOp::NotIn => one_of(k, values(f)?, true),
        FilterOp::IsTrue => equals(k, &Value::Bool(true)),
        FilterOp::IsFalse => equals(k, &Value::Bool(false)),
        FilterOp::TrueOrNull => any_of(vec![equals(k, &Value::Bool(true)), is_empty(k)]),
        FilterOp::FalseOrNull => any_of(vec![equals(k, &Value::Bool(false)), is_empty(k)]),
        FilterOp::Sql | FilterOp::SqlRight => {
            return Err(Error::Unsupported(
                "Qdrant no toma condiciones SQL: se filtran en la grilla".into(),
            ))
        }
    }))
}

/// The browse request with the grid's filters as its `filter` (joined with
/// a filter it already had).
pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let (head, mut body) = split(browse, "el filtro")?;
    let mut must = Vec::new();
    if let Some(i) = body.iter().position(|(k, _)| k == "filter") {
        let (_, old) = body.remove(i);
        if !matches!(old, J::Null) {
            must.push(old);
        }
    }
    for f in filters {
        must.extend(condition(f)?);
    }
    if !must.is_empty() {
        body.push(("filter".into(), obj(vec![("must", J::Arr(must))])));
    }
    Ok(join(&head, body))
}

/// The browse request sorted by the grid's column: `order_by` on a payload
/// key, or as it is for `id` ascending.
pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    let Some(k) = sort.first() else {
        return Ok(query.to_string());
    };
    if sort.len() > 1 {
        return Err(Error::Unsupported(
            "Qdrant ordena por un solo campo a la vez: se ordenan las filas cargadas".into(),
        ));
    }
    if k.column == "id" {
        return if k.descending {
            Err(Error::Unsupported(
                "Qdrant devuelve los puntos por id solo de menor a mayor: se ordenan las filas cargadas".into(),
            ))
        } else {
            // The scroll's own order.
            Ok(query.to_string())
        };
    }
    let (head, mut body) = split(query, "el orden")?;
    if body
        .iter()
        .any(|(k, v)| k == "offset" && !matches!(v, J::Null))
    {
        return Err(Error::Unsupported(
            "Qdrant no ordena una lectura que empieza en un punto (offset): se ordenan las filas cargadas".into(),
        ));
    }
    body.retain(|(k, _)| k != "order_by");
    let order = obj(vec![
        ("key", J::Str(key_of(&k.column)?)),
        (
            "direction",
            J::Str(if k.descending { "desc" } else { "asc" }.into()),
        ),
    ]);
    body.push(("order_by".into(), order));
    Ok(join(&head, body))
}

/// The server's refusal of an `order_by` without a range index, said in
/// Spanish (the grid shows it as the reason it sorts the loaded rows).
pub fn explain(e: Error) -> Error {
    const NO_INDEX: &str = "No range index for `order_by` key: `";
    let text = e.to_string();
    let Some(i) = text.find(NO_INDEX) else {
        return e;
    };
    let rest = &text[i + NO_INDEX.len()..];
    let key = rest.split('`').next().unwrap_or_default();
    Error::Query(format!(
        "Qdrant ordena en el servidor solo por campos del payload con un índice de rango (integer, float o datetime), y «{key}» no tiene uno: se ordenan las filas cargadas."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BROWSE: &str = "POST /collections/demo/points/scroll\n{\n  \"limit\": 100,\n  \"with_payload\": true,\n  \"with_vector\": true\n}";

    fn f(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    /// The `must` list of a filtered browse, compact.
    fn must(filters: &[ColumnFilter]) -> Vec<String> {
        let q = filtered_browse(BROWSE, filters).unwrap();
        let (head, body) = q.split_once('\n').unwrap();
        assert_eq!(head, "POST /collections/demo/points/scroll");
        let body = J::parse(body).unwrap();
        assert_eq!(body.get("limit").and_then(J::as_u64), Some(100));
        body.at(&["filter", "must"])
            .and_then(J::as_arr)
            .unwrap()
            .iter()
            .map(J::compact)
            .collect()
    }

    #[test]
    fn filters_become_qdrant_conditions() {
        let got = must(&[
            f("title", FilterOp::Eq, vec![json!("uno")]),
            f("n", FilterOp::Eq, vec![json!(3)]),
            f("price", FilterOp::Eq, vec![json!(3.5)]),
            f("title", FilterOp::Ne, vec![json!("dos")]),
            f("price", FilterOp::Ge, vec![json!(2)]),
            f("when", FilterOp::Lt, vec![json!("2024-01-31T10:00:00Z")]),
            f("tags", FilterOp::In, vec![json!("a"), json!("b")]),
            f("n", FilterOp::NotIn, vec![json!(1), json!(2)]),
            f("price", FilterOp::In, vec![json!(1.5), json!(2)]),
            f("gone", FilterOp::IsNull, vec![]),
            f("there", FilterOp::NotNull, vec![]),
            f("t", FilterOp::IsEmpty, vec![]),
            f("t", FilterOp::NotEmpty, vec![]),
            f("ok", FilterOp::IsTrue, vec![]),
            f("ok", FilterOp::FalseOrNull, vec![]),
            f("payload.id", FilterOp::Eq, vec![json!("sku-1")]),
            f("a.b", FilterOp::Eq, vec![json!(1)]),
        ]);
        assert_eq!(
            got,
            [
                r#"{"key":"title","match":{"value":"uno"}}"#,
                r#"{"key":"n","match":{"value":3}}"#,
                r#"{"key":"price","range":{"gte":3.5,"lte":3.5}}"#,
                r#"{"must_not":[{"key":"title","match":{"value":"dos"}}]}"#,
                r#"{"key":"price","range":{"gte":2}}"#,
                r#"{"key":"when","range":{"lt":"2024-01-31T10:00:00Z"}}"#,
                r#"{"key":"tags","match":{"any":["a","b"]}}"#,
                r#"{"key":"n","match":{"except":[1,2]}}"#,
                r#"{"should":[{"key":"price","range":{"gte":1.5,"lte":1.5}},{"key":"price","match":{"value":2}}]}"#,
                r#"{"is_empty":{"key":"gone"}}"#,
                r#"{"must_not":[{"is_empty":{"key":"there"}}]}"#,
                r#"{"key":"t","match":{"value":""}}"#,
                r#"{"must_not":[{"is_empty":{"key":"t"}},{"key":"t","match":{"value":""}}]}"#,
                r#"{"key":"ok","match":{"value":true}}"#,
                r#"{"should":[{"key":"ok","match":{"value":false}},{"is_empty":{"key":"ok"}}]}"#,
                r#"{"key":"id","match":{"value":"sku-1"}}"#,
                r#"{"key":"\"a.b\"","match":{"value":1}}"#,
            ]
        );
    }

    #[test]
    fn the_id_column_filters_by_has_id() {
        let got = must(&[
            f("id", FilterOp::Eq, vec![json!(7)]),
            f(
                "id",
                FilterOp::In,
                vec![json!("8"), json!("5c56c793-69f3-4fbf-87e6-c4bf54c28c26")],
            ),
            f("id", FilterOp::NotIn, vec![json!(9)]),
            f("id", FilterOp::NotNull, vec![]),
        ]);
        assert_eq!(
            got,
            [
                r#"{"has_id":[7]}"#,
                r#"{"has_id":[8,"5c56c793-69f3-4fbf-87e6-c4bf54c28c26"]}"#,
                r#"{"must_not":[{"has_id":[9]}]}"#,
            ]
        );
        assert!(matches!(
            filtered_browse(BROWSE, &[f("id", FilterOp::Gt, vec![json!(1)])]),
            Err(Error::Unsupported(_))
        ));
        // Not an id at all: an error, not a filter that matches nothing.
        assert!(matches!(
            filtered_browse(BROWSE, &[f("id", FilterOp::Eq, vec![json!("x")])]),
            Err(Error::Query(_))
        ));
    }

    #[test]
    fn what_qdrant_cant_filter_is_refused_with_the_reason() {
        for op in [
            FilterOp::Contains,
            FilterOp::NotContains,
            FilterOp::StartsWith,
            FilterOp::EndsWith,
        ] {
            let e = filtered_browse(BROWSE, &[f("title", op, vec![json!("x")])]).unwrap_err();
            assert!(
                matches!(&e, Error::Unsupported(m) if m.contains("palabras")),
                "{op:?}: {e:?}"
            );
        }
        let sql = ColumnFilter {
            column: "a".into(),
            op: FilterOp::Sql,
            values: vec![],
            sql: Some("a > 1".into()),
        };
        assert!(matches!(
            filtered_browse(BROWSE, &[sql]),
            Err(Error::Unsupported(_))
        ));
        // A text that isn't a date can't be compared with > or <.
        assert!(matches!(
            filtered_browse(BROWSE, &[f("title", FilterOp::Gt, vec![json!("abc")])]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            filtered_browse(BROWSE, &[f("a\"b", FilterOp::Eq, vec![json!(1)])]),
            Err(Error::Unsupported(_))
        ));
        // A missing value is the user's to fill in.
        assert!(matches!(
            filtered_browse(BROWSE, &[f("a", FilterOp::Eq, vec![])]),
            Err(Error::Query(_))
        ));
        assert!(matches!(
            filtered_browse(BROWSE, &[f("a", FilterOp::In, vec![])]),
            Err(Error::Query(_))
        ));
        // A request that isn't a browse.
        assert!(filtered_browse("GET /collections", &[f("a", FilterOp::IsTrue, vec![])]).is_err());
    }

    #[test]
    fn a_filter_already_there_is_kept() {
        let q = "POST /collections/demo/points/scroll\n{\"limit\":5,\"filter\":{\"must\":[{\"key\":\"a\",\"match\":{\"value\":1}}]}}";
        let out = filtered_browse(q, &[f("b", FilterOp::IsTrue, vec![])]).unwrap();
        let body = J::parse(out.split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            body.get("filter").unwrap().compact(),
            r#"{"must":[{"must":[{"key":"a","match":{"value":1}}]},{"key":"b","match":{"value":true}}]}"#
        );
        assert_eq!(filtered_browse(BROWSE, &[]).unwrap(), BROWSE);
        // Only "id is not null": nothing to add.
        let out = filtered_browse(BROWSE, &[f("id", FilterOp::NotNull, vec![])]).unwrap();
        assert!(!out.contains("filter"), "{out}");
    }

    fn key(column: &str, descending: bool) -> SortKey {
        SortKey {
            column: column.into(),
            descending,
        }
    }

    #[test]
    fn sort_is_order_by_on_one_payload_key() {
        let out = sorted_browse(BROWSE, &[key("price", true)]).unwrap();
        let (head, body) = out.split_once('\n').unwrap();
        assert_eq!(head, "POST /collections/demo/points/scroll");
        let body = J::parse(body).unwrap();
        assert_eq!(
            body.get("order_by").unwrap().compact(),
            r#"{"key":"price","direction":"desc"}"#
        );
        assert_eq!(body.get("limit").and_then(J::as_u64), Some(100));
        // After the filters, and a renamed key.
        let filtered = filtered_browse(BROWSE, &[f("a", FilterOp::IsTrue, vec![])]).unwrap();
        let out = sorted_browse(&filtered, &[key("payload.score", false)]).unwrap();
        let body = J::parse(out.split_once('\n').unwrap().1).unwrap();
        assert!(body.get("filter").is_some());
        assert_eq!(
            body.at(&["order_by", "key"]).and_then(J::as_str),
            Some("score")
        );
        // By id ascending: the scroll's own order; descending can't be.
        assert_eq!(sorted_browse(BROWSE, &[key("id", false)]).unwrap(), BROWSE);
        assert!(matches!(
            sorted_browse(BROWSE, &[key("id", true)]),
            Err(Error::Unsupported(_))
        ));
        // One key at a time; never with an offset.
        assert!(matches!(
            sorted_browse(BROWSE, &[key("a", false), key("b", false)]),
            Err(Error::Unsupported(_))
        ));
        let paged = "POST /collections/demo/points/scroll\n{\"limit\":5,\"offset\":10}";
        assert!(matches!(
            sorted_browse(paged, &[key("a", false)]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(sorted_browse(BROWSE, &[]).unwrap(), BROWSE);
    }

    #[test]
    fn a_key_without_a_range_index_is_explained() {
        let e = explain(Error::Query(
            "Wrong input: No range index for `order_by` key: `title`. Please create one to use `order_by`. (HTTP 400)".into(),
        ));
        let m = e.to_string();
        assert!(
            m.contains("«title»") && m.contains("índice de rango"),
            "{m}"
        );
        let other = explain(Error::Query("boom".into()));
        assert_eq!(other.to_string(), "boom");
    }
}
