//! Weaviate's answers as result rows: gRPC's searches and aggregates,
//! GraphQL's `Get`, `Aggregate` and `Explore`, and REST's.
//!
//! An object is one row: `id`, then `distance`, `certainty` and `score`
//! when the search ranks, then its properties (nested values as JSON text;
//! a cross-reference as its beacons, `[{"beacon": "weaviate://localhost/<C>/<id>"}]`),
//! then any other metadata as `_additional.<key>`, then one column per vector
//! (the default vector is `vector`), marked as vectors so the grid, the cell
//! viewer and the edit scripts know them. A property named like one of those
//! columns shows as `properties.<name>`.
//!
//! Weaviate gives an object's fields sorted by name, so the columns follow
//! the order the query asked for them, else the collection's.

use crate::class::{Class, VectorDef};
use crate::gql::{self, Field};
use crate::grpc::proto as pb;
use crate::search;
use dbine_driver::vector::{self, VectorElement, VectorMeta};
use dbine_driver::{QueryOutcome, ResultColumn};
use dbine_driver_elasticsearch::json::J;
use serde_json::Value;

/// The ranking columns, in their order.
pub const RANKS: &[&str] = &["distance", "certainty", "score"];

/// REST object keys that are neither its id, class, properties nor
/// vectors, shown as `_additional.<key>`.
const REST_EXTRAS: &[&str] = &[
    "creationTimeUnix",
    "lastUpdateTimeUnix",
    "tenant",
    "additional",
];

/// An object as a row: its parts, from a GraphQL `Get` or from REST.
#[derive(Default)]
struct Object<'a> {
    id: Option<&'a J>,
    class: Option<String>,
    props: Vec<(&'a str, &'a J)>,
    ranks: Vec<(&'static str, &'a J)>,
    extras: Vec<(&'a str, &'a J)>,
    /// `""`: the default vector.
    vectors: Vec<(&'a str, &'a J)>,
}

fn from_graphql(item: &J) -> Object<'_> {
    let mut o = Object::default();
    let Some(fields) = item.as_obj() else {
        return o;
    };
    for (k, v) in fields {
        if k != "_additional" {
            o.props.push((k, v));
            continue;
        }
        for (ak, av) in v.as_obj().map(Vec::as_slice).unwrap_or_default() {
            match ak.as_str() {
                "id" => o.id = Some(av),
                "vector" => o.vectors.push(("", av)),
                "vectors" => {
                    for (n, x) in av.as_obj().map(Vec::as_slice).unwrap_or_default() {
                        o.vectors.push((n, x));
                    }
                }
                other => match RANKS.iter().find(|r| **r == other) {
                    Some(r) => o.ranks.push((r, av)),
                    None => o.extras.push((ak, av)),
                },
            }
        }
    }
    o
}

fn from_rest(item: &J) -> Object<'_> {
    let mut o = Object {
        id: item.get("id"),
        class: item.get("class").map(J::text),
        ..Default::default()
    };
    for (k, v) in item.as_obj().map(Vec::as_slice).unwrap_or_default() {
        match k.as_str() {
            "properties" => {
                for (pk, pv) in v.as_obj().map(Vec::as_slice).unwrap_or_default() {
                    o.props.push((pk, pv));
                }
            }
            "vector" if !matches!(v, J::Null) => o.vectors.push(("", v)),
            "vectors" => {
                for (n, x) in v.as_obj().map(Vec::as_slice).unwrap_or_default() {
                    o.vectors.push((n, x));
                }
            }
            k if REST_EXTRAS.contains(&k) && !matches!(v, J::Null) => o.extras.push((k, v)),
            _ => {}
        }
    }
    o
}

/// A data object of REST: it has its class and id.
fn is_object(v: &J) -> bool {
    v.get("class").is_some() && v.get("id").is_some()
}

/// The order a query asked for a collection's fields: its properties, its
/// `_additional` fields, its named vectors.
#[derive(Default)]
struct Asked<'a> {
    props: Vec<&'a str>,
    extras: Vec<&'a str>,
    vectors: Vec<&'a str>,
}

fn asked(f: &Field) -> Asked<'_> {
    let mut a = Asked::default();
    for x in f.fields() {
        if x.name != "_additional" {
            a.props.push(x.key());
            continue;
        }
        for y in x.fields() {
            if y.name == "vectors" {
                a.vectors.extend(y.fields().iter().map(|z| z.key()));
            } else {
                a.extras.push(y.key());
            }
        }
    }
    a
}

/// `names` ordered: first those in `asked`, then those in `known`, then
/// the rest as they came.
fn ordered(names: Vec<String>, asked: &[&str], known: &[&str]) -> Vec<String> {
    let rank = |n: &String| {
        asked
            .iter()
            .position(|a| a == n)
            .map(|p| (0, p))
            .or_else(|| known.iter().position(|k| k == n).map(|p| (1, p)))
            .unwrap_or((2, 0))
    };
    let mut v: Vec<(usize, String)> = names.into_iter().enumerate().collect();
    v.sort_by_key(|(i, n)| {
        let (g, p) = rank(n);
        (g, p, *i)
    });
    v.into_iter().map(|(_, n)| n).collect()
}

fn push_unique(list: &mut Vec<String>, name: &str) {
    if !list.iter().any(|n| n == name) {
        list.push(name.to_string());
    }
}

/// A JSON value's type, in Weaviate's words.
fn observed(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "number",
        J::Num(_) => "int",
        J::Str(_) => "text",
        J::Arr(_) => "array",
        J::Obj(_) => "object",
    }
}

fn plain(name: &str, type_name: &str) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        type_name: type_name.to_string(),
        vector: None,
    }
}

/// The type a vector column shows: `vector(4)`, `multivector(128)`.
pub fn vector_type(multi: bool, dims: Option<u32>) -> String {
    let kind = if multi { "multivector" } else { "vector" };
    match dims {
        Some(d) => format!("{kind}({d})"),
        None => kind.to_string(),
    }
}

/// Several vectors per object: a list of lists.
fn is_multi(v: &J) -> bool {
    v.as_arr()
        .is_some_and(|a| a.first().is_some_and(|x| matches!(x, J::Arr(_))))
}

/// A vector's size: its length, or its inner vectors' for several.
fn dims_of(v: &J, multi: bool) -> Option<u32> {
    let a = v.as_arr()?;
    let a = if multi { a.first()?.as_arr()? } else { a };
    u32::try_from(a.len()).ok()
}

/// A vector column: dense ones marked with their size, several vectors per
/// object as text.
fn vector_column(name: &str, def: Option<&VectorDef>, sample: Option<&J>) -> ResultColumn {
    let multi = def.map(|d| d.multi).unwrap_or(false) || sample.is_some_and(is_multi);
    let dims = sample.and_then(|s| dims_of(s, multi));
    ResultColumn {
        name: name.to_string(),
        type_name: vector_type(multi, dims),
        vector: (!multi).then(|| VectorMeta::dense(dims, VectorElement::F32)),
    }
}

/// A dense vector as the canonical JSON array text; anything else as JSON.
fn vector_cell(v: &J) -> Value {
    if matches!(v, J::Null) {
        return Value::Null;
    }
    let numbers: Option<Vec<f64>> = v.as_arr().and_then(|a| {
        a.iter()
            .map(|x| match x {
                J::Num(n) => n.as_f64(),
                _ => None,
            })
            .collect()
    });
    match numbers {
        Some(n) => vector::json(n),
        None => Value::String(v.compact()),
    }
}

/// A ranking value: Weaviate gives `score` as text.
fn rank_cell(v: &J) -> Value {
    match v {
        J::Str(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .map_or_else(|| Value::String(s.clone()), dbine_driver::json_f64),
        other => other.cell(),
    }
}

/// A cross-reference as GraphQL gives it (`__typename` and
/// `_additional.id` of each object) written as its beacons, which is how
/// REST gives it and writes take it. Anything else stays as it is.
pub fn beacons(v: &J) -> Option<J> {
    let items = v.as_arr()?;
    let mut out = Vec::new();
    for i in items {
        let class = i.get("__typename")?.as_str()?;
        let id = i.at(&["_additional", "id"])?.as_str()?;
        out.push(J::Obj(vec![(
            "beacon".into(),
            J::Str(format!("weaviate://localhost/{class}/{id}")),
        )]));
    }
    Some(J::Arr(out))
}

/// Rows of objects: `class` (when several), `id`, ranks, properties,
/// `_additional.<key>`, vectors.
fn push_objects(
    out: &mut QueryOutcome,
    objects: &[Object],
    class: Option<&Class>,
    asked: &Asked,
    max_rows: usize,
) {
    let mut seen_classes: Vec<String> = Vec::new();
    for o in objects {
        if let Some(c) = &o.class {
            push_unique(&mut seen_classes, c);
        }
    }
    let show_class = seen_classes.len() > 1;
    let has_id = objects.iter().any(|o| o.id.is_some());
    let ranks: Vec<&str> = RANKS
        .iter()
        .copied()
        .filter(|r| objects.iter().any(|o| o.ranks.iter().any(|(n, _)| n == r)))
        .collect();
    let (mut props, mut extras, mut vectors) = (Vec::new(), Vec::new(), Vec::new());
    for o in objects {
        for (k, _) in &o.props {
            push_unique(&mut props, k);
        }
        for (k, _) in &o.extras {
            push_unique(&mut extras, k);
        }
        for (k, _) in &o.vectors {
            push_unique(&mut vectors, k);
        }
    }
    let known_props: Vec<&str> = class
        .map(|c| c.properties.iter().map(|p| p.name.as_str()).collect())
        .unwrap_or_default();
    let known_vectors: Vec<&str> = class
        .map(|c| c.vectors.iter().map(|v| v.name.as_str()).collect())
        .unwrap_or_default();
    let props = ordered(props, &asked.props, &known_props);
    let extras = ordered(extras, &asked.extras, &[]);
    let vectors = ordered(vectors, &asked.vectors, &known_vectors);
    let vector_col = |n: &str| {
        if n.is_empty() {
            "vector".to_string()
        } else {
            n.to_string()
        }
    };
    let mut reserved: Vec<String> = vec!["id".into()];
    if show_class {
        reserved.push("class".into());
    }
    reserved.extend(ranks.iter().map(|r| r.to_string()));
    reserved.extend(vectors.iter().map(|v| vector_col(v)));
    let prop_def = |k: &str| class.and_then(|c| c.properties.iter().find(|p| p.name == k));

    let mut columns = Vec::new();
    if show_class {
        columns.push(plain("class", "text"));
    }
    if has_id {
        columns.push(plain("id", "uuid"));
    }
    for r in &ranks {
        columns.push(plain(r, "float"));
    }
    for k in &props {
        let name = if reserved.contains(k) {
            format!("properties.{k}")
        } else {
            k.clone()
        };
        let type_name = match prop_def(k) {
            Some(p) => p.type_name(),
            None => objects
                .iter()
                .filter_map(|o| {
                    o.props
                        .iter()
                        .find(|(n, _)| n == k)
                        .map(|(_, v)| observed(v))
                })
                .find(|t| !t.is_empty())
                .unwrap_or("")
                .to_string(),
        };
        columns.push(plain(&name, &type_name));
    }
    for k in &extras {
        let t = objects
            .iter()
            .filter_map(|o| {
                o.extras
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| observed(v))
            })
            .find(|t| !t.is_empty())
            .unwrap_or("");
        columns.push(plain(&format!("_additional.{k}"), t));
    }
    for n in &vectors {
        let def = class.and_then(|c| c.vectors.iter().find(|v| &v.name == n));
        let sample = objects.iter().find_map(|o| {
            o.vectors
                .iter()
                .find(|(x, v)| x == n && !matches!(v, J::Null))
                .map(|(_, v)| *v)
        });
        columns.push(vector_column(&vector_col(n), def, sample));
    }
    out.begin_result(columns);
    for o in objects {
        let mut row = Vec::new();
        if show_class {
            row.push(o.class.clone().map_or(Value::Null, Value::String));
        }
        if has_id {
            row.push(o.id.map(J::cell).unwrap_or_default());
        }
        for r in &ranks {
            row.push(
                o.ranks
                    .iter()
                    .find(|(n, _)| n == r)
                    .map(|(_, v)| rank_cell(v))
                    .unwrap_or_default(),
            );
        }
        for k in &props {
            let v = o.props.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
            row.push(match v {
                Some(v) => beacons(v).map_or_else(|| v.cell(), |b| b.cell()),
                None => Value::Null,
            });
        }
        for k in &extras {
            row.push(
                o.extras
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.cell())
                    .unwrap_or_default(),
            );
        }
        for n in &vectors {
            row.push(
                o.vectors
                    .iter()
                    .find(|(x, _)| x == n)
                    .map(|(_, v)| vector_cell(v))
                    .unwrap_or_default(),
            );
        }
        out.push_row(row, max_rows);
    }
}

/// Every leaf of `v` with its dotted path (arrays are leaves).
fn flatten<'a>(prefix: &str, v: &'a J, out: &mut Vec<(String, &'a J)>) {
    match v {
        J::Obj(o) if !o.is_empty() => {
            for (k, x) in o {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&path, x, out);
            }
        }
        other => out.push((prefix.to_string(), other)),
    }
}

/// The dotted paths of a selection's leaves, in its order.
fn selection_paths(prefix: &str, f: &Field, out: &mut Vec<String>) {
    for x in f.fields() {
        let path = if prefix.is_empty() {
            x.key().to_string()
        } else {
            format!("{prefix}.{}", x.key())
        };
        if x.selection.is_some() {
            out.push(path.clone());
            selection_paths(&path, x, out);
        } else {
            out.push(path);
        }
    }
}

/// Rows with each nested key as a dotted column (aggregates, Explore, any
/// other answer).
fn push_flat(out: &mut QueryOutcome, items: &[J], sel: Option<&Field>, max_rows: usize) {
    let rows: Vec<Vec<(String, &J)>> = items
        .iter()
        .map(|i| {
            let mut leaves = Vec::new();
            flatten("", i, &mut leaves);
            leaves
        })
        .collect();
    let mut keys: Vec<String> = Vec::new();
    for r in &rows {
        for (k, _) in r {
            push_unique(&mut keys, k);
        }
    }
    let mut paths = Vec::new();
    if let Some(f) = sel {
        selection_paths("", f, &mut paths);
    }
    let asked: Vec<&str> = paths.iter().map(String::as_str).collect();
    let keys = ordered(keys, &asked, &[]);
    let columns = keys
        .iter()
        .map(|k| {
            let t = rows
                .iter()
                .filter_map(|r| r.iter().find(|(n, _)| n == k).map(|(_, v)| observed(v)))
                .find(|t| !t.is_empty())
                .unwrap_or("");
            plain(if k.is_empty() { "value" } else { k }, t)
        })
        .collect();
    out.begin_result(columns);
    for r in &rows {
        out.push_row(
            keys.iter()
                .map(|k| {
                    r.iter()
                        .find(|(n, _)| n == k)
                        .map(|(_, v)| v.cell())
                        .unwrap_or_default()
                })
                .collect(),
            max_rows,
        );
    }
}

/// Rows of plain objects: their keys as columns, nested values as JSON.
fn push_plain(out: &mut QueryOutcome, items: &[J], max_rows: usize) {
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for i in items {
        for (k, v) in i.as_obj().map(Vec::as_slice).unwrap_or_default() {
            match keys.iter_mut().find(|(n, _)| n == k) {
                Some((_, t)) if t.is_empty() => *t = observed(v),
                Some(_) => {}
                None => keys.push((k.clone(), observed(v))),
            }
        }
    }
    out.begin_result(keys.iter().map(|(k, t)| plain(k, t)).collect());
    for i in items {
        out.push_row(
            keys.iter()
                .map(|(k, _)| i.get(k).map(J::cell).unwrap_or_default())
                .collect(),
            max_rows,
        );
    }
}

/// The fields a query asked for under a top field (`Get`, `Aggregate`…),
/// by their key.
fn children<'a>(f: Option<&'a Field>, key: &str) -> Option<&'a Field> {
    f?.fields().into_iter().find(|x| x.key() == key)
}

/// Pushes a GraphQL answer's `data`. `defs`: the query, for the order of
/// its fields.
pub fn push_graphql(
    out: &mut QueryOutcome,
    data: &J,
    defs: Option<&[gql::Definition]>,
    classes: &[Class],
    max_rows: usize,
) {
    let tops: Vec<&Field> = defs
        .and_then(|d| gql::operations(d).next())
        .map(|(_, d)| gql::fields_of(&d.selection))
        .unwrap_or_default();
    let Some(entries) = data.as_obj() else {
        return;
    };
    let keys = ordered(
        entries.iter().map(|(k, _)| k.clone()).collect(),
        &tops.iter().map(|f| f.key()).collect::<Vec<_>>(),
        &[],
    );
    for key in keys {
        let Some(value) = data.get(&key) else {
            continue;
        };
        let top = tops.iter().copied().find(|f| f.key() == key);
        let name = top.map_or(key.as_str(), |f| f.name.as_str());
        match (name, value) {
            ("Get" | "Aggregate", J::Obj(per_class)) => {
                let asked_order: Vec<&str> = top
                    .map(|f| f.fields().iter().map(|x| x.key()).collect())
                    .unwrap_or_default();
                let class_keys = ordered(
                    per_class.iter().map(|(k, _)| k.clone()).collect(),
                    &asked_order,
                    &[],
                );
                for ck in class_keys {
                    let Some(J::Arr(items)) = value.get(&ck) else {
                        continue;
                    };
                    let sel = children(top, &ck);
                    if name == "Aggregate" {
                        push_flat(out, items, sel, max_rows);
                        continue;
                    }
                    let class_name = sel.map_or(ck.as_str(), |f| f.name.as_str());
                    let class = classes.iter().find(|c| c.name == class_name);
                    let objects: Vec<Object> = items.iter().map(from_graphql).collect();
                    let a = sel.map(asked).unwrap_or_default();
                    push_objects(out, &objects, class, &a, max_rows);
                }
            }
            (_, J::Arr(items)) => push_flat(out, items, top, max_rows),
            (_, J::Null) => {}
            (_, other) => push_flat(out, std::slice::from_ref(other), top, max_rows),
        }
    }
}

/// The order a search asked for an object's parts: its properties (the
/// plain ones, the nested objects, the references), its named vectors.
fn asked_search(req: &pb::SearchRequest) -> (Vec<String>, Vec<String>) {
    let mut props: Vec<String> = Vec::new();
    if let Some(p) = &req.properties {
        for n in p
            .non_ref_properties
            .iter()
            .chain(p.object_properties.iter().map(|o| &o.prop_name))
            .chain(p.ref_properties.iter().map(|r| &r.reference_property))
        {
            push_unique(&mut props, n);
        }
    }
    let vectors = req
        .metadata
        .as_ref()
        .map(|m| m.vectors.clone())
        .unwrap_or_default();
    (props, vectors)
}

/// Pushes a gRPC search's answer: one row per object as `Get` gives them
/// (see [`push_objects`]); grouped, each object with its group's name
/// (`_additional.group`). `class`: the searched collection (an alias's
/// own), for the order and the types of its columns.
pub fn push_search(
    out: &mut QueryOutcome,
    reply: &pb::SearchReply,
    req: &pb::SearchRequest,
    class: Option<&Class>,
    max_rows: usize,
) {
    let mut items: Vec<J> = reply.results.iter().map(search::graphql_item).collect();
    for g in &reply.group_by_results {
        for o in &g.objects {
            let mut item = search::graphql_item(o);
            if let J::Obj(fields) = &mut item {
                if let Some((_, J::Obj(add))) = fields.iter_mut().find(|(k, _)| k == "_additional")
                {
                    add.push(("group".into(), J::Str(g.name.clone())));
                }
            }
            items.push(item);
        }
    }
    let (props, vectors) = asked_search(req);
    let asked = Asked {
        props: props.iter().map(String::as_str).collect(),
        extras: vec!["group"],
        vectors: vectors.iter().map(String::as_str).collect(),
    };
    let objects: Vec<Object> = items.iter().map(from_graphql).collect();
    push_objects(out, &objects, class, &asked, max_rows);
    let grouped = reply
        .generative_grouped_results
        .as_ref()
        .and_then(|g| g.values.first())
        .map(|v| v.result.clone())
        .filter(|t| !t.is_empty());
    if let Some(text) = grouped {
        out.info(format!("Respuesta generada para todo el resultado: {text}"));
    }
}

/// An aggregate's statistics of one property: what its kind gives
/// (`count`, `mean`… for numbers, `topOccurences` for texts…).
fn stats_j(a: &J) -> Option<(String, J)> {
    let property = a.get("property")?.as_str()?.to_string();
    let stats = a
        .as_obj()?
        .iter()
        .find(|(k, _)| k != "property")
        .map(|(_, v)| v.clone())
        .unwrap_or(J::Obj(Vec::new()));
    Some((property, stats))
}

/// One aggregate (the whole collection's, or a group's) as a row's JSON:
/// `groupedBy` (its path and value), `meta.count` and each property's
/// statistics.
fn aggregate_item(g: &J) -> J {
    let mut o: Vec<(String, J)> = Vec::new();
    if let Some(by) = g.get("groupedBy") {
        let value = by
            .as_obj()
            .and_then(|b| b.iter().find(|(k, _)| k != "path"))
            .map(|(_, v)| v.clone())
            .unwrap_or(J::Null);
        o.push((
            "groupedBy".into(),
            J::Obj(vec![
                ("path".into(), by.get("path").cloned().unwrap_or(J::Null)),
                ("value".into(), value),
            ]),
        ));
    }
    if let Some(n) = g.get("objectsCount") {
        o.push(("meta".into(), J::Obj(vec![("count".into(), n.clone())])));
    }
    for a in g
        .at(&["aggregations", "aggregations"])
        .and_then(J::as_arr)
        .unwrap_or_default()
    {
        if let Some((p, stats)) = stats_j(a) {
            o.push((p, stats));
        }
    }
    J::Obj(o)
}

/// Pushes a gRPC aggregate's answer as GraphQL's `Aggregate` shows it: one
/// row, or one per group, each statistic its dotted column.
pub fn push_aggregate(out: &mut QueryOutcome, reply: &pb::AggregateReply, max_rows: usize) {
    let j = J::parse(&crate::grpc::json::to_numbers(
        "weaviate.v1.AggregateReply",
        reply,
    ))
    .unwrap_or(J::Null);
    let items: Vec<J> = if let Some(single) = j.get("singleResult") {
        vec![aggregate_item(single)]
    } else {
        j.at(&["groupedResults", "groups"])
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(aggregate_item)
            .collect()
    };
    push_flat(out, &items, None, max_rows);
}

/// An object of REST's search API (`POST /v1/search/<C>/…`): its id, its
/// properties and references, its `metadata` (ranks, times).
fn from_rest_search(item: &J) -> Object<'_> {
    let mut o = Object {
        id: item.get("id"),
        ..Default::default()
    };
    for key in ["properties", "references"] {
        for (k, v) in item
            .get(key)
            .and_then(J::as_obj)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            o.props.push((k, v));
        }
    }
    for (k, v) in item
        .get("metadata")
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        match RANKS.iter().find(|r| **r == k.as_str()) {
            Some(r) => o.ranks.push((r, v)),
            None => o.extras.push((k, v)),
        }
    }
    o
}

/// Pushes a REST answer.
pub fn push_rest(out: &mut QueryOutcome, answer: &J, classes: &[Class], max_rows: usize) {
    let class_of = |items: &[J]| {
        let first = items.first().and_then(|i| i.get("class")).map(J::text);
        first
            .filter(|f| {
                items
                    .iter()
                    .all(|i| i.get("class").map(J::text).as_ref() == Some(f))
            })
            .and_then(|f| classes.iter().find(|c| c.name == f))
    };
    match answer {
        J::Obj(o) => {
            // REST's search API: `{"results": [{id, properties, metadata}], "tookMs"}`.
            if let Some(items) = answer
                .get("results")
                .and_then(J::as_arr)
                .filter(|a| a.iter().all(|i| i.get("id").is_some()))
            {
                let objs: Vec<Object> = items.iter().map(from_rest_search).collect();
                return push_objects(out, &objs, None, &Asked::default(), max_rows);
            }
            if let Some(items) = answer.get("objects").and_then(J::as_arr) {
                let objs: Vec<Object> = items.iter().map(from_rest).collect();
                return push_objects(out, &objs, class_of(items), &Asked::default(), max_rows);
            }
            if is_object(answer) {
                let one = std::slice::from_ref(answer);
                let objs: Vec<Object> = one.iter().map(from_rest).collect();
                return push_objects(out, &objs, class_of(one), &Asked::default(), max_rows);
            }
            // One list of objects (`classes`, `nodes`…) and nothing else.
            let lists: Vec<&[J]> = o
                .iter()
                .filter_map(|(_, v)| v.as_arr())
                .filter(|a| a.iter().all(|x| x.as_obj().is_some()))
                .collect();
            if o.len() == 1 && lists.len() == 1 {
                return push_plain(out, lists[0], max_rows);
            }
            push_plain(out, std::slice::from_ref(answer), max_rows);
        }
        J::Arr(items) => {
            if !items.is_empty() && items.iter().all(is_object) {
                let objs: Vec<Object> = items.iter().map(from_rest).collect();
                push_objects(out, &objs, class_of(items), &Asked::default(), max_rows);
            } else if items.iter().all(|i| i.as_obj().is_some()) {
                push_plain(out, items, max_rows);
            } else {
                out.begin_result(vec![plain("value", "")]);
                for i in items {
                    out.push_row(vec![i.cell()], max_rows);
                }
            }
        }
        J::Null => {}
        J::Str(s) if s.trim().is_empty() => {}
        other => out.info(other.text()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::tests::article;
    use serde_json::json;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn names(c: &[ResultColumn]) -> Vec<&str> {
        c.iter().map(|c| c.name.as_str()).collect()
    }

    fn graphql(query: &str, data: &str, classes: &[Class]) -> QueryOutcome {
        let defs = gql::parse(query).unwrap();
        let mut out = QueryOutcome::default();
        push_graphql(&mut out, &j(data), Some(&defs), classes, 100);
        out
    }

    #[test]
    fn a_get_gives_one_row_per_object_in_the_order_asked() {
        let out = graphql(
            r#"{ Get { Article(nearVector: {vector: [1, 0]}) {
                 title n by { __typename ... on Author { _additional { id } } } price
                 _additional { id distance creationTimeUnix vectors { text colbert } } } } }"#,
            r#"{"Get":{"Article":[
              {"_additional":{"creationTimeUnix":"1795929370940","distance":0.25,"id":"00000000-0000-0000-0000-000000000001",
                              "vectors":{"colbert":[[1,0],[0,1]],"text":[0.5,1]}},
               "by":[{"__typename":"Author","_additional":{"id":"00000000-0000-0000-0000-0000000000a1"}}],
               "n":3,"price":null,"title":"uno"},
              {"_additional":{"creationTimeUnix":"1795929370941","distance":0.5,"id":"00000000-0000-0000-0000-000000000002",
                              "vectors":{"colbert":null,"text":[0,1]}},
               "by":null,"n":null,"price":2.5,"title":"dos"}]}}"#,
            &[article()],
        );
        assert_eq!(out.results.len(), 1);
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            [
                "id",
                "distance",
                "title",
                "n",
                "by",
                "price",
                "_additional.creationTimeUnix",
                "text",
                "colbert"
            ]
        );
        let col = |n: &str| r.columns.iter().find(|c| c.name == n).unwrap();
        assert_eq!(col("id").type_name, "uuid");
        assert_eq!(col("title").type_name, "text");
        assert_eq!(col("by").type_name, "Author, Editor");
        assert_eq!(col("distance").type_name, "float");
        assert_eq!(
            col("text").vector,
            Some(VectorMeta::dense(Some(2), VectorElement::F32))
        );
        assert_eq!(col("text").type_name, "vector(2)");
        // Several vectors per object: JSON text, not one vector.
        assert_eq!(col("colbert").vector, None);
        assert_eq!(col("colbert").type_name, "multivector(2)");
        let row = &r.rows[0];
        assert_eq!(row[0], json!("00000000-0000-0000-0000-000000000001"));
        assert_eq!(row[1], json!(0.25));
        assert_eq!(row[2], json!("uno"));
        // A reference is its beacons.
        assert_eq!(
            row[4],
            json!(
                r#"[{"beacon":"weaviate://localhost/Author/00000000-0000-0000-0000-0000000000a1"}]"#
            )
        );
        assert_eq!(row[7], json!("[0.5,1]"));
        assert_eq!(row[8], json!("[[1,0],[0,1]]"));
        assert_eq!(r.rows[1][8], Value::Null);
    }

    #[test]
    fn scores_are_numbers_and_names_stay_apart() {
        let out = graphql(
            "{ Get { Doc(bm25: {query: \"x\"}) { score vector _additional { id score explainScore vector } } } }",
            r#"{"Get":{"Doc":[{"_additional":{"explainScore":"BM25F","id":"00000000-0000-0000-0000-000000000003","score":"0.27725887","vector":[1,2,3]},"score":7,"vector":1}]}}"#,
            &[],
        );
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            [
                "id",
                "score",
                "properties.score",
                "properties.vector",
                "_additional.explainScore",
                "vector"
            ]
        );
        assert_eq!(r.rows[0][1], json!(0.27725887));
        assert_eq!(r.rows[0][2], json!(7));
        assert_eq!(
            r.columns[5].vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
    }

    #[test]
    fn without_the_query_the_collections_order() {
        let mut out = QueryOutcome::default();
        push_graphql(
            &mut out,
            &j(
                r#"{"Get":{"Article":[{"_additional":{"id":"00000000-0000-0000-0000-000000000001"},"n":1,"tags":["x"],"title":"a","zz":true}]}}"#,
            ),
            None,
            &[article()],
            100,
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["id", "title", "n", "tags", "zz"]
        );
        assert_eq!(out.results[0].rows[0][3], json!("[\"x\"]"));
        assert_eq!(out.results[0].columns[4].type_name, "boolean");
    }

    #[test]
    fn aggregates_and_explore_are_flat() {
        let out = graphql(
            "{ Aggregate { Article(groupBy: [\"n\"]) { groupedBy { value path } meta { count } title { topOccurrences { value occurs } } } } }",
            r#"{"Aggregate":{"Article":[
                {"groupedBy":{"path":["n"],"value":"2"},"meta":{"count":1},"title":{"topOccurrences":[{"occurs":1,"value":"a"}]}},
                {"groupedBy":{"path":["n"],"value":"1"},"meta":{"count":4},"title":{"topOccurrences":[]}}]}}"#,
            &[],
        );
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            [
                "groupedBy.value",
                "groupedBy.path",
                "meta.count",
                "title.topOccurrences"
            ]
        );
        assert_eq!(r.rows[1][2], json!(4));
        assert_eq!(r.rows[0][1], json!("[\"n\"]"));
        let out = graphql(
            "{ Explore(nearVector: {vector: [1]}) { className beacon distance } }",
            r#"{"Explore":[{"beacon":"weaviate://localhost/A/1","className":"A","distance":0.1}]}"#,
            &[],
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["className", "beacon", "distance"]
        );
        // Two collections in one Get: one result each; a null one is skipped.
        let out = graphql(
            "{ Get { A { x } B { y } C { z } } }",
            r#"{"Get":{"A":[{"x":1}],"B":[],"C":null}}"#,
            &[],
        );
        assert_eq!(out.results.len(), 2);
        assert_eq!(names(&out.results[0].columns), ["x"]);
    }

    #[test]
    fn rest_objects_schema_and_the_rest() {
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(r#"{"deprecations":[],"objects":[
                {"class":"Article","creationTimeUnix":1795929370940,"id":"00000000-0000-0000-0000-000000000001","lastUpdateTimeUnix":1795929370940,
                 "properties":{"n":1,"title":"uno"},"vectorWeights":null,"vectors":{"image":[1,0,0],"text":[0.1,0.2]}},
                {"class":"Article","id":"00000000-0000-0000-0000-000000000002","properties":{"title":"dos","extra":[1]},"tenant":"acme"}],
               "totalResults":2}"#),
            &[article()],
            100,
        );
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            [
                "id",
                "title",
                "n",
                "extra",
                "_additional.creationTimeUnix",
                "_additional.lastUpdateTimeUnix",
                "_additional.tenant",
                "text",
                "image"
            ]
        );
        assert_eq!(r.rows[1][3], json!("[1]"));
        assert_eq!(r.rows[1][6], json!("acme"));
        assert!(r.columns[8].vector.is_some());
        // Objects of several collections say which.
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(
                r#"{"objects":[{"class":"A","id":"1","properties":{}},{"class":"B","id":"2","vector":[1,2]}]}"#,
            ),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["class", "id", "vector"]);
        // One object.
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(r#"{"class":"A","id":"1","properties":{"x":"y"}}"#),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["id", "x"]);
        // The schema: a row per collection.
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(r#"{"classes":[{"class":"A","properties":[]},{"class":"B","description":"d"}]}"#),
            &[],
            100,
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["class", "properties", "description"]
        );
        assert_eq!(out.results[0].rows.len(), 2);
        // Tenants, nodes: a list of objects; scalars; text.
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(r#"[{"name":"t1","activityStatus":"HOT"},{"name":"t2"}]"#),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["name", "activityStatus"]);
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(r#"{"nodes":[{"name":"node1","status":"HEALTHY"}]}"#),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["name", "status"]);
        let mut out = QueryOutcome::default();
        push_rest(&mut out, &J::Str("ok".into()), &[], 100);
        assert!(out.results.is_empty());
        assert_eq!(out.log.len(), 1);
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(r#"{"version":"1.41.0","hostname":"x"}"#),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["version", "hostname"]);
    }

    #[test]
    fn max_rows_bounds_what_is_kept() {
        let mut out = QueryOutcome::default();
        push_rest(
            &mut out,
            &j(
                r#"{"objects":[{"class":"A","id":"1"},{"class":"A","id":"2"},{"class":"A","id":"3"}]}"#,
            ),
            &[],
            2,
        );
        assert_eq!(out.results[0].rows.len(), 2);
    }
}
