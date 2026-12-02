//! The database's collections as [`TableSchema`]s (the ER diagram, the
//! script generator, schema compare, clone and migrations), the way
//! [`crate::ddl`] writes them back, and the tree's row estimates.
//!
//! - A vector's size comes from the collection's first objects (its first
//!   tenant's, with multi-tenancy): Weaviate's schema has none.
//! - Row estimates: gRPC's aggregate counts each collection without
//!   tenants exactly; those with tenants (and every one on a server older
//!   than 1.29, whose gRPC API has no aggregate) add up their shards as
//!   `/v1/nodes` reports them (loaded tenants only, updated by the server
//!   every few seconds).

use crate::class::Class;
use crate::ddl::table_schema;
use dbine_driver::stats::RowEstimate;
use dbine_driver::{kinds, ObjectRef, Result, TableSchema};
use dbine_driver_elasticsearch::json::J;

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

    /// How many objects `class` has: gRPC's aggregate (Weaviate 1.29 on).
    async fn count(&self, class: &Class) -> Result<u64> {
        let reply = self
            .grpc
            .aggregate(crate::grpc::proto::AggregateRequest {
                collection: class.name.clone(),
                objects_count: true,
                ..Default::default()
            })
            .await?;
        match reply.result {
            Some(crate::grpc::proto::aggregate_reply::Result::SingleResult(r)) => {
                Ok(r.objects_count.unwrap_or(0).max(0) as u64)
            }
            _ => Ok(0),
        }
    }

    pub(crate) async fn row_estimates_of(&self) -> Result<Vec<RowEstimate>> {
        let classes = self.refresh_classes().await?;
        let (tenanted, plain): (Vec<&Class>, Vec<&Class>) =
            classes.iter().partition(|c| c.multi_tenancy);
        let mut out = Vec::new();
        // Each collection's aggregate, a few at a time; the shards' counts
        // for those an older server can't aggregate over gRPC.
        let mut counts: Vec<Result<u64>> = Vec::with_capacity(plain.len());
        for chunk in plain.chunks(8) {
            let mut asks = Vec::with_capacity(chunk.len());
            for c in chunk {
                asks.push(self.count(c));
            }
            counts.extend(futures::future::join_all(asks).await);
        }
        let counted: Vec<(&Class, Result<u64>)> = plain.into_iter().zip(counts).collect();
        let mut by_shards: Vec<&Class> = tenanted;
        for (c, n) in counted {
            match n {
                Ok(n) => out.push(estimate(&c.name, n)),
                Err(_) => by_shards.push(c),
            }
        }
        if !by_shards.is_empty() {
            let nodes = self.get("/v1/nodes?output=verbose").await?;
            let shards = shard_counts(&nodes);
            for c in by_shards {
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

    #[test]
    fn counts_from_the_shards() {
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
