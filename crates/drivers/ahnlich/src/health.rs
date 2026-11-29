//! "Chequeo de salud" findings of an Ahnlich server
//! ([`dbine_driver::Session::health_checks`]), from what its protocol
//! reports ([`crate::monitor::Facts`]):
//!
//! - `PING`'s round trip: slow from [`PING_WARN_MS`], critical from
//!   [`PING_CRITICAL_MS`];
//! - the memory left to its allocator (`INFOSERVER`): Ahnlich keeps
//!   everything in memory, with a fixed limit, and refuses writes past it;
//!   a warning under [`MEMORY_WARN`] free, critical under
//!   [`MEMORY_CRITICAL`];
//! - a server that asks for no authentication (the connection got in
//!   without a user);
//! - stores of [`BIG`] entries or more without an algorithm index: each
//!   search goes through every entry; the fix makes an HNSW index;
//! - in a cluster, the nodes the leader can't reach.

use crate::dsl;
use crate::monitor::{size_text, Facts};
use dbine_driver::health::{HealthCheck, Severity};

const PERFORMANCE: &str = "Rendimiento";
const MEMORY: &str = "Memoria";
const SECURITY: &str = "Seguridad";
const REPLICATION: &str = "Replicación";

/// A round trip to `PING` this slow is worth a look (ms).
pub const PING_WARN_MS: u64 = 500;
/// And this slow, a problem.
pub const PING_CRITICAL_MS: u64 = 2_000;
/// Free memory under this share of the limit: a warning.
pub const MEMORY_WARN: f64 = 0.20;
/// Under this share: critical, writes are about to fail.
pub const MEMORY_CRITICAL: f64 = 0.10;
/// Entries from which a store searched without an algorithm index is slow.
pub const BIG: u64 = 100_000;

/// `PING`'s round trip, in ms.
pub fn ping(ms: u64) -> HealthCheck {
    let (severity, title) = if ms >= PING_CRITICAL_MS {
        (
            Severity::Critical,
            format!("El servidor tarda {ms} ms en responder a PING"),
        )
    } else if ms >= PING_WARN_MS {
        (
            Severity::Warning,
            format!("El servidor tarda {ms} ms en responder a PING"),
        )
    } else {
        (
            Severity::Ok,
            format!("El servidor responde a PING en {ms} ms"),
        )
    };
    HealthCheck::new("ping", PERFORMANCE, title, severity).detail(format!(
        "El tiempo de ida y vuelta de un PING, sin trabajo en el servidor: es la red más la espera de Ahnlich. Desde {PING_WARN_MS} ms cada comando se demora; desde {PING_CRITICAL_MS} ms, el servidor o la red están saturados."
    ))
}

/// A `PING` that failed.
pub fn ping_failed(why: &str) -> HealthCheck {
    HealthCheck::new(
        "ping",
        PERFORMANCE,
        "El servidor no responde a PING",
        Severity::Critical,
    )
    .detail(format!("La respuesta fue: {why}"))
}

/// The findings of `f`.
pub fn checks(f: &Facts) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    memory(&mut out, f);
    out.push(if f.user {
        HealthCheck::new(
            "auth",
            SECURITY,
            "El servidor pide usuario y clave, por TLS",
            Severity::Ok,
        )
    } else {
        HealthCheck::new(
            "auth",
            SECURITY,
            "El servidor no pide autenticación",
            Severity::Warning,
        )
        .detail("Cualquiera que llegue al puerto puede leer, cambiar o borrar los almacenes. Arrancá ahnlich-db con --enable-auth, un --auth-config con los usuarios y sus claves, y un certificado (--tls-cert y --tls-key): con autenticación, Ahnlich habla solo por TLS.")
    });
    linear(&mut out, f);
    cluster(&mut out, f);
    out
}

/// The memory left to the allocator.
fn memory(out: &mut Vec<HealthCheck>, f: &Facts) {
    let limit = f.info.limit;
    if limit == 0 {
        return;
    }
    let free = f.info.remaining as f64 / limit as f64;
    let percent = (free * 100.0).round();
    let title = format!(
        "Memoria libre: {} de {} ({percent} %)",
        size_text(f.info.remaining),
        size_text(limit)
    );
    let severity = if free < MEMORY_CRITICAL {
        Severity::Critical
    } else if free < MEMORY_WARN {
        Severity::Warning
    } else {
        Severity::Ok
    };
    out.push(
        HealthCheck::new("memory", MEMORY, title, severity).detail(format!(
            "Ahnlich guarda todo en memoria, con el límite que le da --allocator-size al arrancar: sin memoria libre, cada escritura falla. Avisa con menos del {:.0} % libre y es crítico con menos del {:.0} %. Para tener más, borrá entradas o almacenes que no se usan, o reiniciá el servidor con un --allocator-size mayor (con --enable-persistence, para no perder los datos al reiniciar).",
            MEMORY_WARN * 100.0,
            MEMORY_CRITICAL * 100.0
        )),
    );
}

/// Big stores without an algorithm index: each search reads every entry.
fn linear(out: &mut Vec<HealthCheck>, f: &Facts) {
    let slow: Vec<&(String, crate::proto::db::server::StoreInfo)> = f
        .stores
        .iter()
        .filter(|(_, s)| s.len >= BIG && s.non_linear_indices.iter().all(|i| i.index.is_none()))
        .collect();
    if slow.is_empty() {
        out.push(
            HealthCheck::new(
                "linear_search",
                PERFORMANCE,
                format!("Ningún almacén de {BIG} entradas o más se busca sin índice"),
                Severity::Ok,
            )
            .detail("Un almacén sin índice de algoritmo (kdtree o hnsw) se busca recorriendo todas sus entradas."),
        );
        return;
    }
    let fix: Vec<String> = slow
        .iter()
        .map(|(schema, s)| {
            let schema = (schema != dsl::PUBLIC).then_some(schema.as_str());
            format!(
                "CREATENONLINEARALGORITHMINDEX (hnsw) {}",
                dsl::in_store(&s.name, schema)
            )
        })
        .collect();
    out.push(
        HealthCheck::new(
            "linear_search",
            PERFORMANCE,
            if slow.len() == 1 {
                format!("1 almacén de {BIG} entradas o más se busca sin índice")
            } else {
                format!(
                    "{} almacenes de {BIG} entradas o más se buscan sin índice",
                    slow.len()
                )
            },
            Severity::Info,
        )
        .detail("Sin un índice de algoritmo, GETSIMN recorre todas las entradas del almacén en cada búsqueda. Un índice HNSW busca aproximado y mucho más rápido (GETSIMN … USING hnsw), a cambio de memoria; un KD-tree sirve para pocas dimensiones. El arreglo crea un HNSW con la distancia euclídea, la de Ahnlich por defecto.")
        .objects(slow.iter().map(|(_, s)| s.name.clone()).collect())
        .fix(fix.join("\n")),
    );
}

/// The nodes the leader can't reach, in a cluster.
fn cluster(out: &mut Vec<HealthCheck>, f: &Facts) {
    let Some(nodes) = f.nodes.as_ref().filter(|n| n.len() > 1) else {
        return;
    };
    let down = f.unreachable();
    out.push(if down.is_empty() {
        HealthCheck::new(
            "cluster_nodes",
            REPLICATION,
            format!("Los {} nodos del cluster responden", nodes.len()),
            Severity::Ok,
        )
    } else {
        HealthCheck::new(
            "cluster_nodes",
            REPLICATION,
            format!("{} de {} nodos del cluster no responden", down.len(), nodes.len()),
            Severity::Critical,
        )
        .detail("El líder no alcanza estos nodos: mientras tanto el cluster tiene menos copias de los datos y, si pierde la mayoría, deja de aceptar escrituras. Revisá que los procesos estén vivos y que la red entre ellos funcione.")
        .objects(down.iter().map(|n| format!("{} ({})", n.node_id, n.addr)).collect())
    });
}

impl crate::AhnlichSession {
    pub(crate) async fn health(&self) -> dbine_driver::Result<Vec<HealthCheck>> {
        let start = std::time::Instant::now();
        if let Err(e) = self.client.ping().await {
            return Ok(vec![ping_failed(&e.to_string())]);
        }
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut out = vec![ping(ms)];
        out.extend(checks(&self.facts().await?));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::algorithm::nonlinear::{non_linear_index::Index, HnswConfig, NonLinearIndex};
    use crate::proto::db::server::StoreInfo;
    use crate::proto::shared::cluster::{ClusterNode, NodeHealthStatus, NodeRole};

    fn facts(limit: u64, remaining: u64) -> Facts {
        let mut f = Facts::default();
        f.info.limit = limit;
        f.info.remaining = remaining;
        f
    }

    fn of<'a>(checks: &'a [HealthCheck], id: &str) -> &'a HealthCheck {
        checks.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn ping_and_memory_by_their_thresholds() {
        assert_eq!(ping(3).severity, Severity::Ok);
        assert_eq!(ping(PING_WARN_MS).severity, Severity::Warning);
        assert_eq!(ping(PING_CRITICAL_MS).severity, Severity::Critical);
        assert_eq!(ping_failed("x").severity, Severity::Critical);
        let mem = |remaining: u64| of(&checks(&facts(1000, remaining)), "memory").clone();
        assert_eq!(mem(500).severity, Severity::Ok);
        assert_eq!(mem(200).severity, Severity::Ok);
        assert_eq!(mem(199).severity, Severity::Warning);
        assert_eq!(mem(99).severity, Severity::Critical);
        assert!(mem(500).title.contains("(50 %)"), "{}", mem(500).title);
        // A server that says no limit: nothing to say.
        assert!(checks(&facts(0, 0)).iter().all(|c| c.id != "memory"));
    }

    #[test]
    fn authentication_big_stores_and_the_cluster() {
        let mut f = facts(1000, 900);
        assert_eq!(of(&checks(&f), "auth").severity, Severity::Warning);
        f.user = true;
        assert_eq!(of(&checks(&f), "auth").severity, Severity::Ok);

        let store = |name: &str, len: u64, indexed: bool| StoreInfo {
            name: name.into(),
            len,
            non_linear_indices: if indexed {
                vec![NonLinearIndex {
                    index: Some(Index::Hnsw(HnswConfig::default())),
                }]
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        f.stores = vec![
            ("public".into(), store("small", 10, false)),
            ("public".into(), store("big", BIG, false)),
            ("tenant".into(), store("huge", BIG * 3, false)),
            ("public".into(), store("indexed", BIG * 2, true)),
        ];
        let c = checks(&f);
        let slow = of(&c, "linear_search");
        assert_eq!(slow.severity, Severity::Info);
        assert_eq!(slow.objects, ["big", "huge"]);
        assert_eq!(
            slow.fix.as_deref(),
            Some("CREATENONLINEARALGORITHMINDEX (hnsw) IN big\nCREATENONLINEARALGORITHMINDEX (hnsw) IN huge SCHEMA tenant")
        );
        for line in slow.fix.as_deref().unwrap().lines() {
            assert!(matches!(
                dsl::parse(line).unwrap(),
                dsl::Command::CreateNonLinearAlgorithmIndex(_)
            ));
        }
        assert_eq!(
            slow.title,
            format!("2 almacenes de {BIG} entradas o más se buscan sin índice")
        );
        f.stores.truncate(2);
        assert_eq!(
            of(&checks(&f), "linear_search").title,
            format!("1 almacén de {BIG} entradas o más se busca sin índice")
        );
        f.stores.truncate(1);
        assert_eq!(of(&checks(&f), "linear_search").severity, Severity::Ok);

        // A standalone server: no cluster check; a cluster with a node down.
        let node = |id: u64, health: NodeHealthStatus| ClusterNode {
            node_id: id,
            addr: format!("n{id}:1369"),
            role: NodeRole::Follower as i32,
            health: health as i32,
            term: None,
            commit_index: None,
        };
        f.nodes = Some(vec![node(1, NodeHealthStatus::Healthy)]);
        assert!(checks(&f).iter().all(|c| c.id != "cluster_nodes"));
        f.nodes = Some(vec![
            node(1, NodeHealthStatus::Healthy),
            node(2, NodeHealthStatus::Unreachable),
        ]);
        let c = checks(&f);
        let down = of(&c, "cluster_nodes");
        assert_eq!(down.severity, Severity::Critical);
        assert_eq!(down.objects, ["2 (n2:1369)"]);
    }
}
