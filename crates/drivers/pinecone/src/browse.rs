//! The data grid's column filters and sort on the browse (DBine's list and
//! fetch, `GET /indexes/<index>/vectors/list?…&fetch=true`).
//!
//! - **Metadata filters** become Pinecone's metadata filter, one condition
//!   per column joined by `$and`: `$eq` / `$ne` for text, numbers and
//!   booleans, `$gt`… for numbers only, `$in` / `$nin` for lists of values,
//!   `$exists` for null (a missing key: Pinecone keeps no nulls). The
//!   browse becomes `POST …/vectors/fetch_by_metadata` with that filter (on
//!   a server without it, a pod index or Pinecone Local, the session
//!   searches a fixed vector with the filter instead, and says so).
//!   Pinecone compares whole values, never a piece of a text: "contains",
//!   "starts with" and "ends with" are refused (the grid filters the rows it
//!   loaded), and so are SQL conditions.
//! - **The id** isn't metadata: equal to one id or to a list of them is a
//!   fetch of those ids, "starts with" the list's `prefix`; the rest of the
//!   id's filters, and an id filter with metadata ones, are refused.
//! - **Vectors** aren't filtered.
//! - **Sort:** the list goes by id, ascending (Pinecone's own order), so
//!   that order leaves the browse as it is; Pinecone sorts by nothing else.

use crate::index::{ID, SPARSE, VALUES};
use crate::route::{add_param, param, remove_param};
use dbine_driver::{ColumnFilter, Error, FilterOp, Result, SortKey};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// What a browse request is.
enum Browse {
    /// `GET /indexes/<index>/vectors/list?…` (the path from `/indexes`).
    List(String),
    /// `POST /indexes/<index>/<op>` with its body (fetch by metadata, query).
    Post(String, Obj),
}

/// Why a filter, or an order, can't go into this object's query.
const NO_FILTER: &str = "no se pudo agregar el filtro a la consulta de este objeto";
const NO_ORDER: &str = "no se pudo agregar el orden a la consulta de este objeto";

/// The browse's parts; `refusal`, the whole sentence when it isn't one.
fn parse(browse: &str, refusal: &str) -> Result<Browse> {
    let refuse = || Error::Unsupported(refusal.into());
    let (head, body) = browse.split_once('\n').unwrap_or((browse, ""));
    let (method, path) = head.trim().split_once(' ').ok_or_else(refuse)?;
    let path = path.trim();
    let only = path.split('?').next().unwrap_or_default();
    let segments: Vec<&str> = only.split('/').filter(|s| !s.is_empty()).collect();
    match (method.to_ascii_uppercase().as_str(), segments.as_slice()) {
        ("GET", ["indexes", _, "vectors", "list"]) => Ok(Browse::List(path.to_string())),
        ("POST", ["indexes", _, "vectors", "fetch_by_metadata"] | ["indexes", _, "query"]) => {
            let body = if body.trim().is_empty() { "{}" } else { body };
            match J::parse(body) {
                Ok(J::Obj(o)) => Ok(Browse::Post(path.to_string(), o)),
                _ => Err(refuse()),
            }
        }
        _ => Err(refuse()),
    }
}

/// `/indexes/<index>` of a path.
fn index_of(path: &str) -> String {
    let segments: Vec<&str> = path
        .split('?')
        .next()
        .unwrap_or_default()
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    format!("/{}/{}", segments[0], segments[1])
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

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn on(key: &str, op: &str, v: J) -> J {
    obj(vec![(key, obj(vec![(op, v)]))])
}

fn all_of(cs: Vec<J>) -> J {
    match <[J; 1]>::try_from(cs) {
        Ok([one]) => one,
        Err(cs) => obj(vec![("$and", J::Arr(cs))]),
    }
}

fn any_of(cs: Vec<J>) -> J {
    obj(vec![("$or", J::Arr(cs))])
}

/// A value Pinecone compares: text, a number or a boolean.
fn scalar(v: &Value, column: &str) -> Result<J> {
    match v {
        Value::String(_) | Value::Number(_) | Value::Bool(_) => Ok(J::from_cell(v)),
        _ => Err(Error::Unsupported(format!(
            "Pinecone compara texto, números y booleanos: el filtro de «{column}» se aplica en la grilla"
        ))),
    }
}

fn equals(key: &str, v: &Value, column: &str) -> Result<J> {
    if v.is_null() {
        return Ok(on(key, "$exists", J::Bool(false)));
    }
    Ok(on(key, "$eq", scalar(v, column)?))
}

/// `key` is one of `vs`: `$in` (or `$nin`) for text and numbers alone,
/// equalities otherwise.
fn one_of(key: &str, vs: &[Value], negated: bool, column: &str) -> Result<J> {
    if vs.iter().all(|v| v.is_string() || v.is_number()) {
        let list = J::Arr(vs.iter().map(J::from_cell).collect());
        return Ok(on(key, if negated { "$nin" } else { "$in" }, list));
    }
    if negated {
        let cs = vs
            .iter()
            .map(|v| Ok(on(key, "$ne", scalar(v, column)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(all_of(cs))
    } else {
        let cs = vs
            .iter()
            .map(|v| equals(key, v, column))
            .collect::<Result<Vec<_>>>()?;
        Ok(any_of(cs))
    }
}

fn range(key: &str, op: &str, v: &Value, column: &str) -> Result<J> {
    if !v.is_number() {
        return Err(Error::Unsupported(format!(
            "Pinecone compara con mayor y menor solo números: el filtro de «{column}» se aplica en la grilla"
        )));
    }
    Ok(on(key, op, J::from_cell(v)))
}

/// One metadata column's filter as Pinecone's condition.
pub fn condition(f: &ColumnFilter) -> Result<J> {
    let column = f.column.as_str();
    let key = column.strip_prefix("metadata.").unwrap_or(column);
    if key.is_empty() || key.starts_with('$') {
        return Err(Error::Unsupported(format!(
            "Pinecone no filtra por una clave que empieza con $ («{key}»): se hace en la grilla"
        )));
    }
    let words = || {
        Error::Unsupported(
            "Pinecone compara valores enteros, no busca un texto dentro de otro: el filtro se aplica en la grilla".into(),
        )
    };
    Ok(match f.op {
        FilterOp::Eq => equals(key, first(f)?, column)?,
        FilterOp::Ne => on(key, "$ne", scalar(first(f)?, column)?),
        FilterOp::Gt => range(key, "$gt", first(f)?, column)?,
        FilterOp::Ge => range(key, "$gte", first(f)?, column)?,
        FilterOp::Lt => range(key, "$lt", first(f)?, column)?,
        FilterOp::Le => range(key, "$lte", first(f)?, column)?,
        FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith => {
            return Err(words())
        }
        FilterOp::IsNull => on(key, "$exists", J::Bool(false)),
        FilterOp::NotNull => on(key, "$exists", J::Bool(true)),
        FilterOp::IsEmpty => on(key, "$eq", J::Str(String::new())),
        FilterOp::NotEmpty => all_of(vec![
            on(key, "$exists", J::Bool(true)),
            on(key, "$ne", J::Str(String::new())),
        ]),
        FilterOp::In => one_of(key, values(f)?, false, column)?,
        FilterOp::NotIn => one_of(key, values(f)?, true, column)?,
        FilterOp::IsTrue => on(key, "$eq", J::Bool(true)),
        FilterOp::IsFalse => on(key, "$eq", J::Bool(false)),
        FilterOp::TrueOrNull => any_of(vec![
            on(key, "$eq", J::Bool(true)),
            on(key, "$exists", J::Bool(false)),
        ]),
        FilterOp::FalseOrNull => any_of(vec![
            on(key, "$eq", J::Bool(false)),
            on(key, "$exists", J::Bool(false)),
        ]),
        FilterOp::Sql | FilterOp::SqlRight => {
            return Err(Error::Unsupported(
                "Pinecone no toma condiciones SQL: se filtran en la grilla".into(),
            ))
        }
    })
}

/// The namespace a browse names (`None`: the tab's).
fn namespace_of(b: &Browse) -> Option<String> {
    match b {
        Browse::List(p) => param(p, "namespace"),
        Browse::Post(_, body) => body
            .iter()
            .find(|(k, _)| k == "namespace")
            .map(|(_, v)| v.text()),
    }
}

/// The browse of the records with these ids (or this id prefix).
fn by_id(b: &Browse, f: &ColumnFilter) -> Result<Option<String>> {
    let ns = namespace_of(b);
    let fetch = |ids: &[Value]| -> Result<String> {
        let path = match b {
            Browse::List(p) | Browse::Post(p, _) => index_of(p),
        };
        let mut path = format!("{path}/vectors/fetch");
        for id in ids {
            path = add_param(&path, "ids", &crate::edit::record_id(id)?.text());
        }
        if let Some(n) = &ns {
            path = add_param(&path, "namespace", n);
        }
        Ok(format!("GET {path}"))
    };
    Ok(Some(match f.op {
        FilterOp::Eq => fetch(std::slice::from_ref(first(f)?))?,
        FilterOp::In => fetch(values(f)?)?,
        FilterOp::NotNull | FilterOp::NotEmpty => return Ok(None),
        FilterOp::StartsWith => match b {
            Browse::List(p) => {
                let prefix = crate::edit::record_id(first(f)?)?.text();
                format!("GET {}", add_param(&remove_param(p, "prefix"), "prefix", &prefix))
            }
            Browse::Post(..) => {
                return Err(Error::Unsupported(
                    "Pinecone lista por el comienzo del id, pero no junto con un filtro de metadata: se filtra en la grilla".into(),
                ))
            }
        },
        _ => {
            return Err(Error::Unsupported(
                "Pinecone filtra el id solo por igualdad, una lista de ids o su comienzo: el filtro se aplica en la grilla".into(),
            ))
        }
    }))
}

/// The grid's filters on the browse (see the module's notes).
pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let b = parse(browse, NO_FILTER)?;
    let (mut ids, mut meta) = (Vec::new(), Vec::new());
    for f in filters {
        match f.column.as_str() {
            ID => ids.push(f),
            VALUES | SPARSE => {
                return Err(Error::Unsupported(format!(
                    "Pinecone no filtra por un vector («{}»): busca por similitud con /query; se filtra en la grilla",
                    f.column
                )))
            }
            _ => meta.push(condition(f)?),
        }
    }
    let ids: Vec<&ColumnFilter> = ids
        .into_iter()
        .filter(|f| !matches!(f.op, FilterOp::NotNull | FilterOp::NotEmpty))
        .collect();
    if !ids.is_empty() {
        if !meta.is_empty() || ids.len() > 1 {
            return Err(Error::Unsupported(
                "Pinecone no combina un filtro por id con otros en una misma lectura: se filtra en la grilla".into(),
            ));
        }
        return Ok(by_id(&b, ids[0])?.unwrap_or_else(|| browse.to_string()));
    }
    if meta.is_empty() {
        return Ok(browse.to_string());
    }
    Ok(with_metadata_filter(b, meta))
}

/// The browse of the records that pass any of `conditions` (metadata
/// conditions, as [`condition`] writes them), for "Buscar en la base" ›
/// Datos: one condition as it is, several joined with `$or`.
pub(crate) fn any_of_browse(browse: &str, mut conditions: Vec<J>) -> Result<String> {
    let b = parse(browse, NO_FILTER)?;
    let filter = match conditions.len() {
        1 => conditions.remove(0),
        _ => any_of(conditions),
    };
    Ok(with_metadata_filter(b, vec![filter]))
}

/// `b` as a read by metadata (`fetch_by_metadata` for a list) with `meta`
/// joined with `$and`, after a filter it already had.
fn with_metadata_filter(b: Browse, mut meta: Vec<J>) -> String {
    let (path, mut body) = match b {
        Browse::List(p) => {
            let mut body: Obj = Vec::new();
            if let Some(n) = param(&p, "namespace") {
                body.push(("namespace".into(), J::Str(n)));
            }
            let limit = param(&p, "limit")
                .and_then(|l| l.trim().parse::<u64>().ok())
                .unwrap_or(crate::records::LIST_PAGE as u64);
            body.push(("limit".into(), J::Num(limit.into())));
            (format!("{}/vectors/fetch_by_metadata", index_of(&p)), body)
        }
        Browse::Post(p, body) => (p, body),
    };
    if let Some(i) = body.iter().position(|(k, _)| k == "filter") {
        let (_, old) = body.remove(i);
        if !matches!(old, J::Null) {
            meta.insert(0, old);
        }
    }
    let at = body
        .iter()
        .position(|(k, _)| k == "limit")
        .unwrap_or(body.len());
    body.insert(at, ("filter".into(), all_of(meta)));
    format!("POST {path}\n{}", J::Obj(body).pretty())
}

/// The browse sorted by the grid's column: as it is for `id` ascending.
pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    let Some(k) = sort.first() else {
        return Ok(query.to_string());
    };
    let list = matches!(parse(query, NO_ORDER), Ok(Browse::List(_)));
    if sort.len() == 1 && k.column == ID && !k.descending && list {
        return Ok(query.to_string());
    }
    Err(Error::Unsupported(
        "Pinecone no ordena en el servidor: lista los registros por id, de menor a mayor, y una búsqueda los da por similitud; se ordenan las filas cargadas".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BROWSE: &str = "GET /indexes/movies/vectors/list?namespace=en&limit=100&fetch=true";

    fn f(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    /// The filter of a filtered browse, compact, and its request line.
    fn filter_of(filters: &[ColumnFilter]) -> (String, String) {
        let q = filtered_browse(BROWSE, filters).unwrap();
        let (head, body) = q.split_once('\n').unwrap();
        let body = J::parse(body).unwrap();
        assert_eq!(body.get("limit").and_then(J::as_u64), Some(100));
        assert_eq!(body.get("namespace").and_then(J::as_str), Some("en"));
        (head.to_string(), body.get("filter").unwrap().compact())
    }

    #[test]
    fn metadata_filters_become_pinecones() {
        let (head, one) = filter_of(&[f("genre", FilterOp::Eq, vec![json!("drama")])]);
        assert_eq!(head, "POST /indexes/movies/vectors/fetch_by_metadata");
        assert_eq!(one, r#"{"genre":{"$eq":"drama"}}"#);
        let (_, all) = filter_of(&[
            f("genre", FilterOp::Ne, vec![json!("drama")]),
            f("year", FilterOp::Gt, vec![json!(2000)]),
            f("year", FilterOp::Le, vec![json!(2020.5)]),
            f("genre", FilterOp::In, vec![json!("a"), json!("b")]),
            f("year", FilterOp::NotIn, vec![json!(1), json!(2)]),
            f("seen", FilterOp::IsTrue, vec![]),
            f("gone", FilterOp::IsNull, vec![]),
            f("there", FilterOp::NotNull, vec![]),
            f("t", FilterOp::IsEmpty, vec![]),
            f("t", FilterOp::NotEmpty, vec![]),
            f("ok", FilterOp::FalseOrNull, vec![]),
            f("metadata.score", FilterOp::Eq, vec![json!(5)]),
            f("flag", FilterOp::In, vec![json!(true), json!("x")]),
        ]);
        assert_eq!(
            all,
            concat!(
                r#"{"$and":[{"genre":{"$ne":"drama"}},{"year":{"$gt":2000}},{"year":{"$lte":2020.5}},"#,
                r#"{"genre":{"$in":["a","b"]}},{"year":{"$nin":[1,2]}},{"seen":{"$eq":true}},"#,
                r#"{"gone":{"$exists":false}},{"there":{"$exists":true}},{"t":{"$eq":""}},"#,
                r#"{"$and":[{"t":{"$exists":true}},{"t":{"$ne":""}}]},"#,
                r#"{"$or":[{"ok":{"$eq":false}},{"ok":{"$exists":false}}]},{"score":{"$eq":5}},"#,
                r#"{"$or":[{"flag":{"$eq":true}},{"flag":{"$eq":"x"}}]}]}"#
            )
        );
        // Equal to null is "doesn't have it".
        let (_, null) = filter_of(&[f("x", FilterOp::Eq, vec![Value::Null])]);
        assert_eq!(null, r#"{"x":{"$exists":false}}"#);
    }

    #[test]
    fn a_filter_already_there_is_kept() {
        let q = "POST /indexes/movies/vectors/fetch_by_metadata\n{\"filter\":{\"a\":{\"$eq\":1}},\"limit\":5}";
        let out = filtered_browse(q, &[f("b", FilterOp::IsTrue, vec![])]).unwrap();
        let body = J::parse(out.split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            body.get("filter").unwrap().compact(),
            r#"{"$and":[{"a":{"$eq":1}},{"b":{"$eq":true}}]}"#
        );
        assert_eq!(body.get("limit").and_then(J::as_u64), Some(5));
        assert_eq!(filtered_browse(BROWSE, &[]).unwrap(), BROWSE);
        // Only "id is not null": nothing to add.
        assert_eq!(
            filtered_browse(BROWSE, &[f("id", FilterOp::NotNull, vec![])]).unwrap(),
            BROWSE
        );
    }

    #[test]
    fn the_id_is_fetched_or_listed_by_its_prefix() {
        assert_eq!(
            filtered_browse(BROWSE, &[f("id", FilterOp::Eq, vec![json!("a b")])]).unwrap(),
            "GET /indexes/movies/vectors/fetch?ids=a%20b&namespace=en"
        );
        assert_eq!(
            filtered_browse(BROWSE, &[f("id", FilterOp::In, vec![json!("a"), json!(7)])]).unwrap(),
            "GET /indexes/movies/vectors/fetch?ids=a&ids=7&namespace=en"
        );
        assert_eq!(
            filtered_browse(
                BROWSE,
                &[f("id", FilterOp::StartsWith, vec![json!("doc#")])]
            )
            .unwrap(),
            "GET /indexes/movies/vectors/list?namespace=en&limit=100&fetch=true&prefix=doc%23"
        );
    }

    #[test]
    fn what_pinecone_cant_filter_is_refused_with_the_reason() {
        for bad in [
            f("genre", FilterOp::Contains, vec![json!("x")]),
            f("genre", FilterOp::NotContains, vec![json!("x")]),
            f("genre", FilterOp::StartsWith, vec![json!("x")]),
            f("genre", FilterOp::EndsWith, vec![json!("x")]),
            f("genre", FilterOp::Gt, vec![json!("abc")]),
            f("values", FilterOp::IsNull, vec![]),
            f("sparse_values", FilterOp::NotNull, vec![]),
            f("id", FilterOp::Gt, vec![json!("a")]),
            f("id", FilterOp::Ne, vec![json!("a")]),
            f("$weird", FilterOp::Eq, vec![json!(1)]),
            ColumnFilter {
                column: "a".into(),
                op: FilterOp::Sql,
                values: vec![],
                sql: Some("a > 1".into()),
            },
        ] {
            assert!(
                matches!(
                    filtered_browse(BROWSE, std::slice::from_ref(&bad)),
                    Err(Error::Unsupported(_))
                ),
                "{bad:?}"
            );
        }
        // The id with metadata, or two id filters: not in one request.
        assert!(matches!(
            filtered_browse(
                BROWSE,
                &[
                    f("id", FilterOp::Eq, vec![json!("a")]),
                    f("g", FilterOp::IsTrue, vec![])
                ]
            ),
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
        assert!(filtered_browse("GET /indexes", &[f("a", FilterOp::IsTrue, vec![])]).is_err());
    }

    fn key(column: &str, descending: bool) -> SortKey {
        SortKey {
            column: column.into(),
            descending,
        }
    }

    #[test]
    fn the_list_goes_by_id_and_nothing_else_sorts() {
        assert_eq!(sorted_browse(BROWSE, &[]).unwrap(), BROWSE);
        assert_eq!(sorted_browse(BROWSE, &[key("id", false)]).unwrap(), BROWSE);
        for bad in [
            vec![key("id", true)],
            vec![key("year", false)],
            vec![key("id", false), key("year", false)],
        ] {
            assert!(
                matches!(sorted_browse(BROWSE, &bad), Err(Error::Unsupported(_))),
                "{bad:?}"
            );
        }
        let filtered = filtered_browse(BROWSE, &[f("g", FilterOp::IsTrue, vec![])]).unwrap();
        assert!(matches!(
            sorted_browse(&filtered, &[key("id", false)]),
            Err(Error::Unsupported(_))
        ));
    }
}
