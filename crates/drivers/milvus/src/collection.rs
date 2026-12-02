//! A collection as Milvus describes it (`collections/describe` and
//! `indexes/describe`), read once into [`Collection`] and [`Index`], and
//! what DBine shows from it: its columns and its definition, written as
//! the console requests that create it again.

use dbine_driver::vector::{VectorElement, VectorMeta};
use dbine_driver::ColumnInfo;
use dbine_driver_elasticsearch::json::{Obj, J};

/// Properties Milvus keeps for itself or fixes at creation: a definition
/// leaves them out (`alter_properties` refuses them).
pub const RESERVED_PROPERTIES: &[&str] = &["max_field_id", "namespace.sharding.enabled"];

/// Properties `collections/create` takes, with the `params` key it takes
/// each in: Milvus 2.6 ignores `properties` in a create (3.0 takes both).
/// The rest go through `collections/alter_properties`.
pub const CREATE_PROPERTIES: &[(&str, &str)] = &[("collection.ttl.seconds", "ttlSeconds")];

/// The `params` key of `collections/create` that sets `property`.
pub fn create_param(property: &str) -> Option<&'static str> {
    CREATE_PROPERTIES
        .iter()
        .find(|(p, _)| *p == property)
        .map(|(_, k)| *k)
}

/// A field of a collection's schema.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Field {
    pub name: String,
    /// Milvus's type name: `Int64`, `VarChar`, `FloatVector`…
    pub ty: String,
    /// An `Array`'s element type.
    pub element: Option<String>,
    /// Type parameters (`dim`, `max_length`, `max_capacity`,
    /// `enable_analyzer`…), as text.
    pub params: Vec<(String, String)>,
    pub primary: bool,
    pub auto_id: bool,
    pub nullable: bool,
    pub partition_key: bool,
    pub clustering_key: bool,
    /// Its value is a function's output (BM25): never written.
    pub function_output: bool,
    pub default: Option<J>,
    pub description: String,
}

/// The vector types, as Milvus names them.
pub const VECTOR_TYPES: &[&str] = &[
    "FloatVector",
    "Float16Vector",
    "BFloat16Vector",
    "BinaryVector",
    "Int8Vector",
    "SparseFloatVector",
];

impl Field {
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// A vector's dimensions (bits, for a binary vector).
    pub fn dims(&self) -> Option<u32> {
        self.param("dim").and_then(|d| d.trim().parse().ok())
    }

    pub fn is_vector(&self) -> bool {
        VECTOR_TYPES.contains(&self.ty.as_str())
    }

    pub fn is_sparse(&self) -> bool {
        self.ty == "SparseFloatVector"
    }

    /// What DBine knows about the vectors in it.
    pub fn vector(&self) -> Option<VectorMeta> {
        let element = match self.ty.as_str() {
            "FloatVector" => VectorElement::F32,
            "Float16Vector" => VectorElement::F16,
            "BFloat16Vector" => VectorElement::Bf16,
            "Int8Vector" => VectorElement::I8,
            "BinaryVector" => VectorElement::Bit,
            "SparseFloatVector" => return Some(VectorMeta::sparse(None, VectorElement::F32)),
            _ => return None,
        };
        Some(VectorMeta::dense(self.dims(), element))
    }

    /// The type as DBine shows it: `VarChar(200)`, `FloatVector(768)`,
    /// `Array(VarChar(32), 8)`, `Int64`…
    pub fn type_text(&self) -> String {
        type_text(
            &self.ty,
            self.element.as_deref(),
            self.param("max_length"),
            self.param("max_capacity"),
            self.dims(),
        )
    }
}

/// [`Field::type_text`] from its parts.
pub fn type_text(
    ty: &str,
    element: Option<&str>,
    max_length: Option<&str>,
    max_capacity: Option<&str>,
    dims: Option<u32>,
) -> String {
    match ty {
        "VarChar" => match max_length {
            Some(n) => format!("VarChar({n})"),
            None => "VarChar".into(),
        },
        "Array" => {
            let el = element.unwrap_or("?");
            let el = type_text(el, None, max_length, None, None);
            match max_capacity {
                Some(c) => format!("Array({el}, {c})"),
                None => format!("Array({el})"),
            }
        }
        "SparseFloatVector" => ty.into(),
        t if VECTOR_TYPES.contains(&t) => match dims {
            Some(d) => format!("{t}({d})"),
            None => t.into(),
        },
        t => t.into(),
    }
}

/// A collection as `collections/describe` gives it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Collection {
    pub name: String,
    pub fields: Vec<Field>,
    /// The dynamic field (`$meta`): keys outside the schema.
    pub dynamic: bool,
    pub auto_id: bool,
    pub description: String,
    pub consistency: Option<String>,
    pub shards: Option<u64>,
    pub partitions: Option<u64>,
    pub properties: Vec<(String, String)>,
    pub aliases: Vec<String>,
    /// As `collections/create` takes them (`type` by name).
    pub functions: Vec<J>,
    /// `LoadStateLoaded`, `LoadStateNotLoad`, `LoadStateLoading`…
    pub load: String,
}

fn text_of(v: Option<&J>) -> String {
    v.map(J::text).unwrap_or_default()
}

fn flag(v: &J, key: &str) -> bool {
    v.get(key).and_then(J::as_bool).unwrap_or(false)
}

/// `[{"key": …, "value": …}]` as pairs.
pub fn pairs(v: Option<&J>) -> Vec<(String, String)> {
    v.and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| Some((p.get("key")?.text(), text_of(p.get("value")))))
        .collect()
}

/// A field's default as describe writes it (`{"Data": {"IntData": 7}}`),
/// or plain.
fn default_of(v: Option<&J>) -> Option<J> {
    match v? {
        J::Null => None,
        J::Obj(o) => match o.iter().find(|(k, _)| k == "Data").map(|(_, d)| d) {
            Some(J::Obj(inner)) => inner.first().map(|(_, x)| x.clone()),
            Some(other) => Some(other.clone()),
            None => Some(J::Obj(o.clone())),
        },
        other => Some(other.clone()),
    }
}

/// Milvus's function types by number (describe gives the number).
pub fn function_type(v: &J) -> String {
    match v {
        J::Num(n) => match n.as_u64() {
            Some(1) => "BM25".into(),
            Some(2) => "TextEmbedding".into(),
            Some(3) => "Rerank".into(),
            Some(4) => "MinHash".into(),
            Some(5) => "MolFingerprint".into(),
            _ => n.to_string(),
        },
        other => other.text(),
    }
}

/// A function as describe gives it, as `collections/create` takes it.
fn function_of(f: &J) -> J {
    let mut o: Obj = vec![
        ("name".into(), J::Str(text_of(f.get("name")))),
        (
            "type".into(),
            J::Str(f.get("type").map(function_type).unwrap_or_default()),
        ),
        (
            "inputFieldNames".into(),
            f.get("inputFieldNames")
                .cloned()
                .unwrap_or(J::Arr(Vec::new())),
        ),
        (
            "outputFieldNames".into(),
            f.get("outputFieldNames")
                .cloned()
                .unwrap_or(J::Arr(Vec::new())),
        ),
    ];
    let desc = text_of(f.get("description"));
    if !desc.is_empty() {
        o.insert(1, ("description".into(), J::Str(desc)));
    }
    let params: Obj = match f.get("params") {
        Some(J::Obj(p)) => p.clone(),
        Some(a @ J::Arr(_)) => pairs(Some(a))
            .into_iter()
            .map(|(k, v)| (k, param_json(&v)))
            .collect(),
        _ => Obj::new(),
    };
    if !params.is_empty() {
        o.push(("params".into(), J::Obj(params)));
    }
    J::Obj(o)
}

impl Collection {
    /// From the `data` of `collections/describe`. `name`: the name asked
    /// for (an alias answers for its collection, under the alias's name).
    pub fn parse(name: &str, data: &J) -> Collection {
        let fields = data
            .get("fields")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(|f| Field {
                name: text_of(f.get("name")),
                ty: text_of(f.get("type")),
                element: f.get("elementType").map(J::text).filter(|e| !e.is_empty()),
                params: pairs(f.get("params")),
                primary: flag(f, "primaryKey"),
                auto_id: flag(f, "autoId"),
                nullable: flag(f, "nullable"),
                partition_key: flag(f, "partitionKey"),
                clustering_key: flag(f, "clusteringKey"),
                function_output: flag(f, "isFunctionOutput"),
                default: default_of(f.get("defaultValue")),
                description: text_of(f.get("description")),
            })
            .collect();
        Collection {
            name: name.to_string(),
            fields,
            dynamic: flag(data, "enableDynamicField"),
            auto_id: flag(data, "autoId"),
            description: text_of(data.get("description")),
            consistency: data
                .get("consistencyLevel")
                .map(J::text)
                .filter(|c| !c.is_empty()),
            shards: data.get("shardsNum").and_then(J::as_u64),
            partitions: data.get("partitionsNum").and_then(J::as_u64),
            properties: pairs(data.get("properties")),
            aliases: data
                .get("aliases")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .map(J::text)
                .collect(),
            functions: data
                .get("functions")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .map(function_of)
                .collect(),
            load: text_of(data.get("load")),
        }
    }

    pub fn pk(&self) -> Option<&Field> {
        self.fields.iter().find(|f| f.primary)
    }

    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }

    pub fn has_partition_key(&self) -> bool {
        self.fields.iter().any(|f| f.partition_key)
    }

    /// Loaded, or being loaded: queries and searches can run.
    pub fn loaded(&self) -> bool {
        matches!(self.load.as_str(), "LoadStateLoaded" | "LoadStateLoading")
    }

    pub fn property(&self, key: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The properties a user set (the reserved ones and the defaults Milvus
    /// adds left out).
    pub fn user_properties(&self) -> Vec<(String, String)> {
        self.properties
            .iter()
            .filter(|(k, v)| {
                !RESERVED_PROPERTIES.contains(&k.as_str()) && !(k == "timezone" && v == "UTC")
            })
            .cloned()
            .collect()
    }
}

/// An index as `indexes/describe` gives it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Index {
    pub name: String,
    pub field: String,
    /// `HNSW`, `IVF_FLAT`, `AUTOINDEX`, `INVERTED`…
    pub index_type: String,
    /// `L2`, `IP`, `COSINE`, `HAMMING`, `JACCARD`, `BM25`… (none on scalar
    /// indexes).
    pub metric: Option<String>,
    /// Build parameters (`M`, `efConstruction`, `nlist`…).
    pub params: Obj,
    /// Its other settings (`mmap.enabled`…).
    pub extra: Vec<(String, String)>,
    pub state: String,
    pub indexed_rows: Option<u64>,
    pub total_rows: Option<u64>,
    pub pending_rows: Option<u64>,
    /// Why the build failed (`failReason`), when it did.
    pub fail_reason: Option<String>,
}

/// The indexes of an `indexes/describe` answer's `data`.
pub fn parse_indexes(data: &J) -> Vec<Index> {
    data.as_arr()
        .unwrap_or_default()
        .iter()
        .map(|i| {
            let all = pairs(i.get("indexParams"));
            let get = |k: &str| all.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            let params = match get("params").map(|p| J::parse(&p)) {
                Some(Ok(J::Obj(o))) => o,
                _ => Obj::new(),
            };
            let metric = get("metric_type")
                .or_else(|| i.get("metricType").map(J::text))
                .filter(|m| !m.is_empty());
            Index {
                name: text_of(i.get("indexName")),
                field: text_of(i.get("fieldName")),
                index_type: get("index_type")
                    .or_else(|| i.get("indexType").map(J::text))
                    .unwrap_or_default(),
                metric,
                params,
                extra: all
                    .into_iter()
                    .filter(|(k, _)| !matches!(k.as_str(), "index_type" | "metric_type" | "params"))
                    .collect(),
                state: text_of(i.get("indexState")),
                indexed_rows: i.get("indexedRows").and_then(J::as_u64),
                total_rows: i.get("totalRows").and_then(J::as_u64),
                pending_rows: i.get("pendingRows").and_then(J::as_u64),
                fail_reason: i.get("failReason").map(J::text).filter(|r| !r.is_empty()),
            }
        })
        .collect()
}

/// A type parameter's text as JSON: numbers and booleans as such, JSON
/// objects and lists parsed, the rest as text.
pub fn param_json(v: &str) -> J {
    let t = v.trim();
    match t {
        "true" => J::Bool(true),
        "false" => J::Bool(false),
        _ if t.starts_with('{') || t.starts_with('[') => {
            J::parse(t).unwrap_or_else(|_| J::Str(v.to_string()))
        }
        _ => match serde_json::from_str::<serde_json::Number>(t) {
            Ok(n) if !t.starts_with('+') => J::Num(n),
            _ => J::Str(v.to_string()),
        },
    }
}

/// The columns of a collection, in the order its entities show
/// ([`crate::rows::push_entities`]), as in DBine's other vector drivers:
/// the primary key, the scalar fields, the dynamic keys a sample shows
/// (`sample`: the entities of a query) with the type their values have,
/// then the vectors. Fields keep the schema's order within each group.
pub fn columns(c: &Collection, sample: &[J]) -> Vec<ColumnInfo> {
    let column = |f: &Field| ColumnInfo {
        name: f.name.clone(),
        data_type: f.type_text(),
        nullable: f.nullable,
        primary_key: f.primary,
        auto_increment: f.primary && (f.auto_id || c.auto_id),
        default_value: f.default.as_ref().map(J::text),
    };
    let (vectors, scalars): (Vec<&Field>, Vec<&Field>) =
        c.fields.iter().partition(|f| f.is_vector());
    let mut out: Vec<ColumnInfo> = scalars
        .iter()
        .filter(|f| f.primary)
        .chain(scalars.iter().filter(|f| !f.primary))
        .map(|f| column(f))
        .collect();
    if c.dynamic {
        for (k, t) in dynamic_keys(c, sample) {
            let everywhere = sample
                .iter()
                .all(|e| e.get(&k).is_some_and(|v| !matches!(v, J::Null)));
            out.push(ColumnInfo {
                name: dynamic_column(c, &k),
                data_type: t.to_string(),
                nullable: !everywhere,
                primary_key: false,
                auto_increment: false,
                default_value: None,
            });
        }
    }
    out.extend(vectors.into_iter().map(column));
    out
}

/// The keys of `sample`'s entities that aren't fields (the dynamic
/// field's), in order of appearance, with their first value's type.
pub fn dynamic_keys(c: &Collection, sample: &[J]) -> Vec<(String, &'static str)> {
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for e in sample {
        for (k, v) in e.as_obj().map(Vec::as_slice).unwrap_or_default() {
            if c.field(k).is_some() || k == "$meta" {
                continue;
            }
            match keys.iter_mut().find(|(n, _)| n == k) {
                Some((_, t)) if t.is_empty() => *t = observed_type(v),
                Some(_) => {}
                None => keys.push((k.clone(), observed_type(v))),
            }
        }
    }
    keys
}

/// The column a dynamic key shows as: the key, or `$meta.<key>` when a
/// field or `distance` has that name.
pub fn dynamic_column(c: &Collection, key: &str) -> String {
    if c.field(key).is_some() || key == "distance" {
        format!("$meta.{key}")
    } else {
        key.to_string()
    }
}

/// A dynamic value's type as seen.
pub fn observed_type(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "Bool",
        J::Num(n) if n.is_f64() => "Double",
        J::Num(_) => "Int64",
        J::Str(_) => "VarChar",
        J::Arr(_) | J::Obj(_) => "JSON",
    }
}

/// A field as `collections/create` takes it.
pub fn field_json(f: &Field) -> J {
    let mut o: Obj = vec![
        ("fieldName".into(), J::Str(f.name.clone())),
        ("dataType".into(), J::Str(f.ty.clone())),
    ];
    if f.primary {
        o.push(("isPrimary".into(), J::Bool(true)));
    }
    if let Some(e) = &f.element {
        o.push(("elementDataType".into(), J::Str(e.clone())));
    }
    if !f.params.is_empty() {
        // Sorted: Milvus keeps them in no fixed order.
        let mut params: Obj = f
            .params
            .iter()
            .map(|(k, v)| (k.clone(), param_json(v)))
            .collect();
        params.sort_by(|a, b| a.0.cmp(&b.0));
        o.push(("elementTypeParams".into(), J::Obj(params)));
    }
    if f.nullable {
        o.push(("nullable".into(), J::Bool(true)));
    }
    if let Some(d) = &f.default {
        o.push(("defaultValue".into(), d.clone()));
    }
    if f.partition_key {
        o.push(("isPartitionKey".into(), J::Bool(true)));
    }
    if f.clustering_key {
        o.push(("isClusteringKey".into(), J::Bool(true)));
    }
    if !f.description.is_empty() {
        o.push(("description".into(), J::Str(f.description.clone())));
    }
    J::Obj(o)
}

/// An index as `indexes/create` (and `collections/create`) take it.
pub fn index_json(i: &Index) -> J {
    let mut o: Obj = vec![
        ("fieldName".into(), J::Str(i.field.clone())),
        ("indexName".into(), J::Str(i.name.clone())),
    ];
    if let Some(m) = &i.metric {
        o.push(("metricType".into(), J::Str(m.clone())));
    }
    o.push(("indexType".into(), J::Str(i.index_type.clone())));
    let mut params = i.params.clone();
    for (k, v) in &i.extra {
        if !v.is_empty() && !params.iter().any(|(n, _)| n == k) {
            params.push((k.clone(), param_json(v)));
        }
    }
    if !params.is_empty() {
        // Sorted: Milvus keeps them in no fixed order.
        params.sort_by(|a, b| a.0.cmp(&b.0));
        o.push(("params".into(), J::Obj(params)));
    }
    J::Obj(o)
}

/// A request of the console: its line and its body, pretty.
pub fn request(path: &str, body: J) -> String {
    format!("POST {}{path}\n{}", crate::PREFIX, body.pretty())
}

fn named(key: &str, name: &str) -> (String, J) {
    (key.to_string(), J::Str(name.to_string()))
}

/// The requests that create the collection again, in the order they can
/// run: the collection (schema, shards, partitions, consistency, TTL), its
/// other properties, its indexes, its partitions, its aliases, and its
/// load when it's loaded (made without its indexes, so Milvus doesn't load
/// it on its own: a property such as `mmap.enabled` only changes
/// unloaded). `partitions`: the ones a user made (not `_default`, nor a
/// partition key's).
pub fn definition(c: &Collection, indexes: &[Index], partitions: &[String]) -> String {
    let mut schema: Obj = vec![
        ("autoID".into(), J::Bool(c.auto_id)),
        ("enableDynamicField".into(), J::Bool(c.dynamic)),
        (
            "fields".into(),
            J::Arr(c.fields.iter().map(field_json).collect()),
        ),
    ];
    if !c.functions.is_empty() {
        schema.push(("functions".into(), J::Arr(c.functions.clone())));
    }
    let mut body: Obj = vec![named("collectionName", &c.name)];
    if !c.description.is_empty() {
        body.push(named("description", &c.description));
    }
    body.push(("schema".into(), J::Obj(schema)));
    let mut params: Obj = Vec::new();
    if let Some(s) = c.shards {
        params.push(("shardsNum".into(), J::Num(s.into())));
    }
    if c.has_partition_key() {
        if let Some(p) = c.partitions {
            params.push(("partitionsNum".into(), J::Num(p.into())));
        }
    }
    if let Some(l) = &c.consistency {
        params.push(("consistencyLevel".into(), J::Str(l.clone())));
    }
    let mut later = Vec::new();
    for (k, v) in c.user_properties() {
        match create_param(&k) {
            Some(p) => params.push((p.into(), param_json(&v))),
            None => later.push((k, v)),
        }
    }
    if !params.is_empty() {
        body.push(("params".into(), J::Obj(params)));
    }
    let mut out = vec![request("/collections/create", J::Obj(body))];
    if !later.is_empty() {
        out.push(request(
            "/collections/alter_properties",
            J::Obj(vec![
                named("collectionName", &c.name),
                (
                    "properties".into(),
                    J::Obj(later.into_iter().map(|(k, v)| (k, J::Str(v))).collect()),
                ),
            ]),
        ));
    }
    if !indexes.is_empty() {
        // In the schema's order (Milvus lists them in no fixed order).
        let mut indexes: Vec<&Index> = indexes.iter().collect();
        indexes.sort_by_key(|i| {
            (
                c.fields.iter().position(|f| f.name == i.field),
                i.name.clone(),
            )
        });
        out.push(request(
            "/indexes/create",
            J::Obj(vec![
                named("collectionName", &c.name),
                (
                    "indexParams".into(),
                    J::Arr(indexes.iter().map(|i| index_json(i)).collect()),
                ),
            ]),
        ));
    }
    for p in partitions {
        out.push(request(
            "/partitions/create",
            J::Obj(vec![
                named("collectionName", &c.name),
                named("partitionName", p),
            ]),
        ));
    }
    for a in &c.aliases {
        out.push(request(
            "/aliases/create",
            J::Obj(vec![
                named("aliasName", a),
                named("collectionName", &c.name),
            ]),
        ));
    }
    if c.loaded() {
        out.push(request(
            "/collections/load",
            J::Obj(vec![named("collectionName", &c.name)]),
        ));
    }
    out.join("\n\n")
}

/// An alias's definition: the request that makes it.
pub fn alias_definition(alias: &str, collection: &str) -> String {
    request(
        "/aliases/create",
        J::Obj(vec![
            named("aliasName", alias),
            named("collectionName", collection),
        ]),
    )
}

/// A partition a user made: not `_default`, nor one of a partition key's
/// (`_default_<n>`).
pub fn user_partition(name: &str) -> bool {
    match name.strip_prefix("_default") {
        Some("") => false,
        Some(rest) => !rest
            .strip_prefix('_')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => true,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    /// `collections/describe` of a collection with every field type, as
    /// Milvus 3.0 answers it.
    pub const DESCRIBE: &str = r#"{"aliases":["live"],"autoId":false,"collectionID":470792084070598196,"collectionName":"probe","consistencyLevel":"Bounded","description":"probe","enableDynamicField":true,
      "fields":[{"autoId":false,"clusteringKey":false,"description":"the key","id":100,"name":"id","nullable":false,"partitionKey":false,"primaryKey":true,"type":"Int64"},
        {"autoId":false,"clusteringKey":false,"description":"","id":101,"name":"title","nullable":false,"params":[{"key":"max_length","value":"200"},{"key":"enable_analyzer","value":"true"},{"key":"analyzer_params","value":"{\"type\":\"english\"}"}],"partitionKey":false,"primaryKey":false,"type":"VarChar"},
        {"autoId":false,"clusteringKey":false,"description":"","id":102,"name":"cat","nullable":false,"params":[{"key":"max_length","value":"64"}],"partitionKey":true,"primaryKey":false,"type":"VarChar"},
        {"autoId":false,"clusteringKey":false,"description":"","id":103,"name":"price","nullable":true,"partitionKey":false,"primaryKey":false,"type":"Float"},
        {"autoId":false,"clusteringKey":false,"defaultValue":{"Data":{"IntData":7}},"description":"","id":104,"name":"n","nullable":false,"partitionKey":false,"primaryKey":false,"type":"Int32"},
        {"autoId":false,"clusteringKey":false,"description":"","id":106,"name":"meta","nullable":false,"partitionKey":false,"primaryKey":false,"type":"JSON"},
        {"autoId":false,"clusteringKey":false,"description":"","elementType":"VarChar","id":107,"name":"tags","nullable":false,"params":[{"key":"max_capacity","value":"8"},{"key":"max_length","value":"32"}],"partitionKey":false,"primaryKey":false,"type":"Array"},
        {"autoId":false,"clusteringKey":false,"description":"","id":108,"name":"emb","nullable":false,"params":[{"key":"dim","value":"4"}],"partitionKey":false,"primaryKey":false,"type":"FloatVector"},
        {"autoId":false,"clusteringKey":false,"description":"","id":109,"name":"half","nullable":false,"params":[{"key":"dim","value":"3"}],"partitionKey":false,"primaryKey":false,"type":"Float16Vector"},
        {"autoId":false,"clusteringKey":false,"description":"","id":110,"name":"bf","nullable":false,"params":[{"key":"dim","value":"3"}],"partitionKey":false,"primaryKey":false,"type":"BFloat16Vector"},
        {"autoId":false,"clusteringKey":false,"description":"","id":111,"name":"bin","nullable":false,"params":[{"key":"dim","value":"16"}],"partitionKey":false,"primaryKey":false,"type":"BinaryVector"},
        {"autoId":false,"clusteringKey":false,"description":"","id":112,"isFunctionOutput":true,"name":"sp","nullable":false,"partitionKey":false,"primaryKey":false,"type":"SparseFloatVector"},
        {"autoId":false,"clusteringKey":false,"description":"","id":113,"name":"i8","nullable":false,"params":[{"key":"dim","value":"4"}],"partitionKey":false,"primaryKey":false,"type":"Int8Vector"}],
      "functions":[{"description":"","id":100,"inputFieldNames":["title"],"name":"bm25","outputFieldNames":["sp"],"params":null,"type":1}],
      "indexes":[{"fieldName":"emb","indexName":"emb_idx","metricType":"COSINE"}],"load":"LoadStateLoaded","partitionsNum":16,
      "properties":[{"key":"collection.ttl.seconds","value":"0"},{"key":"timezone","value":"UTC"},{"key":"namespace.sharding.enabled","value":"false"},{"key":"max_field_id","value":"114"},{"key":"mmap.enabled","value":"true"}],
      "shardsNum":1,"structFields":[]}"#;

    pub const INDEXES: &str = r#"[{"failReason":"","fieldName":"emb","indexName":"emb_idx","indexParams":[{"key":"index_type","value":"HNSW"},{"key":"metric_type","value":"COSINE"},{"key":"params","value":"{\"M\":16,\"efConstruction\":200}"}],"indexState":"Finished","indexType":"HNSW","indexedRows":2,"metricType":"COSINE","pendingRows":0,"totalRows":2},
      {"failReason":"","fieldName":"cat","indexName":"cat_idx","indexParams":[{"key":"index_type","value":"INVERTED"}],"indexState":"Finished","indexType":"INVERTED","indexedRows":0,"metricType":"","pendingRows":0,"totalRows":0},
      {"fieldName":"sp","indexName":"sp","indexParams":[{"key":"index_type","value":"SPARSE_INVERTED_INDEX"},{"key":"metric_type","value":"BM25"},{"key":"params","value":"{\"inverted_index_algo\":\"DAAT_MAXSCORE\"}"},{"key":"mmap.enabled","value":"false"}],"indexState":"Finished","indexType":"SPARSE_INVERTED_INDEX","metricType":"BM25"}]"#;

    pub fn probe() -> Collection {
        Collection::parse("probe", &j(DESCRIBE))
    }

    #[test]
    fn a_describe_is_read_whole() {
        let c = probe();
        assert_eq!(c.fields.len(), 13);
        assert!(c.dynamic && !c.auto_id);
        assert_eq!(c.pk().unwrap().name, "id");
        assert!(c.has_partition_key() && c.loaded());
        assert_eq!(c.aliases, ["live"]);
        assert_eq!(c.shards, Some(1));
        assert_eq!(c.partitions, Some(16));
        assert_eq!(c.consistency.as_deref(), Some("Bounded"));
        let n = c.field("n").unwrap();
        assert_eq!(n.default, Some(J::Num(7.into())));
        let tags = c.field("tags").unwrap();
        assert_eq!(tags.type_text(), "Array(VarChar(32), 8)");
        assert_eq!(c.field("title").unwrap().type_text(), "VarChar(200)");
        assert_eq!(c.field("emb").unwrap().type_text(), "FloatVector(4)");
        assert_eq!(c.field("bin").unwrap().type_text(), "BinaryVector(16)");
        assert_eq!(c.field("sp").unwrap().type_text(), "SparseFloatVector");
        assert!(c.field("sp").unwrap().function_output);
        assert_eq!(
            c.field("half").unwrap().vector(),
            Some(VectorMeta::dense(Some(3), VectorElement::F16))
        );
        assert_eq!(
            c.field("bin").unwrap().vector(),
            Some(VectorMeta::dense(Some(16), VectorElement::Bit))
        );
        assert_eq!(
            c.field("i8").unwrap().vector(),
            Some(VectorMeta::dense(Some(4), VectorElement::I8))
        );
        assert_eq!(
            c.field("bf").unwrap().vector(),
            Some(VectorMeta::dense(Some(3), VectorElement::Bf16))
        );
        assert_eq!(c.field("meta").unwrap().vector(), None);
        // The function, as create takes it: its type by name.
        assert_eq!(
            c.functions[0].compact(),
            r#"{"name":"bm25","type":"BM25","inputFieldNames":["title"],"outputFieldNames":["sp"]}"#
        );
        // Only what a user set.
        assert_eq!(
            c.user_properties(),
            [
                ("collection.ttl.seconds".to_string(), "0".to_string()),
                ("mmap.enabled".to_string(), "true".to_string())
            ]
        );
        let no = Collection::parse("x", &j(r#"{"load":"LoadStateNotLoad","fields":[]}"#));
        assert!(!no.loaded());
    }

    #[test]
    fn indexes_with_their_params() {
        let ix = parse_indexes(&j(INDEXES));
        assert_eq!(ix.len(), 3);
        assert_eq!(ix[0].index_type, "HNSW");
        assert_eq!(ix[0].metric.as_deref(), Some("COSINE"));
        assert_eq!(
            J::Obj(ix[0].params.clone()).compact(),
            r#"{"M":16,"efConstruction":200}"#
        );
        assert_eq!(ix[0].indexed_rows, Some(2));
        assert_eq!(ix[1].metric, None);
        assert_eq!(
            ix[2].extra,
            [("mmap.enabled".to_string(), "false".to_string())]
        );
        assert_eq!(
            index_json(&ix[2]).compact(),
            r#"{"fieldName":"sp","indexName":"sp","metricType":"BM25","indexType":"SPARSE_INVERTED_INDEX","params":{"inverted_index_algo":"DAAT_MAXSCORE","mmap.enabled":false}}"#
        );
    }

    #[test]
    fn columns_are_the_scalars_the_dynamic_keys_then_the_vectors() {
        let c = probe();
        let cols = columns(
            &c,
            &[
                j(r#"{"id":1,"extra":"x","distance":3,"title":"a"}"#),
                j(r#"{"id":2,"extra":"y","n2":1.5}"#),
            ],
        );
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
        assert_eq!(got[0], ("id", "Int64", false, true));
        assert_eq!(got[3], ("price", "Float", true, false));
        assert_eq!(cols[4].default_value.as_deref(), Some("7"));
        assert_eq!(
            &got[7..10],
            [
                ("extra", "VarChar", false, false),
                ("$meta.distance", "Int64", true, false),
                ("n2", "Double", true, false)
            ]
        );
        let vectors: Vec<&str> = got[10..].iter().map(|c| c.0).collect();
        assert_eq!(vectors, ["emb", "half", "bf", "bin", "sp", "i8"]);
        // Without the dynamic field, the sample's extra keys aren't columns.
        let mut fixed = probe();
        fixed.dynamic = false;
        assert_eq!(columns(&fixed, &[j(r#"{"id":1,"extra":"x"}"#)]).len(), 13);
        let auto = Collection::parse(
            "a",
            &j(
                r#"{"autoId":true,"fields":[{"name":"pk","type":"VarChar","primaryKey":true,"autoId":true,"params":[{"key":"max_length","value":"36"}]}]}"#,
            ),
        );
        let cols = columns(&auto, &[]);
        assert!(cols[0].auto_increment && cols[0].primary_key);
        assert_eq!(cols[0].data_type, "VarChar(36)");
    }

    #[test]
    fn columns_come_in_the_browses_order() {
        // The schema has the vector before a scalar and the key second.
        let c = Collection::parse(
            "films",
            &j(r#"{"enableDynamicField":true,"fields":[
                {"name":"vector","type":"FloatVector","params":[{"key":"dim","value":"2"}]},
                {"name":"id","type":"Int64","primaryKey":true},
                {"name":"name","type":"VarChar","params":[{"key":"max_length","value":"64"}]}]}"#),
        );
        let sample = [j(r#"{"id":1,"name":"a","vector":[0.5,0.25],"extra":true}"#)];
        let cols: Vec<String> = columns(&c, &sample).into_iter().map(|c| c.name).collect();
        // The key, the scalar fields, the dynamic keys, then the vectors.
        assert_eq!(cols, ["id", "name", "extra", "vector"]);
        let mut out = dbine_driver::QueryOutcome::default();
        crate::rows::push_entities(&mut out, &sample, Some(&c), false, 10);
        let browse: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(browse, cols);
    }

    #[test]
    fn the_definition_makes_it_again() {
        let c = probe();
        let ix = parse_indexes(&j(INDEXES));
        let text = definition(&c, &ix, &["recent".to_string()]);
        let reqs: Vec<&str> = text.split("\n\n").collect();
        let lines: Vec<&str> = reqs.iter().map(|r| r.lines().next().unwrap()).collect();
        assert_eq!(
            lines,
            [
                "POST /v2/vectordb/collections/create",
                "POST /v2/vectordb/collections/alter_properties",
                "POST /v2/vectordb/indexes/create",
                "POST /v2/vectordb/partitions/create",
                "POST /v2/vectordb/aliases/create",
                "POST /v2/vectordb/collections/load",
            ]
        );
        let body = |i: usize| j(reqs[i].split_once('\n').unwrap().1);
        let create = body(0);
        assert_eq!(
            create.get("collectionName").map(J::text),
            Some("probe".into())
        );
        assert_eq!(create.get("description").map(J::text), Some("probe".into()));
        assert_eq!(
            create
                .at(&["schema", "enableDynamicField"])
                .and_then(J::as_bool),
            Some(true)
        );
        let fields = create
            .at(&["schema", "fields"])
            .and_then(J::as_arr)
            .unwrap();
        assert_eq!(
            fields[0].compact(),
            r#"{"fieldName":"id","dataType":"Int64","isPrimary":true,"description":"the key"}"#
        );
        assert_eq!(
            fields[1].compact(),
            r#"{"fieldName":"title","dataType":"VarChar","elementTypeParams":{"analyzer_params":{"type":"english"},"enable_analyzer":true,"max_length":200}}"#
        );
        assert_eq!(
            fields[2].compact(),
            r#"{"fieldName":"cat","dataType":"VarChar","elementTypeParams":{"max_length":64},"isPartitionKey":true}"#
        );
        assert_eq!(
            fields[3].compact(),
            r#"{"fieldName":"price","dataType":"Float","nullable":true}"#
        );
        assert_eq!(
            fields[4].compact(),
            r#"{"fieldName":"n","dataType":"Int32","defaultValue":7}"#
        );
        assert_eq!(
            fields[6].compact(),
            r#"{"fieldName":"tags","dataType":"Array","elementDataType":"VarChar","elementTypeParams":{"max_capacity":8,"max_length":32}}"#
        );
        assert!(create.at(&["schema", "functions"]).is_some());
        // The TTL as `params.ttlSeconds`: Milvus 2.6 ignores `properties`
        // in a create.
        assert_eq!(
            create.get("params").unwrap().compact(),
            r#"{"shardsNum":1,"partitionsNum":16,"consistencyLevel":"Bounded","ttlSeconds":0}"#
        );
        assert!(create.get("properties").is_none());
        // Made without its indexes: they come after the properties.
        assert!(create.get("indexParams").is_none());
        assert_eq!(
            body(1).compact(),
            r#"{"collectionName":"probe","properties":{"mmap.enabled":"true"}}"#
        );
        let indexes = body(2);
        assert_eq!(
            indexes
                .get("indexParams")
                .and_then(J::as_arr)
                .map(|a| a.len()),
            Some(3)
        );
        assert_eq!(
            body(3).compact(),
            r#"{"collectionName":"probe","partitionName":"recent"}"#
        );
        assert_eq!(
            body(4).compact(),
            r#"{"aliasName":"live","collectionName":"probe"}"#
        );
        // A plain collection: just its create.
        let plain = Collection::parse(
            "x",
            &j(
                r#"{"fields":[{"name":"id","type":"Int64","primaryKey":true}],"load":"LoadStateNotLoad"}"#,
            ),
        );
        let text = definition(&plain, &[], &[]);
        assert_eq!(text.matches("POST ").count(), 1);
        assert!(!text.contains("partitionsNum"));
    }

    #[test]
    fn an_alias_and_the_partitions_a_user_made() {
        assert_eq!(
            alias_definition("live", "probe"),
            "POST /v2/vectordb/aliases/create\n{\n  \"aliasName\": \"live\",\n  \"collectionName\": \"probe\"\n}"
        );
        assert!(!user_partition("_default"));
        assert!(!user_partition("_default_12"));
        assert!(user_partition("_default_x"));
        assert!(user_partition("recent"));
    }

    #[test]
    fn params_as_json() {
        assert_eq!(param_json("200"), J::Num(200.into()));
        assert_eq!(param_json("true"), J::Bool(true));
        assert_eq!(param_json("+1"), J::Str("+1".into()));
        assert_eq!(param_json("english"), J::Str("english".into()));
        assert_eq!(param_json(r#"{"a":1}"#).compact(), r#"{"a":1}"#);
    }
}
