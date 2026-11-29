//! An AI store as DBine shows it: its entries as rows, its facts, its
//! columns and the command that makes it again.

use crate::dsl::ai::{self as adsl, value_of};
use crate::proto::ai::query as aq;
use crate::proto::ai::server::{AiStoreInfo, Entry};
use crate::rows::{self, plain};
use dbine_driver::{ColumnInfo, QueryOutcome};
use serde_json::Value;

/// The key's cell: the input as text, or its bytes.
pub fn key_cell(e: &Entry) -> Value {
    match &e.key {
        Some(k) => rows::value_cell(Some(&value_of(k))),
        None => Value::Null,
    }
}

/// Entries as rows: `key` (typed `key_type`, the index model's input),
/// `similarity` when ranked, then the fields.
pub fn push_entries(
    out: &mut QueryOutcome,
    entries: &[Entry],
    key_type: &str,
    ranked: bool,
    max_rows: usize,
) {
    let keys = rows::value_keys(entries.iter().filter_map(|e| e.value.as_ref()));
    let mut columns = vec![plain(rows::KEY, key_type)];
    if ranked {
        columns.push(plain(rows::SIMILARITY, "float"));
    }
    columns.extend(keys.iter().map(|(k, t)| plain(&rows::column_of(k), t)));
    out.begin_result(columns);
    for e in entries {
        let mut row = vec![key_cell(e)];
        if ranked {
            row.push(
                e.similarity
                    .as_ref()
                    .map_or(Value::Null, |x| rows::float_cell(x.value)),
            );
        }
        for (k, _) in &keys {
            row.push(rows::value_cell(
                e.value.as_ref().and_then(|v| v.value.get(k)),
            ));
        }
        out.push_row(row, max_rows);
    }
}

/// Stores: one row each, with their models.
pub fn push_stores(out: &mut QueryOutcome, stores: &[AiStoreInfo], max_rows: usize) {
    out.begin_result(vec![
        plain("name", "string"),
        plain("query_model", "string"),
        plain("index_model", "string"),
        plain("dimension", "integer"),
        plain("len", "integer"),
        plain("size_in_bytes", "integer"),
        plain("predicate_indices", "string"),
        plain("non_linear_indices", "string"),
    ]);
    for s in stores {
        let db = s.db_info.clone().unwrap_or_default();
        out.push_row(
            vec![
                Value::String(s.name.clone()),
                Value::String(adsl::model_name(s.query_model).into()),
                Value::String(adsl::model_name(s.index_model).into()),
                Value::from(s.dimension),
                dbine_driver::json_u64(db.len),
                dbine_driver::json_u64(db.size_in_bytes),
                Value::String(s.predicate_indices.join(", ")),
                Value::String(rows::indexes_text(&db)),
            ],
            max_rows,
        );
    }
}

/// The columns of a store: `key` (what the index model embeds: text, an
/// image or audio), the predicate fields, then those its `sample` shows.
pub fn columns(info: &AiStoreInfo, sample: &[Entry]) -> Vec<ColumnInfo> {
    let mut out = vec![ColumnInfo {
        name: rows::KEY.into(),
        data_type: adsl::input_type(info.index_model).into(),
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

/// The command that makes the store again: its models, predicate and
/// algorithm indexes. The proxy doesn't say whether a store keeps its
/// inputs (`STOREORIGINAL`): a sample entry with its key says it does.
pub fn definition(
    name: &str,
    schema: Option<&str>,
    info: &AiStoreInfo,
    sample: &[Entry],
) -> String {
    let mut predicates = info.predicate_indices.clone();
    predicates.sort();
    adsl::create_text(&aq::CreateStore {
        store: name.to_string(),
        query_model: info.query_model,
        index_model: info.index_model,
        predicates,
        non_linear_indices: info
            .db_info
            .as_ref()
            .map(|d| d.non_linear_indices.clone())
            .unwrap_or_default(),
        error_if_exists: true,
        store_original: sample.iter().any(|e| e.key.is_some()),
        schema: schema.map(str::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::ai::AiModel;
    use crate::proto::keyval::{store_input::Value as Iv, StoreInput, StoreValue};
    use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};
    use crate::proto::similarity::Similarity;

    fn entry(key: Option<&str>, lang: &str, sim: Option<f32>) -> Entry {
        Entry {
            key: key.map(|k| StoreInput {
                value: Some(Iv::RawString(k.into())),
            }),
            value: Some(StoreValue {
                value: [(
                    "lang".to_string(),
                    MetadataValue {
                        value: Some(Mv::RawString(lang.into())),
                    },
                )]
                .into_iter()
                .collect(),
            }),
            similarity: sim.map(|value| Similarity { value }),
        }
    }

    fn info() -> AiStoreInfo {
        AiStoreInfo {
            name: "docs".into(),
            query_model: AiModel::AllMiniLmL6V2 as i32,
            index_model: AiModel::AllMiniLmL6V2 as i32,
            embedding_size: 384,
            dimension: 384,
            predicate_indices: vec!["lang".into()],
            ..Default::default()
        }
    }

    #[test]
    fn entries_stores_columns_and_the_definition() {
        let mut out = QueryOutcome::default();
        push_entries(
            &mut out,
            &[
                entry(Some("el perro"), "es", Some(0.9)),
                entry(None, "en", None),
            ],
            "string",
            true,
            10,
        );
        let r = &out.results[0];
        let names: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["key", "similarity", "lang"]);
        assert!(r.columns[0].vector.is_none());
        assert_eq!(r.rows[0][0], Value::from("el perro"));
        assert_eq!(r.rows[1][0], Value::Null);
        let mut out = QueryOutcome::default();
        push_stores(&mut out, &[info()], 10);
        assert_eq!(out.results[0].rows[0][1], Value::from("all-minilm-l6-v2"));
        let cols = columns(&info(), &[entry(Some("x"), "es", None)]);
        assert_eq!(
            (
                cols[0].name.as_str(),
                cols[0].data_type.as_str(),
                cols[0].primary_key
            ),
            ("key", "string", true)
        );
        assert_eq!(cols[1].name, "lang");
        assert_eq!(
            definition("docs", None, &info(), &[entry(Some("x"), "es", None)]),
            "CREATESTORE docs QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang) STOREORIGINAL"
        );
        assert_eq!(
            definition("docs", Some("t"), &info(), &[]),
            "CREATESTORE docs QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang) SCHEMA t"
        );
    }
}
