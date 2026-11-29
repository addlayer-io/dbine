//! A collection as a [`TableSchema`] (the ER diagram, the script generator,
//! schema compare, clone and migrations), the way [`crate::ddl`] writes it
//! back, and the tree's row estimates (`collections/get_stats`).

use crate::collection::{Collection, Index, CREATE_PROPERTIES};
use crate::ddl::{metric_of, standard_param, KEY_OPTIONS, PROPERTY_OPTIONS};
use crate::{named, MilvusSession};
use dbine_driver::stats::RowEstimate;
use dbine_driver::{
    kinds, ColumnDef, IndexDef, KeyDef, ObjectRef, Result, TableSchema, VectorIndex,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use std::collections::BTreeMap;

/// Type parameters that are part of the type text.
const IN_TYPE: &[&str] = &["dim", "max_length", "max_capacity"];

/// An index parameter's value as text.
fn text(v: &J) -> String {
    match v {
        J::Str(s) => s.clone(),
        other => other.compact(),
    }
}

/// The collection as a table: its fields, key, indexes and settings.
pub fn table_schema(c: &Collection, indexes: &[Index]) -> TableSchema {
    let _ = CREATE_PROPERTIES;
    let columns = c
        .fields
        .iter()
        .map(|f| {
            let mut options = BTreeMap::new();
            if f.partition_key {
                options.insert(KEY_OPTIONS[0].to_string(), "true".to_string());
            }
            if f.clustering_key {
                options.insert(KEY_OPTIONS[1].to_string(), "true".to_string());
            }
            for (k, v) in &f.params {
                if !IN_TYPE.contains(&k.as_str()) {
                    options.insert(k.clone(), v.clone());
                }
            }
            ColumnDef {
                name: f.name.clone(),
                data_type: f.type_text(),
                nullable: f.nullable,
                default_value: f.default.as_ref().map(J::text),
                auto_increment: f.primary && (f.auto_id || c.auto_id),
                comment: (!f.description.is_empty()).then(|| f.description.clone()),
                options,
            }
        })
        .collect();
    let mut ixs: Vec<&Index> = indexes.iter().collect();
    ixs.sort_by_key(|i| {
        (
            c.fields.iter().position(|f| f.name == i.field),
            i.name.clone(),
        )
    });
    let indexes = ixs
        .into_iter()
        .map(|i| {
            let vector_field = c.field(&i.field).is_some_and(|f| f.is_vector());
            let mut options: BTreeMap<String, String> = i
                .extra
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .cloned()
                .collect();
            let vector = vector_field.then(|| VectorIndex {
                algorithm: Some(i.index_type.to_ascii_lowercase()),
                metric: i.metric.as_deref().map(metric_of),
                params: i
                    .params
                    .iter()
                    .map(|(k, v)| (standard_param(&i.index_type, k), text(v)))
                    .collect(),
            });
            if !vector_field {
                for (k, v) in &i.params {
                    options.insert(k.clone(), text(v));
                }
            }
            IndexDef {
                name: i.name.clone(),
                columns: vec![i.field.clone()],
                kind: (!vector_field).then(|| i.index_type.clone()),
                options,
                vector,
                ..Default::default()
            }
        })
        .collect();
    let mut options = BTreeMap::new();
    options.insert("enableDynamicField".to_string(), c.dynamic.to_string());
    if let Some(s) = c.shards {
        options.insert("shardsNum".into(), s.to_string());
    }
    if c.has_partition_key() {
        if let Some(p) = c.partitions {
            options.insert("partitionsNum".into(), p.to_string());
        }
    }
    if let Some(l) = &c.consistency {
        options.insert("consistencyLevel".into(), l.clone());
    }
    let mut others = Obj::new();
    for (k, v) in c.user_properties() {
        if PROPERTY_OPTIONS.contains(&k.as_str()) {
            options.insert(k, v);
        } else {
            others.push((k, J::Str(v)));
        }
    }
    if !others.is_empty() {
        others.sort_by(|a, b| a.0.cmp(&b.0));
        options.insert("properties".into(), J::Obj(others).compact());
    }
    if !c.functions.is_empty() {
        options.insert("functions".into(), J::Arr(c.functions.clone()).compact());
    }
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: c.name.clone(),
        columns,
        primary_key: c.pk().map(|f| KeyDef {
            name: None,
            columns: vec![f.name.clone()],
        }),
        indexes,
        comment: (!c.description.is_empty()).then(|| c.description.clone()),
        options,
        ..Default::default()
    }
}

/// The server said the collection isn't there (dropped since it was listed).
pub fn gone(e: &dbine_driver::Error) -> bool {
    crate::code_of(e) == Some(100)
}

impl MilvusSession {
    /// The database's collections, sorted (aliases left out: they're
    /// collections).
    pub(crate) async fn collection_names(&self) -> Result<Vec<String>> {
        let mut names = self.names("collections/list", &J::Obj(Obj::new())).await?;
        names.sort_by_key(|n| n.to_lowercase());
        Ok(names)
    }

    /// A collection as a table; `None` when it was dropped meanwhile.
    pub(crate) async fn table_of(&self, name: &str) -> Result<Option<TableSchema>> {
        let c = match self.describe(name).await {
            Err(e) if gone(&e) => return Ok(None),
            r => r?,
        };
        let ix = match self.indexes(name).await {
            Err(e) if gone(&e) => return Ok(None),
            r => r?,
        };
        Ok(Some(table_schema(&c, &ix)))
    }

    pub(crate) async fn all_tables(&self) -> Result<Vec<TableSchema>> {
        let mut out = Vec::new();
        for name in self.collection_names().await? {
            out.extend(self.table_of(&name).await?);
        }
        Ok(out)
    }

    /// Each collection's `rowCount` (Milvus's own count, without a scan).
    pub(crate) async fn estimates(&self) -> Result<Vec<RowEstimate>> {
        let mut out = Vec::new();
        for name in self.collection_names().await? {
            let stats = match self.data("collections/get_stats", &named(&name)).await {
                Err(e) if gone(&e) => continue,
                r => r?,
            };
            if let Some(rows) = stats.get("rowCount").and_then(J::as_u64) {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::parse_indexes;
    use crate::collection::tests::{j, probe, INDEXES};
    use crate::ddl::{plan, table_ddl};
    use dbine_driver::DdlParts;

    #[test]
    fn a_collection_as_a_table() {
        let t = table_schema(&probe(), &parse_indexes(&j(INDEXES)));
        assert_eq!(t.kind, "collection");
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
        assert_eq!(t.comment.as_deref(), Some("probe"));
        let col = |n: &str| t.columns.iter().find(|c| c.name == n).unwrap();
        assert_eq!(col("title").data_type, "VarChar(200)");
        assert_eq!(
            col("title")
                .options
                .get("enable_analyzer")
                .map(String::as_str),
            Some("true")
        );
        assert_eq!(
            col("cat").options.get("partition_key").map(String::as_str),
            Some("true")
        );
        assert_eq!(col("n").default_value.as_deref(), Some("7"));
        assert_eq!(col("id").comment.as_deref(), Some("the key"));
        assert!(col("price").nullable && !col("title").nullable);
        // The indexes: the vector ones with standard names, in the schema's order.
        let names: Vec<&str> = t.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["cat_idx", "emb_idx", "sp"]);
        let emb = &t.indexes[1];
        let v = emb.vector.as_ref().unwrap();
        assert_eq!(v.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(v.metric.as_deref(), Some("cosine"));
        assert_eq!(v.params.get("m").map(String::as_str), Some("16"));
        assert_eq!(
            v.params.get("ef_construction").map(String::as_str),
            Some("200")
        );
        assert_eq!(t.indexes[0].kind.as_deref(), Some("INVERTED"));
        assert!(t.indexes[0].vector.is_none());
        assert_eq!(
            t.indexes[2].options.get("mmap.enabled").map(String::as_str),
            Some("false")
        );
        let o = |k: &str| t.options.get(k).map(String::as_str);
        assert_eq!(o("enableDynamicField"), Some("true"));
        assert_eq!(o("shardsNum"), Some("1"));
        assert_eq!(o("partitionsNum"), Some("16"));
        assert_eq!(o("consistencyLevel"), Some("Bounded"));
        assert_eq!(o("collection.ttl.seconds"), Some("0"));
        assert_eq!(o("mmap.enabled"), Some("true"));
        assert!(o("functions").unwrap().contains("BM25"));
    }

    /// What the DDL writes from the table is what the definition writes
    /// from the collection (but the load and the aliases, which the table
    /// doesn't hold).
    #[test]
    fn the_ddl_writes_back_what_was_read() {
        let mut c = probe();
        // The REST API takes no field's description: the DDL leaves it out.
        c.fields[0].description.clear();
        let mut ix = parse_indexes(&j(INDEXES));
        // Every vector with its index, as a loaded collection has.
        ix.extend(parse_indexes(&j(r#"[
          {"fieldName":"half","indexName":"half","indexParams":[{"key":"index_type","value":"FLAT"},{"key":"metric_type","value":"L2"}]},
          {"fieldName":"bf","indexName":"bf","indexParams":[{"key":"index_type","value":"IVF_FLAT"},{"key":"metric_type","value":"IP"},{"key":"params","value":"{\"nlist\":8}"}]},
          {"fieldName":"bin","indexName":"bin","indexParams":[{"key":"index_type","value":"BIN_FLAT"},{"key":"metric_type","value":"HAMMING"}]},
          {"fieldName":"i8","indexName":"i8","indexParams":[{"key":"index_type","value":"HNSW"},{"key":"metric_type","value":"L2"},{"key":"params","value":"{\"M\":8,\"efConstruction\":64}"}]}]"#)));
        let t = table_schema(&c, &ix);
        let bf = t.indexes.iter().find(|i| i.name == "bf").unwrap();
        assert_eq!(
            bf.vector
                .as_ref()
                .unwrap()
                .params
                .get("lists")
                .map(String::as_str),
            Some("8")
        );
        let p = plan(&t).unwrap();
        assert!(p.notes.is_empty(), "{:?}", p.notes);
        let def = crate::collection::definition(&c, &ix, &[]);
        let ddl = table_ddl(
            &t,
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
        let req = |text: &str, line: &str| {
            text.split("\n\n")
                .find(|r| r.starts_with(line))
                .map(|r| J::parse(r.split_once('\n').unwrap().1).unwrap().compact())
        };
        for line in [
            "POST /v2/vectordb/collections/create",
            "POST /v2/vectordb/collections/alter_properties",
            "POST /v2/vectordb/indexes/create",
        ] {
            assert_eq!(req(&def, line), req(&ddl, line), "{line}");
        }
    }
}
