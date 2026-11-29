//! A collection (Weaviate's "class") as `/v1/schema` describes it: its
//! properties with their data types, its vectors (named ones, or the
//! collection's single default vector) and whether it has tenants.
//!
//! Weaviate's schema gives no vector dimensions: an index takes the size of
//! the first vector written to it. DBine learns it from the vectors it reads.

use dbine_driver_elasticsearch::json::J;

#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    pub name: String,
    pub properties: Vec<Property>,
    pub vectors: Vec<VectorDef>,
    pub multi_tenancy: bool,
    /// The class as the server described it.
    pub raw: J,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub name: String,
    /// Weaviate's `dataType`: one primitive (`text`, `int[]`, `object`…),
    /// or the collections a cross-reference points at.
    pub data_type: Vec<String>,
    pub tokenization: Option<String>,
    /// An `object`'s own properties.
    pub nested: Vec<Property>,
    pub raw: J,
}

impl Property {
    /// A cross-reference: its data type names collections, which start
    /// with a capital letter.
    pub fn is_ref(&self) -> bool {
        self.data_type
            .first()
            .and_then(|t| t.chars().next())
            .is_some_and(|c| c.is_ascii_uppercase())
    }

    /// The type DBine shows: the data type, or the referenced collections
    /// joined with `, `.
    pub fn type_name(&self) -> String {
        if self.is_ref() {
            self.data_type.join(", ")
        } else {
            self.data_type.first().cloned().unwrap_or_default()
        }
    }

    /// The data type without its `[]`.
    pub fn base(&self) -> &str {
        let t = self.data_type.first().map(String::as_str).unwrap_or("");
        t.strip_suffix("[]").unwrap_or(t)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VectorDef {
    /// `""`: the collection's default vector (no `vectorConfig`).
    pub name: String,
    /// `hnsw`, `flat` or `dynamic`.
    pub index_type: String,
    /// Weaviate's spelling: `cosine`, `dot`, `l2-squared`, `hamming`,
    /// `manhattan`.
    pub distance: String,
    /// Several vectors per object (`multivector.enabled`, late
    /// interaction): shown as JSON text, not as one vector.
    pub multi: bool,
    /// The vectorizer module, `none` when DBine or the user give the
    /// vectors.
    pub vectorizer: String,
    /// Its `vectorIndexConfig`.
    pub index_config: J,
}

impl VectorDef {
    /// The result column: the vector's name, `vector` for the default one.
    pub fn column(&self) -> String {
        if self.name.is_empty() {
            "vector".into()
        } else {
            self.name.clone()
        }
    }
}

fn texts(j: Option<&J>) -> Vec<String> {
    j.and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

fn property(j: &J) -> Property {
    Property {
        name: j.get("name").map(J::text).unwrap_or_default(),
        data_type: texts(j.get("dataType")),
        tokenization: j
            .get("tokenization")
            .and_then(J::as_str)
            .map(str::to_string),
        nested: j
            .get("nestedProperties")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(property)
            .collect(),
        raw: j.clone(),
    }
}

/// The vectorizer's name: `"none"`, or a module (`{"text2vec-openai": {…}}`
/// in `vectorConfig`, a plain name on the class).
fn vectorizer(v: Option<&J>) -> String {
    match v {
        Some(J::Str(s)) => s.clone(),
        Some(J::Obj(o)) => o.first().map(|(k, _)| k.clone()).unwrap_or_default(),
        _ => "none".into(),
    }
}

fn vector(
    name: &str,
    index_type: Option<&J>,
    config: Option<&J>,
    vectorizer_of: Option<&J>,
) -> VectorDef {
    let config = config.cloned().unwrap_or(J::Obj(Vec::new()));
    VectorDef {
        name: name.to_string(),
        index_type: index_type.and_then(J::as_str).unwrap_or("hnsw").to_string(),
        distance: config
            .get("distance")
            .and_then(J::as_str)
            .unwrap_or("cosine")
            .to_string(),
        multi: config
            .at(&["multivector", "enabled"])
            .and_then(J::as_bool)
            .unwrap_or(false),
        vectorizer: vectorizer(vectorizer_of),
        index_config: config,
    }
}

/// A class of `/v1/schema`.
pub fn parse(j: &J) -> Class {
    let mut vectors = Vec::new();
    // The default vector: the class's own index settings.
    if j.get("vectorIndexConfig").is_some() || j.get("vectorIndexType").is_some() {
        vectors.push(vector(
            "",
            j.get("vectorIndexType"),
            j.get("vectorIndexConfig"),
            j.get("vectorizer"),
        ));
    }
    if let Some(J::Obj(named)) = j.get("vectorConfig") {
        for (name, v) in named {
            vectors.push(vector(
                name,
                v.get("vectorIndexType"),
                v.get("vectorIndexConfig"),
                v.get("vectorizer"),
            ));
        }
    }
    Class {
        name: j.get("class").map(J::text).unwrap_or_default(),
        properties: j
            .get("properties")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(property)
            .collect(),
        vectors,
        multi_tenancy: j
            .at(&["multiTenancyConfig", "enabled"])
            .and_then(J::as_bool)
            .unwrap_or(false),
        raw: j.clone(),
    }
}

/// Every class of a `/v1/schema` answer.
pub fn classes(schema: &J) -> Vec<Class> {
    schema
        .get("classes")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .map(parse)
        .collect()
}

/// `(alias, collection)` of `GET /v1/aliases`.
pub fn aliases(list: &J) -> Vec<(String, String)> {
    list.get("aliases")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|a| {
            Some((
                a.get("alias")?.as_str()?.to_string(),
                a.get("class")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

/// Every cross-reference of `classes`: `(collection, property, the
/// collection it points at)`, one per target.
pub fn references(classes: &[Class]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for c in classes {
        for p in c.properties.iter().filter(|p| p.is_ref()) {
            for t in &p.data_type {
                out.push((c.name.clone(), p.name.clone(), t.clone()));
            }
        }
    }
    out
}

/// A tenant object's name: its collection and its own name. Weaviate's
/// collection and tenant names have no `/`, so the first one splits them.
pub fn tenant_name(class: &str, tenant: &str) -> String {
    format!("{class}/{tenant}")
}

/// The collection and tenant a tree object names: `Class/tenant`, or a
/// plain collection.
pub fn split_tenant(name: &str) -> (&str, Option<&str>) {
    match name.split_once('/') {
        Some((c, t)) => (c, Some(t)),
        None => (name, None),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const ARTICLE: &str = r#"{"class":"Article","description":"news",
      "invertedIndexConfig":{"bm25":{"b":0.75,"k1":1.2}},
      "multiTenancyConfig":{"enabled":false},
      "properties":[
        {"dataType":["text"],"name":"title","tokenization":"word","indexFilterable":true},
        {"dataType":["int"],"name":"n"},
        {"dataType":["number"],"name":"price"},
        {"dataType":["text[]"],"name":"tags","tokenization":"field"},
        {"dataType":["geoCoordinates"],"name":"geo"},
        {"dataType":["phoneNumber"],"name":"phone"},
        {"dataType":["object"],"name":"meta","nestedProperties":[{"dataType":["text"],"name":"a"},{"dataType":["object"],"name":"b","nestedProperties":[{"dataType":["int"],"name":"c"}]}]},
        {"dataType":["Author","Editor"],"name":"by"},
        {"dataType":["date"],"name":"when"}
      ],
      "vectorConfig":{
        "text":{"vectorizer":{"none":{}},"vectorIndexType":"hnsw","vectorIndexConfig":{"distance":"cosine","efConstruction":128}},
        "colbert":{"vectorizer":{"text2colbert-jinaai":{}},"vectorIndexType":"hnsw","vectorIndexConfig":{"distance":"dot","multivector":{"enabled":true}}},
        "image":{"vectorizer":{"none":{}},"vectorIndexType":"flat","vectorIndexConfig":{"distance":"l2-squared"}}
      }}"#;

    pub fn article() -> Class {
        parse(&J::parse(ARTICLE).unwrap())
    }

    #[test]
    fn a_class_with_its_properties_and_named_vectors() {
        let c = article();
        assert_eq!(c.name, "Article");
        assert!(!c.multi_tenancy);
        let props: Vec<(&str, String, bool)> = c
            .properties
            .iter()
            .map(|p| (p.name.as_str(), p.type_name(), p.is_ref()))
            .collect();
        assert_eq!(props[0], ("title", "text".to_string(), false));
        assert_eq!(props[7], ("by", "Author, Editor".to_string(), true));
        assert_eq!(c.properties[3].base(), "text");
        assert_eq!(c.properties[3].tokenization.as_deref(), Some("field"));
        assert_eq!(c.properties[6].nested[1].nested[0].name, "c");
        let vectors: Vec<(&str, &str, &str, bool, &str)> = c
            .vectors
            .iter()
            .map(|v| {
                (
                    v.name.as_str(),
                    v.index_type.as_str(),
                    v.distance.as_str(),
                    v.multi,
                    v.vectorizer.as_str(),
                )
            })
            .collect();
        assert_eq!(
            vectors,
            [
                ("text", "hnsw", "cosine", false, "none"),
                ("colbert", "hnsw", "dot", true, "text2colbert-jinaai"),
                ("image", "flat", "l2-squared", false, "none"),
            ]
        );
    }

    #[test]
    fn the_default_vector_and_tenants() {
        let c = parse(
            &J::parse(
                r#"{"class":"Old","multiTenancyConfig":{"enabled":true},"properties":[],
                "vectorIndexType":"hnsw","vectorIndexConfig":{"distance":"l2-squared"},"vectorizer":"none"}"#,
            )
            .unwrap(),
        );
        assert!(c.multi_tenancy);
        assert_eq!(c.vectors.len(), 1);
        assert_eq!(c.vectors[0].name, "");
        assert_eq!(c.vectors[0].column(), "vector");
        assert_eq!(c.vectors[0].distance, "l2-squared");
        let all = classes(&J::parse(&format!(r#"{{"classes":[{ARTICLE}]}}"#)).unwrap());
        assert_eq!(all.len(), 1);
        assert_eq!(tenant_name("Article", "acme"), "Article/acme");
        assert_eq!(split_tenant("Article/acme"), ("Article", Some("acme")));
        assert_eq!(split_tenant("Article"), ("Article", None));
    }
}
