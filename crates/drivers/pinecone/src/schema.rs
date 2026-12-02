//! An index as a [`TableSchema`] (the ER diagram, the script generator,
//! schema compare, clone and migrations), the way [`crate::ddl`] writes it
//! back, and the tree's row estimates (the tab's namespace's records).

use crate::index::{
    columns, metadata_column, read_capacity, without_nulls, Deployment, IndexInfo, VectorType,
    SPARSE, VALUES,
};
use dbine_driver::stats::RowEstimate;
use dbine_driver::vector::metric;
use dbine_driver::{
    kinds, ColumnDef, IndexDef, KeyDef, ObjectRef, Result, TableSchema, VectorIndex,
};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// The index `info` describes, with the metadata keys a `sample` of its
/// records shows.
pub fn table_schema(info: &IndexInfo, sample: &[J]) -> TableSchema {
    let columns: Vec<ColumnDef> = columns(info, sample)
        .into_iter()
        .map(|c| ColumnDef {
            name: c.name,
            data_type: c.data_type,
            nullable: c.nullable,
            ..Default::default()
        })
        .collect();
    let vector_col = match info.vector_type {
        VectorType::Dense => VALUES,
        VectorType::Sparse => SPARSE,
    };
    let metric = match info.vector_type {
        VectorType::Sparse => Some(metric::IP.to_string()),
        VectorType::Dense => {
            (!info.metric.is_empty()).then(|| crate::ddl::standard_metric(&info.metric))
        }
    };
    let mut indexes = vec![IndexDef {
        name: vector_col.into(),
        columns: vec![vector_col.into()],
        vector: Some(VectorIndex {
            algorithm: None,
            metric,
            params: BTreeMap::new(),
        }),
        ..Default::default()
    }];
    indexes.extend(info.filterable().into_iter().map(|f| {
        let c = metadata_column(&f);
        IndexDef {
            name: c.clone(),
            columns: vec![c],
            ..Default::default()
        }
    }));
    let mut options = BTreeMap::new();
    let spec = info.spec();
    let mut put = |k: &str, v: Option<&J>| {
        if let Some(v) = v.filter(|v| !matches!(v, J::Null)) {
            options.insert(k.to_string(), v.text());
        }
    };
    if info.deployment != Deployment::Unknown {
        put("spec", Some(&J::Str(info.deployment.key().into())));
    }
    match info.deployment {
        Deployment::Serverless | Deployment::Byoc => {
            for k in ["cloud", "region", "environment"] {
                put(k, spec.and_then(|s| s.get(k)));
            }
            put(
                "read_capacity",
                read_capacity(spec.and_then(|s| s.get("read_capacity"))).as_ref(),
            );
        }
        Deployment::Pod => {
            for k in ["environment", "pod_type", "pods", "replicas", "shards"] {
                put(k, spec.and_then(|s| s.get(k)));
            }
        }
        Deployment::Unknown => {}
    }
    put("deletion_protection", info.raw.get("deletion_protection"));
    put(
        "tags",
        info.raw
            .get("tags")
            .filter(|t| t.as_obj().is_some_and(|o| !o.is_empty())),
    );
    if info.integrated {
        if let Some(J::Obj(e)) = info.raw.get("embed").map(without_nulls) {
            let e: Vec<(String, J)> = e.into_iter().filter(|(k, _)| k != "vector_type").collect();
            put("embed", Some(&J::Obj(e)));
        }
    }
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: info.name.clone(),
        columns,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec![crate::index::ID.into()],
        }),
        indexes,
        options,
        ..Default::default()
    }
}

/// Every index with a sample of the tab's namespace.
pub(crate) async fn database_schema(s: &crate::PineconeSession) -> Result<Vec<TableSchema>> {
    let mut out = Vec::new();
    for info in s.list_indexes().await? {
        if info.document {
            let sample = if info.ready {
                s.document_sample(&info).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            out.push(crate::documents::table_schema(&info, &sample));
            continue;
        }
        let sample = if info.ready {
            s.sample(&info).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        out.push(table_schema(&info, &sample));
    }
    out.sort_by_key(|t| t.name.to_lowercase());
    Ok(out)
}

/// Each index's records in the tab's namespace (its stats).
pub(crate) async fn row_estimates(s: &crate::PineconeSession) -> Result<Vec<RowEstimate>> {
    let mut out = Vec::new();
    for info in s.list_indexes().await? {
        if !info.ready {
            continue;
        }
        let Ok(ns) = s.namespaces(&info).await else {
            continue;
        };
        let rows = ns
            .iter()
            .find(|(n, _)| *n == s.namespace)
            .map_or(0, |(_, c)| *c);
        out.push(RowEstimate {
            object: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: info.name.clone(),
            },
            rows,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::plan;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    const DESCRIBES: &[&str] = &[
        r#"{"dimension":1536,"host":"h","metric":"cosine","name":"movies",
          "spec":{"serverless":{"cloud":"aws","read_capacity":{"mode":"OnDemand","status":{"state":"Ready"}},"region":"us-east-1",
                  "schema":{"fields":{"genre":{"filterable":true},"title":{"filterable":true}}}}},
          "status":{"ready":true,"state":"Ready"},"vector_type":"dense","deletion_protection":"enabled","tags":{"env":"prod"}}"#,
        r#"{"dimension":4,"host":"h","metric":"dotproduct","name":"pods",
          "spec":{"pod":{"environment":"us-east-1-aws","metadata_config":{"indexed":["genre"]},"pod_type":"p1.x1","pods":2,"replicas":2,"shards":1}},
          "status":{"ready":true,"state":"Ready"},"vector_type":"dense","deletion_protection":"disabled"}"#,
        r#"{"host":"h","metric":"dotproduct","name":"sparse",
          "spec":{"serverless":{"cloud":"aws","read_capacity":{"mode":"Dedicated","dedicated":{"node_type":"b1","scaling":"Manual","manual":{"replicas":1,"shards":1}},"status":{"state":"Ready"}},"region":"us-east-1"}},
          "status":{"ready":true,"state":"Ready"},"vector_type":"sparse"}"#,
        r#"{"dimension":1024,"host":"h","metric":"cosine","name":"docs",
          "embed":{"model":"llama-text-embed-v2","metric":"cosine","dimension":1024,"vector_type":"dense","field_map":{"text":"chunk_text"}},
          "spec":{"serverless":{"cloud":"aws","region":"us-east-1"}},"status":{"ready":true,"state":"Ready"},"vector_type":"dense"}"#,
        r#"{"name":"local","dimension":3,"metric":"euclidean","host":"127.0.0.1:25077",
          "spec":{"serverless":{"cloud":"aws","region":"us-east-1"}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"disabled"}"#,
    ];

    #[test]
    fn an_index_reads_as_its_ddl_writes_it() {
        for d in DESCRIBES {
            let info = IndexInfo::parse(&j(d));
            let t = table_schema(&info, &[]);
            let p = plan(&t).unwrap_or_else(|e| panic!("{d}: {e}"));
            let def = crate::index::definition(&info);
            let (head, body) = def.split_once('\n').unwrap();
            assert_eq!(head, format!("POST {}", p.path), "{d}");
            assert_eq!(J::Obj(p.body.clone()).compact(), j(body).compact(), "{d}");
        }
    }

    #[test]
    fn columns_indexes_and_options() {
        let info = IndexInfo::parse(&j(DESCRIBES[1]));
        let t = table_schema(&info, &[j(r#"{"id":"a","metadata":{"genre":"x","n":1}}"#)]);
        assert_eq!(t.kind, kinds::COLLECTION);
        let cols: Vec<(&str, &str)> = t
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "string"),
                ("genre", "string"),
                ("n", "number"),
                ("values", "vector(4)"),
                ("sparse_values", "sparse_vector")
            ]
        );
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
        let v = &t.indexes[0];
        assert_eq!(v.columns, ["values"]);
        assert_eq!(
            v.vector.as_ref().unwrap().metric.as_deref(),
            Some(metric::IP)
        );
        assert_eq!(t.indexes[1].columns, ["genre"]);
        assert!(t.indexes[1].vector.is_none());
        let o = |k: &str| t.options.get(k).map(String::as_str);
        assert_eq!(o("spec"), Some("pod"));
        assert_eq!(o("environment"), Some("us-east-1-aws"));
        assert_eq!(o("pods"), Some("2"));
        assert_eq!(o("deletion_protection"), Some("disabled"));
        // A sparse index: its vector index is on the sparse vector.
        let s = table_schema(&IndexInfo::parse(&j(DESCRIBES[2])), &[]);
        assert_eq!(s.indexes[0].columns, ["sparse_values"]);
        assert!(s
            .options
            .get("read_capacity")
            .is_some_and(|r| r.contains("Dedicated")));
        // Integrated: its model in `embed`.
        let e = table_schema(&IndexInfo::parse(&j(DESCRIBES[3])), &[]);
        assert!(e
            .options
            .get("embed")
            .is_some_and(|r| r.contains("llama-text-embed-v2")));
    }
}
