//! A collection as a [`TableSchema`] (the ER diagram, the script generator,
//! schema compare, clone and migrations), the way [`crate::ddl`] writes it
//! back, and the tree's row estimates (`points_count`).

use crate::collection::columns;
use crate::ddl::{
    metric_of, quantization_name, DEFAULT_EF, DEFAULT_M, JSON_OPTIONS, SCALAR_OPTIONS,
};
use crate::rows::{element_name, vector_specs};
use dbine_driver::stats::RowEstimate;
use dbine_driver::vector::param;
use dbine_driver::{
    kinds, ColumnDef, IndexDef, KeyDef, ObjectRef, Result, TableSchema, VectorElement, VectorIndex,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// `v` without the keys whose value is null, at any depth.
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

/// A setting's value as an option's text.
fn text(v: &J) -> String {
    match v {
        J::Str(s) => s.clone(),
        other => other.compact(),
    }
}

fn u64_at(v: Option<&J>, key: &str) -> Option<u64> {
    v.and_then(|h| h.get(key)).and_then(J::as_u64)
}

/// A dense vector's type: `vector(4)`, `vector(3, uint8)`, `multivector(2)`.
pub(crate) fn dense_type(multi: bool, dims: Option<u32>, elem: VectorElement) -> String {
    let head = if multi { "multivector" } else { "vector" };
    match (dims, elem) {
        (Some(d), VectorElement::F32) => format!("{head}({d})"),
        (Some(d), e) => format!("{head}({d}, {})", element_name(e)),
        (None, _) => head.to_string(),
    }
}

/// The collection `name` from its info (`GET /collections/<c>`'s `result`)
/// and a sample of its points (for the payload fields).
pub fn table_schema(name: &str, info: &J, sample: &[J]) -> TableSchema {
    let config = info.get("config");
    let params = config.and_then(|c| c.get("params"));
    let specs = vector_specs(info);
    let mut cols = columns(info, sample);
    // `columns` puts the vectors last: they're made here, with their settings.
    cols.truncate(cols.len().saturating_sub(specs.len()));
    let mut out: Vec<ColumnDef> = cols
        .into_iter()
        .map(|c| ColumnDef {
            name: c.name,
            data_type: c.data_type,
            nullable: c.nullable,
            ..Default::default()
        })
        .collect();
    let collection_hnsw = config.and_then(|c| c.get("hnsw_config"));
    let (cm, cef) = (
        u64_at(collection_hnsw, "m").unwrap_or(DEFAULT_M),
        u64_at(collection_hnsw, "ef_construct").unwrap_or(DEFAULT_EF),
    );
    let mut indexes = Vec::new();
    for s in &specs {
        let column = s.column();
        let raw = if s.sparse {
            params.and_then(|p| p.at(&["sparse_vectors", &s.name]))
        } else if s.name.is_empty() {
            params.and_then(|p| p.get("vectors"))
        } else {
            params.and_then(|p| p.at(&["vectors", &s.name]))
        };
        let mut options = BTreeMap::new();
        if column == "vector" {
            options.insert("unnamed".into(), s.name.is_empty().to_string());
        }
        if s.sparse {
            let index = raw.and_then(|r| r.get("index"));
            for k in ["on_disk", "datatype", "full_scan_threshold"] {
                if let Some(v) = index
                    .and_then(|i| i.get(k))
                    .filter(|v| !matches!(v, J::Null))
                {
                    options.insert(k.to_string(), text(v));
                }
            }
            if let Some(m) = raw
                .and_then(|r| r.get("modifier"))
                .filter(|v| !matches!(v, J::Null))
            {
                options.insert("modifier".into(), text(m));
            }
            out.push(ColumnDef {
                name: column,
                data_type: "sparse_vector".into(),
                nullable: true,
                options,
                ..Default::default()
            });
            continue;
        }
        if let Some(d) = raw
            .and_then(|r| r.get("on_disk"))
            .filter(|v| !matches!(v, J::Null))
        {
            options.insert("on_disk".into(), text(d));
        }
        out.push(ColumnDef {
            name: column.clone(),
            data_type: dense_type(s.multi, s.dims, s.elem),
            nullable: !s.name.is_empty(),
            options,
            ..Default::default()
        });
        // Its index: the vector's own HNSW over the collection's.
        let own = raw.and_then(|r| r.get("hnsw_config"));
        let m = u64_at(own, "m").unwrap_or(cm);
        let ef = u64_at(own, "ef_construct").unwrap_or(cef);
        let mut vi = VectorIndex {
            algorithm: Some(if m == 0 { "flat" } else { "hnsw" }.into()),
            metric: s.distance.as_deref().map(metric_of),
            params: BTreeMap::new(),
        };
        if m != 0 {
            vi.params.insert(param::M.into(), m.to_string());
            vi.params
                .insert(param::EF_CONSTRUCTION.into(), ef.to_string());
        }
        let mut ix_options = BTreeMap::new();
        if let Some(J::Obj(h)) = own.map(without_nulls) {
            let extra: Obj = h
                .into_iter()
                .filter(|(k, _)| k != "m" && k != "ef_construct")
                .collect();
            if !extra.is_empty() {
                ix_options.insert("hnsw_config".into(), J::Obj(extra).compact());
            }
        }
        if let Some(q) = raw
            .and_then(|r| r.get("quantization_config"))
            .filter(|q| q.as_obj().is_some())
        {
            if let Some(n) = quantization_name(q) {
                vi.params.insert(param::QUANTIZATION.into(), n);
            }
            ix_options.insert("quantization_config".into(), without_nulls(q).compact());
        }
        indexes.push(IndexDef {
            name: column.clone(),
            columns: vec![column],
            options: ix_options,
            vector: Some(vi),
            ..Default::default()
        });
    }
    // Payload indexes, by the name their column shows.
    let mut payload: Vec<IndexDef> = Vec::new();
    if let Some(J::Obj(schema)) = info.get("payload_schema") {
        for (field, idx) in schema {
            let shown = if field == "id" || specs.iter().any(|s| s.column() == *field) {
                format!("payload.{field}")
            } else {
                field.clone()
            };
            let mut options = BTreeMap::new();
            if let Some(J::Obj(p)) = idx.get("params") {
                for (k, v) in p {
                    if k != "type" && !matches!(v, J::Null) {
                        options.insert(k.clone(), text(&without_nulls(v)));
                    }
                }
            }
            payload.push(IndexDef {
                name: shown.clone(),
                columns: vec![shown],
                kind: idx.get("data_type").map(J::text),
                options,
                ..Default::default()
            });
        }
    }
    payload.sort_by(|a, b| a.name.cmp(&b.name));
    indexes.extend(payload);
    let mut options = BTreeMap::new();
    for k in SCALAR_OPTIONS {
        if let Some(v) = params
            .and_then(|p| p.get(k))
            .filter(|v| !matches!(v, J::Null))
        {
            options.insert(k.to_string(), text(v));
        }
    }
    for k in JSON_OPTIONS {
        // The info says `optimizer_config`; creation takes `optimizers_config`.
        let from = if *k == "optimizers_config" {
            "optimizer_config"
        } else {
            k
        };
        if let Some(v) = config
            .and_then(|c| c.get(from))
            .filter(|v| v.as_obj().is_some())
        {
            options.insert(k.to_string(), without_nulls(v).compact());
        }
    }
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.to_string(),
        columns: out,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes,
        options,
        ..Default::default()
    }
}

/// The points a collection's info counts.
pub fn points_count(info: &J) -> Option<u64> {
    info.get("points_count").and_then(J::as_u64)
}

/// The collections' names, sorted (aliases left out: they're collections).
pub(crate) async fn collection_names(s: &crate::QdrantSession) -> Result<Vec<String>> {
    let list = s.get("/collections").await?;
    let mut names: Vec<String> = list
        .get("collections")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|c| c.get("name").map(J::text))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// The server said the collection isn't there (dropped since it was listed).
pub fn gone(e: &dbine_driver::Error) -> bool {
    matches!(e, dbine_driver::Error::Query(m) if m.ends_with("(HTTP 404)"))
}

/// A collection's info and sample; `None` when it was dropped meanwhile.
async fn read_one(
    s: &crate::QdrantSession,
    name: &str,
    sample: bool,
) -> Result<Option<(J, Vec<J>)>> {
    let info = match s.collection_info(name).await {
        Err(e) if gone(&e) => return Ok(None),
        r => r?,
    };
    let points = if sample {
        match s.sample(name).await {
            Err(e) if gone(&e) => return Ok(None),
            r => r?,
        }
    } else {
        Vec::new()
    };
    Ok(Some((info, points)))
}

/// Every collection with its info and a sample.
pub(crate) async fn database_schema(s: &crate::QdrantSession) -> Result<Vec<TableSchema>> {
    let mut out = Vec::new();
    for name in collection_names(s).await? {
        if let Some((info, sample)) = read_one(s, &name, true).await? {
            out.push(table_schema(&name, &info, &sample));
        }
    }
    Ok(out)
}

/// Each collection's `points_count` (the collection's own metadata).
pub(crate) async fn row_estimates(s: &crate::QdrantSession) -> Result<Vec<RowEstimate>> {
    let mut out = Vec::new();
    for name in collection_names(s).await? {
        let Some((info, _)) = read_one(s, &name, false).await? else {
            continue;
        };
        if let Some(rows) = points_count(&info) {
            out.push(RowEstimate {
                object: ObjectRef {
                    kind: kinds::COLLECTION.into(),
                    schema: None,
                    name,
                },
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

    const INFO: &str = r#"{"status":"green","points_count":3,"config":{
      "params":{"vectors":{"text":{"size":4,"distance":"Cosine","on_disk":true,"hnsw_config":{"m":32,"payload_m":8}},
                           "image":{"size":3,"distance":"Dot","datatype":"uint8","quantization_config":{"binary":{"always_ram":null}}},
                           "colbert":{"size":2,"distance":"Euclid","multivector_config":{"comparator":"max_sim"},"hnsw_config":{"m":0}}},
                "sparse_vectors":{"bm25":{"index":{"on_disk":true,"datatype":"float16"},"modifier":"idf"}},
                "shard_number":2,"replication_factor":1,"write_consistency_factor":1,"on_disk_payload":true},
      "hnsw_config":{"m":16,"ef_construct":100,"full_scan_threshold":10000,"max_indexing_threads":0,"on_disk":false},
      "optimizer_config":{"deleted_threshold":0.2,"indexing_threshold":10000,"max_segment_size":null},
      "wal_config":{"wal_capacity_mb":32,"wal_segments_ahead":0},
      "quantization_config":null},
      "payload_schema":{"title":{"data_type":"keyword","points":3},
                        "body":{"data_type":"text","params":{"type":"text","tokenizer":"word","lowercase":true,"min_token_len":null},"points":1},
                        "text":{"data_type":"keyword","points":1}}}"#;

    #[test]
    fn a_collection_as_a_table_schema() {
        let t = table_schema(
            "docs",
            &j(INFO),
            &[j(r#"{"id":1,"payload":{"title":"a","n":1,"text":"x"}}"#)],
        );
        assert_eq!(t.kind, "collection");
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
        let cols: Vec<(&str, &str)> = t
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "integer"),
                ("title", "keyword"),
                ("body", "text"),
                ("payload.text", "keyword"),
                ("n", "integer"),
                ("text", "vector(4)"),
                ("image", "vector(3, uint8)"),
                ("colbert", "multivector(2)"),
                ("bm25", "sparse_vector"),
            ]
        );
        let c = |n: &str| t.columns.iter().find(|c| c.name == n).unwrap();
        assert_eq!(
            c("text").options.get("on_disk").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            c("bm25").options.get("modifier").map(String::as_str),
            Some("idf")
        );
        assert_eq!(
            c("bm25").options.get("datatype").map(String::as_str),
            Some("float16")
        );
        let ix = |n: &str| t.indexes.iter().find(|i| i.name == n).unwrap();
        let text = ix("text").vector.as_ref().unwrap();
        assert_eq!(text.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(text.metric.as_deref(), Some("cosine"));
        assert_eq!(text.params.get("m").map(String::as_str), Some("32"));
        assert_eq!(
            text.params.get("ef_construction").map(String::as_str),
            Some("100")
        );
        assert_eq!(
            ix("text").options.get("hnsw_config").map(String::as_str),
            Some(r#"{"payload_m":8}"#)
        );
        let image = ix("image");
        assert_eq!(image.vector.as_ref().unwrap().metric.as_deref(), Some("ip"));
        assert_eq!(
            image
                .vector
                .as_ref()
                .unwrap()
                .params
                .get("quantization")
                .map(String::as_str),
            Some("binary")
        );
        let colbert = ix("colbert").vector.as_ref().unwrap();
        assert_eq!(colbert.algorithm.as_deref(), Some("flat"));
        assert_eq!(colbert.metric.as_deref(), Some("l2"));
        // Payload indexes, sorted, by the name their column shows.
        let payload: Vec<(&str, Option<&str>)> = t
            .indexes
            .iter()
            .filter(|i| i.vector.is_none())
            .map(|i| (i.name.as_str(), i.kind.as_deref()))
            .collect();
        assert_eq!(
            payload,
            [
                ("body", Some("text")),
                ("payload.text", Some("keyword")),
                ("title", Some("keyword"))
            ]
        );
        assert_eq!(
            ix("body").options,
            BTreeMap::from([
                ("lowercase".to_string(), "true".to_string()),
                ("tokenizer".to_string(), "word".to_string())
            ])
        );
        assert_eq!(t.options.get("shard_number").map(String::as_str), Some("2"));
        assert_eq!(
            t.options.get("on_disk_payload").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            t.options.get("optimizers_config").map(String::as_str),
            Some(r#"{"deleted_threshold":0.2,"indexing_threshold":10000}"#)
        );
        assert!(!t.options.contains_key("quantization_config"));
    }

    #[test]
    fn what_is_read_is_written_back_the_same() {
        let t = table_schema("docs", &j(INFO), &[]);
        let script = table_ddl(
            &t,
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
        let create = script
            .split("\n\n")
            .find(|r| r.contains("PUT /collections/docs\n"))
            .unwrap();
        let body = j(create.split_once("PUT /collections/docs\n").unwrap().1);
        let params = j(INFO);
        let params = params.at(&["config", "params"]).unwrap();
        // The vectors and sparse vectors as the server reported them.
        assert_eq!(
            body.get("vectors").unwrap().compact(),
            without_nulls(params.get("vectors").unwrap()).compact()
        );
        assert_eq!(
            body.get("sparse_vectors").unwrap().compact(),
            params.get("sparse_vectors").unwrap().compact()
        );
        assert_eq!(body.get("shard_number").and_then(J::as_u64), Some(2));
        assert!(body.get("optimizers_config").is_some());
        assert!(script.contains(r#""field_name": "text""#), "{script}");
        assert!(script.contains(r#""tokenizer": "word""#), "{script}");
        // The unnamed default vector stays unnamed; a named `vector` stays named.
        for (info, unnamed) in [
            (
                r#"{"config":{"params":{"vectors":{"size":2,"distance":"Dot"}}}}"#,
                true,
            ),
            (
                r#"{"config":{"params":{"vectors":{"vector":{"size":2,"distance":"Dot"}}}}}"#,
                false,
            ),
        ] {
            let t = table_schema("x", &j(info), &[]);
            let script = table_ddl(
                &t,
                DdlParts {
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let body = j(script.split_once("PUT /collections/x\n").unwrap().1);
            assert_eq!(body.at(&["vectors", "size"]).is_some(), unnamed, "{script}");
        }
    }

    #[test]
    fn a_collection_dropped_meanwhile_is_left_out() {
        assert!(gone(&dbine_driver::Error::Query(
            "Not found: Collection `x` doesn't exist! (HTTP 404)".into()
        )));
        assert!(!gone(&dbine_driver::Error::Query("boom (HTTP 500)".into())));
        assert!(!gone(&dbine_driver::Error::Connect("refused".into())));
    }

    #[test]
    fn row_counts_are_the_collection_s() {
        assert_eq!(points_count(&j(INFO)), Some(3));
        assert_eq!(points_count(&j("{}")), None);
    }
}
