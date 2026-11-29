//! The database's collections as [`TableSchema`]s (the ER diagram, the
//! script generator, schema compare, clone and migrations), the way
//! [`crate::ddl`] writes them back, and the tree's row estimates.
//!
//! - A vector's size comes from the collection's first objects (its first
//!   tenant's, with multi-tenancy): Weaviate's schema has none.
//! - Row estimates: one `Aggregate` counts every collection without
//!   tenants exactly; those with tenants add up their tenants' shards as
//!   `/v1/nodes` reports them (loaded tenants only, updated by the server
//!   every few seconds).

use crate::class::Class;
use crate::ddl::table_schema;
use dbine_driver::stats::RowEstimate;
use dbine_driver::{kinds, ObjectRef, Result, TableSchema};
use dbine_driver_elasticsearch::json::J;

/// The `Aggregate` that counts the objects of `classes`.
pub fn count_query(classes: &[&Class]) -> String {
    let parts: Vec<String> = classes
        .iter()
        .map(|c| format!("{} {{ meta {{ count }} }}", c.name))
        .collect();
    format!("{{ Aggregate {{ {} }} }}", parts.join(" "))
}

/// Each collection's count from that `Aggregate`'s data.
pub fn counts(data: &J) -> Vec<(String, u64)> {
    data.get("Aggregate")
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|(class, v)| {
            let n = v.as_arr()?.first()?.at(&["meta", "count"])?.as_u64()?;
            Some((class.clone(), n))
        })
        .collect()
}

/// Each collection's objects in `/v1/nodes?output=verbose`, every shard
/// (a tenant is one) of every node added up.
pub fn shard_counts(nodes: &J) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    for n in nodes.get("nodes").and_then(J::as_arr).unwrap_or_default() {
        for s in n.get("shards").and_then(J::as_arr).unwrap_or_default() {
            let (Some(class), Some(count)) = (
                s.get("class").and_then(J::as_str),
                s.get("objectCount").and_then(J::as_u64),
            ) else {
                continue;
            };
            match out.iter_mut().find(|(c, _)| c == class) {
                Some((_, total)) => *total += count,
                None => out.push((class.to_string(), count)),
            }
        }
    }
    out
}

fn estimate(class: &str, rows: u64) -> RowEstimate {
    RowEstimate {
        object: ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: class.to_string(),
        },
        rows,
    }
}

impl crate::WeaviateSession {
    /// A tenant to read a collection with multi-tenancy's vectors from: its
    /// first active one.
    async fn some_tenant(&self, class: &Class) -> Option<String> {
        let list = self.tenants_of(&class.name).await.ok()?;
        list.iter()
            .find(|t| {
                t.get("activityStatus")
                    .and_then(J::as_str)
                    .is_none_or(|s| s == "HOT" || s == "ACTIVE")
            })
            .and_then(|t| t.get("name").map(J::text))
    }

    pub(crate) async fn table_of(&self, class: &Class) -> TableSchema {
        let tenant = if class.multi_tenancy {
            self.some_tenant(class).await
        } else {
            None
        };
        let dims = self.vector_dims(class, tenant.as_deref()).await;
        table_schema(class, &|v| {
            dims.iter().find(|(n, _)| n == v).map(|(_, d)| *d)
        })
    }

    pub(crate) async fn database_schema_of(&self) -> Result<Vec<TableSchema>> {
        let classes = self.refresh_classes().await?;
        let mut out = Vec::with_capacity(classes.len());
        for c in classes.iter() {
            out.push(self.table_of(c).await);
        }
        out.sort_by_key(|t| t.name.to_lowercase());
        Ok(out)
    }

    pub(crate) async fn row_estimates_of(&self) -> Result<Vec<RowEstimate>> {
        let classes = self.refresh_classes().await?;
        let (tenanted, plain): (Vec<&Class>, Vec<&Class>) =
            classes.iter().partition(|c| c.multi_tenancy);
        let mut out = Vec::new();
        if !plain.is_empty() {
            let (data, _) = self.graphql(&count_query(&plain)).await?;
            out.extend(counts(&data).into_iter().map(|(c, n)| estimate(&c, n)));
        }
        if !tenanted.is_empty() {
            let nodes = self.get("/v1/nodes?output=verbose").await?;
            let shards = shard_counts(&nodes);
            for c in tenanted {
                let n = shards
                    .iter()
                    .find(|(name, _)| *name == c.name)
                    .map_or(0, |(_, n)| *n);
                out.push(estimate(&c.name, n));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::parse;

    #[test]
    fn counts_from_one_aggregate_and_from_the_shards() {
        let a = parse(&J::parse(r#"{"class":"A"}"#).unwrap());
        let b = parse(&J::parse(r#"{"class":"B"}"#).unwrap());
        assert_eq!(
            count_query(&[&a, &b]),
            "{ Aggregate { A { meta { count } } B { meta { count } } } }"
        );
        let data = J::parse(
            r#"{"Aggregate":{"A":[{"meta":{"count":3}}],"B":[{"meta":{"count":0}}],"C":null}}"#,
        )
        .unwrap();
        assert_eq!(counts(&data), [("A".to_string(), 3), ("B".to_string(), 0)]);
        let nodes = J::parse(
            r#"{"nodes":[{"name":"n1","shards":[{"class":"T","name":"t1","objectCount":4},{"class":"T","name":"t2","objectCount":1},{"class":"U","name":"x","objectCount":7}]},
                         {"name":"n2","shards":[{"class":"T","name":"t3","objectCount":2}]},{"name":"n3","shards":null}]}"#,
        )
        .unwrap();
        assert_eq!(
            shard_counts(&nodes),
            [("T".to_string(), 7), ("U".to_string(), 7)]
        );
    }
}
