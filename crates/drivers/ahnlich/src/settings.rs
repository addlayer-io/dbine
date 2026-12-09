//! "Comparar configuración" (docs/config-compare.md) on Ahnlich, the DB
//! (`ahnlich-db`) and its AI proxy (`ahnlich-ai`): what `INFOSERVER`
//! reports about the server (its version, what it is, the address it
//! listens on and its memory limit, `--allocator-size`) and, on the DB,
//! how many nodes its cluster has (`ClusterInfo`). Ahnlich has one
//! database, `default`, which is the server itself, so every setting is
//! the server's; the stores' own settings (dimension, indexes, models)
//! are compared with "Comparar esquemas".
//!
//! The rest of its configuration (persistence, authentication, the clients
//! it takes, the message size, the threads, the proxy's models) is
//! command-line options read when it starts that the protocol doesn't
//! report, and the protocol changes none: no script
//! ([`crate::unsupported::SETTINGS`]).

use crate::client::Client;
use crate::proto::shared::cluster::ClusterNode;
use crate::proto::shared::info::ServerInfo;
use crate::rows;
use dbine_driver::settings::{ServerSettings, Setting};
use dbine_driver::{Error, Result};

/// `--allocator-size`'s default, the same on the DB and the proxy (what
/// Ahnlich calls 10 GiB).
pub const ALLOCATOR_DEFAULT: u64 = 10_073_741_824;

/// The edition: what the server says it is.
fn edition(info: &ServerInfo) -> &'static str {
    if rows::server_type(info) == "AI" {
        "Ahnlich AI"
    } else {
        "Ahnlich DB"
    }
}

/// What `INFOSERVER` (and `ClusterInfo`, `nodes`) reports, as settings.
pub fn read(info: &ServerInfo, nodes: Option<&[ClusterNode]>) -> ServerSettings {
    let ai = rows::server_type(info) == "AI";
    let program = if ai { "ahnlich-ai" } else { "ahnlich-db" };
    let mut settings = vec![
        Setting {
            category: Some("server".into()),
            kind: Some("integer".into()),
            unit: Some("B".into()),
            default: Some(ALLOCATOR_DEFAULT.to_string()),
            restart: Some(true),
            description: Some(format!(
                "La memoria que puede usar el servidor (--allocator-size de {program} al arrancar): sin lugar, una escritura falla."
            )),
            ..Setting::server("allocator-size", Some(info.limit.to_string()))
        },
        Setting {
            category: Some("server".into()),
            kind: Some("string".into()),
            read_only: true,
            host_specific: true,
            description: Some(format!(
                "La dirección en la que escucha (--host y --port de {program})."
            )),
            ..Setting::server("address", Some(info.address.clone()))
        },
    ];
    if let Some(nodes) = nodes {
        settings.push(Setting {
            category: Some("cluster".into()),
            kind: Some("integer".into()),
            read_only: true,
            description: Some("Los nodos del cluster; un servidor solo se cuenta como uno.".into()),
            ..Setting::server("cluster.nodes", Some(nodes.len().to_string()))
        });
    }
    let others = if ai {
        "--supported-models, --db-host, --db-port, --ai-model-idle-time, --enable-persistence, --enable-auth, --maximum-clients, --message-size, --threadpool-size…"
    } else {
        "--enable-persistence, --persistence-interval, --enable-auth, --maximum-clients, --message-size, --threadpool-size, --cluster-*…"
    };
    let mut notes = vec![format!(
        "Ahnlich informa por su protocolo solo su versión, su dirección y su límite de memoria (--allocator-size). El resto de su configuración ({others}) son opciones de {program} al arrancar que su protocolo no muestra."
    )];
    if ai {
        notes.push(
            "La base detrás del proxy (ahnlich-db) tiene su propia configuración: se compara conectándose a ella como Ahnlich."
                .into(),
        );
    }
    ServerSettings {
        version: info.version.clone(),
        edition: Some(edition(info).into()),
        settings,
        extensions: Vec::new(),
        notes,
    }
}

/// Reads them with `client`; `cluster`: ask for the cluster's nodes (the
/// AI service has no `ClusterInfo`).
pub(crate) async fn settings(client: &Client, cluster: bool) -> Result<ServerSettings> {
    let info = match client.info_server().await {
        Ok(r) => r.info.unwrap_or_default(),
        Err(Error::Query(e)) => {
            return Ok(ServerSettings {
                notes: vec![format!(
                    "No se pudo leer lo que el servidor dice de sí mismo (INFOSERVER): {e}"
                )],
                ..Default::default()
            })
        }
        Err(e) => return Err(e),
    };
    let nodes = if cluster {
        match client.cluster_info().await {
            Ok(r) => Some(r.nodes),
            // Before ClusterInfo existed, the call isn't there.
            Err(Error::Query(_)) => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    Ok(read(&info, nodes.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::server_types::ServerType;

    fn info(kind: ServerType) -> ServerInfo {
        ServerInfo {
            address: "0.0.0.0:1369".into(),
            version: "0.3.2".into(),
            r#type: kind as i32,
            limit: 2_147_483_648,
            remaining: 2_000_000_000,
        }
    }

    #[test]
    fn the_db_and_its_cluster() {
        let got = read(&info(ServerType::Database), Some(&[ClusterNode::default()]));
        assert_eq!(got.version, "0.3.2");
        assert_eq!(got.edition.as_deref(), Some("Ahnlich DB"));
        let names: Vec<_> = got.settings.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["allocator-size", "address", "cluster.nodes"]);
        let mem = &got.settings[0];
        assert_eq!(mem.value.as_deref(), Some("2147483648"));
        assert_eq!(mem.default.as_deref(), Some("10073741824"));
        assert_eq!(mem.unit.as_deref(), Some("B"));
        assert_eq!(mem.restart, Some(true));
        assert!(!mem.read_only && !mem.host_specific);
        assert!(got.settings[1].host_specific && got.settings[1].read_only);
        assert_eq!(got.settings[2].value.as_deref(), Some("1"));
        // What's free is a reading, not a setting.
        assert!(!got
            .settings
            .iter()
            .any(|s| s.value.as_deref() == Some("2000000000")));
        assert_eq!(got.notes.len(), 1);
        assert!(got.notes[0].contains("ahnlich-db") && got.notes[0].contains("--maximum-clients"));
    }

    #[test]
    fn the_ai_proxy() {
        let got = read(&info(ServerType::Ai), None);
        assert_eq!(got.edition.as_deref(), Some("Ahnlich AI"));
        assert!(!got.settings.iter().any(|s| s.name == "cluster.nodes"));
        assert!(got.settings[0]
            .description
            .as_deref()
            .is_some_and(|d| d.contains("ahnlich-ai")));
        assert!(got.notes[0].contains("--supported-models"));
        assert!(got.notes[1].contains("como Ahnlich"));
    }
}
