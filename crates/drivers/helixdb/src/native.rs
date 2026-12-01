//! Native queries (the v2 operation tree) that this driver writes: the
//! request envelope, label sources, predicates and the console text.
//!
//! A request is `{"request_type": "read"|"write", "query_name": …,
//! "query": {"read"|"write": {"entries": [{"query": {"name": …, "root":
//! <operation>}}], "returns": [names]}}}`. Each operation is one
//! externally tagged object whose predecessor sits under `input`.

use dbine_driver_elasticsearch::json::J;

/// Whether an element is a node or an edge: HelixDB numbers them apart
/// and names their operations apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Entity {
    Node,
    Edge,
}

impl Entity {
    /// Its object kind in the tree.
    pub fn kind(self) -> &'static str {
        match self {
            Entity::Node => crate::LABEL,
            Entity::Edge => crate::EDGE,
        }
    }

    pub fn of_kind(kind: &str) -> Entity {
        if kind == crate::EDGE {
            Entity::Edge
        } else {
            Entity::Node
        }
    }

    /// `nodes` / `edges`, the operations' own spelling.
    pub fn plural(self) -> &'static str {
        match self {
            Entity::Node => "nodes",
            Entity::Edge => "edges",
        }
    }

    /// `node` / `edge`, as index specs spell it (`node_vector`…).
    pub fn singular(self) -> &'static str {
        match self {
            Entity::Node => "node",
            Entity::Edge => "edge",
        }
    }
}

/// An object from `(key, value)` pairs, in that order.
pub fn obj<const N: usize>(pairs: [(&str, J); N]) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

pub fn s(text: &str) -> J {
    J::Str(text.to_string())
}

pub fn n(v: u64) -> J {
    J::Num(v.into())
}

/// `{"property": name}`: an expression reading a property (`$id`,
/// `$label` and the other system names included).
pub fn property(name: &str) -> J {
    obj([("property", s(name))])
}

/// `{"constant": <tagged>}`.
pub fn constant(tagged: J) -> J {
    obj([("constant", tagged)])
}

/// `{op: {"left": …, "right": …}}`: `eq`, `neq`, `gt`, `gte`, `lt`, `lte`.
pub fn compare(op: &str, left: J, right: J) -> J {
    obj([(op, obj([("left", left), ("right", right)]))])
}

/// The predicate `$label = label`.
pub fn label_is(label: &str) -> J {
    compare(
        "eq",
        property("$label"),
        constant(obj([("string", s(label))])),
    )
}

/// `{"and": {"predicates": […]}}`, or the one predicate alone.
pub fn and(mut predicates: Vec<J>) -> J {
    if predicates.len() == 1 {
        return predicates.remove(0);
    }
    obj([("and", obj([("predicates", J::Arr(predicates))]))])
}

pub fn or(mut predicates: Vec<J>) -> J {
    if predicates.len() == 1 {
        return predicates.remove(0);
    }
    obj([("or", obj([("predicates", J::Arr(predicates))]))])
}

pub fn not(predicate: J) -> J {
    obj([("not", obj([("predicate", predicate)]))])
}

/// The elements of `entity` with `label` (a label scan, through the
/// label's own membership set).
pub fn of_label(entity: Entity, label: &str) -> J {
    where_(entity, label_is(label))
}

/// `nodes_where` / `edges_where` with `predicate`.
pub fn where_(entity: Entity, predicate: J) -> J {
    let op = match entity {
        Entity::Node => "nodes_where",
        Entity::Edge => "edges_where",
    };
    obj([(op, obj([("predicate", predicate)]))])
}

/// The elements with these ids.
pub fn by_ids(entity: Entity, ids: &[u64]) -> J {
    obj([(
        entity.plural(),
        obj([(
            "reference",
            obj([("ids", J::Arr(ids.iter().map(|i| n(*i)).collect()))]),
        )]),
    )])
}

/// `{op: {"input": input, …rest}}`.
pub fn step(op: &str, input: J, rest: Vec<(&str, J)>) -> J {
    let mut fields = vec![("input".to_string(), input)];
    fields.extend(rest.into_iter().map(|(k, v)| (k.to_string(), v)));
    J::Obj(vec![(op.to_string(), J::Obj(fields))])
}

/// `{"literal": n}`: a stream bound.
pub fn literal(v: u64) -> J {
    obj([("literal", n(v))])
}

pub fn limit(input: J, count: u64) -> J {
    step("limit", input, vec![("count", literal(count))])
}

/// Every property of each element, with `$id` and `$label` (and, for
/// edges, `$from` and `$to`).
pub fn all_properties(entity: Entity, input: J) -> J {
    match entity {
        Entity::Node => step("value_map", input, vec![]),
        Entity::Edge => step("edge_properties", input, vec![]),
    }
}

/// A request of one or more named entries, returning all of them.
pub fn request(write: bool, name: &str, entries: Vec<(&str, J)>) -> J {
    let kind = if write { "write" } else { "read" };
    let returns = J::Arr(entries.iter().map(|(n, _)| s(n)).collect());
    let entries = J::Arr(
        entries
            .into_iter()
            .map(|(n, root)| obj([("query", obj([("name", s(n)), ("root", root)]))]))
            .collect(),
    );
    obj([
        ("request_type", s(kind)),
        ("query_name", s(name)),
        (
            "query",
            obj([(kind, obj([("entries", entries), ("returns", returns)]))]),
        ),
    ])
}

/// The console text of a native request: `POST /v2/query` and its body.
pub fn console_text(request: &J) -> String {
    format!("POST /v2/query\n{}", request.pretty())
}

/// The roots of a request's entries (inside `for_each` bodies too), with
/// their names.
#[cfg(test)]
pub fn entries(request: &J) -> Vec<(Option<String>, &J)> {
    fn walk<'a>(list: &'a [J], out: &mut Vec<(Option<String>, &'a J)>) {
        for e in list {
            if let Some(q) = e.get("query") {
                if let Some(root) = q.get("root") {
                    out.push((q.get("name").map(J::text), root));
                }
            } else if let Some(body) = e.at(&["for_each", "body"]).and_then(J::as_arr) {
                walk(body, out);
            }
        }
    }
    let mut out = Vec::new();
    for kind in ["read", "write"] {
        if let Some(list) = request.at(&["query", kind, "entries"]).and_then(J::as_arr) {
            walk(list, &mut out);
        }
    }
    out
}

/// The names a request returns, in its order.
pub fn returns(request: &J) -> Vec<String> {
    ["read", "write"]
        .iter()
        .find_map(|k| request.at(&["query", k, "returns"]).and_then(J::as_arr))
        .map(|a| a.iter().map(J::text).collect())
        .unwrap_or_default()
}

/// The labels a request reads: `$label = …` predicates, label-scoped
/// searches and index operations, anywhere in it.
pub fn labels_in(request: &J) -> Vec<(Entity, String)> {
    fn walk(j: &J, entity: Option<Entity>, out: &mut Vec<(Entity, String)>) {
        match j {
            J::Obj(fields) => {
                for (k, v) in fields {
                    let here = match k.as_str() {
                        "nodes_where"
                        | "vector_search_nodes"
                        | "text_search_nodes"
                        | "vector_search_nodes_within"
                        | "text_search_nodes_within"
                        | "add_n" => Some(Entity::Node),
                        "edges_where"
                        | "vector_search_edges"
                        | "text_search_edges"
                        | "vector_search_edges_within"
                        | "text_search_edges_within"
                        | "add_e" => Some(Entity::Edge),
                        _ => None,
                    };
                    if let (Some(e), Some(label)) = (here, v.get("label").and_then(J::as_str)) {
                        push(out, e, label);
                    }
                    let entity = here.or(entity);
                    if k == "eq" {
                        let is_label =
                            v.at(&["left", "property"]).and_then(J::as_str) == Some("$label");
                        if let (true, Some(label), Some(e)) = (
                            is_label,
                            v.at(&["right", "constant", "string"]).and_then(J::as_str),
                            entity,
                        ) {
                            push(out, e, label);
                        }
                    }
                    walk(v, entity, out);
                }
            }
            J::Arr(items) => items.iter().for_each(|x| walk(x, entity, out)),
            _ => {}
        }
    }
    fn push(out: &mut Vec<(Entity, String)>, e: Entity, label: &str) {
        if !out.iter().any(|(x, l)| *x == e && l == label) {
            out.push((e, label.to_string()));
        }
    }
    let mut out = Vec::new();
    walk(request, None, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_request() {
        let r = request(
            false,
            "dbine_browse",
            vec![(
                "rows",
                limit(
                    all_properties(Entity::Node, of_label(Entity::Node, "Doc")),
                    10,
                ),
            )],
        );
        assert_eq!(
            r.compact(),
            r#"{"request_type":"read","query_name":"dbine_browse","query":{"read":{"entries":[{"query":{"name":"rows","root":{"limit":{"input":{"value_map":{"input":{"nodes_where":{"predicate":{"eq":{"left":{"property":"$label"},"right":{"constant":{"string":"Doc"}}}}}}}},"count":{"literal":10}}}}}],"returns":["rows"]}}}"#
        );
        assert_eq!(returns(&r), vec!["rows"]);
        assert_eq!(entries(&r).len(), 1);
        assert_eq!(labels_in(&r), vec![(Entity::Node, "Doc".to_string())]);
    }

    #[test]
    fn labels_of_searches_and_edges() {
        let r = J::parse(
            r#"{"request_type":"read","query":{"read":{"entries":[
              {"query":{"name":"a","root":{"vector_search_edges":{"label":"CITES","property":"e"}}}},
              {"for_each":{"param":"p","body":[{"query":{"name":"b","root":{"edge_properties":{"input":{"edges_where":{"predicate":{"eq":{"left":{"property":"$label"},"right":{"constant":{"string":"LINKS"}}}}}}}}}}]}}
            ],"returns":["a","b"]}}}"#,
        )
        .unwrap();
        assert_eq!(
            labels_in(&r),
            vec![
                (Entity::Edge, "CITES".to_string()),
                (Entity::Edge, "LINKS".to_string())
            ]
        );
        assert_eq!(entries(&r).len(), 2);
    }
}
