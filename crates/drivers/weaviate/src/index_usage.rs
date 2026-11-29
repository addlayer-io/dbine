//! A collection's indexes (`Session::index_usage`): their structure and
//! state, as `/v1/schema` and `/v1/nodes?output=verbose` describe them.
//!
//! - the object id, which Weaviate always indexes: the primary key;
//! - each property's inverted indexes: filterable (`indexFilterable`, a
//!   roaring bitmap for `where`), searchable (`indexSearchable`, the BM25
//!   index of a text, with its tokenization) and range (`indexRangeFilters`,
//!   for greater-than and less-than on numbers and dates);
//! - the collection-wide ones of `invertedIndexConfig`: timestamps, null
//!   state and property length;
//! - each vector's index: HNSW, flat or dynamic, its distance, its build
//!   settings and its compression (PQ, BQ, SQ, RQ), or none (`skip`).
//!
//! The state is each shard's: its objects, its vector index status
//! (`READY`, `INDEXING`, `READONLY`), the vectors waiting for it and whether
//! it's compressed. Weaviate counts no use per index: the report has no
//! counters and says so.

use crate::class::Class;
use crate::ddl::{metric_of, quantization_on};
use dbine_driver::vector::{param, VectorIndex};
use dbine_driver::{IndexUsage, IndexUsageReport};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

fn flag(p: &J, key: &str) -> bool {
    p.get(key).and_then(J::as_bool).unwrap_or(false)
}

/// The report of `class`; `shards`: its shards of `/v1/nodes?output=verbose`
/// (one tenant's, for a tenant).
pub fn report(class: &Class, shards: &[&J]) -> IndexUsageReport {
    let mut indexes = vec![IndexUsage {
        name: "id".into(),
        kind: "id".into(),
        unique: true,
        primary_key: true,
        key_columns: vec!["id".into()],
        ..Default::default()
    }];
    let vector_names: Vec<String> = class.vectors.iter().map(|v| v.column()).collect();
    for p in &class.properties {
        let column = if vector_names.contains(&p.name) {
            format!("properties.{}", p.name)
        } else {
            p.name.clone()
        };
        let mut add = |suffix: &str, kind: String| {
            indexes.push(IndexUsage {
                name: format!("{column} ({suffix})"),
                kind,
                key_columns: vec![column.clone()],
                ..Default::default()
            });
        };
        if flag(&p.raw, "indexFilterable") {
            add("indexFilterable", "filterable".into());
        }
        if flag(&p.raw, "indexSearchable") {
            add(
                "indexSearchable",
                match &p.tokenization {
                    Some(t) => format!("searchable (BM25, {t})"),
                    None => "searchable (BM25)".into(),
                },
            );
        }
        if flag(&p.raw, "indexRangeFilters") {
            add("indexRangeFilters", "rangeable".into());
        }
    }
    let inverted = class.raw.get("invertedIndexConfig");
    for (key, column, kind) in [
        (
            "indexTimestamps",
            "_creationTimeUnix, _lastUpdateTimeUnix",
            "timestamps",
        ),
        ("indexNullState", "(nulos)", "null state"),
        (
            "indexPropertyLength",
            "(largo de las propiedades)",
            "property length",
        ),
    ] {
        if inverted.is_some_and(|i| flag(i, key)) {
            indexes.push(IndexUsage {
                name: key.to_string(),
                kind: kind.into(),
                key_columns: column.split(", ").map(str::to_string).collect(),
                ..Default::default()
            });
        }
    }
    for v in &class.vectors {
        let c = &v.index_config;
        let mut params = BTreeMap::new();
        let mut put = |key: &str, value: Option<&J>| {
            if let Some(x) = value.filter(|x| !matches!(x, J::Null)) {
                params.insert(key.to_string(), x.text());
            }
        };
        let hnsw = if v.index_type == "dynamic" {
            c.get("hnsw")
        } else {
            Some(c)
        };
        if v.index_type != "flat" {
            put(param::M, hnsw.and_then(|h| h.get("maxConnections")));
            put(
                param::EF_CONSTRUCTION,
                hnsw.and_then(|h| h.get("efConstruction")),
            );
            put("ef", hnsw.and_then(|h| h.get("ef")));
            put(
                "flatSearchCutoff",
                hnsw.and_then(|h| h.get("flatSearchCutoff")),
            );
            put("filterStrategy", hnsw.and_then(|h| h.get("filterStrategy")));
        }
        if v.index_type == "dynamic" {
            put("threshold", c.get("threshold"));
        }
        put(
            "vectorCacheMaxObjects",
            hnsw.and_then(|h| h.get("vectorCacheMaxObjects")),
        );
        let quantized = hnsw
            .and_then(quantization_on)
            .or_else(|| c.get("flat").and_then(quantization_on))
            .or_else(|| quantization_on(c));
        if let Some(q) = quantized {
            params.insert(param::QUANTIZATION.into(), q.into());
        }
        if v.multi {
            params.insert("multivector".into(), "true".into());
        }
        if v.vectorizer != "none" {
            params.insert("vectorizer".into(), v.vectorizer.clone());
        }
        let skipped = flag(c, "skip");
        indexes.push(IndexUsage {
            name: v.column(),
            kind: if skipped {
                "sin índice (skip)".into()
            } else {
                v.index_type.to_uppercase()
            },
            key_columns: vec![v.column()],
            vector: Some(VectorIndex {
                algorithm: Some(if skipped {
                    "none".into()
                } else {
                    v.index_type.clone()
                }),
                metric: Some(metric_of(&v.distance)),
                params,
            }),
            ..Default::default()
        });
    }
    // One sentence per line: the counters Weaviate lacks, then each
    // shard's state.
    let mut note = vec!["Weaviate no cuenta cuántas veces se usa cada índice.".to_string()];
    for s in shards {
        let text = |k: &str| s.get(k).map(J::text).unwrap_or_default();
        let name = text("name");
        note.push(format!(
            "Shard {name}: {} objetos, índice vectorial {}.",
            text("objectCount"),
            text("vectorIndexingStatus")
        ));
        if let Some(q) = s
            .get("vectorQueueLength")
            .and_then(J::as_u64)
            .filter(|q| *q > 0)
        {
            note.push(format!("Shard {name}: {q} vectores esperan su índice."));
        }
        if s.get("compressed").and_then(J::as_bool) == Some(true) {
            note.push(format!(
                "Shard {name}: su índice vectorial está comprimido."
            ));
        }
        if s.get("loaded").and_then(J::as_bool) == Some(false) {
            note.push(format!("Shard {name}: no está cargado."));
        }
    }
    let note = note.join("\n");
    IndexUsageReport {
        since: None,
        stats_available: false,
        note: Some(note),
        indexes,
        foreign_keys: Vec::new(),
        seek_scan_split: false,
        writes_counted: false,
    }
}

impl crate::WeaviateSession {
    pub(crate) async fn index_report(
        &self,
        table: &dbine_driver::ObjectRef,
    ) -> dbine_driver::Result<Option<IndexUsageReport>> {
        let (name, tenant) = Self::target(table);
        let class = self.class_of(&name).await?;
        let nodes = self.get("/v1/nodes?output=verbose").await.ok();
        let shards: Vec<&J> = crate::monitor::shards(nodes.as_ref())
            .into_iter()
            .map(|(_, s)| s)
            .filter(|s| s.get("class").and_then(J::as_str) == Some(class.name.as_str()))
            .filter(|s| {
                tenant
                    .as_deref()
                    .is_none_or(|t| s.get("name").and_then(J::as_str) == Some(t))
            })
            .collect();
        Ok(Some(report(&class, &shards)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::parse;

    #[test]
    fn the_inverted_and_the_vector_indexes() {
        // The server fills in each flag.
        let raw = r#"{"class":"A","invertedIndexConfig":{"indexTimestamps":true,"indexNullState":false},
            "properties":[
              {"dataType":["text"],"name":"title","tokenization":"word","indexFilterable":true,"indexSearchable":true,"indexRangeFilters":false},
              {"dataType":["int"],"name":"n","indexFilterable":true,"indexSearchable":false,"indexRangeFilters":true},
              {"dataType":["blob"],"name":"img","indexFilterable":false,"indexSearchable":false}],
            "vectorConfig":{
              "text":{"vectorizer":{"none":{}},"vectorIndexType":"hnsw","vectorIndexConfig":{"distance":"cosine","maxConnections":32,"efConstruction":128,"ef":-1,"pq":{"enabled":false},"rq":{"enabled":true,"bits":8}}},
              "img":{"vectorizer":{"none":{}},"vectorIndexType":"flat","vectorIndexConfig":{"distance":"l2-squared","bq":{"enabled":true}}},
              "dyn":{"vectorizer":{"text2vec-openai":{}},"vectorIndexType":"dynamic","vectorIndexConfig":{"distance":"dot","threshold":10000,"hnsw":{"maxConnections":16},"flat":{}}},
              "raw":{"vectorizer":{"none":{}},"vectorIndexType":"hnsw","vectorIndexConfig":{"distance":"cosine","skip":true}}}}"#;
        let c = parse(&J::parse(raw).unwrap());
        let shard = J::parse(r#"{"class":"A","name":"s1","objectCount":7,"vectorIndexingStatus":"INDEXING","vectorQueueLength":3,"compressed":true,"loaded":true}"#).unwrap();
        let r = report(&c, &[&shard]);
        let got: Vec<(&str, &str)> = r
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.kind.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "id"),
                ("title (indexFilterable)", "filterable"),
                ("title (indexSearchable)", "searchable (BM25, word)"),
                ("n (indexFilterable)", "filterable"),
                ("n (indexRangeFilters)", "rangeable"),
                ("indexTimestamps", "timestamps"),
                ("text", "HNSW"),
                ("img", "FLAT"),
                ("dyn", "DYNAMIC"),
                ("raw", "sin índice (skip)"),
            ]
        );
        assert!(r.indexes[0].primary_key && r.indexes[0].unique);
        let text = r.indexes[6].vector.as_ref().unwrap();
        assert_eq!(text.metric.as_deref(), Some("cosine"));
        assert_eq!(text.params.get(param::M).map(String::as_str), Some("32"));
        assert_eq!(
            text.params.get(param::QUANTIZATION).map(String::as_str),
            Some("rq")
        );
        let img = r.indexes[7].vector.as_ref().unwrap();
        assert_eq!(img.algorithm.as_deref(), Some("flat"));
        assert_eq!(
            img.params.get(param::QUANTIZATION).map(String::as_str),
            Some("bq")
        );
        assert!(!img.params.contains_key(param::M));
        let dynamic = r.indexes[8].vector.as_ref().unwrap();
        assert_eq!(
            dynamic.params.get("threshold").map(String::as_str),
            Some("10000")
        );
        assert_eq!(dynamic.params.get(param::M).map(String::as_str), Some("16"));
        assert_eq!(
            dynamic.params.get("vectorizer").map(String::as_str),
            Some("text2vec-openai")
        );
        assert_eq!(
            r.indexes[9].vector.as_ref().unwrap().algorithm.as_deref(),
            Some("none")
        );
        // Structure and state, no counters.
        assert!(!r.stats_available);
        let note = r.note.unwrap();
        assert!(note.contains("no cuenta"), "{note}");
        assert!(
            note.contains("\nShard s1: 7 objetos, índice vectorial INDEXING.\nShard s1: 3 vectores esperan su índice.\nShard s1: su índice vectorial está comprimido."),
            "{note}"
        );
    }
}
