//! The data grid's column filters and sort on the browse request
//! (`POST /collections/<c>/get`).
//!
//! - **Filters** become Chroma's own, all of them joined with `$and`:
//!   - `id`: the request's `ids` (equality or a list; with a list already
//!     there, the ids in both). Chroma can't leave ids out.
//!   - `document`: `where_document`: `$contains` and `$not_contains`, and
//!     `$regex` / `$not_regex` (the text escaped) for equality, starts with
//!     and ends with, empty and null.
//!   - a metadata key: `where`: `$eq`, `$ne`, `$gt`, `$gte`, `$lt`, `$lte`
//!     (numbers only), `$in` and `$nin` (one type per list, else `$or` /
//!     `$and` of equalities). Chroma has no test for a missing key, so "is
//!     null" and "is not null" are refused, but true-or-null is `$ne:
//!     false` (a record without the key passes `$ne`). It finds text inside
//!     the document only, so "contains" on a key is refused.
//!   - `uri`, the embedding and sparse vectors: refused.
//!
//!   A refused filter has its reason, and the grid filters the rows it
//!   loaded.
//! - **Sort:** Chroma's `get` has no order: every sort is refused with the
//!   reason, and the grid sorts the rows it loaded.

use dbine_driver::{ColumnFilter, Error, FilterOp, Result, SortKey};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// The browse request with the grid's filters as its `ids`, `where` and
/// `where_document` (joined with what it already had).
pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let (head, mut body) = split(browse)?;
    let (mut wheres, mut docs) = (Vec::new(), Vec::new());
    let mut ids: Option<Vec<J>> =
        take(&mut body, "ids").and_then(|i| i.as_arr().map(<[J]>::to_vec));
    if let Some(w) = take(&mut body, "where").filter(|w| !is_empty(w)) {
        wheres.push(w);
    }
    if let Some(w) = take(&mut body, "where_document").filter(|w| !is_empty(w)) {
        docs.push(w);
    }
    for f in filters {
        match f.column.as_str() {
            "id" => {
                if let Some(list) = id_condition(f)? {
                    ids = Some(match ids {
                        Some(old) => old.into_iter().filter(|i| list.contains(i)).collect(),
                        None => list,
                    });
                }
            }
            "document" => docs.push(document_condition(f)?),
            "uri" => {
                return Err(Error::Unsupported(
                    "Chroma no filtra por uri: el filtro se aplica en la grilla".into(),
                ))
            }
            "embedding" => {
                return Err(Error::Unsupported(
                    "Chroma no filtra por el embedding (los vecinos se buscan con /query): el filtro se aplica en la grilla".into(),
                ))
            }
            "distance" | "score" => {
                return Err(Error::Unsupported(format!(
                    "«{}» la calcula la consulta: el filtro se aplica en la grilla",
                    f.column
                )))
            }
            _ => wheres.push(metadata_condition(f)?),
        }
    }
    if let Some(ids) = ids {
        body.push(("ids".into(), J::Arr(ids)));
    }
    if let Some(w) = all_of(wheres) {
        body.push(("where".into(), w));
    }
    if let Some(w) = all_of(docs) {
        body.push(("where_document".into(), w));
    }
    Ok(format!("{head}\n{}", J::Obj(body).pretty()))
}

/// Chroma's `get` has no order (see the module's docs).
pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(query.to_string());
    }
    Err(Error::Unsupported(
        "Chroma no ordena los registros en el servidor: se ordenan las filas cargadas".into(),
    ))
}

/// `s` as a regular expression that matches it literally (the escapes of
/// Rust's `regex::escape`, which Chroma's server uses).
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The browse request's head line and its body as an object.
fn split(browse: &str) -> Result<(String, Obj)> {
    let (head, body) = browse.split_once('\n').unwrap_or((browse, "{}"));
    let body = if body.trim().is_empty() { "{}" } else { body };
    match J::parse(body) {
        Ok(J::Obj(o)) if head.trim_start().to_ascii_uppercase().starts_with("POST ") => {
            Ok((head.to_string(), o))
        }
        _ => Err(Error::Unsupported(
            "no se pudo agregar el filtro a la consulta de este objeto".into(),
        )),
    }
}

/// Removes key `k` from `body`, giving its value.
fn take(body: &mut Obj, k: &str) -> Option<J> {
    let i = body.iter().position(|(n, _)| n == k)?;
    Some(body.remove(i).1).filter(|v| !matches!(v, J::Null))
}

fn is_empty(v: &J) -> bool {
    matches!(v, J::Obj(o) if o.is_empty())
}

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// Conditions joined with `$and` (one alone as it is).
fn all_of(mut cs: Vec<J>) -> Option<J> {
    match cs.len() {
        0 => None,
        1 => cs.pop(),
        _ => Some(obj(vec![("$and", J::Arr(cs))])),
    }
}

fn any_of(mut cs: Vec<J>) -> J {
    if cs.len() == 1 {
        return cs.remove(0);
    }
    obj(vec![("$or", J::Arr(cs))])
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

/// The ids an `id` filter keeps; `None`: every record.
fn id_condition(f: &ColumnFilter) -> Result<Option<Vec<J>>> {
    let ids = |vs: &[Value]| -> Result<Vec<J>> { vs.iter().map(crate::edit::record_id).collect() };
    Ok(Some(match f.op {
        FilterOp::Eq => ids(std::slice::from_ref(first(f)?))?,
        FilterOp::In => ids(values(f)?)?,
        // Every record has an id.
        FilterOp::IsNull | FilterOp::IsEmpty => Vec::new(),
        FilterOp::NotNull | FilterOp::NotEmpty => return Ok(None),
        _ => {
            return Err(Error::Unsupported(
                "Chroma filtra el id solo por igualdad o por una lista de ids: el filtro se aplica en la grilla".into(),
            ))
        }
    }))
}

fn regex(op: &str, pattern: String) -> J {
    obj(vec![(op, J::Str(pattern))])
}

/// A filter on the document, as `where_document`.
fn document_condition(f: &ColumnFilter) -> Result<J> {
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let whole = |v: &Value| format!("^{}$", escape(&text(v)));
    // Chroma's `$regex` matches no record without a document; `$not_regex`
    // matches those too.
    let any = || regex("$regex", "(?s).".into());
    let empty = || regex("$regex", "^$".into());
    Ok(match f.op {
        FilterOp::Contains => obj(vec![("$contains", J::Str(text(first(f)?)))]),
        FilterOp::NotContains => obj(vec![("$not_contains", J::Str(text(first(f)?)))]),
        FilterOp::StartsWith => regex("$regex", format!("^{}", escape(&text(first(f)?)))),
        FilterOp::EndsWith => regex("$regex", format!("{}$", escape(&text(first(f)?)))),
        FilterOp::Eq => regex("$regex", whole(first(f)?)),
        FilterOp::Ne => regex("$not_regex", whole(first(f)?)),
        FilterOp::In => any_of(values(f)?.iter().map(|v| regex("$regex", whole(v))).collect()),
        FilterOp::NotIn => all_of(
            values(f)?
                .iter()
                .map(|v| regex("$not_regex", whole(v)))
                .collect(),
        )
        .unwrap_or_else(any),
        FilterOp::IsEmpty => empty(),
        FilterOp::NotEmpty => any(),
        FilterOp::IsNull => obj(vec![(
            "$and",
            J::Arr(vec![
                regex("$not_regex", "(?s).".into()),
                regex("$not_regex", "^$".into()),
            ]),
        )]),
        FilterOp::NotNull => obj(vec![("$or", J::Arr(vec![any(), empty()]))]),
        FilterOp::Sql | FilterOp::SqlRight => return Err(sql()),
        _ => {
            return Err(Error::Unsupported(
                "Chroma busca en el documento por texto, no lo compara con mayor y menor ni como booleano: el filtro se aplica en la grilla".into(),
            ))
        }
    })
}

fn sql() -> Error {
    Error::Unsupported("Chroma no toma condiciones SQL: se filtran en la grilla".into())
}

/// A filter value as a metadata scalar.
fn scalar(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Number(n) => J::Num(n.clone()),
        Value::String(s) => J::Str(s.clone()),
        other => J::Str(other.to_string()),
    }
}

/// A number for `$gt` and the rest: a number, or text that reads as one.
fn numeric(v: &Value, column: &str) -> Result<J> {
    let n = match v {
        Value::Number(n) => Some(n.clone()),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .ok()
            .map(serde_json::Number::from)
            .or_else(|| {
                s.trim()
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
            }),
        _ => None,
    };
    n.map(J::Num).ok_or_else(|| {
        Error::Unsupported(format!(
            "Chroma compara con mayor y menor solo números: el filtro de «{column}» se aplica en la grilla"
        ))
    })
}

/// The kind of a scalar, for `$in` lists of one type.
fn kind(v: &J) -> u8 {
    match v {
        J::Bool(_) => 0,
        J::Num(n) if n.is_f64() => 1,
        J::Num(_) => 2,
        _ => 3,
    }
}

/// A filter on a metadata key, as `where`.
pub(crate) fn metadata_condition(f: &ColumnFilter) -> Result<J> {
    let key = f
        .column
        .strip_prefix("metadata.")
        .filter(|k| crate::rows::RESERVED.contains(k))
        .unwrap_or(&f.column);
    let on = |op: &str, v: J| obj(vec![(key, obj(vec![(op, v)]))]);
    let list = |op: &str, single: &str, vs: &[Value]| -> J {
        let items: Vec<J> = vs.iter().map(scalar).collect();
        if items.iter().all(|i| kind(i) == kind(&items[0])) {
            on(op, J::Arr(items))
        } else {
            let each: Vec<J> = items.into_iter().map(|i| on(single, i)).collect();
            if op == "$in" {
                any_of(each)
            } else {
                all_of(each).unwrap_or_else(|| obj(vec![]))
            }
        }
    };
    Ok(match f.op {
        FilterOp::Eq => on("$eq", scalar(first(f)?)),
        FilterOp::Ne => on("$ne", scalar(first(f)?)),
        FilterOp::Gt => on("$gt", numeric(first(f)?, &f.column)?),
        FilterOp::Ge => on("$gte", numeric(first(f)?, &f.column)?),
        FilterOp::Lt => on("$lt", numeric(first(f)?, &f.column)?),
        FilterOp::Le => on("$lte", numeric(first(f)?, &f.column)?),
        FilterOp::In => list("$in", "$eq", values(f)?),
        FilterOp::NotIn => list("$nin", "$ne", values(f)?),
        FilterOp::IsTrue => on("$eq", J::Bool(true)),
        FilterOp::IsFalse => on("$eq", J::Bool(false)),
        // A record without the key passes `$ne`.
        FilterOp::TrueOrNull => on("$ne", J::Bool(false)),
        FilterOp::FalseOrNull => on("$ne", J::Bool(true)),
        FilterOp::IsEmpty => on("$eq", J::Str(String::new())),
        FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith => {
            return Err(Error::Unsupported(
                "Chroma busca un texto dentro del documento, no dentro de un valor de los metadatos: el filtro se aplica en la grilla".into(),
            ))
        }
        FilterOp::IsNull | FilterOp::NotNull | FilterOp::NotEmpty => {
            return Err(Error::Unsupported(
                "Chroma no busca registros a los que les falta una clave de los metadatos: el filtro se aplica en la grilla".into(),
            ))
        }
        FilterOp::Sql | FilterOp::SqlRight => return Err(sql()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BROWSE: &str = "POST /collections/docs/get\n{\n  \"limit\": 100,\n  \"include\": [\"documents\", \"metadatas\", \"embeddings\", \"uris\"]\n}";

    fn f(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    /// A filtered browse's body.
    fn body(filters: &[ColumnFilter]) -> J {
        let q = filtered_browse(BROWSE, filters).unwrap();
        let (head, body) = q.split_once('\n').unwrap();
        assert_eq!(head, "POST /collections/docs/get");
        let body = J::parse(body).unwrap();
        assert_eq!(body.get("limit").and_then(J::as_u64), Some(100));
        body
    }

    fn where_of(filters: &[ColumnFilter]) -> String {
        body(filters).get("where").unwrap().compact()
    }

    #[test]
    fn metadata_filters_become_where() {
        assert_eq!(
            where_of(&[f("title", FilterOp::Eq, vec![json!("uno")])]),
            r#"{"title":{"$eq":"uno"}}"#
        );
        assert_eq!(
            where_of(&[
                f("title", FilterOp::Ne, vec![json!("dos")]),
                f("n", FilterOp::Ge, vec![json!(2)]),
                f("price", FilterOp::Lt, vec![json!("3.5")]),
                f("tags", FilterOp::In, vec![json!("a"), json!("b")]),
                f("n", FilterOp::NotIn, vec![json!(1), json!(2)]),
                f("ok", FilterOp::IsTrue, vec![]),
                f("ok", FilterOp::FalseOrNull, vec![]),
                f("t", FilterOp::IsEmpty, vec![]),
                f("metadata.id", FilterOp::Eq, vec![json!("sku")]),
            ]),
            concat!(
                r#"{"$and":[{"title":{"$ne":"dos"}},{"n":{"$gte":2}},{"price":{"$lt":3.5}},"#,
                r#"{"tags":{"$in":["a","b"]}},{"n":{"$nin":[1,2]}},{"ok":{"$eq":true}},"#,
                r#"{"ok":{"$ne":true}},{"t":{"$eq":""}},{"id":{"$eq":"sku"}}]}"#
            )
        );
        // A list of several types: one equality each.
        assert_eq!(
            where_of(&[f("k", FilterOp::In, vec![json!(1), json!(2.5)])]),
            r#"{"$or":[{"k":{"$eq":1}},{"k":{"$eq":2.5}}]}"#
        );
        assert_eq!(
            where_of(&[f("k", FilterOp::NotIn, vec![json!(1), json!("x")])]),
            r#"{"$and":[{"k":{"$ne":1}},{"k":{"$ne":"x"}}]}"#
        );
    }

    #[test]
    fn document_filters_become_where_document() {
        let wd = |filters: &[ColumnFilter]| body(filters).get("where_document").unwrap().compact();
        assert_eq!(
            wd(&[f("document", FilterOp::Contains, vec![json!("hola")])]),
            r#"{"$contains":"hola"}"#
        );
        assert_eq!(
            wd(&[
                f("document", FilterOp::NotContains, vec![json!("x")]),
                f("document", FilterOp::StartsWith, vec![json!("ho(")]),
                f("document", FilterOp::EndsWith, vec![json!("do.")]),
                f("document", FilterOp::Eq, vec![json!("a b")]),
                f("document", FilterOp::Ne, vec![json!("c")]),
            ]),
            concat!(
                r#"{"$and":[{"$not_contains":"x"},{"$regex":"^ho\\("},{"$regex":"do\\.$"},"#,
                r#"{"$regex":"^a b$"},{"$not_regex":"^c$"}]}"#
            )
        );
        assert_eq!(
            wd(&[f("document", FilterOp::In, vec![json!("a"), json!("b")])]),
            r#"{"$or":[{"$regex":"^a$"},{"$regex":"^b$"}]}"#
        );
        assert_eq!(
            wd(&[f("document", FilterOp::IsEmpty, vec![])]),
            r#"{"$regex":"^$"}"#
        );
        assert_eq!(
            wd(&[f("document", FilterOp::NotEmpty, vec![])]),
            r#"{"$regex":"(?s)."}"#
        );
        assert_eq!(
            wd(&[f("document", FilterOp::IsNull, vec![])]),
            r#"{"$and":[{"$not_regex":"(?s)."},{"$not_regex":"^$"}]}"#
        );
        assert_eq!(
            wd(&[f("document", FilterOp::NotNull, vec![])]),
            r#"{"$or":[{"$regex":"(?s)."},{"$regex":"^$"}]}"#
        );
        // Both kinds together.
        let b = body(&[
            f("document", FilterOp::Contains, vec![json!("x")]),
            f("n", FilterOp::Eq, vec![json!(1)]),
        ]);
        assert!(b.get("where").is_some() && b.get("where_document").is_some());
    }

    #[test]
    fn the_id_column_filters_by_ids() {
        let ids = |filters: &[ColumnFilter]| body(filters).get("ids").unwrap().compact();
        assert_eq!(ids(&[f("id", FilterOp::Eq, vec![json!("a")])]), r#"["a"]"#);
        assert_eq!(
            ids(&[f("id", FilterOp::In, vec![json!("a"), json!(7)])]),
            r#"["a","7"]"#
        );
        assert_eq!(ids(&[f("id", FilterOp::IsNull, vec![])]), "[]");
        // Two lists: the ids in both.
        assert_eq!(
            ids(&[
                f("id", FilterOp::In, vec![json!("a"), json!("b")]),
                f("id", FilterOp::Eq, vec![json!("b")]),
            ]),
            r#"["b"]"#
        );
        // Every record has an id.
        let out = filtered_browse(BROWSE, &[f("id", FilterOp::NotNull, vec![])]).unwrap();
        assert!(!out.contains("ids"), "{out}");
        for op in [
            FilterOp::Ne,
            FilterOp::NotIn,
            FilterOp::Gt,
            FilterOp::Contains,
        ] {
            assert!(
                matches!(
                    filtered_browse(BROWSE, &[f("id", op, vec![json!("a")])]),
                    Err(Error::Unsupported(_))
                ),
                "{op:?}"
            );
        }
    }

    #[test]
    fn what_chroma_cant_filter_is_refused_with_the_reason() {
        let refused = |filter: ColumnFilter| {
            let e = filtered_browse(BROWSE, &[filter]).unwrap_err();
            assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
            e.to_string()
        };
        assert!(refused(f("title", FilterOp::Contains, vec![json!("x")])).contains("documento"));
        assert!(refused(f("title", FilterOp::StartsWith, vec![json!("x")])).contains("documento"));
        assert!(refused(f("title", FilterOp::IsNull, vec![])).contains("falta"));
        refused(f("title", FilterOp::NotNull, vec![]));
        refused(f("title", FilterOp::NotEmpty, vec![]));
        assert!(refused(f("title", FilterOp::Gt, vec![json!("abc")])).contains("números"));
        refused(f("uri", FilterOp::Eq, vec![json!("s3://x")]));
        refused(f("embedding", FilterOp::Eq, vec![json!("[1]")]));
        refused(f("distance", FilterOp::Lt, vec![json!(1)]));
        refused(f("document", FilterOp::Gt, vec![json!("a")]));
        refused(ColumnFilter {
            column: "a".into(),
            op: FilterOp::Sql,
            values: vec![],
            sql: Some("a > 1".into()),
        });
        // A missing value is the user's to fill in.
        assert!(matches!(
            filtered_browse(BROWSE, &[f("a", FilterOp::Eq, vec![])]),
            Err(Error::Query(_))
        ));
        // A request that isn't a browse.
        assert!(filtered_browse("GET /collections", &[f("a", FilterOp::IsTrue, vec![])]).is_err());
    }

    #[test]
    fn filters_already_there_are_kept() {
        let q = "POST /collections/docs/get\n{\"limit\":5,\"where\":{\"a\":1},\"where_document\":{\"$contains\":\"x\"},\"ids\":[\"a\",\"b\"]}";
        let out = filtered_browse(
            q,
            &[
                f("b", FilterOp::IsTrue, vec![]),
                f("document", FilterOp::Contains, vec![json!("y")]),
                f("id", FilterOp::Eq, vec![json!("a")]),
            ],
        )
        .unwrap();
        let b = J::parse(out.split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            b.get("where").unwrap().compact(),
            r#"{"$and":[{"a":1},{"b":{"$eq":true}}]}"#
        );
        assert_eq!(
            b.get("where_document").unwrap().compact(),
            r#"{"$and":[{"$contains":"x"},{"$contains":"y"}]}"#
        );
        assert_eq!(b.get("ids").unwrap().compact(), r#"["a"]"#);
        assert_eq!(filtered_browse(BROWSE, &[]).unwrap(), BROWSE);
    }

    #[test]
    fn sort_is_refused_with_the_reason() {
        let key = |c: &str| SortKey {
            column: c.into(),
            descending: false,
        };
        assert_eq!(sorted_browse(BROWSE, &[]).unwrap(), BROWSE);
        for c in ["id", "n", "document"] {
            let e = sorted_browse(BROWSE, &[key(c)]).unwrap_err();
            assert!(
                matches!(&e, Error::Unsupported(m) if m.contains("no ordena")),
                "{e:?}"
            );
        }
    }

    #[test]
    fn regex_escapes() {
        assert_eq!(escape("a.b*c"), r"a\.b\*c");
        assert_eq!(
            escape("(x)[y]{z}^$|?+#&-~\\"),
            r"\(x\)\[y\]\{z\}\^\$\|\?\+\#\&\-\~\\"
        );
        assert_eq!(escape("hola mundo"), "hola mundo");
    }
}
