//! Reads with a `where` (`ReadSpec::filter`: transfers, subsets). Weaviate's
//! cursor (`after`) takes no filter, and a `where` with `sort` doesn't sort
//! globally: Weaviate takes the first `limit` objects that pass the filter
//! (in its own order) and sorts only those (checked against 1.41), so "the
//! user's where AND id greater than the last id, sorted by `_id`" skips
//! objects. The read pages by keyset on the id instead, in two steps per
//! page: the cursor gives the next [`crate::transfer::PAGE`] ids
//! (`Get { C(after: …, limit: …) { _additional { id } } }`, ids only), and
//! one query brings the objects among them that pass the filter (the
//! user's where AND `id` ContainsAny those ids). Every object is looked at
//! once, in id order, and no `QUERY_MAXIMUM_RESULTS` cap applies (that one
//! limits offsets).
//!
//! The filter is Weaviate's own `where`, as GraphQL writes it
//! (`{path: ["n"], operator: GreaterThan, valueInt: 3}`, with or without
//! `where:` in front) or as REST's JSON does (`{"path": ["n"], "operator":
//! "GreaterThan", "valueInt": 3}`). Anything else is refused: it goes into a
//! GraphQL query, so it must parse as exactly one argument value.

use crate::class::Class;
use crate::collection::{gql_string, selection};
use crate::gql;
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::J;

/// A JSON `where` as a GraphQL literal: keys bare, `operator` an enum.
fn graphql_literal(j: &J, key: Option<&str>) -> String {
    match j {
        J::Obj(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{k}: {}", graphql_literal(v, Some(k))))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        J::Arr(a) => format!(
            "[{}]",
            a.iter()
                .map(|v| graphql_literal(v, key.filter(|k| *k != "operands")))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        J::Str(s) if key == Some("operator") => s.clone(),
        other => other.compact(),
    }
}

/// The user's filter as the GraphQL value of `where`, checked.
pub fn where_of(text: &str) -> Result<String> {
    let t = text.trim();
    let t = t.strip_prefix("where:").map(str::trim).unwrap_or(t);
    let bad = || {
        Error::Query(format!(
            "El filtro «{}» no es un where de Weaviate: escribilo como en GraphQL, por ejemplo {{path: [\"n\"], operator: GreaterThan, valueInt: 3}}.",
            dbine_driver_elasticsearch::http::clip(text.trim(), 120)
        ))
    };
    let value = match J::parse(t) {
        Ok(j @ J::Obj(_)) => graphql_literal(&j, None),
        Ok(_) => return Err(bad()),
        Err(_) => t.to_string(),
    };
    if !value.starts_with('{') {
        return Err(bad());
    }
    // It must be one argument value, nothing more.
    let probe = format!("{{ Get {{ X(where: {value}) {{ _additional {{ id }} }} }} }}");
    let defs = gql::parse(&probe).map_err(|_| bad())?;
    let ops: Vec<_> = gql::operations(&defs).collect();
    let field = gql::top_field(&defs, "Get").and_then(|g| g.fields().into_iter().next());
    match (ops.len(), field.and_then(|f| f.arg("where"))) {
        (1, Some(a)) if probe[a.value_start..a.value_end] == value => Ok(value),
        _ => Err(bad()),
    }
}

fn tenant_arg(tenant: Option<&str>) -> String {
    tenant
        .map(|t| format!(", tenant: {}", gql_string(t)))
        .unwrap_or_default()
}

/// The cursor's next ids after `after` (the first ones with `None`).
pub fn ids_query(class: &str, tenant: Option<&str>, after: Option<&str>) -> String {
    format!(
        "{{ Get {{ {class}(after: {}, limit: {}{}) {{ _additional {{ id }} }} }} }}",
        gql_string(after.unwrap_or("")),
        crate::transfer::PAGE,
        tenant_arg(tenant)
    )
}

/// The GraphQL that brings, among `ids`, the objects that pass
/// `where_value` (already checked): every property, the id and, with
/// `vectors`, every vector.
pub fn page_query(
    class: &Class,
    tenant: Option<&str>,
    where_value: &str,
    ids: &[String],
    vectors: bool,
) -> String {
    let list: Vec<String> = ids.iter().map(|i| gql_string(i)).collect();
    let args = format!(
        "where: {{operator: And, operands: [{where_value}, {{path: [\"id\"], operator: ContainsAny, valueText: [{}]}}]}}, limit: {}{}",
        list.join(", "),
        ids.len().max(1),
        tenant_arg(tenant)
    );
    let mut fields: Vec<String> = class.properties.iter().map(selection).collect();
    let mut additional = vec!["id".to_string()];
    if vectors {
        if class.vectors.iter().any(|v| v.name.is_empty()) {
            additional.push("vector".into());
        }
        let named: Vec<&str> = class
            .vectors
            .iter()
            .filter(|v| !v.name.is_empty())
            .map(|v| v.name.as_str())
            .collect();
        if !named.is_empty() {
            additional.push(format!("vectors {{ {} }}", named.join(" ")));
        }
    }
    fields.push(format!("_additional {{ {} }}", additional.join(" ")));
    format!(
        "{{ Get {{ {}({args}) {{ {} }} }} }}",
        class.name,
        fields.join(" ")
    )
}

/// An object as GraphQL gives it, in the shape REST gives it (what the
/// transfer's rows read): `id`, `properties` (references as their beacons),
/// `vector` and `vectors`.
pub fn rest_object(o: &J, class: &Class) -> J {
    let mut props = Vec::new();
    for p in &class.properties {
        let Some(v) = o.get(&p.name).filter(|v| !matches!(v, J::Null)) else {
            continue;
        };
        let v = if p.is_ref() {
            crate::rows::beacons(v).unwrap_or_else(|| v.clone())
        } else {
            v.clone()
        };
        props.push((p.name.clone(), v));
    }
    let mut out = Vec::new();
    if let Some(id) = o.at(&["_additional", "id"]) {
        out.push(("id".to_string(), id.clone()));
    }
    out.push(("properties".into(), J::Obj(props)));
    for key in ["vector", "vectors"] {
        if let Some(v) = o
            .at(&["_additional", key])
            .filter(|v| !matches!(v, J::Null))
        {
            out.push((key.to_string(), v.clone()));
        }
    }
    J::Obj(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::parse;
    use crate::class::tests::article;

    #[test]
    fn the_users_where_in_graphql_or_json() {
        assert_eq!(
            where_of(r#"{path: ["n"], operator: GreaterThan, valueInt: 3}"#).unwrap(),
            r#"{path: ["n"], operator: GreaterThan, valueInt: 3}"#
        );
        assert_eq!(
            where_of(r#"  where: {path: ["n"], operator: Equal, valueInt: 1} "#).unwrap(),
            r#"{path: ["n"], operator: Equal, valueInt: 1}"#
        );
        assert_eq!(
            where_of(r#"{"operator":"And","operands":[{"path":["n"],"operator":"GreaterThan","valueInt":3},{"path":["title"],"operator":"Like","valueText":"a*"}]}"#).unwrap(),
            r#"{operator: And, operands: [{path: ["n"], operator: GreaterThan, valueInt: 3}, {path: ["title"], operator: Like, valueText: "a*"}]}"#
        );
        // Not one value: refused, whatever the server would make of it.
        for bad in [
            "",
            "n > 3",
            "[1, 2]",
            r#"{path: ["n"]}) { x } } } { Get { Other { y"#,
            r#"{path: ["n"], operator: Equal, valueInt: 1}, limit: 1"#,
            r#"{path: ["n"]"#,
            "\"text\"",
        ] {
            assert!(matches!(where_of(bad), Err(Error::Query(_))), "{bad:?}");
        }
    }

    #[test]
    fn pages_by_keyset_on_the_id() {
        // The cursor gives the ids, in order.
        let first = ids_query("Article", None, None);
        assert_eq!(
            first,
            format!(
                "{{ Get {{ Article(after: \"\", limit: {}) {{ _additional {{ id }} }} }} }}",
                crate::transfer::PAGE
            )
        );
        assert!(gql::parse(&first).is_ok());
        let next = ids_query(
            "Article",
            Some("acme"),
            Some("00000000-0000-0000-0000-000000000009"),
        );
        assert!(
            next.contains(r#"after: "00000000-0000-0000-0000-000000000009""#)
                && next.contains(r#"tenant: "acme""#),
            "{next}"
        );
        // The filter, among those ids.
        let c = article();
        let w = where_of(r#"{path: ["n"], operator: GreaterThan, valueInt: 3}"#).unwrap();
        let ids = vec!["a1".to_string(), "a2".to_string()];
        let q = page_query(&c, None, &w, &ids, true);
        assert!(gql::parse(&q).is_ok(), "{q}");
        assert!(q.starts_with(&format!(
            r#"{{ Get {{ Article(where: {{operator: And, operands: [{w}, {{path: ["id"], operator: ContainsAny, valueText: ["a1", "a2"]}}]}}, limit: 2) {{ title n "#
        )), "{q}");
        assert!(q.contains("by { __typename ... on Author { _additional { id } } ... on Editor { _additional { id } } }"));
        assert!(
            q.ends_with("_additional { id vectors { text colbert image } } } } }"),
            "{q}"
        );
        let q = page_query(&c, Some("acme"), &w, &ids, false);
        assert!(
            q.contains(r#"tenant: "acme""#) && q.ends_with("_additional { id } } } }"),
            "{q}"
        );
    }

    #[test]
    fn graphql_objects_read_as_rest_objects() {
        let c = parse(
            &J::parse(r#"{"class":"Book","properties":[{"name":"title","dataType":["text"]},{"name":"by","dataType":["Author"]},{"name":"n","dataType":["int"]}],
                "vectorIndexConfig":{"distance":"cosine"},"vectorConfig":{"v":{"vectorIndexType":"hnsw","vectorIndexConfig":{}}}}"#)
            .unwrap(),
        );
        let o = J::parse(
            r#"{"title":"uno","n":null,"by":[{"__typename":"Author","_additional":{"id":"a1"}}],
            "_additional":{"id":"b1","vector":[1,2],"vectors":{"v":[0.5]}}}"#,
        )
        .unwrap();
        assert_eq!(
            rest_object(&o, &c).compact(),
            r#"{"id":"b1","properties":{"title":"uno","by":[{"beacon":"weaviate://localhost/Author/a1"}]},"vector":[1,2],"vectors":{"v":[0.5]}}"#
        );
    }
}
