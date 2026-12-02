//! A store's indexes (`Session::index_usage`), from `GETSTORE`:
//!
//! - `key`, the vector every entry is keyed by: the primary key, which
//!   `GETKEY` and `DELKEY` find by its numbers;
//! - each predicate index, one field each;
//! - its algorithm indexes on the key: the KD-tree (Euclidean) and the
//!   HNSW, with its distance and settings.
//!
//! Ahnlich counts no use per index: the report has no counters and says
//! so, with the store's entries and size.

use crate::monitor::size_text;
use crate::proto::db::server::StoreInfo;
use crate::{rows, schema};
use dbine_driver::{IndexUsage, IndexUsageReport, ObjectRef, Result};

/// The report of a store.
pub fn report(info: &StoreInfo) -> IndexUsageReport {
    let mut indexes = vec![IndexUsage {
        name: rows::KEY.into(),
        kind: format!("clave ({})", rows::vector_type(Some(info.dimension))),
        unique: true,
        primary_key: true,
        key_columns: vec![rows::KEY.into()],
        ..Default::default()
    }];
    let mut predicates: Vec<&String> = info.predicate_indices.iter().collect();
    predicates.sort();
    for field in predicates {
        let column = rows::column_of(field);
        indexes.push(IndexUsage {
            name: column.clone(),
            kind: "predicado".into(),
            key_columns: vec![column],
            ..Default::default()
        });
    }
    // The KD-tree first, as the definition writes them.
    let mut algorithms: Vec<_> = info
        .non_linear_indices
        .iter()
        .filter(|i| i.index.is_some())
        .map(schema::vector_index)
        .collect();
    algorithms.sort_by_key(|i| i.name != "kdtree");
    for ix in algorithms {
        let kind = match ix.name.as_str() {
            "kdtree" => "KD-tree",
            _ => "HNSW",
        };
        let mut vector = ix.vector.clone();
        if let Some(v) = &mut vector {
            v.params.extend(ix.options.clone());
        }
        indexes.push(IndexUsage {
            name: ix.name.clone(),
            kind: kind.into(),
            key_columns: vec![rows::KEY.into()],
            vector,
            ..Default::default()
        });
    }
    IndexUsageReport {
        since: None,
        stats_available: false,
        note: Some(format!(
            "Ahnlich no cuenta cuántas veces se usa cada índice. El almacén tiene {} entradas y ocupa {}.",
            info.len,
            size_text(info.size_in_bytes)
        )),
        indexes,
        foreign_keys: Vec::new(),
        seek_scan_split: false,
        writes_counted: false,
    }
}

impl crate::AhnlichSession {
    pub(crate) async fn index_report(&self, table: &ObjectRef) -> Result<Option<IndexUsageReport>> {
        let (name, schema) = crate::target(table);
        let info = self.client.get_store(name, schema).await?;
        Ok(Some(report(&info)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::algorithm::algorithms::DistanceMetric;
    use crate::proto::algorithm::nonlinear::{
        non_linear_index::Index, HnswConfig, KdTreeConfig, NonLinearIndex,
    };

    #[test]
    fn the_key_the_predicates_and_the_algorithm_indexes() {
        let info = StoreInfo {
            name: "docs".into(),
            len: 7,
            size_in_bytes: 4096,
            dimension: 3,
            predicate_indices: vec!["lang".into(), "key".into()],
            non_linear_indices: vec![
                NonLinearIndex {
                    index: Some(Index::Hnsw(HnswConfig {
                        distance: Some(DistanceMetric::Cosine as i32),
                        maximum_connections: Some(24),
                        extend_candidates: Some(true),
                        ..Default::default()
                    })),
                },
                NonLinearIndex {
                    index: Some(Index::Kdtree(KdTreeConfig {})),
                },
            ],
        };
        let r = report(&info);
        let names: Vec<&str> = r.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["key", "metadata.key", "lang", "kdtree", "hnsw"]);
        let key = &r.indexes[0];
        assert!(key.primary_key && key.unique);
        assert_eq!(key.kind, "clave (vector(3))");
        // A field named `key` is shown as its column.
        assert_eq!(r.indexes[1].key_columns, ["metadata.key"]);
        let kd = r.indexes[3].vector.clone().unwrap();
        assert_eq!(
            (kd.algorithm.as_deref(), kd.metric.as_deref()),
            (Some("kdtree"), Some("l2"))
        );
        let h = r.indexes[4].vector.clone().unwrap();
        assert_eq!(h.metric.as_deref(), Some("cosine"));
        assert_eq!(h.params.get("m").map(String::as_str), Some("24"));
        assert_eq!(
            h.params.get("extend_candidates").map(String::as_str),
            Some("true")
        );
        assert!(!r.stats_available && !r.seek_scan_split && !r.writes_counted);
        assert!(r.note.unwrap().contains("7 entradas y ocupa 4.0 KiB"));
    }
}
