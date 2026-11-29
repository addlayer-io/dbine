//! The AI proxy's operations, from what it reports: `INFOSERVER` (its own
//! memory), `LISTCLIENTS`, and each store with the DB's facts behind it
//! (`db_info`), read as the DB's ([`crate::monitor::Facts`]): the monitor,
//! the health checks, the properties, the processes and index usage. The
//! AI service has no `ClusterInfo`.

use super::AiSession;
use crate::dsl::ai as adsl;
use crate::monitor::{self, Facts};
use crate::proto::db::server::StoreInfo;
use crate::{health, index_usage, properties};
use dbine_driver::functions::{parse_catalog, FunctionInfo};
use dbine_driver::{IndexUsageReport, ObjectRef, Result};

const CATALOG: &str = include_str!("../functions/ahnlich-ai.txt");

/// The commands of the AI proxy's language and the words they take.
pub fn catalog() -> Vec<FunctionInfo> {
    parse_catalog(CATALOG, None)
}

impl AiSession {
    pub(crate) async fn facts(&self) -> Result<Facts> {
        let c = &self.client;
        let info = c.info_server().await?.info.unwrap_or_default();
        let clients = c.list_clients().await?.clients;
        let mut stores = Vec::new();
        for schema in &self.schemas {
            for st in self.stores_of(schema).await? {
                let db = st.db_info.unwrap_or_else(|| StoreInfo {
                    name: st.name.clone(),
                    dimension: st.dimension,
                    predicate_indices: st.predicate_indices.clone(),
                    ..Default::default()
                });
                stores.push((
                    schema.clone(),
                    StoreInfo {
                        name: st.name,
                        ..db
                    },
                ));
            }
        }
        Ok(Facts {
            info,
            clients,
            stores,
            unlisted: Vec::new(),
            nodes: None,
            user: self.user,
        })
    }

    pub(crate) async fn monitor_snapshot(&self) -> Result<dbine_driver::MonitorSnapshot> {
        Ok(monitor::snapshot(&self.facts().await?, &self.version))
    }

    pub(crate) async fn process_list(&self) -> Result<Vec<dbine_driver::ServerProcess>> {
        let clients = self.client.list_clients().await?.clients;
        Ok(monitor::processes(&clients, monitor::now_secs()))
    }

    pub(crate) async fn health(&self) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        let start = std::time::Instant::now();
        if let Err(e) = self.client.ping().await {
            return Ok(vec![health::ping_failed(&e.to_string())]);
        }
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut out = vec![health::ping(ms)];
        out.extend(health::checks(&self.facts().await?));
        Ok(out)
    }

    pub(crate) async fn server_properties(
        &self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        if database != properties::DATABASE {
            return Err(dbine_driver::Error::Query(format!(
                "Ahnlich tiene una sola base, «{}»; «{database}» no existe",
                properties::DATABASE
            )));
        }
        Ok(properties::properties(&self.version, &self.facts().await?))
    }

    /// The DB's report of the store, its key said as what the models embed.
    pub(crate) async fn index_report(&self, table: &ObjectRef) -> Result<Option<IndexUsageReport>> {
        let (name, schema) = crate::target(table);
        let info = self.get_store(name, schema).await?;
        let db = info.db_info.clone().unwrap_or(StoreInfo {
            name: info.name.clone(),
            dimension: info.dimension,
            predicate_indices: info.predicate_indices.clone(),
            ..Default::default()
        });
        let mut r = index_usage::report(&db);
        if let Some(key) = r.indexes.first_mut() {
            key.kind = format!(
                "clave ({} con {}, vector({}))",
                adsl::input_type(info.index_model),
                adsl::model_name(info.index_model),
                info.dimension
            );
        }
        Ok(Some(r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::FunctionKind;

    #[test]
    fn the_catalog_has_the_ai_commands() {
        for line in CATALOG.lines().map(str::trim) {
            if !line.is_empty() && !line.starts_with('#') {
                assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
            }
        }
        let all = catalog();
        for c in [
            "CREATESTORE",
            "SET",
            "GETSIMN",
            "GETKEY",
            "DELKEY",
            "PURGESTORES",
            "LISTSTORES",
        ] {
            assert!(
                all.iter()
                    .any(|f| f.name == c && f.kind == FunctionKind::Command),
                "{c}"
            );
        }
        for o in [
            "QUERYMODEL",
            "INDEXMODEL",
            "STOREORIGINAL",
            "all-minilm-l6-v2",
            "resnet-50",
        ] {
            assert!(
                all.iter()
                    .any(|f| f.name == o && f.kind == FunctionKind::Operator),
                "{o}"
            );
        }
    }
}
