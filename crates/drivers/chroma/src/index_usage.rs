//! A collection's indexes (`Session::index_usage`), as its definitions:
//!
//! - the record id, which Chroma always indexes: the primary key;
//! - the document's full-text index (`#document`, `fts_index`);
//! - each metadata key's inverted index, by value type
//!   (`string_inverted_index`, `int_…`, `float_…`, `bool_…`), from the
//!   schema, where Chroma records every key written; one turned off is
//!   listed as disabled;
//! - a sparse vector's index (Chroma Cloud);
//! - the embedding's vector index: HNSW, or SPANN on Chroma Cloud, with its
//!   space and parameters.
//!
//! Chroma counts no use per index: the report has no counters and says so.
//! On Chroma Cloud, `indexing_status` says how many writes the indexes
//! have taken in, which the note adds.

use crate::rows::metadata_column;
use dbine_driver::vector::{param, VectorIndex};
use dbine_driver::{IndexUsage, IndexUsageReport};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// The report of a collection (`info`: `GET …/collections/<c>`; `indexing`:
/// its `indexing_status`, Chroma Cloud only).
pub fn report(info: &J, indexing: Option<&J>) -> IndexUsageReport {
    let mut indexes = vec![IndexUsage {
        name: "id".into(),
        kind: "id".into(),
        unique: true,
        primary_key: true,
        key_columns: vec!["id".into()],
        ..Default::default()
    }];
    let on = |v: &J| v.get("enabled").and_then(J::as_bool);
    let keys: Vec<(String, J)> = info
        .at(&["schema", "keys"])
        .and_then(J::as_obj)
        .cloned()
        .unwrap_or_default();
    // The document's full-text index (and an inverted one, if turned on).
    if let Some(doc) = keys.iter().find(|(k, _)| k == "#document").map(|(_, v)| v) {
        for (idx, v) in doc.get("string").and_then(J::as_obj).into_iter().flatten() {
            let listed = idx == "fts_index" || on(v) == Some(true);
            if listed {
                indexes.push(IndexUsage {
                    name: "document".into(),
                    kind: idx.clone(),
                    key_columns: vec!["document".into()],
                    disabled: on(v) == Some(false),
                    ..Default::default()
                });
            }
        }
    }
    let mut scalar = Vec::new();
    let mut sparse = Vec::new();
    for (key, vts) in keys.iter().filter(|(k, _)| !k.starts_with('#')) {
        let column = metadata_column(key);
        for (vt, idxs) in vts.as_obj().into_iter().flatten() {
            for (idx, v) in idxs.as_obj().into_iter().flatten() {
                if vt == "sparse_vector" {
                    if on(v) == Some(true) {
                        let params: BTreeMap<String, String> = v
                            .get("config")
                            .and_then(J::as_obj)
                            .into_iter()
                            .flatten()
                            .filter(|(_, x)| x.is_scalar() && !matches!(x, J::Null))
                            .map(|(k, x)| (k.clone(), x.text()))
                            .collect();
                        sparse.push(IndexUsage {
                            name: column.clone(),
                            kind: idx.clone(),
                            key_columns: vec![column.clone()],
                            vector: Some(VectorIndex {
                                algorithm: Some("sparse".into()),
                                metric: None,
                                params,
                            }),
                            ..Default::default()
                        });
                    }
                    continue;
                }
                if !idx.ends_with("_inverted_index") && on(v) != Some(true) {
                    continue;
                }
                scalar.push(IndexUsage {
                    name: column.clone(),
                    kind: idx.clone(),
                    key_columns: vec![column.clone()],
                    disabled: on(v) == Some(false),
                    ..Default::default()
                });
            }
        }
    }
    scalar.sort_by(|a, b| a.name.cmp(&b.name).then(a.kind.cmp(&b.kind)));
    indexes.extend(scalar);
    indexes.extend(sparse);
    // The embedding's index.
    let config = info.get("configuration_json");
    let set = |k: &str| {
        config
            .and_then(|c| c.get(k))
            .filter(|v| v.as_obj().is_some())
    };
    let (algorithm, settings) = match (set("hnsw"), set("spann")) {
        (_, Some(s)) => ("spann", Some(s)),
        (Some(h), None) => ("hnsw", Some(h)),
        (None, None) => ("hnsw", None),
    };
    let mut vi = VectorIndex {
        algorithm: Some(algorithm.into()),
        metric: None,
        params: BTreeMap::new(),
    };
    for (k, v) in settings.and_then(J::as_obj).into_iter().flatten() {
        if matches!(v, J::Null) {
            continue;
        }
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
    indexes.push(IndexUsage {
        name: "embedding".into(),
        kind: algorithm.to_ascii_uppercase(),
        key_columns: vec!["embedding".into()],
        vector: Some(vi),
        ..Default::default()
    });
    let mut note = String::from("Chroma no cuenta cuántas veces se usa cada índice.");
    let n = |k: &str| indexing.and_then(|s| s.get(k)).and_then(J::as_u64);
    if let (Some(done), Some(total)) = (n("num_indexed_ops"), n("total_ops")) {
        note.push_str(&format!(
            " Escrituras que ya están en los índices: {done} de {total}; las que faltan se buscan sin índice hasta que entran."
        ));
    }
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

impl crate::ChromaSession {
    pub(crate) async fn index_report(
        &self,
        table: &dbine_driver::ObjectRef,
    ) -> dbine_driver::Result<Option<IndexUsageReport>> {
        let info = self.fresh_info(&table.name).await?;
        // Chroma Cloud only: Chroma's own server answers that it has none.
        let indexing = self
            .call(
                "GET",
                &format!("{}/{}/indexing_status", self.collections(), info.id),
                None,
            )
            .await
            .ok();
        Ok(Some(report(&info.raw, indexing.as_ref())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = r##"{"id":"1","name":"docs","dimension":3,
      "configuration_json":{"hnsw":{"space":"cosine","ef_construction":200,"ef_search":100,"max_neighbors":32,"resize_factor":1.2,"sync_threshold":1000},"spann":null},
      "schema":{"defaults":{},"keys":{
        "#document":{"string":{"fts_index":{"enabled":true,"config":{}},"string_inverted_index":{"enabled":false,"config":{}}}},
        "#embedding":{"float_list":{"vector_index":{"enabled":true,"config":{"space":"cosine"}}}},
        "title":{"string":{"fts_index":{"enabled":false,"config":{}},"string_inverted_index":{"enabled":true,"config":{}}}},
        "n":{"int":{"int_inverted_index":{"enabled":true,"config":{}}}},
        "hidden":{"string":{"string_inverted_index":{"enabled":false,"config":{}}}},
        "id":{"string":{"string_inverted_index":{"enabled":true,"config":{}}}},
        "terms":{"sparse_vector":{"sparse_vector_index":{"enabled":true,"config":{"bm25":true}}}}}}}"##;

    #[test]
    fn the_id_the_document_the_keys_and_the_embedding() {
        let r = report(&J::parse(INFO).unwrap(), None);
        let got: Vec<(&str, &str, bool)> = r
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.kind.as_str(), i.disabled))
            .collect();
        assert_eq!(
            got,
            [
                ("id", "id", false),
                ("document", "fts_index", false),
                ("hidden", "string_inverted_index", true),
                ("metadata.id", "string_inverted_index", false),
                ("n", "int_inverted_index", false),
                ("title", "string_inverted_index", false),
                ("terms", "sparse_vector_index", false),
                ("embedding", "HNSW", false),
            ]
        );
        let id = &r.indexes[0];
        assert!(id.primary_key && id.unique);
        assert_eq!(id.key_columns, ["id"]);
        assert_eq!(r.indexes[3].key_columns, ["metadata.id"]);
        let terms = r.indexes[6].vector.clone().unwrap();
        assert_eq!(terms.params.get("bm25").map(String::as_str), Some("true"));
        let e = r.indexes[7].vector.clone().unwrap();
        assert_eq!(e.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(e.metric.as_deref(), Some("cosine"));
        assert_eq!(e.params.get(param::M).map(String::as_str), Some("32"));
        assert_eq!(
            e.params.get(param::EF_CONSTRUCTION).map(String::as_str),
            Some("200")
        );
        assert_eq!(e.params.get("ef_search").map(String::as_str), Some("100"));
        assert!(!e.params.contains_key("space"));
        // No counters: nothing is judged, and the note says so.
        assert!(!r.stats_available && !r.seek_scan_split && !r.writes_counted);
        assert!(r.note.unwrap().contains("no cuenta"));
        assert!(r.foreign_keys.is_empty());
    }

    #[test]
    fn spann_and_chroma_clouds_indexing() {
        let info = J::parse(
            r#"{"id":"1","name":"c","dimension":8,"configuration_json":{"hnsw":null,"spann":{"space":"ip","search_nprobe":64}}}"#,
        )
        .unwrap();
        let st = J::parse(
            r#"{"op_indexing_progress":0.5,"num_unindexed_ops":5,"num_indexed_ops":5,"total_ops":10}"#,
        )
        .unwrap();
        let r = report(&info, Some(&st));
        let e = r.indexes.last().unwrap();
        assert_eq!(e.kind, "SPANN");
        let v = e.vector.clone().unwrap();
        assert_eq!(v.algorithm.as_deref(), Some("spann"));
        assert_eq!(v.metric.as_deref(), Some("ip"));
        assert_eq!(
            v.params.get("search_nprobe").map(String::as_str),
            Some("64")
        );
        assert!(r.note.unwrap().contains("5 de 10"));
        // Without a schema: the id and the embedding.
        assert_eq!(r.indexes.len(), 2);
    }
}
