//! The data grid's column filters and sort on the browse request
//! (`entities/query`).
//!
//! - **Filters** become Milvus's boolean expression (`filter`), joined with
//!   `and` (and with the filter the request already had): `==`, `!=`, `<`…
//!   for values, `like` with `%` for "contains", "starts with" and "ends
//!   with" (the value's `%`, `_` and `\` escaped), `is null` / `is not
//!   null`, `in [...]` / `not in [...]`, and an SQL condition as Milvus's
//!   own expression (its syntax is close to SQL's). A dynamic key is
//!   `$meta["key"]`. What Milvus can't compare (a vector, a whole JSON
//!   value) the server refuses with its reason, and the grid filters the
//!   rows it loaded.
//! - **Sort** is `orderByFields` (`"field:asc"`, `"field:desc"`), which
//!   Milvus has since 3.0 on scalar fields; the session refuses it on older
//!   servers, and the server refuses a field it can't sort (a vector, a
//!   JSON field), so the grid sorts the rows it loaded.

use dbine_driver::{ColumnFilter, Error, FilterOp, Result, SortKey};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// The browse request's head line and its body as an object.
fn split(browse: &str, refusal: &str) -> Result<(String, Obj)> {
    let (head, body) = browse.split_once('\n').unwrap_or((browse, "{}"));
    let body = if body.trim().is_empty() { "{}" } else { body };
    let is_query = crate::readonly::endpoint(
        head.trim()
            .strip_prefix("POST ")
            .or_else(|| head.trim().strip_prefix("post "))
            .unwrap_or_default()
            .trim(),
    )
    .is_some_and(|e| e == "entities/query" || e.ends_with("search"));
    match J::parse(body) {
        Ok(J::Obj(o)) if is_query => Ok((head.to_string(), o)),
        _ => Err(Error::Unsupported(refusal.into())),
    }
}

fn join(head: &str, body: Obj) -> String {
    format!("{head}\n{}", J::Obj(body).pretty())
}

/// A column as an expression's identifier: a field's name, or the dynamic
/// key a browse renamed (`$meta.<key>`, or any name that isn't an
/// identifier) as `$meta["key"]`.
pub fn identifier(column: &str) -> String {
    let plain = |s: &str| {
        let mut c = s.chars();
        c.next()
            .is_some_and(|x| x.is_ascii_alphabetic() || x == '_')
            && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
    };
    match column.strip_prefix("$meta.") {
        Some(key) => format!("$meta[{}]", J::Str(key.into()).compact()),
        None if plain(column) => column.to_string(),
        None => format!("$meta[{}]", J::Str(column.into()).compact()),
    }
}

/// A value as an expression literal: numbers and booleans as they are,
/// text in double quotes.
fn literal(v: &Value) -> String {
    match v {
        Value::String(s) => J::Str(s.clone()).compact(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// `%`, `_` and `\` inside a `like` pattern, escaped with `\`.
fn like_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn first(f: &ColumnFilter) -> Result<&Value> {
    f.values
        .first()
        .ok_or_else(|| Error::Query(format!("el filtro de «{}» necesita un valor", f.column)))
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

/// One column's filter as a Milvus condition.
pub fn condition(f: &ColumnFilter) -> Result<String> {
    if f.column == "distance" {
        return Err(Error::Unsupported(
            "la distancia de una búsqueda no se filtra en el servidor: se filtran las filas cargadas".into(),
        ));
    }
    let c = identifier(&f.column);
    let cmp = |op: &str| -> Result<String> {
        let v = first(f)?;
        Ok(if v.is_null() {
            if op == "!=" {
                format!("{c} is not null")
            } else {
                format!("{c} is null")
            }
        } else {
            format!("{c} {op} {}", literal(v))
        })
    };
    let like = |pattern: String| format!("{c} like {}", J::Str(pattern).compact());
    let list = |vs: &[Value]| vs.iter().map(literal).collect::<Vec<_>>().join(", ");
    let sql = || {
        f.sql
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Query(format!("el filtro de «{}» está vacío", f.column)))
    };
    Ok(match f.op {
        FilterOp::Eq => cmp("==")?,
        FilterOp::Ne => cmp("!=")?,
        FilterOp::Gt => cmp(">")?,
        FilterOp::Ge => cmp(">=")?,
        FilterOp::Lt => cmp("<")?,
        FilterOp::Le => cmp("<=")?,
        FilterOp::Contains => like(format!("%{}%", like_escape(&text_of(first(f)?)))),
        FilterOp::NotContains => format!(
            "not ({})",
            like(format!("%{}%", like_escape(&text_of(first(f)?))))
        ),
        FilterOp::StartsWith => like(format!("{}%", like_escape(&text_of(first(f)?)))),
        FilterOp::EndsWith => like(format!("%{}", like_escape(&text_of(first(f)?)))),
        FilterOp::IsNull => format!("{c} is null"),
        FilterOp::NotNull => format!("{c} is not null"),
        FilterOp::IsEmpty => format!("{c} == \"\""),
        FilterOp::NotEmpty => format!("({c} is not null and {c} != \"\")"),
        FilterOp::In => format!("{c} in [{}]", list(values(f)?)),
        FilterOp::NotIn => format!("{c} not in [{}]", list(values(f)?)),
        FilterOp::IsTrue => format!("{c} == true"),
        FilterOp::IsFalse => format!("{c} == false"),
        FilterOp::TrueOrNull => format!("({c} == true or {c} is null)"),
        FilterOp::FalseOrNull => format!("({c} == false or {c} is null)"),
        FilterOp::Sql => format!("({})", sql()?),
        FilterOp::SqlRight => format!("{c} {}", sql()?),
    })
}

/// The browse request with the grid's filters in its `filter` (joined
/// with the one it already had).
pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let (head, mut body) = split(
        browse,
        "no se pudo agregar el filtro a la consulta de este objeto",
    )?;
    let mut parts = Vec::new();
    if let Some(i) = body.iter().position(|(k, _)| k == "filter") {
        let (_, old) = body.remove(i);
        let old = old.text();
        if !old.trim().is_empty() {
            parts.push(format!("({})", old.trim()));
        }
    }
    for f in filters {
        parts.push(condition(f)?);
    }
    body.insert(
        1.min(body.len()),
        ("filter".into(), J::Str(parts.join(" and "))),
    );
    Ok(join(&head, body))
}

/// The browse request sorted by the grid's columns (`orderByFields`).
pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(query.to_string());
    }
    let mut keys = Vec::new();
    for k in sort {
        if k.column == "distance" {
            return Err(Error::Unsupported(
                "una búsqueda ya viene ordenada por distancia: se ordenan las filas cargadas"
                    .into(),
            ));
        }
        if k.column.starts_with("$meta.") {
            return Err(Error::Unsupported(
                "Milvus no ordena por una clave del campo dinámico: se ordenan las filas cargadas"
                    .into(),
            ));
        }
        let dir = if k.descending { "desc" } else { "asc" };
        keys.push(J::Str(format!("{}:{dir}", k.column)));
    }
    let (head, mut body) = split(
        query,
        "no se pudo agregar el orden a la consulta de este objeto",
    )?;
    body.retain(|(k, _)| k != "orderByFields");
    body.push(("orderByFields".into(), J::Arr(keys)));
    Ok(join(&head, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn browse() -> String {
        crate::browse_text("docs", 100)
    }

    fn f(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    fn filter_of(text: &str) -> String {
        let (head, body) = text.split_once('\n').unwrap();
        assert_eq!(head, "POST /v2/vectordb/entities/query");
        let body = J::parse(body).unwrap();
        assert_eq!(body.get("limit").and_then(J::as_u64), Some(100));
        body.get("filter").map(J::text).unwrap()
    }

    #[test]
    fn filters_as_one_expression() {
        let q = filtered_browse(
            &browse(),
            &[
                f("title", FilterOp::Eq, vec![json!("a \"b\"")]),
                f("price", FilterOp::Ge, vec![json!(3.5)]),
                f("id", FilterOp::In, vec![json!(1), json!(2)]),
                f("$meta.extra", FilterOp::NotNull, vec![]),
                f("ok", FilterOp::TrueOrNull, vec![]),
            ],
        )
        .unwrap();
        assert_eq!(
            filter_of(&q),
            r#"title == "a \"b\"" and price >= 3.5 and id in [1, 2] and $meta["extra"] is not null and (ok == true or ok is null)"#
        );
        let one = |filter: ColumnFilter| filter_of(&filtered_browse(&browse(), &[filter]).unwrap());
        assert_eq!(
            one(f("title", FilterOp::Contains, vec![json!("50%_x")])),
            r#"title like "%50\\%\\_x%""#
        );
        assert_eq!(
            one(f("title", FilterOp::StartsWith, vec![json!("ab")])),
            r#"title like "ab%""#
        );
        assert_eq!(
            one(f("title", FilterOp::EndsWith, vec![json!("ab")])),
            r#"title like "%ab""#
        );
        assert_eq!(
            one(f("title", FilterOp::NotContains, vec![json!("ab")])),
            r#"not (title like "%ab%")"#
        );
        assert_eq!(
            one(f("price", FilterOp::Eq, vec![Value::Null])),
            "price is null"
        );
        assert_eq!(
            one(f("price", FilterOp::Ne, vec![Value::Null])),
            "price is not null"
        );
        assert_eq!(
            one(f("tag", FilterOp::NotIn, vec![json!("a")])),
            r#"tag not in ["a"]"#
        );
        assert_eq!(
            one(f("title", FilterOp::NotEmpty, vec![])),
            r#"(title is not null and title != "")"#
        );
        assert_eq!(
            one(f("odd name", FilterOp::IsTrue, vec![])),
            r#"$meta["odd name"] == true"#
        );
        let mut sql = f("price", FilterOp::SqlRight, vec![]);
        sql.sql = Some("between 1 and 5".into());
        assert_eq!(one(sql), "price between 1 and 5");
        let mut sql = f("price", FilterOp::Sql, vec![]);
        sql.sql = Some("json_contains(tags, \"x\")".into());
        assert_eq!(one(sql), r#"(json_contains(tags, "x"))"#);
        assert!(
            filtered_browse(&browse(), &[f("distance", FilterOp::Lt, vec![json!(1)])]).is_err()
        );
        assert!(filtered_browse(&browse(), &[f("x", FilterOp::In, vec![])]).is_err());
    }

    #[test]
    fn a_filter_it_had_stays() {
        let mine = "POST /v2/vectordb/entities/query\n{\"collectionName\":\"docs\",\"filter\":\"id > 5\",\"limit\":100}";
        let q = filtered_browse(mine, &[f("ok", FilterOp::IsFalse, vec![])]).unwrap();
        assert_eq!(filter_of(&q), "(id > 5) and ok == false");
        assert!(filtered_browse(
            "POST /v2/vectordb/collections/list\n{}",
            &[f("x", FilterOp::IsNull, vec![])]
        )
        .is_err());
        assert_eq!(filtered_browse(mine, &[]).unwrap(), mine);
    }

    #[test]
    fn sort_by_fields() {
        let s = |k: &str, d: bool| SortKey {
            column: k.into(),
            descending: d,
        };
        let q = sorted_browse(&browse(), &[s("title", true), s("id", false)]).unwrap();
        let body = J::parse(q.split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            body.get("orderByFields").unwrap().compact(),
            r#"["title:desc","id:asc"]"#
        );
        // Sorted again: the order is replaced.
        let again = sorted_browse(&q, &[s("id", true)]).unwrap();
        assert!(again.contains("\"id:desc\"") && !again.contains("title:desc"));
        assert!(sorted_browse(&browse(), &[s("$meta.extra", false)]).is_err());
        assert!(sorted_browse(&browse(), &[s("distance", false)]).is_err());
        assert_eq!(sorted_browse(&browse(), &[]).unwrap(), browse());
    }
}
