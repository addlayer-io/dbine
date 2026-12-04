//! The browse request of a label, and the grid's filters and sort on it.
//!
//! A label's rows are a native read: the label scan (`nodes_where` or
//! `edges_where` on `$label`), a `limit`, and every property
//! (`value_map`, or `edge_properties` for edges, which adds `$from` and
//! `$to`). Filters join the scan's predicate; a sort is an `order_by`
//! right above the scan, under the limit.

use crate::console::{self, Unit};
use crate::native::{self, Entity};
use crate::value::{self, As};
use dbine_driver::{ColumnFilter, Error, FilterOp, ObjectRef, Result, SortKey};
use dbine_driver_elasticsearch::json::J;
use serde_json::Value;

/// The name of the browse's one entry, and of the requests DBine sends.
pub const ROWS: &str = "rows";
pub const QUERY_NAME: &str = "dbine_browse";

/// The request that shows a label's first `limit` rows.
pub fn request(entity: Entity, label: &str, limit: u32) -> J {
    native::request(
        false,
        QUERY_NAME,
        vec![(
            ROWS,
            native::all_properties(
                entity,
                native::limit(native::of_label(entity, label), u64::from(limit)),
            ),
        )],
    )
}

pub fn browse_query(obj: &ObjectRef, limit: u32) -> String {
    native::console_text(&request(Entity::of_kind(&obj.kind), &obj.name, limit))
}

/// The native request of a browse text (`POST /v2/query` and its body).
fn parse(text: &str) -> Result<J> {
    let not_native = || {
        Error::Unsupported(
            "La consulta ya no es la lectura nativa de una etiqueta (POST /v2/query con nodes_where o edges_where): la grilla filtra y ordena las filas cargadas."
                .into(),
        )
    };
    let units = console::parse_located(text).map_err(|_| not_native())?;
    match units.as_slice() {
        [one] => match &one.unit {
            Unit::Rest(req) if req.path_only() == "/v2/query" => req
                .body
                .as_deref()
                .and_then(|b| J::parse(b).ok())
                .ok_or_else(not_native),
            _ => Err(not_native()),
        },
        _ => Err(not_native()),
    }
}

fn get_mut<'a>(j: &'a mut J, key: &str) -> Option<&'a mut J> {
    match j {
        J::Obj(fields) => fields.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// The one operation of an operation object (`{"limit": {…}}`).
fn op_of(j: &J) -> Option<(&str, &J)> {
    match j.as_obj()?.as_slice() {
        [(k, v)] => Some((k.as_str(), v)),
        _ => None,
    }
}

const SCANS: &[&str] = &["nodes_where", "edges_where"];
const SORTS: &[&str] = &["order_by", "order_by_multiple"];

/// The slot holding the label scan, or the sort right above it: following
/// `input` down from the first entry's root.
fn scan_slot(request: &mut J) -> Option<&mut J> {
    let entries = get_mut(get_mut(get_mut(request, "query")?, "read")?, "entries")?;
    let J::Arr(entries) = entries else {
        return None;
    };
    let root = get_mut(get_mut(entries.first_mut()?, "query")?, "root")?;
    slot_below(root)
}

fn slot_below(slot: &mut J) -> Option<&mut J> {
    let (op, body) = op_of(slot)?;
    let op = op.to_string();
    let found = SCANS.contains(&op.as_str())
        || (SORTS.contains(&op.as_str())
            && body
                .get("input")
                .and_then(op_of)
                .is_some_and(|(inner, _)| SCANS.contains(&inner)));
    if found {
        return Some(slot);
    }
    slot_below(get_mut(get_mut(slot, &op)?, "input")?)
}

/// The scan inside a slot (the slot itself, or under its sort).
fn scan_of(slot: &mut J) -> Option<&mut J> {
    let op = op_of(slot)?.0.to_string();
    if SORTS.contains(&op.as_str()) {
        return get_mut(get_mut(slot, &op)?, "input");
    }
    Some(slot)
}

fn no_scan() -> Error {
    Error::Unsupported(
        "La consulta no lee una etiqueta con nodes_where o edges_where: la grilla filtra y ordena las filas cargadas."
            .into(),
    )
}

fn tagged(v: &Value) -> Result<J> {
    value::tagged(v, As::Text)
}

fn first(f: &ColumnFilter) -> Result<&Value> {
    f.values.first().ok_or_else(|| {
        Error::Query(format!(
            "Falta el valor del filtro de la columna {}.",
            f.column
        ))
    })
}

/// A comparison of `column` with `v`; a text that reads as a date also
/// matches a date-time (HelixDB compares only values of the same kind).
fn compare(op: &str, column: &str, v: &Value) -> Result<J> {
    let left = || native::property(column);
    let plain = native::compare(op, left(), native::constant(tagged(v)?));
    match v.as_str().and_then(value::date_millis) {
        Some(ms) => Ok(native::or(vec![
            plain,
            native::compare(
                op,
                left(),
                native::constant(native::obj([("date_time", J::Num(ms.into()))])),
            ),
        ])),
        None => Ok(plain),
    }
}

fn text_op(op: &str, part: &str, column: &str, v: &Value) -> J {
    let text = J::Str(match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    });
    native::obj([(
        op,
        native::obj([
            ("value", native::property(column)),
            (part, native::constant(native::obj([("string", text)]))),
        ]),
    )])
}

fn is_null(column: &str) -> J {
    native::obj([("is_null", native::obj([("property", native::s(column))]))])
}

fn is_not_null(column: &str) -> J {
    native::obj([(
        "is_not_null",
        native::obj([("property", native::s(column))]),
    )])
}

fn boolean(column: &str, b: bool) -> J {
    native::compare(
        "eq",
        native::property(column),
        native::constant(native::obj([("bool", J::Bool(b))])),
    )
}

/// One column filter as a HelixDB predicate (the browse's, and the
/// vector search's candidate scan: `vsearch`).
pub(crate) fn condition(f: &ColumnFilter) -> Result<J> {
    let c = f.column.as_str();
    Ok(match f.op {
        FilterOp::Eq => compare("eq", c, first(f)?)?,
        FilterOp::Ne => compare("neq", c, first(f)?)?,
        FilterOp::Gt => compare("gt", c, first(f)?)?,
        FilterOp::Ge => compare("gte", c, first(f)?)?,
        FilterOp::Lt => compare("lt", c, first(f)?)?,
        FilterOp::Le => compare("lte", c, first(f)?)?,
        FilterOp::Contains => text_op("contains", "substring", c, first(f)?),
        FilterOp::NotContains => native::not(text_op("contains", "substring", c, first(f)?)),
        FilterOp::StartsWith => text_op("starts_with", "prefix", c, first(f)?),
        FilterOp::EndsWith => text_op("ends_with", "suffix", c, first(f)?),
        FilterOp::IsNull => is_null(c),
        FilterOp::NotNull => is_not_null(c),
        FilterOp::IsEmpty => compare("eq", c, &Value::String(String::new()))?,
        FilterOp::NotEmpty => native::and(vec![
            is_not_null(c),
            compare("neq", c, &Value::String(String::new()))?,
        ]),
        FilterOp::In | FilterOp::NotIn => {
            let values = f.values.iter().map(tagged).collect::<Result<Vec<_>>>()?;
            let is_in = native::obj([(
                "is_in",
                native::obj([
                    ("value", native::property(c)),
                    (
                        "values",
                        native::constant(native::obj([("array", J::Arr(values))])),
                    ),
                ]),
            )]);
            if f.op == FilterOp::In {
                is_in
            } else {
                native::not(is_in)
            }
        }
        FilterOp::IsTrue => boolean(c, true),
        FilterOp::IsFalse => boolean(c, false),
        FilterOp::TrueOrNull => native::or(vec![boolean(c, true), is_null(c)]),
        FilterOp::FalseOrNull => native::or(vec![boolean(c, false), is_null(c)]),
        FilterOp::Sql | FilterOp::SqlRight => {
            return Err(Error::Unsupported(
                "HelixDB no toma condiciones SQL dentro de una consulta nativa: usá los filtros de la grilla, o escribí la consulta en SQL o en Cypher en la consola."
                    .into(),
            ))
        }
    })
}

/// The predicates of a scan, without an `and` around them.
fn predicates(scan: &J) -> Vec<J> {
    let Some((_, body)) = op_of(scan) else {
        return Vec::new();
    };
    match body.get("predicate") {
        Some(p) => match p.at(&["and", "predicates"]).and_then(J::as_arr) {
            Some(list) => list.to_vec(),
            None => vec![p.clone()],
        },
        None => Vec::new(),
    }
}

pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    let mut request = parse(browse)?;
    let conditions = filters.iter().map(condition).collect::<Result<Vec<_>>>()?;
    let slot = scan_slot(&mut request).ok_or_else(no_scan)?;
    let scan = scan_of(slot).ok_or_else(no_scan)?;
    let mut all = predicates(scan);
    all.extend(conditions);
    let op = op_of(scan).ok_or_else(no_scan)?.0.to_string();
    let body = get_mut(scan, &op).ok_or_else(no_scan)?;
    match get_mut(body, "predicate") {
        Some(p) => *p = native::and(all),
        None => return Err(no_scan()),
    }
    Ok(native::console_text(&request))
}

/// The cell editor's foreign-key list: the label's browse, at most
/// [`dbine_driver::lookup::LOOKUP_MAX`] elements sorted by the key and,
/// with a search and a label, only those whose label `contains` it (which
/// is case-sensitive), the search one JSON string.
pub fn lookup_query(
    obj: &ObjectRef,
    key_columns: &[String],
    label: Option<&str>,
    search: &str,
    limit: u32,
) -> Result<String> {
    let mut q = browse_query(obj, dbine_driver::lookup::clamp_limit(limit));
    if let (Some(l), false) = (label, search.is_empty()) {
        let contains = ColumnFilter {
            column: l.into(),
            op: FilterOp::Contains,
            values: vec![Value::String(search.into())],
            sql: None,
        };
        q = filtered_browse(&q, &[contains])?;
    }
    let sort: Vec<SortKey> = key_columns
        .iter()
        .map(|c| SortKey {
            column: c.clone(),
            descending: false,
        })
        .collect();
    sorted_browse(&q, &sort)
}

pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    let mut request = parse(query)?;
    let slot = scan_slot(&mut request).ok_or_else(no_scan)?;
    let scan = scan_of(slot).ok_or_else(no_scan)?.clone();
    let order = |k: &SortKey| native::s(if k.descending { "desc" } else { "asc" });
    *slot = match sort {
        [] => scan,
        [one] => native::step(
            "order_by",
            scan,
            vec![("property", native::s(&one.column)), ("order", order(one))],
        ),
        many => native::step(
            "order_by_multiple",
            scan,
            vec![(
                "orderings",
                J::Arr(
                    many.iter()
                        .map(|k| J::Arr(vec![native::s(&k.column), order(k)]))
                        .collect(),
                ),
            )],
        ),
    };
    Ok(native::console_text(&request))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn browse() -> String {
        browse_query(
            &ObjectRef {
                kind: crate::LABEL.into(),
                schema: None,
                name: "Doc".into(),
            },
            100,
        )
    }

    #[test]
    fn lookup_query_holds_the_search_once() {
        let doc = ObjectRef {
            kind: crate::LABEL.into(),
            schema: None,
            name: "Doc".into(),
        };
        let q = lookup_query(&doc, &["$id".into()], Some("name"), "a'b\"c\\d;e", 500).unwrap();
        let c = q.replace(char::is_whitespace, "");
        // One JSON string, its quote and backslash escaped.
        assert_eq!(
            c.matches(r#"{"constant":{"string":"a'b\"c\\d;e"}}"#)
                .count(),
            1,
            "{q}"
        );
        assert_eq!(c.matches("a'b").count(), 1, "{q}");
        assert!(
            c.contains(r#"{"contains":{"value":{"property":"name"}"#),
            "{q}"
        );
        assert!(
            c.contains(r#""property":"$id","order":"asc""#),
            "ordered by the key: {q}"
        );
        // At most 50 rows, whatever was asked.
        assert_eq!(
            q.replace(char::is_whitespace, ""),
            lookup_query(&doc, &["$id".into()], Some("name"), "a'b\"c\\d;e", 50)
                .unwrap()
                .replace(char::is_whitespace, "")
        );
        // Without a label the search is ignored.
        let q = lookup_query(&doc, &["$id".into()], None, "x", 50).unwrap();
        assert!(!q.contains("contains"), "{q}");
    }

    fn filter(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    /// The scan's predicate of a browse text.
    fn predicate(text: &str) -> String {
        let body = J::parse(text.split_once('\n').unwrap().1).unwrap();
        let root = native::entries(&body)[0].1.clone();
        let scan = root.at(&["value_map", "input", "limit", "input"]).unwrap();
        let scan = scan
            .at(&["order_by", "input"])
            .or_else(|| scan.at(&["order_by_multiple", "input"]))
            .unwrap_or(scan);
        scan.at(&["nodes_where", "predicate"]).unwrap().compact()
    }

    /// What's under the browse's limit, compact.
    fn under_limit(text: &str) -> String {
        let body = J::parse(text.split_once('\n').unwrap().1).unwrap();
        let root = native::entries(&body)[0].1.clone();
        root.at(&["value_map", "input", "limit", "input"])
            .unwrap()
            .compact()
    }

    const LABEL_DOC: &str =
        r#"{"eq":{"left":{"property":"$label"},"right":{"constant":{"string":"Doc"}}}}"#;

    #[test]
    fn the_browse_is_a_label_scan() {
        let text = browse();
        assert!(text.starts_with("POST /v2/query\n{"), "{text}");
        assert_eq!(predicate(&text), LABEL_DOC);
        let edge = browse_query(
            &ObjectRef {
                kind: crate::EDGE.into(),
                schema: None,
                name: "CITES".into(),
            },
            5,
        );
        assert!(edge.contains("\"edge_properties\""), "{edge}");
        assert!(edge.contains("\"edges_where\""), "{edge}");
    }

    #[test]
    fn filters_join_the_label() {
        let text = filtered_browse(
            &browse(),
            &[
                filter("title", FilterOp::Eq, vec![json!("one")]),
                filter("n", FilterOp::Gt, vec![json!(2)]),
                filter("tag", FilterOp::IsNull, vec![]),
            ],
        )
        .unwrap();
        assert_eq!(
            predicate(&text),
            format!(
                r#"{{"and":{{"predicates":[{LABEL_DOC},{{"eq":{{"left":{{"property":"title"}},"right":{{"constant":{{"string":"one"}}}}}}}},{{"gt":{{"left":{{"property":"n"}},"right":{{"constant":{{"i64":2}}}}}}}},{{"is_null":{{"property":"tag"}}}}]}}}}"#
            )
        );
        // A second filter joins the first one's.
        let again = filtered_browse(&text, &[filter("a", FilterOp::IsTrue, vec![])]).unwrap();
        assert!(
            predicate(&again).matches(LABEL_DOC).count() == 1,
            "{}",
            predicate(&again)
        );
        assert!(predicate(&again).contains(r#"{"bool":true}"#));
    }

    #[test]
    fn text_and_list_filters() {
        let p = |f: ColumnFilter| predicate(&filtered_browse(&browse(), &[f]).unwrap());
        assert!(
            p(filter("t", FilterOp::Contains, vec![json!("x")])).contains(
                r#"{"contains":{"value":{"property":"t"},"substring":{"constant":{"string":"x"}}}}"#
            )
        );
        assert!(p(filter("t", FilterOp::NotContains, vec![json!("x")]))
            .contains(r#"{"not":{"predicate":{"contains""#));
        assert!(
            p(filter("t", FilterOp::StartsWith, vec![json!("x")])).contains(
                r#"{"starts_with":{"value":{"property":"t"},"prefix":{"constant":{"string":"x"}}}}"#
            )
        );
        assert!(p(filter("t", FilterOp::EndsWith, vec![json!("x")])).contains(r#""suffix""#));
        assert!(p(filter("t", FilterOp::In, vec![json!("a"), json!(1)])).contains(r#"{"is_in":{"value":{"property":"t"},"values":{"constant":{"array":[{"string":"a"},{"i64":1}]}}}}"#));
        assert!(p(filter("t", FilterOp::NotNull, vec![]))
            .contains(r#"{"is_not_null":{"property":"t"}}"#));
        assert!(p(filter("t", FilterOp::IsEmpty, vec![])).contains(r#"{"string":""}"#));
        assert!(p(filter("$id", FilterOp::Eq, vec![json!(7)])).contains(r#"{"property":"$id"}"#));
    }

    #[test]
    fn date_texts_also_match_date_times() {
        let p = predicate(
            &filtered_browse(
                &browse(),
                &[filter(
                    "at",
                    FilterOp::Ge,
                    vec![json!("2023-11-14T22:13:20.000Z")],
                )],
            )
            .unwrap(),
        );
        assert!(p.contains(r#"{"date_time":1700000000000}"#), "{p}");
        assert!(
            p.contains(r#"{"string":"2023-11-14T22:13:20.000Z"}"#),
            "{p}"
        );
    }

    #[test]
    fn sql_conditions_and_other_requests_are_refused() {
        let mut f = filter("t", FilterOp::Sql, vec![]);
        f.sql = Some("t = 1".into());
        let e = filtered_browse(&browse(), &[f]).unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)));
        let e = filtered_browse(
            "MATCH (n:Doc) RETURN n",
            &[filter("t", FilterOp::IsNull, vec![])],
        )
        .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)));
    }

    #[test]
    fn a_sort_is_an_order_by_on_the_scan() {
        let text = sorted_browse(
            &browse(),
            &[SortKey {
                column: "title".into(),
                descending: true,
            }],
        )
        .unwrap();
        let under = under_limit(&text);
        assert!(
            under.starts_with(r#"{"order_by":{"input":{"nodes_where""#)
                && under.contains(r#""property":"title","order":"desc""#),
            "{under}"
        );
        // Sorting again replaces the sort, and keeps the filters.
        let filtered = filtered_browse(&text, &[filter("n", FilterOp::IsNull, vec![])]).unwrap();
        let resorted = sorted_browse(
            &filtered,
            &[
                SortKey {
                    column: "n".into(),
                    descending: false,
                },
                SortKey {
                    column: "$id".into(),
                    descending: true,
                },
            ],
        )
        .unwrap();
        let under = under_limit(&resorted);
        assert!(
            under.starts_with(r#"{"order_by_multiple":{"input":{"nodes_where""#)
                && under.contains(r#""orderings":[["n","asc"],["$id","desc"]]"#),
            "{under}"
        );
        assert!(predicate(&resorted).contains("is_null"));
        // No sort: the label's own order.
        let plain = sorted_browse(&resorted, &[]).unwrap();
        assert!(
            under_limit(&plain).starts_with(r#"{"nodes_where""#),
            "{plain}"
        );
    }
}
