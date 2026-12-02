//! "Propiedades" of the server's one database
//! ([`dbine_driver::Session::database_properties`]): what the server says
//! about itself, read-only. Ahnlich's settings (its memory limit,
//! persistence, authentication, the clients it takes) are command-line
//! options of `ahnlich-db` when it starts; its protocol reads none of them
//! back except the memory, and changes none.

use crate::monitor::{role_text, size_text, Facts};
use crate::{unsupported, AhnlichSession};
use dbine_driver::{DatabaseProperties, Error, PropertyInfo, Result};

/// Ahnlich's one database, as DBine shows it.
pub const DATABASE: &str = "default";

/// The facts of `f`.
pub fn properties(version: &str, f: &Facts) -> DatabaseProperties {
    let mut p = DatabaseProperties::default();
    let mut fact = |label: &str, value: String| {
        p.info.push(PropertyInfo {
            group: String::new(),
            label: label.into(),
            value,
        })
    };
    fact("Versión", version.to_string());
    fact("Dirección", f.info.address.clone());
    fact("Límite de memoria", size_text(f.info.limit));
    fact("Memoria libre", size_text(f.info.remaining));
    fact("Almacenes", f.stores.len().to_string());
    fact("Entradas", f.entries().to_string());
    fact("Tamaño de los almacenes", size_text(f.store_bytes()));
    fact("Clientes conectados", f.clients.len().to_string());
    fact(
        "Autenticación",
        if f.user {
            "sí: usuario y clave, por TLS".into()
        } else {
            "no: el servidor no pide usuario ni clave".into()
        },
    );
    if let Some(nodes) = &f.nodes {
        if nodes.len() > 1 {
            fact("Cluster", format!("{} nodos", nodes.len()));
            if let Some(leader) = nodes.iter().find(|n| role_text(n.role) == "líder") {
                fact("Líder", format!("{} ({})", leader.node_id, leader.addr));
            }
        } else {
            fact("Cluster", "no: un solo servidor".into());
        }
    }
    p
}

/// Only `default` exists.
fn check(database: &str) -> Result<()> {
    if database == DATABASE {
        Ok(())
    } else {
        Err(Error::Query(format!(
            "Ahnlich tiene una sola base, «{DATABASE}»; «{database}» no existe"
        )))
    }
}

impl AhnlichSession {
    pub(crate) async fn server_properties(&self, database: &str) -> Result<DatabaseProperties> {
        check(database)?;
        Ok(properties(&self.version, &self.facts().await?))
    }
}

/// What changing a property answers.
pub fn alter(database: &str) -> Result<()> {
    check(database)?;
    unsupported::err(unsupported::ALTER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::shared::cluster::{ClusterNode, NodeHealthStatus, NodeRole};

    #[test]
    fn the_facts_read_only() {
        let mut f = Facts::default();
        f.info.address = "0.0.0.0:1369".into();
        f.info.limit = 10 * 1024 * 1024 * 1024;
        f.info.remaining = 5 * 1024 * 1024;
        f.nodes = Some(vec![ClusterNode {
            node_id: 1,
            addr: "a:1".into(),
            role: NodeRole::Leader as i32,
            health: NodeHealthStatus::Healthy as i32,
            term: None,
            commit_index: None,
        }]);
        let p = properties("Ahnlich DB 0.3.2", &f);
        assert!(p.fields.is_empty() && p.values.is_empty());
        let info = |l: &str| {
            p.info
                .iter()
                .find(|i| i.label == l)
                .map(|i| i.value.as_str())
        };
        assert_eq!(info("Versión"), Some("Ahnlich DB 0.3.2"));
        assert_eq!(info("Límite de memoria"), Some("10.0 GiB"));
        assert_eq!(info("Memoria libre"), Some("5.0 MiB"));
        assert_eq!(
            info("Autenticación"),
            Some("no: el servidor no pide usuario ni clave")
        );
        assert_eq!(info("Cluster"), Some("no: un solo servidor"));
        assert!(check("default").is_ok() && check("x").is_err());
        assert!(matches!(alter("default"), Err(Error::Unsupported(_))));
        assert!(matches!(alter("x"), Err(Error::Query(_))));
    }
}
