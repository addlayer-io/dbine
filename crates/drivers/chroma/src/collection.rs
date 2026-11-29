//! A collection as DBine shows it: its columns (the record's id, document,
//! uri, metadata keys and embedding) and its definition, written as the
//! console request that creates it again.
//!
//! What a collection says about itself (`GET …/collections/<name>`): its id,
//! `dimension` (fixed by the first embedding written; `null` while empty),
//! `metadata`, `configuration_json` (the HNSW or SPANN index and its space)
//! and, since Chroma 1.x, a `schema`: the index of each value type
//! (`defaults`) and of each key (`keys`), where Chroma also records every
//! metadata key written, with its type.

use crate::rows::{dense_type, metadata_column};
use dbine_driver::ColumnInfo;
use dbine_driver_elasticsearch::json::J;

/// What the session keeps of a collection.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub id: String,
    pub name: String,
    /// The embeddings' size; `None` until the first is written.
    pub dimension: Option<u32>,
    /// The whole answer.
    pub raw: J,
}

impl Info {
    /// From `GET …/collections/<name>` (or an item of the list).
    pub fn from_json(j: &J) -> Option<Info> {
        let id = j.get("id").and_then(J::as_str)?;
        let name = j.get("name").and_then(J::as_str)?;
        Some(Info {
            id: id.to_string(),
            name: name.to_string(),
            dimension: dimension(j),
            raw: j.clone(),
        })
    }
}

/// The embeddings' size a collection's info gives.
pub fn dimension(info: &J) -> Option<u32> {
    info.get("dimension")
        .and_then(J::as_u64)
        .and_then(|d| u32::try_from(d).ok())
}

/// The schema's value types, with the column type each one gives.
const VALUE_TYPES: &[(&str, &str)] = &[
    ("string", "string"),
    ("int", "integer"),
    ("float", "float"),
    ("bool", "boolean"),
    ("sparse_vector", "sparse_vector"),
    ("float_list", "array"),
];

/// A key's type in the schema: its value types (`{"int": {…}}`).
fn schema_type(value_types: &J) -> Option<&'static str> {
    VALUE_TYPES
        .iter()
        .find(|(vt, _)| value_types.get(vt).is_some_and(|v| !matches!(v, J::Null)))
        .map(|(_, t)| *t)
}

/// Chroma's value type (the schema's `string`, `int`, `float`, `bool`)
/// for a metadata column's type, as this driver or another engine spells
/// it.
pub fn metadata_value_type(data_type: &str) -> Option<&'static str> {
    let t = data_type.trim().to_ascii_lowercase();
    let head = t.split(['(', ' ']).next().unwrap_or_default();
    Some(match head {
        "string" | "text" | "varchar" | "char" | "nvarchar" | "nchar" | "character" | "citext"
        | "varchar2" | "nvarchar2" | "keyword" | "uuid" | "enum" | "str" => "string",
        "integer" | "int" | "int2" | "int4" | "int8" | "bigint" | "smallint" | "tinyint"
        | "mediumint" | "long" | "short" | "serial" | "bigserial" => "int",
        "float" | "double" | "real" | "float4" | "float8" | "numeric" | "decimal" | "number" => {
            "float"
        }
        "boolean" | "bool" | "bit" => "bool",
        _ => return None,
    })
}

/// The metadata keys: the schema's (Chroma records every key written,
/// with its type) and the sample's, by name, with their column type.
pub fn metadata_keys(info: &J, sample: &J) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    if let Some(J::Obj(keys)) = info.at(&["schema", "keys"]) {
        for (k, vt) in keys {
            if k.starts_with('#') {
                continue;
            }
            if let Some(t) = schema_type(vt) {
                fields.push((k.clone(), t.to_string()));
            }
        }
    }
    for m in sample
        .get("metadatas")
        .and_then(J::as_arr)
        .unwrap_or_default()
    {
        for (k, v) in m.as_obj().map(Vec::as_slice).unwrap_or_default() {
            let seen = crate::rows::type_of(v);
            match fields.iter_mut().find(|(n, _)| n == k) {
                // The schema says the elements' type; a list is a list.
                Some((_, t)) if seen == "array" => *t = seen.to_string(),
                Some(_) => {}
                None if !seen.is_empty() => fields.push((k.clone(), seen.to_string())),
                None => {}
            }
        }
    }
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    fields
}

/// Whether the sample has a record with a uri.
pub fn has_uris(sample: &J) -> bool {
    sample
        .get("uris")
        .and_then(J::as_arr)
        .is_some_and(|u| u.iter().any(|x| !matches!(x, J::Null)))
}

fn column(name: &str, data_type: &str, nullable: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.to_string(),
        data_type: data_type.to_string(),
        nullable,
        primary_key: false,
        auto_increment: false,
        default_value: None,
    }
}

/// The columns of a collection: `id`, `document`, `uri` (when the sample
/// has one), the metadata keys (the schema's and the sample's, by name),
/// `embedding`, then the keys that hold sparse vectors. `sample`: a `get`
/// answer with metadatas and uris.
pub fn columns(info: &J, sample: &J) -> Vec<ColumnInfo> {
    let metas = sample
        .get("metadatas")
        .and_then(J::as_arr)
        .unwrap_or_default();
    let mut out = vec![ColumnInfo {
        primary_key: true,
        ..column("id", "string", false)
    }];
    out.push(column("document", "string", true));
    if has_uris(sample) {
        out.push(column("uri", "string", true));
    }
    let keys = metadata_keys(info, sample);
    let everywhere = |k: &str| {
        !metas.is_empty()
            && metas
                .iter()
                .all(|m| m.get(k).is_some_and(|v| !matches!(v, J::Null)))
    };
    for (k, t) in keys.iter().filter(|(_, t)| t != "sparse_vector") {
        out.push(column(&metadata_column(k), t, !everywhere(k)));
    }
    out.push(column("embedding", &dense_type(dimension(info)), false));
    for (k, t) in keys.iter().filter(|(_, t)| t == "sparse_vector") {
        out.push(column(&metadata_column(k), t, true));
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

/// `v` with every object's keys by name, at any depth: Chroma keeps no
/// order for a collection's metadata, so two reads of the same one would
/// differ otherwise.
pub fn sorted(v: &J) -> J {
    match v {
        J::Obj(o) => {
            let mut o: Vec<(String, J)> = o.iter().map(|(k, x)| (k.clone(), sorted(x))).collect();
            o.sort_by(|a, b| a.0.cmp(&b.0));
            J::Obj(o)
        }
        J::Arr(a) => J::Arr(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The schema's keys whose indexes aren't as the defaults have them for
/// their value type (an inverted index turned off, a sparse vector index
/// turned on). Chroma's own keys (`#document`, `#embedding`) aren't.
pub fn schema_overrides(info: &J) -> Vec<(String, J)> {
    let Some(schema) = info.get("schema") else {
        return Vec::new();
    };
    let defaults = schema.get("defaults");
    let mut out = Vec::new();
    for (k, vts) in schema
        .get("keys")
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if k.starts_with('#') {
            continue;
        }
        let changed = vts
            .as_obj()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .any(|(vt, indexes)| {
                indexes
                    .as_obj()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .any(|(idx, v)| {
                        let on = v.get("enabled").and_then(J::as_bool);
                        let default = defaults
                            .and_then(|d| d.at(&[vt, idx, "enabled"]))
                            .and_then(J::as_bool);
                        on.is_some() && default.is_some() && on != default
                    })
            });
        if changed {
            out.push((k.clone(), without_nulls(vts)));
        }
    }
    out
}

/// The console request that creates the collection again: its name,
/// metadata and index configuration; or, when the schema turns some key's
/// index off or on against the defaults, the schema with those keys and the
/// embedding's index (Chroma takes one or the other, never both).
pub fn definition(info: &J) -> String {
    let name = info.get("name").map(J::text).unwrap_or_default();
    let mut body: Vec<(String, J)> = vec![("name".into(), J::Str(name))];
    if let Some(m @ J::Obj(o)) = info.get("metadata") {
        if !o.is_empty() {
            body.push(("metadata".into(), sorted(m)));
        }
    }
    let overrides = schema_overrides(info);
    if !overrides.is_empty() {
        let mut keys = overrides;
        if let Some(e) = info.at(&["schema", "keys", "#embedding"]) {
            keys.push(("#embedding".into(), without_nulls(e)));
        }
        let defaults = info
            .at(&["schema", "defaults"])
            .map(without_nulls)
            .unwrap_or(J::Obj(Vec::new()));
        body.push((
            "schema".into(),
            J::Obj(vec![
                ("defaults".into(), defaults),
                ("keys".into(), J::Obj(keys)),
            ]),
        ));
    } else {
        let config = info.get("configuration_json");
        let mut c: Vec<(String, J)> = Vec::new();
        for key in ["hnsw", "spann"] {
            if let Some(v) = config
                .and_then(|c| c.get(key))
                .filter(|v| !matches!(v, J::Null))
            {
                c.push((key.into(), without_nulls(v)));
            }
        }
        // The embedding function the clients use, when they know it.
        if let Some(ef) = config
            .and_then(|c| c.get("embedding_function"))
            .filter(|ef| ef.get("type").and_then(J::as_str) == Some("known"))
        {
            c.push(("embedding_function".into(), without_nulls(ef)));
        }
        if !c.is_empty() {
            body.push(("configuration".into(), J::Obj(c)));
        }
    }
    format!("POST /collections\n{}", J::Obj(body).pretty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    /// A collection as Chroma 1.4 answers for it, after records with
    /// metadata `k` (int), `f` (float), `t` (string), `b` (bool) and `arr`
    /// (a list of ints) were written.
    const INFO: &str = r##"{"id":"d41160cb-665e-4df2-9404-a4e4b3a97773","name":"docs",
      "configuration_json":{"hnsw":{"space":"cosine","ef_construction":200,"ef_search":100,"max_neighbors":32,"resize_factor":1.2,"sync_threshold":1000},"spann":null,"embedding_function":null},
      "schema":{"defaults":{"string":{"fts_index":{"enabled":false,"config":{}},"string_inverted_index":{"enabled":true,"config":{}}},
                            "float_list":{"vector_index":{"enabled":false,"config":{"space":"cosine","hnsw":{"ef_construction":200,"max_neighbors":32,"ef_search":100,"num_threads":18,"batch_size":100,"sync_threshold":1000,"resize_factor":1.2}}}},
                            "sparse_vector":{"sparse_vector_index":{"enabled":false,"config":{"embedding_function":{"type":"unknown"},"bm25":false}}},
                            "int":{"int_inverted_index":{"enabled":true,"config":{}}},
                            "float":{"float_inverted_index":{"enabled":true,"config":{}}},
                            "bool":{"bool_inverted_index":{"enabled":true,"config":{}}}},
                "keys":{"f":{"float":{"float_inverted_index":{"enabled":true,"config":{}}}},
                        "arr":{"int":{"int_inverted_index":{"enabled":true,"config":{}}}},
                        "k":{"int":{"int_inverted_index":{"enabled":true,"config":{}}}},
                        "#document":{"string":{"fts_index":{"enabled":true,"config":{}},"string_inverted_index":{"enabled":false,"config":{}}}},
                        "#embedding":{"float_list":{"vector_index":{"enabled":true,"config":{"space":"cosine","source_key":"#document","hnsw":{"ef_construction":200,"max_neighbors":32,"ef_search":100,"num_threads":18,"batch_size":100,"sync_threshold":1000,"resize_factor":1.2}}}}},
                        "t":{"string":{"fts_index":{"enabled":false,"config":{}},"string_inverted_index":{"enabled":true,"config":{}}}},
                        "b":{"bool":{"bool_inverted_index":{"enabled":true,"config":{}}}}}},
      "metadata":{"owner":"search-team","n":3},"dimension":3,"tenant":"default_tenant","database":"default_database","log_position":0,"version":0}"##;

    const SAMPLE: &str = r#"{"ids":["a","b"],"uris":[null,null],
      "metadatas":[{"k":1,"t":"x","f":1.5,"b":true,"arr":[1,2]},{"t":"y","k":2,"extra":"z"}],
      "include":["metadatas","uris"]}"#;

    #[test]
    fn the_info_the_session_keeps() {
        let i = Info::from_json(&j(INFO)).unwrap();
        assert_eq!(i.id, "d41160cb-665e-4df2-9404-a4e4b3a97773");
        assert_eq!(i.name, "docs");
        assert_eq!(i.dimension, Some(3));
        let empty = Info::from_json(&j(r#"{"id":"x","name":"y","dimension":null}"#)).unwrap();
        assert_eq!(empty.dimension, None);
        assert!(Info::from_json(&j(r#"{"error":"NotFoundError"}"#)).is_none());
    }

    #[test]
    fn columns_from_the_schema_and_a_sample() {
        let cols = columns(&j(INFO), &j(SAMPLE));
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
                ("id", "string", false, true),
                ("document", "string", true, false),
                ("arr", "array", true, false),
                ("b", "boolean", true, false),
                ("extra", "string", true, false),
                ("f", "float", true, false),
                ("k", "integer", false, false),
                ("t", "string", false, false),
                ("embedding", "vector(3)", false, false),
            ]
        );
        // A uri in the sample shows the column; a key named like a field is
        // shown apart; an empty collection still has its fields.
        let cols = columns(
            &j(r#"{"id":"x","name":"y","dimension":null}"#),
            &j(r#"{"ids":["a"],"uris":["s3://x"],"metadatas":[{"document":"d"}]}"#),
        );
        let names: Vec<_> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            ["id", "document", "uri", "metadata.document", "embedding"]
        );
        assert_eq!(cols[4].data_type, "vector");
    }

    #[test]
    fn a_sparse_key_is_a_vector_column_at_the_end() {
        let info = j(
            r#"{"id":"x","name":"y","dimension":2,"schema":{"defaults":{},"keys":{
            "sp":{"sparse_vector":{"sparse_vector_index":{"enabled":true,"config":{"bm25":true}}}},
            "t":{"string":{"string_inverted_index":{"enabled":true,"config":{}}}}}}}"#,
        );
        let cols = columns(&info, &j(r#"{"ids":[],"metadatas":[]}"#));
        let got: Vec<(&str, &str)> = cols
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "string"),
                ("document", "string"),
                ("t", "string"),
                ("embedding", "vector(2)"),
                ("sp", "sparse_vector"),
            ]
        );
    }

    #[test]
    fn the_definition_creates_it_again() {
        let text = definition(&j(INFO));
        let (line, body) = text.split_once('\n').unwrap();
        assert_eq!(line, "POST /collections");
        let body = j(body);
        assert_eq!(body.get("name").and_then(J::as_str), Some("docs"));
        assert_eq!(
            body.at(&["metadata", "owner"]).and_then(J::as_str),
            Some("search-team")
        );
        assert_eq!(
            body.at(&["configuration", "hnsw", "space"])
                .and_then(J::as_str),
            Some("cosine")
        );
        assert_eq!(
            body.at(&["configuration", "hnsw", "max_neighbors"])
                .and_then(J::as_u64),
            Some(32)
        );
        // Nulls left out; the schema only when it changes an index.
        assert!(body.at(&["configuration", "spann"]).is_none());
        assert!(body.at(&["configuration", "embedding_function"]).is_none());
        assert!(body.get("schema").is_none());

        // SPANN (Chroma Cloud), an embedding function the clients know, no
        // metadata.
        let text = definition(&j(r#"{"id":"x","name":"cloud","metadata":null,
            "configuration_json":{"hnsw":null,"spann":{"space":"ip","search_nprobe":64,"write_nprobe":32},
            "embedding_function":{"type":"known","name":"openai","config":{"model_name":"text-embedding-3-small"}}}}"#));
        let body = j(text.split_once('\n').unwrap().1);
        assert!(body.get("metadata").is_none());
        assert_eq!(
            body.at(&["configuration", "spann", "search_nprobe"])
                .and_then(J::as_u64),
            Some(64)
        );
        assert_eq!(
            body.at(&["configuration", "embedding_function", "name"])
                .and_then(J::as_str),
            Some("openai")
        );
        assert!(body.at(&["configuration", "hnsw"]).is_none());
    }

    #[test]
    fn a_key_with_its_index_changed_makes_a_schema() {
        let info = j(r##"{"id":"x","name":"notes","metadata":{"a":1},
          "configuration_json":{"hnsw":{"space":"ip","ef_construction":100},"spann":null,"embedding_function":null},
          "schema":{"defaults":{"string":{"fts_index":{"enabled":false,"config":{}},"string_inverted_index":{"enabled":true,"config":{}}},
                                "int":{"int_inverted_index":{"enabled":true,"config":{}}}},
                    "keys":{"body":{"string":{"string_inverted_index":{"enabled":false,"config":{}}}},
                            "n":{"int":{"int_inverted_index":{"enabled":true,"config":{}}}},
                            "#document":{"string":{"fts_index":{"enabled":true,"config":{}}}},
                            "#embedding":{"float_list":{"vector_index":{"enabled":true,"config":{"space":"ip","source_key":"#document","hnsw":{"ef_construction":100,"num_threads":18}}}}}}}}"##);
        let text = definition(&info);
        let body = j(text.split_once('\n').unwrap().1);
        assert!(body.get("configuration").is_none());
        assert_eq!(body.at(&["metadata", "a"]).and_then(J::as_u64), Some(1));
        assert_eq!(
            body.at(&[
                "schema",
                "keys",
                "body",
                "string",
                "string_inverted_index",
                "enabled"
            ])
            .and_then(J::as_bool),
            Some(false)
        );
        // The key as the defaults have it isn't repeated; the embedding's
        // index is.
        assert!(body.at(&["schema", "keys", "n"]).is_none());
        assert!(body.at(&["schema", "keys", "#document"]).is_none());
        assert_eq!(
            body.at(&[
                "schema",
                "keys",
                "#embedding",
                "float_list",
                "vector_index",
                "config",
                "space"
            ])
            .and_then(J::as_str),
            Some("ip")
        );
        assert!(body.at(&["schema", "defaults"]).is_some());
    }
}
