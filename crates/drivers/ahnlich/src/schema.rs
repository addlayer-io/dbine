//! A store as a [`TableSchema`] (the ER diagram, the script generator,
//! schema compare, clone and migrations), the way [`crate::ddl`] writes it
//! back, and the tree's row counts (each store's `len`).

use crate::proto::algorithm::algorithms::DistanceMetric;
use crate::proto::algorithm::nonlinear::{non_linear_index::Index, NonLinearIndex};
use crate::proto::db::server::StoreInfo;
use crate::proto::keyval::DbStoreEntry;
use crate::{dsl, rows, store};
use dbine_driver::stats::RowEstimate;
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, ColumnDef, IndexDef, KeyDef, ObjectRef, Result, TableSchema, VectorIndex,
};
use std::collections::BTreeMap;

/// A non-linear index as a vector index row on `key`.
pub fn vector_index(i: &NonLinearIndex) -> IndexDef {
    let (name, vi, options) = match &i.index {
        Some(Index::Hnsw(c)) => {
            let distance = c
                .distance
                .and_then(|d| DistanceMetric::try_from(d).ok())
                .unwrap_or(DistanceMetric::Euclidean);
            let mut params = BTreeMap::new();
            params.insert(
                param::M.to_string(),
                c.maximum_connections.unwrap_or(dsl::HNSW_M).to_string(),
            );
            params.insert(
                param::EF_CONSTRUCTION.to_string(),
                c.ef_construction
                    .unwrap_or(dsl::HNSW_EF_CONSTRUCTION)
                    .to_string(),
            );
            let mut options = BTreeMap::new();
            if let Some(m0) = c.maximum_connections_zero.filter(|m| *m != dsl::HNSW_M0) {
                options.insert("maximum_connections_zero".to_string(), m0.to_string());
            }
            for (k, v) in [
                ("extend_candidates", c.extend_candidates),
                ("keep_pruned_connections", c.keep_pruned_connections),
            ] {
                if v == Some(true) {
                    options.insert(k.to_string(), "true".into());
                }
            }
            (
                "hnsw",
                VectorIndex {
                    algorithm: Some("hnsw".into()),
                    metric: Some(
                        match distance {
                            DistanceMetric::Euclidean => metric::L2,
                            DistanceMetric::Cosine => metric::COSINE,
                            DistanceMetric::DotProduct => metric::IP,
                        }
                        .into(),
                    ),
                    params,
                },
                options,
            )
        }
        _ => (
            "kdtree",
            VectorIndex {
                algorithm: Some("kdtree".into()),
                metric: Some(metric::L2.into()),
                params: BTreeMap::new(),
            },
            BTreeMap::new(),
        ),
    };
    IndexDef {
        name: name.into(),
        columns: vec![rows::KEY.into()],
        options,
        vector: Some(vi),
        ..Default::default()
    }
}

/// The store `name` (in `schema`) from its info and a sample of its
/// entries (for the value's fields).
pub fn table_schema(
    name: &str,
    schema: &str,
    info: &StoreInfo,
    sample: &[DbStoreEntry],
) -> TableSchema {
    let columns = store::columns(info, sample)
        .into_iter()
        .map(|c| ColumnDef {
            nullable: c.nullable,
            name: c.name,
            data_type: c.data_type,
            ..Default::default()
        })
        .collect();
    let mut nl: Vec<&NonLinearIndex> = info.non_linear_indices.iter().collect();
    nl.sort_by_key(|i| matches!(i.index, Some(Index::Hnsw(_))));
    let mut indexes: Vec<IndexDef> = nl.into_iter().map(vector_index).collect();
    let mut predicates: Vec<IndexDef> = info
        .predicate_indices
        .iter()
        .map(|k| {
            let column = rows::column_of(k);
            IndexDef {
                name: column.clone(),
                columns: vec![column],
                ..Default::default()
            }
        })
        .collect();
    // By field, as the server sorts them (and the definition writes them).
    predicates.sort_by(|a, b| rows::key_of(&a.name).cmp(rows::key_of(&b.name)));
    indexes.extend(predicates);
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: Some(schema.to_string()),
        name: name.to_string(),
        columns,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec![rows::KEY.into()],
        }),
        indexes,
        ..Default::default()
    }
}

/// The server said the store isn't there (dropped since it was listed).
pub fn gone(e: &dbine_driver::Error) -> bool {
    matches!(e, dbine_driver::Error::Query(m) if m.contains("not found"))
}

impl crate::AhnlichSession {
    /// Every store of the tree's schemas, with its fields from a sample.
    pub(crate) async fn all_tables(&self) -> Result<Vec<TableSchema>> {
        let mut out = Vec::new();
        for schema in &self.schemas {
            for info in self.stores_of(schema).await? {
                let s = (schema != dsl::PUBLIC).then_some(schema.as_str());
                let sample = match self.sample(&info.name, s).await {
                    Err(e) if gone(&e) => continue,
                    r => r?,
                };
                out.push(table_schema(&info.name, schema, &info, &sample));
            }
        }
        Ok(out)
    }

    /// Each store's `len`, from the listing (no store is read).
    pub(crate) async fn store_counts(&self) -> Result<Vec<RowEstimate>> {
        let mut out = Vec::new();
        for schema in &self.schemas {
            for info in self.stores_of(schema).await? {
                out.push(RowEstimate {
                    object: ObjectRef {
                        kind: kinds::COLLECTION.into(),
                        schema: Some(schema.clone()),
                        name: info.name,
                    },
                    rows: info.len,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::table_ddl;
    use crate::proto::algorithm::nonlinear::{HnswConfig, KdTreeConfig};
    use crate::proto::keyval::{StoreKey, StoreValue};
    use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};
    use dbine_driver::DdlParts;

    fn info() -> StoreInfo {
        StoreInfo {
            name: "docs".into(),
            len: 2,
            size_in_bytes: 10,
            non_linear_indices: vec![
                NonLinearIndex {
                    index: Some(Index::Hnsw(HnswConfig {
                        distance: Some(DistanceMetric::DotProduct as i32),
                        ef_construction: Some(200),
                        maximum_connections: Some(16),
                        maximum_connections_zero: Some(32),
                        extend_candidates: Some(false),
                        keep_pruned_connections: Some(true),
                    })),
                },
                NonLinearIndex {
                    index: Some(Index::Kdtree(KdTreeConfig {})),
                },
            ],
            predicate_indices: vec!["lang".into(), "key".into()],
            dimension: 3,
        }
    }

    fn entry(pairs: &[(&str, &str)]) -> DbStoreEntry {
        DbStoreEntry {
            key: Some(StoreKey {
                key: vec![1.0, 2.0, 3.0],
            }),
            value: Some(StoreValue {
                value: pairs
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.to_string(),
                            MetadataValue {
                                value: Some(Mv::RawString(v.to_string())),
                            },
                        )
                    })
                    .collect(),
            }),
        }
    }

    #[test]
    fn a_store_as_a_table_schema() {
        let t = table_schema(
            "docs",
            "public",
            &info(),
            &[entry(&[("lang", "es"), ("title", "x")])],
        );
        assert_eq!(t.kind, "collection");
        assert_eq!(t.schema.as_deref(), Some("public"));
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["key"]);
        let cols: Vec<(&str, &str)> = t
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("key", "vector(3)"),
                ("lang", "string"),
                ("metadata.key", "string"),
                ("title", "string")
            ]
        );
        let ix: Vec<(&str, Option<&str>)> = t
            .indexes
            .iter()
            .map(|i| {
                (
                    i.name.as_str(),
                    i.vector.as_ref().and_then(|v| v.metric.as_deref()),
                )
            })
            .collect();
        assert_eq!(
            ix,
            [
                ("kdtree", Some("l2")),
                ("hnsw", Some("ip")),
                ("metadata.key", None),
                ("lang", None)
            ]
        );
        let hnsw = &t.indexes[1];
        assert_eq!(
            hnsw.vector
                .as_ref()
                .unwrap()
                .params
                .get("ef_construction")
                .map(String::as_str),
            Some("200")
        );
        assert_eq!(
            hnsw.vector
                .as_ref()
                .unwrap()
                .params
                .get("m")
                .map(String::as_str),
            Some("16")
        );
        assert_eq!(
            hnsw.options
                .get("keep_pruned_connections")
                .map(String::as_str),
            Some("true")
        );
        assert!(!hnsw.options.contains_key("maximum_connections_zero"));
    }

    #[test]
    fn what_is_read_is_written_back_the_same() {
        let t = table_schema("docs", "tenant_1", &info(), &[]);
        let script = table_ddl(
            &t,
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
        let create = script.lines().last().unwrap();
        // The same command the definition gives.
        let mut i = info();
        i.predicate_indices.sort();
        assert_eq!(create, store::definition("docs", Some("tenant_1"), &i));
        assert_eq!(
            create,
            "CREATESTORE docs DIMENSION 3 PREDICATES (key, lang) NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: dotproduct, ef_construction: 200, keep_pruned_connections: true}) SCHEMA tenant_1"
        );
    }

    #[test]
    fn a_store_dropped_meanwhile_is_left_out() {
        assert!(gone(&dbine_driver::Error::Query(
            "Store \"x\" not found".into()
        )));
        assert!(!gone(&dbine_driver::Error::Query("boom".into())));
    }
}
