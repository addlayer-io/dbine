//! A collection as DBine shows it: its columns (the point id, the payload
//! fields and the vectors) and its definition, written as the console
//! requests that create it again.

use crate::rows::vector_specs;
use dbine_driver::ColumnInfo;
use dbine_driver_elasticsearch::json::J;

/// The columns of a collection: `id`, then the payload fields (indexed
/// ones with their index type, the rest as seen in `sample`), then the
/// vectors. `info`: the `result` of `GET /collections/<c>`.
pub fn columns(info: &J, sample: &[J]) -> Vec<ColumnInfo> {
    let specs = vector_specs(info);
    let vector_names: Vec<String> = specs.iter().map(|s| s.column()).collect();
    let numeric_ids = sample
        .iter()
        .all(|p| matches!(p.get("id"), Some(J::Num(_))));
    let mut out = vec![ColumnInfo {
        name: "id".into(),
        data_type: if numeric_ids { "integer" } else { "uuid" }.into(),
        nullable: false,
        primary_key: true,
        auto_increment: false,
        default_value: None,
    }];
    // Payload fields: the indexed ones first (with their index type), then
    // the others in the order the sample shows them.
    let mut fields: Vec<(String, String)> = Vec::new();
    if let Some(J::Obj(schema)) = info.get("payload_schema") {
        for (name, idx) in schema {
            let t = idx.get("data_type").map(J::text).unwrap_or_default();
            fields.push((name.clone(), t));
        }
    }
    for p in sample {
        if let Some(J::Obj(payload)) = p.get("payload") {
            for (k, v) in payload {
                if !fields.iter().any(|(n, _)| n == k) {
                    fields.push((k.clone(), observed_type(v).into()));
                }
            }
        }
    }
    for (name, data_type) in fields {
        let everywhere = !sample.is_empty()
            && sample.iter().all(|p| {
                p.at(&["payload", &name])
                    .is_some_and(|v| !matches!(v, J::Null))
            });
        let shown = if name == "id" || vector_names.contains(&name) {
            format!("payload.{name}")
        } else {
            name
        };
        out.push(ColumnInfo {
            name: shown,
            data_type,
            nullable: !everywhere,
            primary_key: false,
            auto_increment: false,
            default_value: None,
        });
    }
    for s in &specs {
        let data_type = if s.sparse {
            "sparse_vector".to_string()
        } else {
            crate::schema::dense_type(s.multi, s.dims, s.elem)
        };
        out.push(ColumnInfo {
            name: s.column(),
            data_type,
            // The unnamed vector is every point's; named ones may be missing.
            nullable: !s.name.is_empty(),
            primary_key: false,
            auto_increment: false,
            default_value: None,
        });
    }
    out
}

/// A payload value's type as seen.
fn observed_type(v: &J) -> &'static str {
    match v {
        J::Null => "null",
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "float",
        J::Num(_) => "integer",
        J::Str(_) => "string",
        J::Arr(_) => "array",
        J::Obj(_) => "object",
    }
}

/// A path segment, percent-encoded.
pub fn seg(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `v` without the keys whose value is `null`, at any depth.
fn without_nulls(v: &J) -> J {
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

/// The console requests that create the collection `name` again: its
/// `PUT` with the settings that can be given at creation, then one `PUT …/index`
/// per payload index.
pub fn definition(name: &str, info: &J) -> String {
    let config = info.get("config");
    let params = config.and_then(|c| c.get("params"));
    let mut body: Vec<(String, J)> = Vec::new();
    let mut put = |key: &str, v: Option<&J>| {
        if let Some(v) = v.filter(|v| !matches!(v, J::Null)) {
            body.push((key.to_string(), without_nulls(v)));
        }
    };
    for key in [
        "vectors",
        "sparse_vectors",
        "shard_number",
        "sharding_method",
        "replication_factor",
        "write_consistency_factor",
        "on_disk_payload",
    ] {
        put(key, params.and_then(|p| p.get(key)));
    }
    put("hnsw_config", config.and_then(|c| c.get("hnsw_config")));
    // The info's `optimizer_config` is creation's `optimizers_config`.
    put(
        "optimizers_config",
        config.and_then(|c| c.get("optimizer_config")),
    );
    put("wal_config", config.and_then(|c| c.get("wal_config")));
    put(
        "quantization_config",
        config.and_then(|c| c.get("quantization_config")),
    );
    put(
        "strict_mode_config",
        config.and_then(|c| c.get("strict_mode_config")),
    );
    // The collection's own key-value notes (Qdrant 1.16 and later).
    put("metadata", config.and_then(|c| c.get("metadata")));
    let path = format!("/collections/{}", seg(name));
    let mut text = format!("PUT {path}\n{}", J::Obj(body).pretty());
    if let Some(J::Obj(schema)) = info.get("payload_schema") {
        for (field, idx) in schema {
            let field_schema = match idx.get("params") {
                Some(p @ J::Obj(_)) => without_nulls(p),
                _ => idx.get("data_type").cloned().unwrap_or(J::Null),
            };
            let req = J::Obj(vec![
                ("field_name".into(), J::Str(field.clone())),
                ("field_schema".into(), field_schema),
            ]);
            // Waits, so what the script runs next finds the index.
            text.push_str(&format!("\n\nPUT {path}/index?wait=true\n{}", req.pretty()));
        }
    }
    text
}

/// An alias's definition: the request that creates it.
pub fn alias_definition(alias: &str, collection: &str) -> String {
    let create = J::Obj(vec![
        ("collection_name".into(), J::Str(collection.into())),
        ("alias_name".into(), J::Str(alias.into())),
    ]);
    let body = J::Obj(vec![(
        "actions".into(),
        J::Arr(vec![J::Obj(vec![("create_alias".into(), create)])]),
    )]);
    format!("POST /collections/aliases\n{}", body.pretty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    const INFO: &str = r#"{"status":"green","points_count":3,
      "config":{"params":{"vectors":{"text":{"size":4,"distance":"Cosine"},"image":{"size":3,"distance":"Dot","datatype":"uint8","on_disk":true}},
                          "sparse_vectors":{"bm25":{"modifier":"idf"}},"shard_number":2,"replication_factor":1,
                          "write_consistency_factor":1,"on_disk_payload":true},
                "hnsw_config":{"m":16,"ef_construct":100,"full_scan_threshold":10000,"max_indexing_threads":0,"on_disk":false},
                "optimizer_config":{"deleted_threshold":0.2,"vacuum_min_vector_number":1000,"default_segment_number":0,"max_segment_size":null,"memmap_threshold":null,"indexing_threshold":10000,"flush_interval_sec":5,"max_optimization_threads":null},
                "wal_config":{"wal_capacity_mb":32,"wal_segments_ahead":0},
                "quantization_config":{"scalar":{"type":"int8","always_ram":true}},
                "strict_mode_config":{"enabled":false},
                "metadata":{"owner":"search-team","embedding_model":"bge-small"}},
      "payload_schema":{"title":{"data_type":"keyword","points":3},"price":{"data_type":"float","points":2,"params":{"type":"float","is_principal":true}}}}"#;

    #[test]
    fn columns_from_the_config_the_indexes_and_a_sample() {
        let cols = columns(
            &j(INFO),
            &[
                j(r#"{"id":1,"payload":{"title":"a","price":3.5,"tags":["x"]}}"#),
                j(r#"{"id":2,"payload":{"title":"b","in_stock":true}}"#),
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
        assert_eq!(
            got,
            [
                ("id", "integer", false, true),
                ("title", "keyword", false, false),
                ("price", "float", true, false),
                ("tags", "array", true, false),
                ("in_stock", "boolean", true, false),
                ("text", "vector(4)", true, false),
                ("image", "vector(3, uint8)", true, false),
                ("bm25", "sparse_vector", true, false),
            ]
        );
        // Ids that are UUIDs; and a payload field that collides with a vector's name.
        let cols = columns(
            &j(r#"{"config":{"params":{"vectors":{"size":2,"distance":"Dot"}}}}"#),
            &[j(
                r#"{"id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","payload":{"vector":1,"id":"x"}}"#,
            )],
        );
        let names: Vec<_> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "payload.vector", "payload.id", "vector"]);
        assert_eq!(cols[0].data_type, "uuid");
    }

    /// The same type wherever the column shows: the tree, the schema, results.
    #[test]
    fn a_multivector_column_says_its_size() {
        let info = j(
            r#"{"config":{"params":{"vectors":{"colbert":{"size":2,"distance":"Cosine","multivector_config":{"comparator":"max_sim"}}}}}}"#,
        );
        let cols = columns(&info, &[]);
        assert_eq!(cols[1].data_type, "multivector(2)");
        let mut out = dbine_driver::QueryOutcome::default();
        crate::rows::push_result(
            &mut out,
            &j(r#"{"points":[{"id":1,"vector":{"colbert":[[1.0,0.0],[0.0,1.0]]}}]}"#),
            &crate::rows::vector_specs(&info),
            10,
        );
        assert_eq!(out.results[0].columns[1].type_name, "multivector(2)");
    }

    #[test]
    fn the_definition_creates_it_again() {
        let text = definition("my demo", &j(INFO));
        let (create, rest) = text.split_once("\n\n").unwrap();
        let (line, body) = create.split_once('\n').unwrap();
        assert_eq!(line, "PUT /collections/my%20demo");
        let body = j(body);
        assert_eq!(
            body.at(&["vectors", "image", "datatype"])
                .and_then(J::as_str),
            Some("uint8")
        );
        assert_eq!(
            body.at(&["vectors", "image", "on_disk"])
                .and_then(J::as_bool),
            Some(true)
        );
        assert_eq!(
            body.at(&["sparse_vectors", "bm25", "modifier"])
                .and_then(J::as_str),
            Some("idf")
        );
        assert_eq!(body.get("shard_number").and_then(J::as_u64), Some(2));
        assert_eq!(body.at(&["hnsw_config", "m"]).and_then(J::as_u64), Some(16));
        assert!(body.at(&["quantization_config", "scalar"]).is_some());
        // What creation takes under another name, and nulls left out.
        assert!(body.get("optimizers_config").is_some());
        assert!(body
            .at(&["optimizers_config", "max_segment_size"])
            .is_none());
        assert!(body.get("optimizer_config").is_none());
        assert!(body.get("strict_mode_config").is_some());
        assert!(body.get("wal_config").is_some());
        assert_eq!(
            body.at(&["metadata", "owner"]).and_then(J::as_str),
            Some("search-team")
        );
        // One request per payload index, in the schema's order.
        let indexes: Vec<&str> = rest.split("\n\n").collect();
        assert_eq!(indexes.len(), 2);
        assert_eq!(
            indexes[0],
            "PUT /collections/my%20demo/index?wait=true\n{\n  \"field_name\": \"title\",\n  \"field_schema\": \"keyword\"\n}"
        );
        let price = j(indexes[1].split_once('\n').unwrap().1);
        assert_eq!(
            price.at(&["field_schema", "type"]).and_then(J::as_str),
            Some("float")
        );
        assert_eq!(
            price
                .at(&["field_schema", "is_principal"])
                .and_then(J::as_bool),
            Some(true)
        );
        // Without indexes: just the collection.
        let plain = definition(
            "x",
            &j(r#"{"config":{"params":{"vectors":{"size":2,"distance":"Dot"}}}}"#),
        );
        assert!(!plain.contains("/index"));
        assert!(plain.starts_with("PUT /collections/x\n{"));
    }

    #[test]
    fn an_alias_is_the_request_that_makes_it() {
        let text = alias_definition("live", "demo");
        let (line, body) = text.split_once('\n').unwrap();
        assert_eq!(line, "POST /collections/aliases");
        assert_eq!(
            j(body).compact(),
            r#"{"actions":[{"create_alias":{"collection_name":"demo","alias_name":"live"}}]}"#
        );
    }
}
