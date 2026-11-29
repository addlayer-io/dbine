//! A collection as DBine shows it: its columns (the object's id, its
//! properties and its vectors), its definition (the REST request that
//! creates it again) and the GraphQL query that browses it.

use crate::class::{Class, Property};
use crate::rows::vector_type;
use dbine_driver::ColumnInfo;
use dbine_driver_elasticsearch::json::J;

/// The columns of a collection: `id`, its properties, then its vectors.
/// `dims`: each vector's size, as read from its objects (the schema has
/// none).
pub fn columns(class: &Class, dims: &dyn Fn(&str) -> Option<u32>) -> Vec<ColumnInfo> {
    let vector_names: Vec<String> = class.vectors.iter().map(|v| v.column()).collect();
    let mut out = vec![ColumnInfo {
        name: "id".into(),
        data_type: "uuid".into(),
        nullable: false,
        primary_key: true,
        auto_increment: false,
        default_value: None,
    }];
    for p in &class.properties {
        let name = if vector_names.contains(&p.name) {
            format!("properties.{}", p.name)
        } else {
            p.name.clone()
        };
        out.push(ColumnInfo {
            name,
            data_type: p.type_name(),
            nullable: true,
            primary_key: false,
            auto_increment: false,
            default_value: None,
        });
    }
    for v in &class.vectors {
        out.push(ColumnInfo {
            name: v.column(),
            data_type: vector_type(v.multi, dims(&v.name)),
            nullable: true,
            primary_key: false,
            auto_increment: false,
            default_value: None,
        });
    }
    out
}

/// `v` without the keys whose value is `null`, at any depth.
pub fn without_nulls(v: &J) -> J {
    match v {
        J::Obj(o) => J::Obj(
            o.iter()
                .filter(|(_, x)| !matches!(x, J::Null))
                .map(|(k, x)| (k.clone(), without_nulls(x)))
                .collect(),
        ),
        J::Arr(a) => J::Arr(a.iter().map(without_nulls).collect()),
        other => other.clone(),
    }
}

/// The class as creation takes it: without what the server works out
/// itself (the shards it made; no sharding at all with tenants, which
/// Weaviate refuses).
pub fn creatable(class: &Class) -> J {
    let J::Obj(o) = without_nulls(&class.raw) else {
        return J::Obj(Vec::new());
    };
    J::Obj(
        o.into_iter()
            .filter(|(k, _)| !(k == "shardingConfig" && class.multi_tenancy))
            .map(|(k, v)| match (k.as_str(), v) {
                ("shardingConfig", J::Obj(s)) => (
                    k,
                    J::Obj(
                        s.into_iter()
                            .filter(|(sk, _)| {
                                !matches!(
                                    sk.as_str(),
                                    "actualCount" | "actualVirtualCount" | "desiredVirtualCount"
                                )
                            })
                            .collect(),
                    ),
                ),
                (_, v) => (k, v),
            })
            .collect(),
    )
}

/// The REST request that creates the collection again.
pub fn definition(class: &Class) -> String {
    format!("POST /v1/schema\n{}", creatable(class).pretty())
}

/// A tenant's definition: the request that adds it to its collection.
pub fn tenant_definition(class: &str, tenant: &J) -> String {
    let body = J::Arr(vec![without_nulls(tenant)]);
    format!("POST /v1/schema/{class}/tenants\n{}", body.pretty())
}

/// An alias's definition: the request that makes it again.
pub fn alias_definition(alias: &str, class: &str) -> String {
    let body = J::Obj(vec![
        ("alias".into(), J::Str(alias.to_string())),
        ("class".into(), J::Str(class.to_string())),
    ]);
    format!("POST /v1/aliases\n{}", body.pretty())
}

/// A string as a GraphQL literal.
pub fn gql_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// What a property's field asks for: its sub-fields where its type has
/// them (geo coordinates, phone numbers, nested objects, references).
pub fn selection(p: &Property) -> String {
    if p.is_ref() {
        let targets: Vec<String> = p
            .data_type
            .iter()
            .map(|t| format!("... on {t} {{ _additional {{ id }} }}"))
            .collect();
        return format!("{} {{ __typename {} }}", p.name, targets.join(" "));
    }
    match p.base() {
        "geoCoordinates" => format!("{} {{ latitude longitude }}", p.name),
        "phoneNumber" => format!(
            "{} {{ input defaultCountry internationalFormatted }}",
            p.name
        ),
        "object" if !p.nested.is_empty() => {
            let inner: Vec<String> = p.nested.iter().map(selection).collect();
            format!("{} {{ {} }}", p.name, inner.join(" "))
        }
        _ => p.name.clone(),
    }
}

/// The comment after a property's field: its type, and a text's
/// tokenization (the grid's filters read it back).
pub fn type_comment(p: &Property) -> String {
    match (&p.tokenization, p.base()) {
        (Some(t), "text") => format!("{} ({t})", p.type_name()),
        _ => p.type_name(),
    }
}

/// The GraphQL query that shows a collection's (or a tenant's) first
/// `limit` objects: every property, the id and every vector. Each property
/// says its type in a comment.
pub fn browse(class: &Class, tenant: Option<&str>, limit: u32) -> String {
    let mut args = format!("limit: {limit}");
    if let Some(t) = tenant {
        args.push_str(&format!(", tenant: {}", gql_string(t)));
    }
    let mut lines = vec![
        "{".to_string(),
        "  Get {".to_string(),
        format!("    {}({args}) {{", class.name),
    ];
    for p in &class.properties {
        lines.push(format!("      {} # {}", selection(p), type_comment(p)));
    }
    let mut additional = vec!["id".to_string()];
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
    lines.push(format!("      _additional {{ {} }}", additional.join(" ")));
    lines.push("    }".into());
    lines.push("  }".into());
    lines.push("}".into());
    lines.join("\n")
}

/// The browse of a collection DBine doesn't know the properties of (one
/// made after the session read the schema): REST lists objects whole.
pub fn browse_rest(class: &str, tenant: Option<&str>, limit: u32) -> String {
    let mut q = format!("GET /v1/objects?class={class}&limit={limit}&include=vector");
    if let Some(t) = tenant {
        q.push_str(&format!("&tenant={t}"));
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::parse;
    use crate::class::tests::article;
    use crate::gql;

    #[test]
    fn columns_are_the_id_the_properties_and_the_vectors() {
        let cols = columns(&article(), &|v| (v == "text").then_some(4));
        let got: Vec<(&str, &str, bool, bool)> = cols
            .iter()
            .map(|c| {
                (
                    c.name.as_str(),
                    c.data_type.as_str(),
                    c.nullable,
                    c.primary_key,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("id", "uuid", false, true),
                ("title", "text", true, false),
                ("n", "int", true, false),
                ("price", "number", true, false),
                ("tags", "text[]", true, false),
                ("geo", "geoCoordinates", true, false),
                ("phone", "phoneNumber", true, false),
                ("meta", "object", true, false),
                ("by", "Author, Editor", true, false),
                ("when", "date", true, false),
                ("text", "vector(4)", true, false),
                ("colbert", "multivector", true, false),
                ("image", "vector", true, false),
            ]
        );
        // A property named like a vector keeps its place, renamed.
        let c = parse(
            &J::parse(r#"{"class":"A","properties":[{"name":"vector","dataType":["int"]}],"vectorIndexType":"hnsw"}"#)
                .unwrap(),
        );
        let names: Vec<String> = columns(&c, &|_| None).into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["id", "properties.vector", "vector"]);
    }

    #[test]
    fn the_definition_creates_it_again() {
        let raw = r#"{"class":"A","description":null,"properties":[{"name":"t","dataType":["text"]}],
          "shardingConfig":{"virtualPerPhysical":128,"desiredCount":1,"actualCount":1,"desiredVirtualCount":128,"actualVirtualCount":128,"key":"_id","strategy":"hash","function":"murmur3"},
          "multiTenancyConfig":{"enabled":false},"vectorIndexType":"hnsw","vectorIndexConfig":{"distance":"cosine"}}"#;
        let text = definition(&parse(&J::parse(raw).unwrap()));
        let (line, body) = text.split_once('\n').unwrap();
        assert_eq!(line, "POST /v1/schema");
        let body = J::parse(body).unwrap();
        assert_eq!(body.get("class").and_then(J::as_str), Some("A"));
        assert!(body.get("description").is_none());
        let sharding = body.get("shardingConfig").unwrap();
        assert!(sharding.get("actualCount").is_none());
        assert!(sharding.get("desiredVirtualCount").is_none());
        assert_eq!(sharding.get("desiredCount").and_then(J::as_u64), Some(1));
        // With tenants: no sharding, which Weaviate refuses then.
        let mt = raw.replace(r#""enabled":false"#, r#""enabled":true"#);
        let body = definition(&parse(&J::parse(&mt).unwrap()));
        assert!(!body.contains("shardingConfig"), "{body}");
        assert_eq!(
            tenant_definition("A", &J::parse(r#"{"name":"t1","activityStatus":"HOT"}"#).unwrap()),
            "POST /v1/schema/A/tenants\n[\n  {\n    \"name\": \"t1\",\n    \"activityStatus\": \"HOT\"\n  }\n]"
        );
    }

    #[test]
    fn the_browse_asks_for_every_property_and_vector() {
        let q = browse(&article(), None, 50);
        let defs = gql::parse(&q).unwrap();
        let class = gql::top_field(&defs, "Get").unwrap().fields()[0];
        assert_eq!(class.name, "Article");
        let keys: Vec<&str> = class.fields().iter().map(|f| f.key()).collect();
        assert_eq!(
            keys,
            [
                "title",
                "n",
                "price",
                "tags",
                "geo",
                "phone",
                "meta",
                "by",
                "when",
                "_additional"
            ]
        );
        assert!(q.contains("      title # text (word)\n"), "{q}");
        assert!(q.contains("      tags # text[] (field)\n"), "{q}");
        assert!(
            q.contains("geo { latitude longitude } # geoCoordinates"),
            "{q}"
        );
        assert!(q.contains("meta { a b { c } } # object"), "{q}");
        assert!(
            q.contains("by { __typename ... on Author { _additional { id } } ... on Editor { _additional { id } } } # Author, Editor"),
            "{q}"
        );
        assert!(
            q.contains("_additional { id vectors { text colbert image } }"),
            "{q}"
        );
        assert!(q.contains("Article(limit: 50) {"), "{q}");
        // A tenant, and the default vector.
        let c = parse(
            &J::parse(r#"{"class":"B","multiTenancyConfig":{"enabled":true},"properties":[],"vectorIndexType":"hnsw"}"#)
                .unwrap(),
        );
        let q = browse(&c, Some("acme"), 10);
        assert!(q.contains("B(limit: 10, tenant: \"acme\") {"), "{q}");
        assert!(q.contains("_additional { id vector }"), "{q}");
        assert!(gql::parse(&q).is_ok());
        assert_eq!(
            browse_rest("B", Some("acme"), 10),
            "GET /v1/objects?class=B&limit=10&include=vector&tenant=acme"
        );
    }
}
