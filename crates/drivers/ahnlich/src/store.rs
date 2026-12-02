//! A store as DBine shows it: its columns (the key vector and the values'
//! keys) and its definition, the command that creates it again.

use crate::proto::db::server::StoreInfo;
use crate::proto::keyval::DbStoreEntry;
use crate::{dsl, rows};
use dbine_driver::ColumnInfo;

/// The columns of a store: `key` (its vector: the entry's identity), then
/// the value keys with a predicate index, then the others its `sample`
/// shows, in order of appearance.
pub fn columns(info: &StoreInfo, sample: &[DbStoreEntry]) -> Vec<ColumnInfo> {
    let mut out = vec![ColumnInfo {
        name: rows::KEY.into(),
        data_type: rows::vector_type(Some(info.dimension)),
        nullable: false,
        primary_key: true,
        auto_increment: false,
        default_value: None,
    }];
    let values: Vec<_> = sample.iter().filter_map(|e| e.value.as_ref()).collect();
    let seen = rows::value_keys(values.iter().copied());
    let mut keys: Vec<(String, &'static str)> = info
        .predicate_indices
        .iter()
        .map(|k| {
            let t = seen
                .iter()
                .find(|(n, _)| n == k)
                .map_or("string", |(_, t)| t);
            (k.clone(), t)
        })
        .collect();
    for (k, t) in seen {
        if !keys.iter().any(|(n, _)| *n == k) {
            keys.push((k, t));
        }
    }
    for (k, t) in keys {
        let everywhere = !values.is_empty() && values.iter().all(|v| v.value.contains_key(&k));
        out.push(ColumnInfo {
            name: rows::column_of(&k),
            data_type: t.into(),
            nullable: !everywhere,
            primary_key: false,
            auto_increment: false,
            default_value: None,
        });
    }
    out
}

/// The command that creates the store again: its dimension, predicate
/// indexes and non-linear indexes (with their settings).
pub fn definition(name: &str, schema: Option<&str>, info: &StoreInfo) -> String {
    let mut text = format!(
        "CREATESTORE {} DIMENSION {}",
        dsl::name(name),
        info.dimension
    );
    if !info.predicate_indices.is_empty() {
        let keys: Vec<String> = info
            .predicate_indices
            .iter()
            .map(|k| dsl::name(k))
            .collect();
        text.push_str(&format!(" PREDICATES ({})", keys.join(", ")));
    }
    if !info.non_linear_indices.is_empty() {
        text.push_str(&format!(
            " NONLINEARALGORITHMINDEX ({})",
            rows::indexes_text(info)
        ));
    }
    text.push_str(&dsl::schema_clause(schema));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{self, Command};
    use crate::proto::algorithm::algorithms::DistanceMetric;
    use crate::proto::algorithm::nonlinear::{
        non_linear_index::Index, HnswConfig, KdTreeConfig, NonLinearIndex,
    };
    use crate::proto::keyval::{StoreKey, StoreValue};
    use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};

    fn entry(key: &[f32], pairs: &[(&str, Mv)]) -> DbStoreEntry {
        DbStoreEntry {
            key: Some(StoreKey { key: key.to_vec() }),
            value: Some(StoreValue {
                value: pairs
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.to_string(),
                            MetadataValue {
                                value: Some(v.clone()),
                            },
                        )
                    })
                    .collect(),
            }),
        }
    }

    fn info() -> StoreInfo {
        StoreInfo {
            name: "docs".into(),
            len: 2,
            size_in_bytes: 100,
            non_linear_indices: vec![
                NonLinearIndex {
                    index: Some(Index::Kdtree(KdTreeConfig {})),
                },
                NonLinearIndex {
                    index: Some(Index::Hnsw(HnswConfig {
                        distance: Some(DistanceMetric::Cosine as i32),
                        ef_construction: Some(100),
                        maximum_connections: Some(24),
                        maximum_connections_zero: Some(32),
                        extend_candidates: Some(false),
                        keep_pruned_connections: Some(false),
                    })),
                },
            ],
            predicate_indices: vec!["lang".into(), "author".into()],
            dimension: 3,
        }
    }

    #[test]
    fn the_key_the_indexed_values_then_the_sampled_ones() {
        let cols = columns(
            &info(),
            &[
                entry(
                    &[1.0, 2.0, 3.0],
                    &[
                        ("lang", Mv::RawString("es".into())),
                        ("title", Mv::RawString("a".into())),
                    ],
                ),
                entry(
                    &[4.0, 5.0, 6.0],
                    &[
                        ("lang", Mv::RawString("en".into())),
                        ("img", Mv::Image(vec![1])),
                    ],
                ),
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
                ("key", "vector(3)", false, true),
                // The predicate indexes, as the server lists them.
                ("lang", "string", false, false),
                ("author", "string", true, false),
                ("title", "string", true, false),
                ("img", "image", true, false),
            ]
        );
        // An empty store: the key and its predicates.
        let cols = columns(&info(), &[]);
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["key", "lang", "author"]);
        assert!(cols[1].nullable);
        // A value key named like a column.
        let cols = columns(
            &StoreInfo {
                dimension: 1,
                ..Default::default()
            },
            &[entry(&[1.0], &[("key", Mv::RawString("x".into()))])],
        );
        assert_eq!(cols[1].name, "metadata.key");
    }

    #[test]
    fn the_definition_creates_it_again() {
        let text = definition("docs", None, &info());
        assert_eq!(
            text,
            "CREATESTORE docs DIMENSION 3 PREDICATES (lang, author) NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine, maximum_connections: 24})"
        );
        match dsl::parse(&text).unwrap() {
            Command::CreateStore(r) => {
                assert_eq!(r.dimension, 3);
                assert_eq!(r.create_predicates, ["lang", "author"]);
                assert_eq!(r.non_linear_indices.len(), 2);
                assert!(r.error_if_exists);
            }
            other => panic!("{other:?}"),
        }
        // In another schema; without indexes.
        let plain = StoreInfo {
            dimension: 768,
            ..Default::default()
        };
        assert_eq!(
            definition("my store", Some("tenant_1"), &plain),
            "CREATESTORE \"my store\" DIMENSION 768 SCHEMA tenant_1"
        );
        assert_eq!(
            definition("x", Some("public"), &plain),
            "CREATESTORE x DIMENSION 768"
        );
    }
}
