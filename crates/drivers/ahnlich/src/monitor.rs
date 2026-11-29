//! The Monitor ([`dbine_driver::Session::monitor`]) and the process list
//! ([`dbine_driver::Session::processes`]) of an Ahnlich server, from what
//! its protocol reports:
//!
//! - `INFOSERVER`: the version, and the memory its allocator may use
//!   (`limit`, set with `--allocator-size` when it starts) and what's left
//!   of it (`remaining`). Ahnlich keeps everything in memory: when nothing
//!   is left, a write fails.
//! - `LISTCLIENTS`: the connected clients and since when. They are the
//!   process list: Ahnlich runs no work of its own a client can see, and
//!   it can't disconnect a client.
//! - `LISTSTORES` of the tree's schemas: each store's entries (`len`), size
//!   and indexes. Ahnlich can't list its schemas, so the ones the tree
//!   doesn't show aren't counted.
//! - `ClusterInfo`: the cluster's nodes, each with its role and whether it
//!   answers; a standalone server answers with itself as the leader.
//!
//! Ahnlich reports no CPU, request rates or timings.

use crate::proto::client::ConnectedClient;
use crate::proto::db::server::StoreInfo;
use crate::proto::shared::cluster::{ClusterNode, NodeHealthStatus, NodeRole};
use crate::proto::shared::info::ServerInfo;
use crate::{dsl, rows, schema};
use dbine_driver::{Metric, MetricUnit, MonitorSnapshot, MonitorTable, Result, ServerProcess};
use serde_json::{json, Value};

/// Rows of the stores table, at most.
pub const MAX_ROWS: usize = 500;

/// What the server reports about itself, read once for the Monitor, the
/// health checks and the properties.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub info: ServerInfo,
    pub clients: Vec<ConnectedClient>,
    /// `(schema, store)`, for the tree's schemas.
    pub stores: Vec<(String, StoreInfo)>,
    /// The schemas whose stores couldn't be listed, and why.
    pub unlisted: Vec<(String, String)>,
    /// The cluster's nodes; `None`: the server doesn't answer `ClusterInfo`
    /// (older than the call).
    pub nodes: Option<Vec<ClusterNode>>,
    /// The connection has a user: the server asks for authentication.
    pub user: bool,
}

impl Facts {
    pub fn used(&self) -> u64 {
        self.info.limit.saturating_sub(self.info.remaining)
    }

    pub fn entries(&self) -> u64 {
        self.stores.iter().map(|(_, s)| s.len).sum()
    }

    pub fn store_bytes(&self) -> u64 {
        self.stores.iter().map(|(_, s)| s.size_in_bytes).sum()
    }

    /// The nodes that don't answer.
    pub fn unreachable(&self) -> Vec<&ClusterNode> {
        self.nodes
            .iter()
            .flatten()
            .filter(|n| n.health == NodeHealthStatus::Unreachable as i32)
            .collect()
    }
}

/// Bytes as KiB, MiB or GiB, for the facts.
pub fn size_text(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KIB * KIB * KIB {
        format!("{:.1} GiB", b / (KIB * KIB * KIB))
    } else if b >= KIB * KIB {
        format!("{:.1} MiB", b / (KIB * KIB))
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} bytes")
    }
}

/// A node's role, in Spanish.
pub fn role_text(role: i32) -> &'static str {
    match NodeRole::try_from(role) {
        Ok(NodeRole::Leader) => "líder",
        Ok(NodeRole::Follower) => "seguidor",
        Ok(NodeRole::Learner) => "aprendiz",
        _ => "sin rol",
    }
}

/// A node's state, in Spanish.
fn health_text(health: i32) -> &'static str {
    match NodeHealthStatus::try_from(health) {
        Ok(NodeHealthStatus::Healthy) => "responde",
        Ok(NodeHealthStatus::Unreachable) => "inalcanzable",
        _ => "sin estado",
    }
}

/// When a client connected, in seconds since the epoch: Ahnlich writes it
/// as Rust prints a `SystemTime` (`SystemTime { tv_sec: …, tv_nsec: … }`,
/// in quotes), or as the seconds alone.
pub fn connected_at(text: &str) -> Option<i64> {
    let t = text.trim().trim_matches('"');
    if let Ok(s) = t.parse::<i64>() {
        return Some(s);
    }
    let rest = t.split("tv_sec:").nth(1)?;
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// `secs` since the epoch as `yyyy-mm-dd hh:mm:ss` (UTC).
pub fn utc_text(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The snapshot of `f`.
pub fn snapshot(f: &Facts, version: &str) -> MonitorSnapshot {
    let mut s = MonitorSnapshot::default();
    let i = &f.info;
    s.metrics.push(
        Metric::new("mem_used", "Memoria usada", "Memoria", MetricUnit::Bytes, Some(f.used() as f64))
            .max(Some(i.limit as f64))
            .help("La memoria que el asignador de Ahnlich tiene en uso, contra su límite (--allocator-size al arrancar). Ahnlich guarda todo en memoria: al llegar al límite, cada escritura falla.")
            .source("INFOSERVER: limit − remaining"),
    );
    s.metrics.push(
        Metric::new(
            "mem_free",
            "Memoria libre",
            "Memoria",
            MetricUnit::Bytes,
            Some(i.remaining as f64),
        )
        .help("Lo que le queda al asignador de Ahnlich antes de rechazar escrituras.")
        .source("INFOSERVER: remaining"),
    );
    s.metrics.push(
        Metric::new("clients", "Clientes conectados", "Conexiones", MetricUnit::Count, Some(f.clients.len() as f64))
            .help("Las conexiones abiertas al servidor, esta incluida. Ahnlich acepta 512 por defecto (--maximum-clients).")
            .source("LISTCLIENTS"),
    );
    s.metrics.push(
        Metric::new(
            "stores",
            "Almacenes",
            "Almacenamiento",
            MetricUnit::Count,
            Some(f.stores.len() as f64),
        )
        .help("Los almacenes de los esquemas que muestra el árbol.")
        .source("LISTSTORES"),
    );
    s.metrics.push(
        Metric::new(
            "entries",
            "Entradas",
            "Almacenamiento",
            MetricUnit::Count,
            Some(f.entries() as f64),
        )
        .help("Las entradas de esos almacenes: cada una es un vector y sus valores.")
        .source("LISTSTORES: len"),
    );
    s.metrics.push(
        Metric::new("store_bytes", "Tamaño de los almacenes", "Almacenamiento", MetricUnit::Bytes, Some(f.store_bytes() as f64))
            .help("Lo que ocupan en memoria esos almacenes, con sus índices, como Ahnlich lo calcula cada tanto.")
            .source("LISTSTORES: size_in_bytes"),
    );
    if let Some(nodes) = f.nodes.as_ref().filter(|n| n.len() > 1) {
        s.metrics.push(
            Metric::new(
                "nodes",
                "Nodos",
                "Cluster",
                MetricUnit::Count,
                Some(nodes.len() as f64),
            )
            .source("ClusterInfo"),
        );
        s.metrics.push(
            Metric::new("nodes_down", "Nodos inalcanzables", "Cluster", MetricUnit::Count, Some(f.unreachable().len() as f64))
                .help("Los nodos que el líder no alcanza: sin ellos, el cluster tiene menos copias de los datos.")
                .source("ClusterInfo: health"),
        );
    }

    let mut stores = MonitorTable::new(
        "stores",
        "Almacenes",
        &[
            "esquema",
            "almacén",
            "entradas",
            "tamaño (bytes)",
            "dimensión",
            "índices de predicado",
            "índices de algoritmo",
        ],
    );
    let mut sorted: Vec<&(String, StoreInfo)> = f.stores.iter().collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.1.size_in_bytes));
    for (schema, st) in sorted.iter().take(MAX_ROWS) {
        stores.rows.push(vec![
            json!(schema),
            json!(st.name),
            json!(st.len),
            json!(st.size_in_bytes),
            json!(st.dimension),
            json!(st.predicate_indices.join(", ")),
            json!(rows::indexes_text(st)),
        ]);
    }
    if f.stores.len() > MAX_ROWS {
        s.notes.push(format!(
            "La tabla de almacenes muestra los {MAX_ROWS} más grandes de {}.",
            f.stores.len()
        ));
    }
    s.tables.push(stores);

    let mut clients = MonitorTable::new(
        "clients",
        "Clientes",
        &["dirección", "conectado desde (UTC)"],
    );
    for c in &f.clients {
        clients.rows.push(vec![
            json!(c.address),
            connected_at(&c.time_connected).map_or(Value::Null, |t| json!(utc_text(t))),
        ]);
    }
    s.tables.push(clients);

    if let Some(nodes) = &f.nodes {
        let mut t = MonitorTable::new(
            "cluster",
            "Nodos del cluster",
            &[
                "nodo",
                "dirección",
                "rol",
                "estado",
                "término",
                "índice confirmado",
            ],
        );
        for n in nodes {
            t.rows.push(vec![
                json!(n.node_id),
                json!(n.addr),
                json!(role_text(n.role)),
                json!(health_text(n.health)),
                n.term.map_or(Value::Null, |x| json!(x)),
                n.commit_index.map_or(Value::Null, |x| json!(x)),
            ]);
        }
        s.tables.push(t);
    }

    s.info.push(("Versión".into(), version.to_string()));
    s.info.push(("Dirección".into(), i.address.clone()));
    s.info
        .push(("Límite de memoria".into(), size_text(i.limit)));
    if let Some(nodes) = &f.nodes {
        let mode = if nodes.len() > 1 {
            format!("cluster de {} nodos", nodes.len())
        } else {
            "un solo servidor".into()
        };
        s.info.push(("Modo".into(), mode));
    }
    s.notes.push("Ahnlich no informa CPU, comandos por segundo ni tiempos de respuesta: su protocolo da la memoria, los clientes y cada almacén.".into());
    if !f.unlisted.is_empty() {
        let list: Vec<String> = f
            .unlisted
            .iter()
            .map(|(schema, why)| format!("{schema} ({why})"))
            .collect();
        s.notes.push(format!(
            "No se pudieron leer los almacenes de estos esquemas: {}.",
            list.join(", ")
        ));
    }
    s.notes.push("Ahnlich no lista sus esquemas: se cuentan los que muestra el árbol (public y los de la conexión).".into());
    s
}

/// The connected clients as the process list: each by its address, with
/// since when (`now_secs`: the time now, in seconds since the epoch).
pub fn processes(clients: &[ConnectedClient], now_secs: i64) -> Vec<ServerProcess> {
    clients
        .iter()
        .map(|c| {
            let since = connected_at(&c.time_connected);
            ServerProcess {
                id: c.address.clone(),
                status: Some("conectado".into()),
                active: false,
                system: false,
                own: false,
                host: Some(
                    c.address
                        .rsplit_once(':')
                        .map_or(c.address.as_str(), |(h, _)| h)
                        .to_string(),
                ),
                command: since.map(|t| format!("conectado desde {} (UTC)", utc_text(t))),
                elapsed_ms: since
                    .filter(|t| *t <= now_secs)
                    .map(|t| u64::try_from(now_secs - t).unwrap_or_default() * 1000),
                ..Default::default()
            }
        })
        .collect()
}

/// The time now, in seconds since the epoch.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or_default())
}

impl crate::AhnlichSession {
    /// The server's facts, read now.
    pub(crate) async fn facts(&self) -> Result<Facts> {
        let c = &self.client;
        let info = c.info_server().await?.info.unwrap_or_default();
        let clients = c.list_clients().await?.clients;
        let mut stores = Vec::new();
        let mut unlisted = Vec::new();
        for schema in &self.schemas {
            match self.stores_of(schema).await {
                Ok(list) => stores.extend(list.into_iter().map(|s| (schema.clone(), s))),
                Err(e) if schema != dsl::PUBLIC && !schema::gone(&e) => {
                    unlisted.push((schema.clone(), e.to_string()))
                }
                // A schema with no stores yet doesn't exist for Ahnlich.
                Err(e) if schema::gone(&e) => {}
                Err(e) => return Err(e),
            }
        }
        // Before ClusterInfo existed, the call isn't there: no cluster.
        let nodes = c.cluster_info().await.ok().map(|r| r.nodes);
        Ok(Facts {
            info,
            clients,
            stores,
            unlisted,
            nodes,
            user: self.user,
        })
    }

    pub(crate) async fn monitor_snapshot(&self) -> Result<MonitorSnapshot> {
        let f = self.facts().await?;
        Ok(snapshot(&f, &self.version))
    }

    pub(crate) async fn process_list(&self) -> Result<Vec<ServerProcess>> {
        let clients = self.client.list_clients().await?.clients;
        Ok(processes(&clients, now_secs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::shared::info::ServerInfo;

    pub(crate) fn facts() -> Facts {
        Facts {
            info: ServerInfo {
                address: "0.0.0.0:1369".into(),
                version: "0.3.2".into(),
                r#type: 1,
                limit: 10 * 1024 * 1024 * 1024,
                remaining: 9 * 1024 * 1024 * 1024,
            },
            clients: vec![
                ConnectedClient {
                    address: "192.168.1.5:58316".into(),
                    time_connected: "\"SystemTime { tv_sec: 1795934498, tv_nsec: 618777815 }\""
                        .into(),
                },
                ConnectedClient {
                    address: "[::1]:4000".into(),
                    time_connected: "1795934400".into(),
                },
            ],
            stores: vec![
                (
                    "public".into(),
                    StoreInfo {
                        name: "docs".into(),
                        len: 3,
                        size_in_bytes: 2048,
                        dimension: 3,
                        predicate_indices: vec!["lang".into()],
                        ..Default::default()
                    },
                ),
                (
                    "tenant".into(),
                    StoreInfo {
                        name: "big".into(),
                        len: 200_000,
                        size_in_bytes: 90_000_000,
                        dimension: 768,
                        ..Default::default()
                    },
                ),
            ],
            unlisted: vec![("gone".into(), "sin permiso".into())],
            nodes: Some(vec![ClusterNode {
                node_id: 1,
                addr: "0.0.0.0:1369".into(),
                role: NodeRole::Leader as i32,
                health: NodeHealthStatus::Healthy as i32,
                term: None,
                commit_index: None,
            }]),
            user: false,
        }
    }

    #[test]
    fn the_snapshot_of_what_the_server_reports() {
        let s = snapshot(&facts(), "Ahnlich DB 0.3.2");
        let m = |k: &str| s.metrics.iter().find(|x| x.key == k).unwrap();
        assert_eq!(m("mem_used").value, Some((1024u64 * 1024 * 1024) as f64));
        assert_eq!(m("mem_used").max, Some((10u64 * 1024 * 1024 * 1024) as f64));
        assert_eq!(m("clients").value, Some(2.0));
        assert_eq!(m("stores").value, Some(2.0));
        assert_eq!(m("entries").value, Some(200_003.0));
        assert_eq!(m("store_bytes").value, Some(90_002_048.0));
        // One node: no cluster metrics, its table says it's the leader.
        assert!(s.metrics.iter().all(|x| x.key != "nodes"));
        let t = |k: &str| s.tables.iter().find(|x| x.key == k).unwrap();
        // The biggest store first.
        assert_eq!(t("stores").rows[0][1], json!("big"));
        assert_eq!(t("stores").rows[1][5], json!("lang"));
        assert_eq!(t("clients").rows[0][1], json!("2026-11-29 06:41:38"));
        assert_eq!(t("cluster").rows[0][2], json!("líder"));
        assert!(s
            .info
            .contains(&("Límite de memoria".into(), "10.0 GiB".into())));
        assert!(s.info.contains(&("Modo".into(), "un solo servidor".into())));
        assert!(s.notes.iter().any(|n| n.contains("gone (sin permiso)")));
    }

    #[test]
    fn a_cluster_counts_its_nodes() {
        let mut f = facts();
        let node = |id: u64, role: NodeRole, health: NodeHealthStatus| ClusterNode {
            node_id: id,
            addr: format!("10.0.0.{id}:1369"),
            role: role as i32,
            health: health as i32,
            term: Some(4),
            commit_index: Some(90),
        };
        f.nodes = Some(vec![
            node(1, NodeRole::Leader, NodeHealthStatus::Healthy),
            node(2, NodeRole::Follower, NodeHealthStatus::Healthy),
            node(3, NodeRole::Follower, NodeHealthStatus::Unreachable),
        ]);
        let s = snapshot(&f, "v");
        let m = |k: &str| s.metrics.iter().find(|x| x.key == k).unwrap();
        assert_eq!(m("nodes").value, Some(3.0));
        assert_eq!(m("nodes_down").value, Some(1.0));
        let t = s.tables.iter().find(|x| x.key == "cluster").unwrap();
        assert_eq!(t.rows[2][3], json!("inalcanzable"));
        assert_eq!(t.rows[1][4], json!(4));
        // An older server without ClusterInfo: no table.
        f.nodes = None;
        assert!(snapshot(&f, "v").tables.iter().all(|x| x.key != "cluster"));
    }

    #[test]
    fn the_clients_are_the_processes() {
        let p = processes(&facts().clients, 1_795_934_500);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].id, "192.168.1.5:58316");
        assert_eq!(p[0].host.as_deref(), Some("192.168.1.5"));
        assert_eq!(p[0].elapsed_ms, Some(2_000));
        assert_eq!(p[1].host.as_deref(), Some("[::1]"));
        assert_eq!(p[1].elapsed_ms, Some(100_000));
        assert!(p.iter().all(|x| !x.system && !x.active));
        assert_eq!(connected_at("nonsense"), None);
        assert_eq!(utc_text(0), "1970-01-01 00:00:00");
        assert_eq!(utc_text(951_782_400), "2000-02-29 00:00:00");
        assert_eq!(size_text(512), "512 bytes");
        assert_eq!(size_text(1536), "1.5 KiB");
    }
}
