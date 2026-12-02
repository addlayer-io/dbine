//! HelixDB's answers as result rows.
//!
//! A node or an edge is one row: `$id`, `$label` (and `$from`, `$to` for an
//! edge, `$distance` or `$score` for a search hit), its properties in order
//! of appearance, and its vector properties last, marked as vectors with
//! their index's dimension. A native query gives one result per returned
//! name; a Cypher or SQL statement one result with its own columns, where a
//! single column of nodes (or of relationships) is spread the same way.

use crate::catalog::VectorSpec;
use crate::native::{self, Entity};
use dbine_driver::vector::{self, VectorElement, VectorMeta};
use dbine_driver::{QueryOutcome, ResultColumn};
use dbine_driver_elasticsearch::json::J;
use std::collections::HashMap;

/// Each label's vector properties, as far as the session knows them.
pub type Specs = HashMap<(Entity, String), Vec<VectorSpec>>;

/// The names HelixDB gives what isn't a property, in the order they're
/// shown.
pub const SYSTEM: &[&str] = &["$id", "$label", "$from", "$to", "$distance", "$score"];

/// The `(entity, label, property)` whose vector index would mark a column
/// of a native answer: the numeric arrays of each row's label.
pub fn native_candidates(answer: &J, request: Option<&J>) -> Vec<(Entity, String, String)> {
    let known = request.map(native::labels_in).unwrap_or_default();
    let mut out = Vec::new();
    for (_, value) in answer.as_obj().map(Vec::as_slice).unwrap_or_default() {
        for row in value.as_arr().unwrap_or_default() {
            let Some((entity, label)) = row_label(row, &known) else {
                continue;
            };
            for (k, v) in row.as_obj().map(Vec::as_slice).unwrap_or_default() {
                if !k.starts_with('$') && numbers(v).is_some() {
                    add(&mut out, entity, &label, k);
                }
            }
        }
    }
    out
}

/// [`native_candidates`] for a Cypher or SQL answer: the nodes' and
/// relationships' numeric arrays.
pub fn cypher_candidates(answer: &J) -> Vec<(Entity, String, String)> {
    let mut out = Vec::new();
    for row in answer.get("rows").and_then(J::as_arr).unwrap_or_default() {
        for cell in row.as_arr().unwrap_or_default() {
            let Some(element) = element(cell) else {
                continue;
            };
            let Some(label) = element.label.as_deref() else {
                continue;
            };
            for (k, v) in element.properties {
                if numbers(v).is_some() {
                    add(&mut out, element.entity, label, k);
                }
            }
        }
    }
    out
}

fn add(out: &mut Vec<(Entity, String, String)>, entity: Entity, label: &str, property: &str) {
    if !out
        .iter()
        .any(|(e, l, p)| *e == entity && l == label && p == property)
    {
        out.push((entity, label.to_string(), property.to_string()));
    }
}

/// A non-empty array of numbers.
fn numbers(v: &J) -> Option<Vec<f64>> {
    let items = v.as_arr().filter(|a| !a.is_empty())?;
    items
        .iter()
        .map(|x| match x {
            J::Num(n) => n.as_f64(),
            _ => None,
        })
        .collect()
}

/// The label of a native row: its `$label` (an edge when it has `$from`
/// or `$to`, or when the request reads only edges of that name), or the
/// request's one label.
fn row_label(row: &J, known: &[(Entity, String)]) -> Option<(Entity, String)> {
    match row.get("$label").and_then(J::as_str) {
        Some(label) => {
            let edge = row.get("$from").is_some()
                || row.get("$to").is_some()
                || (known.contains(&(Entity::Edge, label.to_string()))
                    && !known.contains(&(Entity::Node, label.to_string())));
            Some((
                if edge { Entity::Edge } else { Entity::Node },
                label.to_string(),
            ))
        }
        None if known.len() == 1 => Some(known[0].clone()),
        None => None,
    }
}

/// A Cypher node or relationship.
struct Element<'a> {
    entity: Entity,
    id: Option<&'a str>,
    label: Option<String>,
    start: Option<&'a str>,
    end: Option<&'a str>,
    properties: &'a [(String, J)],
}

fn element(cell: &J) -> Option<Element<'_>> {
    let kind = cell.get("$type").and_then(J::as_str)?;
    let properties = cell
        .get("properties")
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or_default();
    match kind {
        "node" => Some(Element {
            entity: Entity::Node,
            id: cell.get("id").and_then(J::as_str),
            label: cell
                .get("labels")
                .and_then(J::as_arr)
                .and_then(|l| l.first())
                .map(J::text),
            start: None,
            end: None,
            properties,
        }),
        "relationship" => Some(Element {
            entity: Entity::Edge,
            id: cell.get("id").and_then(J::as_str),
            label: cell.get("type").map(J::text),
            start: cell.get("start").and_then(J::as_str),
            end: cell.get("end").and_then(J::as_str),
            properties,
        }),
        _ => None,
    }
}

/// A Cypher id (an unsigned decimal string) as a number.
fn id_number(id: &str) -> J {
    id.parse::<u64>()
        .map(|n| J::Num(n.into()))
        .unwrap_or_else(|_| J::Str(id.to_string()))
}

/// A Cypher node or relationship as the row a native query gives.
fn element_row(e: &Element<'_>) -> J {
    let mut fields = Vec::new();
    if let Some(id) = e.id {
        fields.push(("$id".to_string(), id_number(id)));
    }
    if let Some(l) = &e.label {
        fields.push(("$label".to_string(), J::Str(l.clone())));
    }
    if let Some(s) = e.start {
        fields.push(("$from".to_string(), id_number(s)));
    }
    if let Some(t) = e.end {
        fields.push(("$to".to_string(), id_number(t)));
    }
    fields.extend(e.properties.iter().map(|(k, v)| (k.clone(), decode(v))));
    J::Obj(fields)
}

/// A Cypher value without its envelopes: `{"$type": "integer"}` is the
/// number, `float` its text (`NaN`, `Infinity`), `map` its value. Nodes,
/// relationships and paths stay as they are.
fn decode(v: &J) -> J {
    match v {
        J::Arr(items) => J::Arr(items.iter().map(decode).collect()),
        J::Obj(fields) => match v.get("$type").and_then(J::as_str) {
            Some("integer") => {
                let text = v.get("value").map(J::text).unwrap_or_default();
                text.parse::<i64>()
                    .map(|n| J::Num(n.into()))
                    .or_else(|_| text.parse::<u64>().map(|n| J::Num(n.into())))
                    .unwrap_or(J::Str(text))
            }
            Some("float") => v.get("value").cloned().unwrap_or(J::Null),
            Some("map") => match v.get("value") {
                Some(J::Obj(inner)) => {
                    J::Obj(inner.iter().map(|(k, x)| (k.clone(), decode(x))).collect())
                }
                _ => J::Null,
            },
            Some(_) => v.clone(),
            None => J::Obj(fields.iter().map(|(k, x)| (k.clone(), decode(x))).collect()),
        },
        other => other.clone(),
    }
}

fn plain(name: &str, type_name: &str) -> ResultColumn {
    ResultColumn::new(name, type_name)
}

/// A JSON value's type, for a column.
fn type_of(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "float",
        J::Num(_) => "integer",
        J::Str(_) => "string",
        J::Arr(_) => "array",
        J::Obj(_) => "object",
    }
}

fn system_type(name: &str) -> &'static str {
    match name {
        "$id" | "$from" | "$to" => "id",
        "$label" => "string",
        _ => "float",
    }
}

/// The vector spec of `property` for a row of `label`.
fn spec_of<'a>(
    specs: &'a Specs,
    label: Option<&(Entity, String)>,
    known: &[(Entity, String)],
    property: &str,
) -> Option<&'a VectorSpec> {
    let find = |key: &(Entity, String)| {
        specs
            .get(key)
            .and_then(|v| v.iter().find(|s| s.property == property))
    };
    match label {
        Some(l) => find(l),
        None => known.iter().find_map(find),
    }
}

/// A vector column: dense `float32` with its index's dimension.
pub fn vector_column(name: &str, dims: u32) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        type_name: format!("vector({dims})"),
        vector: Some(VectorMeta::dense(Some(dims), VectorElement::F32)),
    }
}

/// A vector property as its cell: the canonical JSON array of its `f32`
/// numbers (HelixDB indexes them as `f32`, and answers them as `f64` with
/// the float's tail: `0.10000000149011612` is `0.1`).
pub fn vector_cell(v: &J) -> serde_json::Value {
    match v {
        J::Null => serde_json::Value::Null,
        other => match numbers(other) {
            Some(n) => vector::json(n.into_iter().map(|x| x as f32)),
            None => serde_json::Value::String(other.compact()),
        },
    }
}

/// Rows of elements (nodes, edges, search hits): system names first,
/// properties in order of appearance, vectors last.
fn push_elements(
    out: &mut QueryOutcome,
    rows: &[J],
    known: &[(Entity, String)],
    specs: &Specs,
    max_rows: usize,
    from_request: bool,
) {
    let labels: Vec<Option<(Entity, String)>> = rows.iter().map(|r| row_label(r, known)).collect();
    let mut keys: Vec<String> = Vec::new();
    for r in rows {
        for (k, _) in r.as_obj().map(Vec::as_slice).unwrap_or_default() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
    }
    // `$label` that only repeats the one label the request reads (a
    // label's browse) is left out.
    if let (true, [(_, only)]) = (from_request, known) {
        if rows
            .iter()
            .all(|r| r.get("$label").and_then(J::as_str) == Some(only.as_str()))
        {
            keys.retain(|k| k != "$label");
        }
    }
    if rows.is_empty() {
        keys.push("$id".into());
        if !from_request || known.len() != 1 {
            keys.push("$label".into());
        }
        if known.iter().any(|(e, _)| *e == Entity::Edge) {
            keys.push("$from".into());
            keys.push("$to".into());
        }
        for key in known {
            for spec in specs.get(key).map(Vec::as_slice).unwrap_or_default() {
                if !keys.contains(&spec.property) {
                    keys.push(spec.property.clone());
                }
            }
        }
    }
    // Each key's vector spec: from the label of a row that has it.
    let vector_dims = |k: &str| -> Option<u32> {
        if k.starts_with('$') {
            return None;
        }
        if rows.is_empty() {
            return spec_of(specs, None, known, k).map(|s| s.dims);
        }
        rows.iter().zip(&labels).find_map(|(r, l)| {
            r.get(k)?;
            spec_of(specs, l.as_ref(), known, k).map(|s| s.dims)
        })
    };
    let mut system: Vec<String> = SYSTEM
        .iter()
        .filter(|s| keys.iter().any(|k| k == *s))
        .map(|s| s.to_string())
        .collect();
    let mut props = Vec::new();
    let mut vectors = Vec::new();
    for k in &keys {
        if SYSTEM.contains(&k.as_str()) {
            continue;
        }
        match vector_dims(k) {
            Some(d) => vectors.push((k.clone(), d)),
            None => props.push(k.clone()),
        }
    }
    let mut columns: Vec<ResultColumn> = system.iter().map(|k| plain(k, system_type(k))).collect();
    for k in &props {
        let t = rows
            .iter()
            .filter_map(|r| r.get(k))
            .find(|v| !matches!(v, J::Null))
            .map(type_of)
            .unwrap_or("");
        columns.push(plain(k, t));
    }
    columns.extend(vectors.iter().map(|(k, d)| vector_column(k, *d)));
    out.begin_result(columns);
    system.append(&mut props);
    for r in rows {
        let mut row: Vec<serde_json::Value> = system
            .iter()
            .map(|k| r.get(k).map(J::cell).unwrap_or_default())
            .collect();
        row.extend(
            vectors
                .iter()
                .map(|(k, _)| r.get(k).map(vector_cell).unwrap_or_default()),
        );
        out.push_row(row, max_rows);
    }
}

/// A returned value that isn't a list of elements.
fn push_value(out: &mut QueryOutcome, name: &str, value: &J, max_rows: usize) {
    match value {
        J::Arr(items) => {
            out.begin_result(vec![plain(
                name,
                items
                    .iter()
                    .find(|v| !matches!(v, J::Null))
                    .map(type_of)
                    .unwrap_or(""),
            )]);
            for v in items {
                out.push_row(vec![v.cell()], max_rows);
            }
        }
        J::Obj(fields) => {
            out.begin_result(fields.iter().map(|(k, v)| plain(k, type_of(v))).collect());
            out.push_row(fields.iter().map(|(_, v)| v.cell()).collect(), max_rows);
        }
        other => {
            out.begin_result(vec![plain(name, type_of(other))]);
            out.push_row(vec![other.cell()], max_rows);
        }
    }
}

/// Whether a list holds elements (objects), or is empty.
fn is_elements(v: &J) -> bool {
    v.as_arr().is_some_and(|a| {
        a.iter().all(|x| matches!(x, J::Obj(_) | J::Null))
            && a.iter().any(|x| matches!(x, J::Obj(_)))
    })
}

/// A native query's answer: one result per returned name, in the
/// request's order.
pub fn push_native(
    out: &mut QueryOutcome,
    answer: &J,
    request: Option<&J>,
    specs: &Specs,
    max_rows: usize,
) {
    let known = request.map(native::labels_in).unwrap_or_default();
    let fields = answer.as_obj().map(Vec::as_slice).unwrap_or_default();
    let mut order: Vec<String> = request.map(native::returns).unwrap_or_default();
    for (k, _) in fields {
        if !order.contains(k) {
            order.push(k.clone());
        }
    }
    for name in order {
        let Some(value) = answer.get(&name) else {
            continue;
        };
        match value {
            J::Arr(items) if items.is_empty() => {
                push_elements(out, &[], &known, specs, max_rows, true)
            }
            v if is_elements(v) => {
                let rows: Vec<J> = v
                    .as_arr()
                    .unwrap_or_default()
                    .iter()
                    .filter(|x| matches!(x, J::Obj(_)))
                    .cloned()
                    .collect();
                push_elements(out, &rows, &known, specs, max_rows, true)
            }
            other => push_value(out, &name, other, max_rows),
        }
    }
}

/// A Cypher or SQL answer (`{"columns": […], "rows": [[…]]}`).
pub fn push_cypher(out: &mut QueryOutcome, answer: &J, specs: &Specs, max_rows: usize) {
    let columns: Vec<String> = answer
        .get("columns")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .map(J::text)
        .collect();
    let rows = answer.get("rows").and_then(J::as_arr).unwrap_or_default();
    if columns.is_empty() {
        out.info("HelixDB ejecutó la sentencia, que no devuelve filas.");
        return;
    }
    // One column of nodes, or of relationships: a row per element.
    if columns.len() == 1 {
        let cells: Vec<&J> = rows
            .iter()
            .filter_map(|r| r.as_arr().and_then(|c| c.first()))
            .filter(|c| !matches!(c, J::Null))
            .collect();
        let elements: Option<Vec<Element<'_>>> = cells.iter().map(|c| element(c)).collect();
        if let Some(elements) =
            elements.filter(|e| !e.is_empty() && e.iter().all(|x| x.entity == e[0].entity))
        {
            let rows: Vec<J> = elements.iter().map(element_row).collect();
            let known: Vec<(Entity, String)> = elements
                .iter()
                .filter_map(|e| e.label.clone().map(|l| (e.entity, l)))
                .fold(Vec::new(), |mut acc, k| {
                    if !acc.contains(&k) {
                        acc.push(k);
                    }
                    acc
                });
            push_elements(out, &rows, &known, specs, max_rows, false);
            return;
        }
    }
    let decoded: Vec<Vec<J>> = rows
        .iter()
        .map(|r| r.as_arr().unwrap_or_default().iter().map(decode).collect())
        .collect();
    out.begin_result(
        columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let t = decoded
                    .iter()
                    .filter_map(|r| r.get(i))
                    .find(|v| !matches!(v, J::Null))
                    .map(type_of)
                    .unwrap_or("");
                plain(c, t)
            })
            .collect(),
    );
    for r in decoded {
        out.push_row(r.iter().map(J::cell).collect(), max_rows);
    }
}

/// Any other answer (health, diagnostics, explain): an array of objects is
/// a row each, an object one row with its keys. An object whose one list
/// holds objects (the diagnostics' `checks`) is that list's rows, with its
/// other keys as messages.
pub fn push_plain(out: &mut QueryOutcome, answer: &J, max_rows: usize) {
    match answer {
        J::Obj(fields) => {
            let lists: Vec<&(String, J)> = fields.iter().filter(|(_, v)| is_elements(v)).collect();
            if lists.len() == 1 && fields.iter().all(|(_, v)| v.is_scalar() || is_elements(v)) {
                for (k, v) in fields {
                    if v.is_scalar() {
                        out.info(format!("{k}: {}", v.text()));
                    }
                }
                let rows = lists[0].1.as_arr().unwrap_or_default();
                push_objects(out, rows, max_rows);
                return;
            }
            push_value(out, "value", answer, max_rows);
        }
        J::Arr(items) if is_elements(answer) => push_objects(out, items, max_rows),
        J::Str(text) => {
            out.begin_result(vec![plain("line", "string")]);
            for line in text.lines() {
                out.push_row(vec![serde_json::Value::String(line.to_string())], max_rows);
            }
        }
        other => push_value(out, "value", other, max_rows),
    }
}

/// Objects as rows: their keys in order of appearance.
fn push_objects(out: &mut QueryOutcome, items: &[J], max_rows: usize) {
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for item in items {
        for (k, v) in item.as_obj().map(Vec::as_slice).unwrap_or_default() {
            match keys.iter_mut().find(|(n, _)| n == k) {
                Some((_, t)) if t.is_empty() => *t = type_of(v),
                Some(_) => {}
                None => keys.push((k.clone(), type_of(v))),
            }
        }
    }
    out.begin_result(keys.iter().map(|(k, t)| plain(k, t)).collect());
    for item in items {
        out.push_row(
            keys.iter()
                .map(|(k, _)| item.get(k).map(J::cell).unwrap_or_default())
                .collect(),
            max_rows,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn specs() -> Specs {
        let mut s = Specs::new();
        s.insert(
            (Entity::Node, "Doc".into()),
            vec![VectorSpec {
                property: "embedding".into(),
                dims: 3,
                metric: None,
            }],
        );
        s
    }

    fn names(out: &QueryOutcome, i: usize) -> Vec<String> {
        out.results[i]
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect()
    }

    fn browse_request() -> J {
        native::request(
            false,
            "dbine_browse",
            vec![(
                "rows",
                native::limit(
                    native::all_properties(Entity::Node, native::of_label(Entity::Node, "Doc")),
                    10,
                ),
            )],
        )
    }

    #[test]
    fn nodes_with_their_vectors_last() {
        let answer = J::parse(r#"{"rows":[{"$id":0,"$label":"Doc","embedding":[0.10000000149011612,0.20000000298023224,0.30000001192092896],"n":1,"title":"one"},{"$id":1,"$label":"Doc","title":"two","extra":{"k":[1]}}]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_native(&mut out, &answer, Some(&browse_request()), &specs(), 100);
        assert_eq!(out.results.len(), 1);
        // `$label` only repeats the label browsed.
        assert_eq!(names(&out, 0), ["$id", "n", "title", "extra", "embedding"]);
        let v = out.results[0].columns.last().unwrap();
        assert_eq!(v.type_name, "vector(3)");
        assert_eq!(
            v.vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        let rows = &out.results[0].rows;
        assert_eq!(rows[0][4], json!("[0.1,0.2,0.3]"));
        assert_eq!(rows[1][4], json!(null));
        assert_eq!(rows[1][3], json!("{\"k\":[1]}"));
        assert_eq!(rows[0][0], json!(0));
    }

    #[test]
    fn edges_with_their_ends() {
        let answer =
            J::parse(r#"{"e":[{"$from":0,"$id":7,"$label":"CITES","$to":1,"w":0.5}]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_native(&mut out, &answer, None, &Specs::new(), 100);
        assert_eq!(names(&out, 0), ["$id", "$label", "$from", "$to", "w"]);
        assert_eq!(
            out.results[0].rows[0],
            vec![json!(7), json!("CITES"), json!(0), json!(1), json!(0.5)]
        );
    }

    #[test]
    fn counts_receipts_and_order_of_returns() {
        let request = J::parse(
            r#"{"request_type":"write","query":{"write":{"entries":[],"returns":["z","a","n"]}}}"#,
        )
        .unwrap();
        let answer =
            J::parse(r#"{"a":{"index_id":"1","kind":"accepted"},"n":42,"z":["x","y"]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_native(&mut out, &answer, Some(&request), &Specs::new(), 100);
        assert_eq!(out.results.len(), 3);
        assert_eq!(names(&out, 0), ["z"]);
        assert_eq!(out.results[0].rows.len(), 2);
        assert_eq!(names(&out, 1), ["index_id", "kind"]);
        assert_eq!(names(&out, 2), ["n"]);
        assert_eq!(out.results[2].rows, vec![vec![json!(42)]]);
    }

    #[test]
    fn an_empty_answer_keeps_the_label_columns() {
        let answer = J::parse(r#"{"rows":[]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_native(&mut out, &answer, Some(&browse_request()), &specs(), 100);
        assert_eq!(names(&out, 0), ["$id", "embedding"]);
        assert!(out.results[0].rows.is_empty());
    }

    #[test]
    fn a_column_of_nodes_is_spread() {
        let answer = J::parse(r#"{"columns":["n"],"rows":[[{"$type":"node","id":"0","labels":["Doc"],"properties":{"embedding":[0.5,1.0,0.25],"title":"one"}}],[{"$type":"node","id":"18446744073709551615","labels":["Doc"],"properties":{"title":"two"}}]]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_cypher(&mut out, &answer, &specs(), 100);
        assert_eq!(names(&out, 0), ["$id", "$label", "title", "embedding"]);
        assert_eq!(out.results[0].rows[0][3], json!("[0.5,1,0.25]"));
        // Ids stay exact.
        assert_eq!(out.results[0].rows[1][0], json!("18446744073709551615"));
        assert_eq!(out.results[0].rows[0][0], json!(0));
    }

    #[test]
    fn a_column_of_relationships_is_spread() {
        let answer = J::parse(r#"{"columns":["r"],"rows":[[{"$type":"relationship","end":"1","id":"0","properties":{"w":0.5},"start":"0","type":"CITES"}]]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_cypher(&mut out, &answer, &Specs::new(), 100);
        assert_eq!(names(&out, 0), ["$id", "$label", "$from", "$to", "w"]);
        assert_eq!(
            out.results[0].rows[0],
            vec![json!(0), json!("CITES"), json!(0), json!(1), json!(0.5)]
        );
    }

    #[test]
    fn other_columns_keep_their_values() {
        let answer = J::parse(r#"{"columns":["name","big","nan","m","n"],"rows":[["Ada",{"$type":"integer","value":"9007199254740993"},{"$type":"float","value":"NaN"},{"$type":"map","value":{"$type":"x"}},{"$type":"node","id":"3","labels":["Doc"],"properties":{}}]]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_cypher(&mut out, &answer, &Specs::new(), 100);
        assert_eq!(names(&out, 0), ["name", "big", "nan", "m", "n"]);
        let row = &out.results[0].rows[0];
        assert_eq!(row[0], json!("Ada"));
        assert_eq!(row[1], json!("9007199254740993"));
        assert_eq!(row[2], json!("NaN"));
        assert_eq!(row[3], json!("{\"$type\":\"x\"}"));
        assert!(row[4].as_str().unwrap().contains("\"labels\""));
    }

    #[test]
    fn a_write_without_return() {
        let answer = J::parse(r#"{"columns":[],"rows":[]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_cypher(&mut out, &answer, &Specs::new(), 100);
        assert!(out.results.is_empty());
        assert_eq!(out.log.len(), 1);
    }

    #[test]
    fn candidates_are_numeric_arrays_by_label() {
        let answer = J::parse(r#"{"rows":[{"$id":0,"$label":"Doc","embedding":[0.1,0.2],"tags":["a"],"n":1}],"e":[{"$id":0,"$label":"CITES","$from":0,"$to":1,"v":[1,2]}]}"#).unwrap();
        assert_eq!(
            native_candidates(&answer, None),
            vec![
                (Entity::Node, "Doc".to_string(), "embedding".to_string()),
                (Entity::Edge, "CITES".to_string(), "v".to_string()),
            ]
        );
        // Without `$label`, the request's one label.
        let answer = J::parse(r#"{"rows":[{"$id":0,"embedding":[0.1,0.2]}]}"#).unwrap();
        assert_eq!(
            native_candidates(&answer, Some(&browse_request())),
            vec![(Entity::Node, "Doc".to_string(), "embedding".to_string())]
        );
        let answer = J::parse(r#"{"columns":["n"],"rows":[[{"$type":"node","id":"0","labels":["Doc"],"properties":{"e":[1,2]}}]]}"#).unwrap();
        assert_eq!(
            cypher_candidates(&answer),
            vec![(Entity::Node, "Doc".to_string(), "e".to_string())]
        );
    }

    #[test]
    fn plain_answers() {
        let answer = J::parse(r#"{"ready":true,"mode":"writer"}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_plain(&mut out, &answer, 100);
        assert_eq!(names(&out, 0), ["ready", "mode"]);
        let answer = J::parse(r#"{"uptime_secs":5,"checks":[{"id":"a","status":"pass"},{"id":"b","status":"warn","fix":"x"}]}"#).unwrap();
        let mut out = QueryOutcome::default();
        push_plain(&mut out, &answer, 100);
        // An object with one list of objects: its rows.
        assert_eq!(names(&out, 0), ["id", "status", "fix"]);
        assert_eq!(out.results[0].rows.len(), 2);
    }
}
