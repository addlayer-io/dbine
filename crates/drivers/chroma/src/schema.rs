//! A collection as a [`TableSchema`] (the ER diagram, the script generator,
//! schema compare, clone and migrations), the way [`crate::ddl`] writes it
//! back, and the tree's row estimates (each collection's count).

use crate::collection::{columns, schema_overrides, sorted, without_nulls, Info};
use dbine_driver::stats::RowEstimate;
use dbine_driver::vector::param;
use dbine_driver::{
    kinds, ColumnDef, IndexDef, KeyDef, ObjectRef, Result, TableSchema, VectorIndex,
};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// The collection from its info (`GET …/collections/<c>`) and a sample of
/// its records (a `get` answer with metadatas and uris).
pub fn table_schema(info: &J, sample: &J) -> TableSchema {
    let overrides = schema_overrides(info);
    let mut out: Vec<ColumnDef> = Vec::new();
    for c in columns(info, sample) {
        let key = c
            .name
            .strip_prefix("metadata.")
            .filter(|k| crate::rows::RESERVED.contains(k))
            .unwrap_or(&c.name)
            .to_string();
        let mut options = BTreeMap::new();
        if let Some((_, vts)) = overrides.iter().find(|(k, _)| *k == key) {
            if c.data_type == "sparse_vector" {
                if let Some(b) = vts
                    .at(&["sparse_vector", "sparse_vector_index", "config", "bm25"])
                    .and_then(J::as_bool)
                {
                    options.insert("bm25".into(), b.to_string());
                }
            } else {
                // A key whose inverted index is off.
                let off = vts.as_obj().into_iter().flatten().any(|(_, idx)| {
                    idx.as_obj().into_iter().flatten().any(|(name, v)| {
                        name.ends_with("_inverted_index")
                            && v.get("enabled").and_then(J::as_bool) == Some(false)
                    })
                });
                if off {
                    options.insert("inverted_index".into(), "false".into());
                }
            }
        }
        out.push(ColumnDef {
            name: c.name,
            data_type: c.data_type,
            nullable: c.nullable,
            options,
            ..Default::default()
        });
    }
    // The embedding's index: HNSW, or SPANN on Chroma Cloud.
    let config = info.get("configuration_json");
    let (algorithm, settings) = match (
        config
            .and_then(|c| c.get("hnsw"))
            .filter(|h| h.as_obj().is_some()),
        config
            .and_then(|c| c.get("spann"))
            .filter(|h| h.as_obj().is_some()),
    ) {
        (_, Some(sp)) => ("spann", Some(without_nulls(sp))),
        (Some(h), None) => ("hnsw", Some(without_nulls(h))),
        (None, None) => ("hnsw", None),
    };
    let mut vi = VectorIndex {
        algorithm: Some(algorithm.into()),
        metric: Some("l2".into()),
        params: BTreeMap::new(),
    };
    for (k, v) in settings.as_ref().and_then(J::as_obj).into_iter().flatten() {
        match k.as_str() {
            "space" => vi.metric = Some(v.text()),
            "max_neighbors" => {
                vi.params.insert(param::M.into(), v.text());
            }
            other => {
                vi.params.insert(other.to_string(), v.text());
            }
        }
    }
    let mut options = BTreeMap::new();
    if let Some(m @ J::Obj(o)) = info.get("metadata") {
        if !o.is_empty() {
            options.insert("metadata".into(), sorted(m).compact());
        }
    }
    if let Some(ef) = config
        .and_then(|c| c.get("embedding_function"))
        .filter(|ef| ef.get("type").and_then(J::as_str) == Some("known"))
    {
        options.insert(
            "embedding_function".into(),
            sorted(&without_nulls(ef)).compact(),
        );
    }
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: info.get("name").map(J::text).unwrap_or_default(),
        columns: out,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![IndexDef {
            name: "embedding".into(),
            columns: vec!["embedding".into()],
            vector: Some(vi),
            ..Default::default()
        }],
        options,
        ..Default::default()
    }
}

/// The server said the collection isn't there (dropped since it was
/// listed): a 404, or the 412 Chroma answers while a collection being
/// dropped is still listed without its segments.
pub fn gone(e: &dbine_driver::Error) -> bool {
    matches!(e, dbine_driver::Error::Query(m)
        if m.ends_with("(HTTP 404)") || (m.ends_with("(HTTP 412)") && m.contains("segment")))
}

fn object(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.to_string(),
    }
}

/// The collections of the session's database, sorted by name.
pub(crate) async fn collection_names(s: &crate::ChromaSession) -> Result<Vec<String>> {
    let mut names: Vec<String> = s
        .list_all(&s.collections())
        .await?
        .iter()
        .filter_map(|c| c.get("name").map(J::text))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// A collection's info and sample; `None` when it was dropped meanwhile.
async fn read_one(s: &crate::ChromaSession, name: &str) -> Result<Option<(Info, J)>> {
    let info = match s.fresh_info(name).await {
        Err(e) if gone(&e) => return Ok(None),
        r => r?,
    };
    let sample = match s.sample(&info).await {
        Err(e) if gone(&e) => return Ok(None),
        r => r?,
    };
    Ok(Some(((*info).clone(), sample)))
}

/// Every collection with its info and a sample.
pub(crate) async fn database_schema(s: &crate::ChromaSession) -> Result<Vec<TableSchema>> {
    let mut out = Vec::new();
    for name in collection_names(s).await? {
        if let Some((info, sample)) = read_one(s, &name).await? {
            out.push(table_schema(&info.raw, &sample));
        }
    }
    Ok(out)
}

/// Each collection's record count.
pub(crate) async fn row_estimates(s: &crate::ChromaSession) -> Result<Vec<RowEstimate>> {
    let mut out = Vec::new();
    for name in collection_names(s).await? {
        let info = match s.info(&name).await {
            Err(e) if gone(&e) => continue,
            r => r?,
        };
        let count = match s
            .call(
                "GET",
                &format!("{}/{}/count", s.collections(), info.id),
                None,
            )
            .await
        {
            Err(e) if gone(&e) => continue,
            r => r?,
        };
        if let Some(rows) = count.as_u64() {
            out.push(RowEstimate {
                object: object(&name),
                rows,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::table_ddl;
    use dbine_driver::DdlParts;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    const INFO: &str = r##"{"id":"d41160cb-665e-4df2-9404-a4e4b3a97773","name":"docs",
      "configuration_json":{"hnsw":{"space":"cosine","ef_construction":200,"ef_search":100,"max_neighbors":32,"resize_factor":1.2,"sync_threshold":1000},"spann":null,
                            "embedding_function":{"type":"known","name":"default","config":{}}},
      "schema":{"defaults":{"string":{"fts_index":{"enabled":false,"config":{}},"string_inverted_index":{"enabled":true,"config":{}}},
                            "int":{"int_inverted_index":{"enabled":true,"config":{}}}},
                "keys":{"t":{"string":{"string_inverted_index":{"enabled":false,"config":{}}}},
                        "k":{"int":{"int_inverted_index":{"enabled":true,"config":{}}}},
                        "#embedding":{"float_list":{"vector_index":{"enabled":true,"config":{"space":"cosine"}}}}}},
      "metadata":{"owner":"it"},"dimension":3}"##;

    const SAMPLE: &str =
        r#"{"ids":["a","b"],"uris":[null,null],"metadatas":[{"k":1,"t":"x"},{"k":2}]}"#;

    #[test]
    fn a_collection_as_a_table() {
        let t = table_schema(&j(INFO), &j(SAMPLE));
        assert_eq!(t.kind, "collection");
        assert_eq!(t.name, "docs");
        let cols: Vec<(&str, &str, bool)> = t
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "string", false),
                ("document", "string", true),
                ("k", "integer", false),
                ("t", "string", true),
                ("embedding", "vector(3)", false),
            ]
        );
        let t_col = t.columns.iter().find(|c| c.name == "t").unwrap();
        assert_eq!(
            t_col.options.get("inverted_index").map(String::as_str),
            Some("false")
        );
        assert!(t.columns[2].options.is_empty());
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
        let ix = &t.indexes[0];
        assert_eq!(ix.columns, ["embedding"]);
        let vi = ix.vector.as_ref().unwrap();
        assert_eq!(vi.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(vi.metric.as_deref(), Some("cosine"));
        assert_eq!(vi.params.get("m").map(String::as_str), Some("32"));
        assert_eq!(
            vi.params.get("ef_construction").map(String::as_str),
            Some("200")
        );
        assert_eq!(vi.params.get("ef_search").map(String::as_str), Some("100"));
        assert_eq!(
            vi.params.get("resize_factor").map(String::as_str),
            Some("1.2")
        );
        assert_eq!(
            t.options.get("metadata").map(String::as_str),
            Some(r#"{"owner":"it"}"#)
        );
        assert!(t
            .options
            .get("embedding_function")
            .unwrap()
            .contains("default"));
    }

    #[test]
    fn what_it_reads_the_ddl_writes_back() {
        let t = table_schema(&j(INFO), &j(SAMPLE));
        let script = table_ddl(
            &t,
            DdlParts {
                drop: false,
                if_exists: false,
                create: true,
                indexes: true,
                foreign_keys: false,
            },
        )
        .unwrap();
        let body = j(script.split("POST /collections\n").nth(1).unwrap());
        // `t` has its index off: the schema form, with the embedding's index.
        assert_eq!(
            body.at(&[
                "schema",
                "keys",
                "t",
                "string",
                "string_inverted_index",
                "enabled"
            ])
            .and_then(J::as_bool),
            Some(false)
        );
        let hnsw = body
            .at(&[
                "schema",
                "keys",
                "#embedding",
                "float_list",
                "vector_index",
                "config",
                "hnsw",
            ])
            .unwrap();
        assert_eq!(hnsw.get("max_neighbors").and_then(J::as_u64), Some(32));
        assert_eq!(hnsw.get("ef_construction").and_then(J::as_u64), Some(200));
        assert_eq!(
            body.at(&["metadata", "owner"]).and_then(J::as_str),
            Some("it")
        );
        // Without the override: the configuration form, the same settings.
        let mut plain = t.clone();
        for c in &mut plain.columns {
            c.options.clear();
        }
        let script = table_ddl(
            &plain,
            DdlParts {
                drop: false,
                if_exists: false,
                create: true,
                indexes: true,
                foreign_keys: false,
            },
        )
        .unwrap();
        let body = j(script.split("POST /collections\n").nth(1).unwrap());
        assert_eq!(
            body.at(&["configuration", "hnsw"]).unwrap().compact(),
            r#"{"space":"cosine","ef_construction":200,"ef_search":100,"max_neighbors":32,"resize_factor":1.2,"sync_threshold":1000}"#
        );
        assert_eq!(
            body.at(&["configuration", "embedding_function", "name"])
                .and_then(J::as_str),
            Some("default")
        );
    }

    #[test]
    fn a_collection_dropped_meanwhile_is_gone() {
        use dbine_driver::Error;
        assert!(gone(&Error::Query(
            "Collection [x] does not exist (HTTP 404)".into()
        )));
        assert!(gone(&Error::Query(
            "Missing field: [Missing metadata segment] (HTTP 412)".into()
        )));
        assert!(!gone(&Error::Query(
            "Invalid where clause (HTTP 400)".into()
        )));
        assert!(!gone(&Error::Connect("x".into())));
    }

    #[test]
    fn spann_and_an_empty_collection() {
        let t = table_schema(
            &j(r#"{"id":"x","name":"c","dimension":null,"metadata":null,
                   "configuration_json":{"hnsw":null,"spann":{"space":"ip","search_nprobe":64,"ef_search":null}}}"#),
            &j(r#"{"ids":[],"metadatas":[]}"#),
        );
        let vi = t.indexes[0].vector.as_ref().unwrap();
        assert_eq!(vi.algorithm.as_deref(), Some("spann"));
        assert_eq!(vi.metric.as_deref(), Some("ip"));
        assert_eq!(
            vi.params.get("search_nprobe").map(String::as_str),
            Some("64")
        );
        assert!(!vi.params.contains_key("ef_search"));
        assert!(t.options.is_empty());
        assert_eq!(t.columns.last().unwrap().data_type, "vector");
    }
}
