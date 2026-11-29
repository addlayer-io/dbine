//! Ahnlich's answers as result rows.
//!
//! An entry is one row: `key`, its vector (a store's keys are vectors: the
//! vector is the entry's identity), `similarity` when the command ranks
//! (`GETSIMN`), then its values' keys, the union in order of appearance
//! (each entry's in alphabetical order, as the server keeps them). The
//! `key` column is marked as a dense float32 vector with the store's
//! dimension. A value key named `key` or `similarity` shows as
//! `metadata.<key>`. Values are text; an image or an audio clip is binary.
//! Stores, the server and its clients get their own shapes.

use crate::dsl;
use crate::proto::client::ConnectedClient;
use crate::proto::db::server::StoreInfo;
use crate::proto::keyval::StoreValue;
use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};
use crate::proto::shared::info::ServerInfo;
use dbine_driver::vector::{self, VectorElement, VectorMeta};
use dbine_driver::{QueryOutcome, ResultColumn};
use serde_json::Value;

/// The column of an entry's vector.
pub const KEY: &str = "key";
/// The column of a ranked entry's similarity.
pub const SIMILARITY: &str = "similarity";
/// What a value key named like one of those columns is shown as.
pub const METADATA_PREFIX: &str = "metadata.";

/// An entry of an answer.
#[derive(Debug, Clone, Copy)]
pub struct Entry<'a> {
    pub key: &'a [f32],
    pub value: Option<&'a StoreValue>,
    pub similarity: Option<f32>,
}

/// A vector of `dims` float32 numbers, as a column type.
pub fn vector_type(dims: Option<u32>) -> String {
    match dims {
        Some(d) => format!("vector({d})"),
        None => "vector".into(),
    }
}

/// The `key` column.
pub fn key_column(dims: Option<u32>) -> ResultColumn {
    ResultColumn {
        name: KEY.into(),
        type_name: vector_type(dims),
        vector: Some(VectorMeta::dense(dims, VectorElement::F32)),
    }
}

/// A value's type: `string`, `image` or `audio`.
pub fn value_type(v: &MetadataValue) -> &'static str {
    match &v.value {
        Some(Mv::Image(_)) => "image",
        Some(Mv::Audio(_)) => "audio",
        _ => "string",
    }
}

/// The column a value key shows as.
pub fn column_of(key: &str) -> String {
    if key == KEY || key == SIMILARITY {
        format!("{METADATA_PREFIX}{key}")
    } else {
        key.to_string()
    }
}

/// The value key a column stands for.
#[cfg_attr(not(test), allow(dead_code))] // the edit scripts' (next part)
pub fn key_of(column: &str) -> &str {
    match column.strip_prefix(METADATA_PREFIX) {
        Some(k) if k == KEY || k == SIMILARITY => k,
        _ => column,
    }
}

/// The value keys of `values`, in order of appearance, each with the type
/// of its first value.
pub fn value_keys<'a>(
    values: impl IntoIterator<Item = &'a StoreValue>,
) -> Vec<(String, &'static str)> {
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for v in values {
        for (k, x) in &v.value {
            if !keys.iter().any(|(n, _)| n == k) {
                keys.push((k.clone(), value_type(x)));
            }
        }
    }
    keys
}

/// A value as a cell: its text, or its bytes.
pub fn value_cell(v: Option<&MetadataValue>) -> Value {
    match v.and_then(|v| v.value.as_ref()) {
        None => Value::Null,
        Some(Mv::RawString(s)) => Value::String(s.clone()),
        Some(Mv::Image(b) | Mv::Audio(b)) => dbine_driver::json_bytes(b),
    }
}

/// A 32-bit float as a number cell, the shortest way that reads back the
/// same (not its widened `f64` digits).
pub fn float_cell(x: f32) -> Value {
    format!("{x}")
        .parse::<f64>()
        .map_or(Value::Null, dbine_driver::json_f64)
}

fn plain(name: &str, type_name: &str) -> ResultColumn {
    ResultColumn {
        name: name.into(),
        type_name: type_name.into(),
        vector: None,
    }
}

/// Entries as rows. `dims`: the store's dimension (else the first key's
/// length); `ranked`: a `similarity` column.
pub fn push_entries(
    out: &mut QueryOutcome,
    entries: &[Entry<'_>],
    dims: Option<u32>,
    ranked: bool,
    max_rows: usize,
) {
    let dims = dims.or_else(|| entries.first().map(|e| e.key.len() as u32));
    let keys = value_keys(entries.iter().filter_map(|e| e.value));
    let mut columns = vec![key_column(dims)];
    if ranked {
        columns.push(plain(SIMILARITY, "float"));
    }
    columns.extend(keys.iter().map(|(k, t)| plain(&column_of(k), t)));
    out.begin_result(columns);
    for e in entries {
        let mut row = vec![vector::json(e.key.iter().copied())];
        if ranked {
            row.push(e.similarity.map_or(Value::Null, float_cell));
        }
        for (k, _) in &keys {
            row.push(value_cell(e.value.and_then(|v| v.value.get(k))));
        }
        out.push_row(row, max_rows);
    }
}

/// A store's indexes as text: `kdtree, hnsw {…}`.
/// The server lists them in any order: KD-tree first, then HNSW.
pub fn indexes_text(info: &StoreInfo) -> String {
    use crate::proto::algorithm::nonlinear::non_linear_index::Index;
    let mut all: Vec<_> = info.non_linear_indices.iter().collect();
    all.sort_by_key(|i| matches!(i.index, Some(Index::Hnsw(_))));
    all.into_iter()
        .map(dsl::index)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Stores (`LISTSTORES`, `GETSTORE`): one row each.
pub fn push_stores(out: &mut QueryOutcome, stores: &[StoreInfo], max_rows: usize) {
    out.begin_result(vec![
        plain("name", "string"),
        plain("len", "integer"),
        plain("size_in_bytes", "integer"),
        plain("dimension", "integer"),
        plain("predicate_indices", "string"),
        plain("non_linear_indices", "string"),
    ]);
    for s in stores {
        out.push_row(
            vec![
                Value::String(s.name.clone()),
                dbine_driver::json_u64(s.len),
                dbine_driver::json_u64(s.size_in_bytes),
                Value::from(s.dimension),
                Value::String(s.predicate_indices.join(", ")),
                Value::String(indexes_text(s)),
            ],
            max_rows,
        );
    }
}

/// `INFOSERVER`: one row.
pub fn push_server(out: &mut QueryOutcome, info: &ServerInfo) {
    out.begin_result(vec![
        plain("address", "string"),
        plain("version", "string"),
        plain("type", "string"),
        plain("limit", "integer"),
        plain("remaining", "integer"),
    ]);
    out.push_row(
        vec![
            Value::String(info.address.clone()),
            Value::String(info.version.clone()),
            Value::String(server_type(info).into()),
            dbine_driver::json_u64(info.limit),
            dbine_driver::json_u64(info.remaining),
        ],
        1,
    );
}

/// `Database` or `AI`.
pub fn server_type(info: &ServerInfo) -> &'static str {
    use crate::proto::server_types::ServerType;
    match ServerType::try_from(info.r#type) {
        Ok(ServerType::Ai) => "AI",
        _ => "Database",
    }
}

/// `LISTCLIENTS`: one row per client.
pub fn push_clients(out: &mut QueryOutcome, clients: &[ConnectedClient], max_rows: usize) {
    out.begin_result(vec![
        plain("address", "string"),
        plain("time_connected", "string"),
    ]);
    for c in clients {
        out.push_row(
            vec![
                Value::String(c.address.clone()),
                Value::String(c.time_connected.clone()),
            ],
            max_rows,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sv(pairs: &[(&str, Mv)]) -> StoreValue {
        StoreValue {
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
                .collect::<BTreeMap<_, _>>(),
        }
    }

    fn s(x: &str) -> Mv {
        Mv::RawString(x.into())
    }

    #[test]
    fn entries_are_rows_key_similarity_then_values() {
        let a = sv(&[("title", s("uno")), ("lang", s("es"))]);
        let b = sv(&[("author", s("ana")), ("title", s("dos"))]);
        let entries = [
            Entry {
                key: &[0.1, 0.2],
                value: Some(&a),
                similarity: Some(0.9),
            },
            Entry {
                key: &[1.0, -2.5],
                value: Some(&b),
                similarity: Some(0.25),
            },
            Entry {
                key: &[3.0, 4.0],
                value: None,
                similarity: None,
            },
        ];
        let mut out = QueryOutcome::default();
        push_entries(&mut out, &entries, Some(2), true, 10);
        let r = &out.results[0];
        let names: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
        // Each entry's keys come sorted; the union in order of appearance.
        assert_eq!(names, ["key", "similarity", "lang", "title", "author"]);
        assert_eq!(r.columns[0].type_name, "vector(2)");
        assert_eq!(
            r.columns[0].vector,
            Some(VectorMeta::dense(Some(2), VectorElement::F32))
        );
        assert_eq!(r.columns[1].type_name, "float");
        assert_eq!(r.columns[2].type_name, "string");
        assert_eq!(
            r.rows[0],
            [
                Value::from("[0.1,0.2]"),
                Value::from(0.9),
                Value::from("es"),
                Value::from("uno"),
                Value::Null
            ]
        );
        assert_eq!(r.rows[1][0], Value::from("[1,-2.5]"));
        assert_eq!(r.rows[1][1], Value::from(0.25));
        assert_eq!(
            r.rows[2],
            [
                Value::from("[3,4]"),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null
            ]
        );
        // Unranked: no similarity; the dimension from the first key.
        let mut out = QueryOutcome::default();
        push_entries(&mut out, &entries[..1], None, false, 10);
        let names: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["key", "lang", "title"]);
        assert_eq!(
            out.results[0].columns[0].vector.as_ref().unwrap().dims,
            Some(2)
        );
    }

    #[test]
    fn a_value_named_like_a_column_is_metadata_dot() {
        let v = sv(&[("key", s("k")), ("similarity", s("x")), ("other", s("o"))]);
        let mut out = QueryOutcome::default();
        push_entries(
            &mut out,
            &[Entry {
                key: &[1.0],
                value: Some(&v),
                similarity: Some(1.0),
            }],
            Some(1),
            true,
            10,
        );
        let names: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "key",
                "similarity",
                "metadata.key",
                "other",
                "metadata.similarity"
            ]
        );
        assert_eq!(key_of("metadata.key"), "key");
        assert_eq!(key_of("metadata.similarity"), "similarity");
        assert_eq!(key_of("metadata.other"), "metadata.other");
        assert_eq!(key_of("title"), "title");
    }

    #[test]
    fn images_and_audio_are_binary() {
        let v = sv(&[
            ("img", Mv::Image(vec![0, 255])),
            ("snd", Mv::Audio(vec![1])),
            ("t", s("x")),
        ]);
        let mut out = QueryOutcome::default();
        push_entries(
            &mut out,
            &[Entry {
                key: &[1.0],
                value: Some(&v),
                similarity: None,
            }],
            Some(1),
            false,
            10,
        );
        let r = &out.results[0];
        let types: Vec<(&str, &str)> = r
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(
            types,
            [
                ("key", "vector(1)"),
                ("img", "image"),
                ("snd", "audio"),
                ("t", "string")
            ]
        );
        assert_eq!(r.rows[0][1], Value::from("0x00FF"));
        assert_eq!(r.rows[0][2], Value::from("0x01"));
    }

    #[test]
    fn stores_the_server_and_its_clients() {
        use crate::proto::algorithm::nonlinear::{
            non_linear_index::Index, KdTreeConfig, NonLinearIndex,
        };
        let mut out = QueryOutcome::default();
        push_stores(
            &mut out,
            &[StoreInfo {
                name: "docs".into(),
                len: 3,
                size_in_bytes: 1024,
                non_linear_indices: vec![NonLinearIndex {
                    index: Some(Index::Kdtree(KdTreeConfig {})),
                }],
                predicate_indices: vec!["author".into(), "lang".into()],
                dimension: 4,
            }],
            10,
        );
        assert_eq!(
            out.results[0].rows[0],
            [
                Value::from("docs"),
                Value::from(3),
                Value::from(1024),
                Value::from(4),
                Value::from("author, lang"),
                Value::from("kdtree")
            ]
        );
        let mut out = QueryOutcome::default();
        push_server(
            &mut out,
            &ServerInfo {
                address: "0.0.0.0:1369".into(),
                version: "0.3.2".into(),
                r#type: 1,
                limit: 10,
                remaining: 7,
            },
        );
        assert_eq!(out.results[0].rows[0][1], Value::from("0.3.2"));
        assert_eq!(out.results[0].rows[0][2], Value::from("Database"));
        let mut out = QueryOutcome::default();
        push_clients(
            &mut out,
            &[ConnectedClient {
                address: "1.2.3.4:5".into(),
                time_connected: "t".into(),
            }],
            10,
        );
        assert_eq!(out.results[0].rows.len(), 1);
        // A float reads as its own shortest digits.
        assert_eq!(float_cell(0.1), Value::from(0.1));
    }
}
