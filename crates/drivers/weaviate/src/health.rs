//! "Chequeo de salud" findings of a Weaviate server
//! ([`dbine_driver::Session::health_checks`]), each with the console
//! requests that fix it where there's a fix:
//!
//! - liveness and readiness (`/v1/.well-known/live` and `ready`);
//! - each node's status and operational mode, and whether the Raft cluster
//!   is synchronized;
//! - shards in read-only (`READONLY`, which Weaviate sets when the disk fills
//!   up or after an error): `PUT /v1/schema/<C>/shards/<shard>` with
//!   `{"status": "READY"}` puts each back;
//! - the indexing queue (vectors waiting for their index, shards indexing)
//!   and the batch queue;
//! - shards with fewer replicas than their collection asks for, and, in a
//!   cluster, collections kept on one node only;
//! - a connection without a key (the server allows anonymous access), or
//!   whose key travels over plain HTTP.

use crate::monitor::{nodes, shards};
use dbine_driver::health::{HealthCheck, Severity};
use dbine_driver_elasticsearch::json::J;

const AVAILABILITY: &str = "Disponibilidad";
const INDEXING: &str = "Indexación";
const REPLICATION: &str = "Replicación";
const SECURITY: &str = "Seguridad";

/// What the checks look at.
pub struct Facts<'a> {
    /// The status of `GET /v1/.well-known/live` and `ready`; `None` when
    /// the request failed.
    pub live: Option<u16>,
    pub ready: Option<u16>,
    /// `GET /v1/nodes?output=verbose`; `None` when the key can't read it.
    pub nodes: Option<&'a J>,
    /// `GET /v1/cluster/statistics`.
    pub cluster: Option<&'a J>,
    /// The connection sends an API key or a token.
    pub has_key: bool,
    pub https: bool,
}

fn text(v: Option<&J>) -> String {
    v.map(J::text).unwrap_or_default()
}

/// The request that puts a shard back to `READY`.
pub fn ready_fix(class: &str, shard: &str) -> String {
    format!("PUT /v1/schema/{class}/shards/{shard}\n{{\"status\": \"READY\"}}")
}

pub fn checks(f: &Facts) -> Vec<HealthCheck> {
    let mut out = Vec::new();

    // Liveness and readiness.
    let ok = |s: Option<u16>| s.is_some_and(|s| (200..300).contains(&s));
    out.push(if !ok(f.live) {
        HealthCheck::new("live", AVAILABILITY, "Weaviate no responde que está vivo", Severity::Critical)
            .detail(match f.live {
                Some(s) => format!("GET /v1/.well-known/live: HTTP {s}. El proceso no atiende bien: revisá su log y reinicialo si no vuelve."),
                None => "GET /v1/.well-known/live no respondió. El proceso no atiende bien: revisá su log y reinicialo si no vuelve.".to_string(),
            })
    } else if !ok(f.ready) {
        HealthCheck::new("ready", AVAILABILITY, "Weaviate no está listo para atender", Severity::Critical)
            .detail(match f.ready {
                Some(s) => format!("GET /v1/.well-known/ready: HTTP {s}. Está vivo pero todavía no atiende: carga sus shards al arrancar o no encuentra al resto del cluster (el quórum de Raft)."),
                None => "GET /v1/.well-known/ready no respondió. Está vivo pero todavía no atiende: carga sus shards al arrancar o no encuentra al resto del cluster (el quórum de Raft).".to_string(),
            })
    } else {
        HealthCheck::new("ready", AVAILABILITY, "Weaviate está vivo y listo", Severity::Ok)
            .detail("GET /v1/.well-known/live y ready responden 200.")
    });

    // Nodes.
    match f.nodes {
        None => out.push(
            HealthCheck::new("nodes", AVAILABILITY, "No se pudieron leer los nodos", Severity::Info)
                .detail("La clave de la conexión no puede leer GET /v1/nodes (permiso read_nodes): los chequeos de nodos, shards, colas y réplicas quedan sin hacer."),
        ),
        Some(_) => {
            let all = nodes(f.nodes);
            let bad: Vec<String> = all
                .iter()
                .filter(|n| n.get("status").and_then(J::as_str) != Some("HEALTHY"))
                .map(|n| format!("{} ({})", text(n.get("name")), text(n.get("status"))))
                .collect();
            out.push(if bad.is_empty() {
                HealthCheck::new("nodes", AVAILABILITY, format!("Los {} nodos están sanos", all.len()), Severity::Ok)
                    .detail("Todos los nodos de GET /v1/nodes están en HEALTHY.")
            } else {
                HealthCheck::new("nodes", AVAILABILITY, format!("{} nodos no están sanos", bad.len()), Severity::Critical)
                    .detail("Un nodo UNHEALTHY, UNAVAILABLE o TIMEOUT no sirve sus shards: lo que no tiene réplicas en otro nodo no se puede leer ni escribir. Revisá el log del nodo y su conexión con el resto del cluster.")
                    .objects(bad)
            });
            let modes: Vec<String> = all
                .iter()
                .filter_map(|n| {
                    let m = n.get("operationalMode").and_then(J::as_str)?;
                    (m != "ReadWrite").then(|| format!("{} ({m})", text(n.get("name"))))
                })
                .collect();
            if !modes.is_empty() {
                out.push(
                    HealthCheck::new("operational_mode", AVAILABILITY, "Hay nodos que no aceptan lecturas y escrituras", Severity::Warning)
                        .detail("El modo de operación del nodo (OPERATIONAL_MODE) no es ReadWrite: ReadOnly rechaza las escrituras, WriteOnly las lecturas y ScaleOut se usa para mover datos. Se cambia en la configuración del nodo y al reiniciarlo.")
                        .objects(modes),
                );
            }
        }
    }
    if let Some(c) = f.cluster {
        if c.get("synchronized").and_then(J::as_bool) == Some(false) {
            out.push(
                HealthCheck::new("raft", AVAILABILITY, "El cluster no está sincronizado", Severity::Warning)
                    .detail("GET /v1/cluster/statistics: synchronized es false. Algún nodo no aplicó todavía los últimos cambios del esquema; si dura, revisá la red entre los nodos y su log de Raft."),
            );
        }
    }

    let all_shards = shards(f.nodes);
    if f.nodes.is_some() {
        // Read-only shards.
        let mut readonly: Vec<(String, String)> = Vec::new();
        for (_, s) in &all_shards {
            if s.get("vectorIndexingStatus").and_then(J::as_str) == Some("READONLY") {
                let key = (text(s.get("class")), text(s.get("name")));
                if !readonly.contains(&key) {
                    readonly.push(key);
                }
            }
        }
        out.push(if readonly.is_empty() {
            HealthCheck::new("readonly_shards", AVAILABILITY, "Ningún shard está en solo lectura", Severity::Ok)
        } else {
            let fix = readonly
                .iter()
                .map(|(c, s)| ready_fix(c, s))
                .collect::<Vec<_>>()
                .join("\n\n");
            HealthCheck::new(
                "readonly_shards",
                AVAILABILITY,
                format!("{} shards están en solo lectura", readonly.len()),
                Severity::Critical,
            )
            .detail("Un shard en READONLY rechaza las escrituras. Weaviate lo pone así cuando el disco pasa DISK_USE_READONLY_PERCENTAGE (90 % por omisión) o después de un error al escribir: liberá espacio o resolvé el error antes de volverlo a READY, o vuelve a pasar.")
            .objects(readonly.iter().map(|(c, s)| format!("{c}/{s}")).collect())
            .fix(fix)
        });

        // The indexing queue.
        let waiting: Vec<(String, u64)> = all_shards
            .iter()
            .filter_map(|(_, s)| {
                let q = s.get("vectorQueueLength").and_then(J::as_u64).unwrap_or(0);
                let indexing =
                    s.get("vectorIndexingStatus").and_then(J::as_str) == Some("INDEXING");
                (q > 0 || indexing).then(|| {
                    (
                        format!("{}/{}", text(s.get("class")), text(s.get("name"))),
                        q,
                    )
                })
            })
            .collect();
        out.push(if waiting.is_empty() {
            HealthCheck::new("indexing", INDEXING, "No hay vectores esperando su índice", Severity::Ok)
        } else {
            let total: u64 = waiting.iter().map(|(_, q)| q).sum();
            HealthCheck::new(
                "indexing",
                INDEXING,
                format!("{total} vectores esperan su índice en {} shards", waiting.len()),
                Severity::Info,
            )
            .detail("Con la indexación asíncrona (ASYNC_INDEXING), los vectores escritos entran al índice de a poco: hasta entonces, las búsquedas por vector no los encuentran. Una cola que no baja dice que el servidor no da abasto con las escrituras.")
            .objects(waiting.into_iter().map(|(s, _)| s).collect())
        });
        let batch: u64 = nodes(f.nodes)
            .iter()
            .filter_map(|n| n.at(&["batchStats", "queueLength"]).and_then(J::as_u64))
            .sum();
        if batch > 0 {
            out.push(
                HealthCheck::new("batch_queue", INDEXING, format!("{batch} lotes esperan su turno"), Severity::Info)
                    .detail("Los lotes de objetos se encolan cuando llegan más rápido de lo que el servidor los procesa. Si la cola crece, bajá la concurrencia o el tamaño de los lotes de los clientes."),
            );
        }

        // Replicas.
        let mut short: Vec<String> = Vec::new();
        for item in all_shards.iter().filter_map(|(_, s)| {
            let have = s.get("numberOfReplicas").and_then(J::as_u64)?;
            let want = s.get("replicationFactor").and_then(J::as_u64)?;
            (have < want).then(|| {
                format!(
                    "{}/{} ({have} de {want})",
                    text(s.get("class")),
                    text(s.get("name"))
                )
            })
        }) {
            if !short.contains(&item) {
                short.push(item);
            }
        }
        out.push(if short.is_empty() {
            HealthCheck::new("replicas", REPLICATION, "Cada shard tiene las réplicas que pide su colección", Severity::Ok)
        } else {
            HealthCheck::new("replicas", REPLICATION, format!("{} shards tienen menos réplicas de las pedidas", short.len()), Severity::Warning)
                .detail("Una réplica falta cuando su nodo está caído o no terminó de copiarla. Mientras falte, el shard tolera menos fallas y las lecturas con consistencia QUORUM o ALL pueden fallar.")
                .objects(short)
        });
        if nodes(f.nodes).len() > 1 {
            let mut single: Vec<String> = all_shards
                .iter()
                .filter(|(_, s)| s.get("replicationFactor").and_then(J::as_u64) == Some(1))
                .map(|(_, s)| text(s.get("class")))
                .collect();
            single.sort();
            single.dedup();
            if !single.is_empty() {
                out.push(
                    HealthCheck::new("single_replica", REPLICATION, format!("{} colecciones viven en un solo nodo", single.len()), Severity::Info)
                        .detail("Su replicationConfig.factor es 1: si cae el nodo de un shard, esos objetos no se pueden leer hasta que vuelva. En un cluster, un factor de 3 tolera un nodo caído.")
                        .objects(single),
                );
            }
        }
    }

    // Security.
    if !f.has_key {
        out.push(
            HealthCheck::new("anonymous", SECURITY, "El servidor acepta conexiones sin clave", Severity::Warning)
                .detail("Esta conexión entró sin clave de API: el servidor tiene AUTHENTICATION_ANONYMOUS_ACCESS_ENABLED=true y cualquiera que llegue a su puerto lee y escribe todo. Activá las claves de API (AUTHENTICATION_APIKEY_ENABLED) u OIDC, y RBAC para dar a cada uno lo suyo."),
        );
    } else if !f.https {
        out.push(
            HealthCheck::new("plain_http", SECURITY, "La clave de API viaja sin cifrar", Severity::Warning)
                .detail("La conexión usa HTTP sin TLS: la clave va en cada petición y cualquiera en la red puede leerla. Poné Weaviate detrás de TLS y activá «https» en la conexión."),
        );
    } else {
        out.push(HealthCheck::new(
            "auth",
            SECURITY,
            "La conexión usa una clave sobre TLS",
            Severity::Ok,
        ));
    }
    out
}

impl crate::WeaviateSession {
    /// The status of a `GET` whose body doesn't matter; `None` when it
    /// failed.
    async fn status_of(&self, path: &str) -> Option<u16> {
        self.client
            .get(format!("{}{path}", self.base))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .ok()
            .map(|r| r.status().as_u16())
    }

    pub(crate) async fn health(&self) -> dbine_driver::Result<Vec<HealthCheck>> {
        let live = self.status_of("/v1/.well-known/live").await;
        let ready = self.status_of("/v1/.well-known/ready").await;
        let nodes = self.get("/v1/nodes?output=verbose").await.ok();
        let cluster = self.get("/v1/cluster/statistics").await.ok();
        Ok(checks(&Facts {
            live,
            ready,
            nodes: nodes.as_ref(),
            cluster: cluster.as_ref(),
            has_key: self.has_key,
            https: self.base.starts_with("https://"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts<'a>(nodes: Option<&'a J>, cluster: Option<&'a J>) -> Facts<'a> {
        Facts {
            live: Some(200),
            ready: Some(200),
            nodes,
            cluster,
            has_key: true,
            https: true,
        }
    }

    fn find<'a>(c: &'a [HealthCheck], id: &str) -> &'a HealthCheck {
        c.iter()
            .find(|x| x.id == id)
            .unwrap_or_else(|| panic!("no {id}: {c:?}"))
    }

    const SICK: &str = r#"{"nodes":[
      {"batchStats":{"queueLength":3},"name":"n1","operationalMode":"ReadOnly","status":"HEALTHY","shards":[
        {"class":"Article","name":"s1","vectorIndexingStatus":"READONLY","vectorQueueLength":0,"numberOfReplicas":1,"replicationFactor":2},
        {"class":"Article","name":"s2","vectorIndexingStatus":"INDEXING","vectorQueueLength":40,"numberOfReplicas":2,"replicationFactor":2},
        {"class":"Book","name":"acme","vectorIndexingStatus":"READONLY","vectorQueueLength":2,"numberOfReplicas":1,"replicationFactor":1}]},
      {"batchStats":{"queueLength":0},"name":"n2","operationalMode":"ReadWrite","status":"UNAVAILABLE","shards":[
        {"class":"Article","name":"s1","vectorIndexingStatus":"READONLY","numberOfReplicas":1,"replicationFactor":2}]}]}"#;

    #[test]
    fn a_healthy_server() {
        let nodes = J::parse(r#"{"nodes":[{"batchStats":{"queueLength":0},"name":"n1","operationalMode":"ReadWrite","status":"HEALTHY","shards":[{"class":"A","name":"s","vectorIndexingStatus":"READY","vectorQueueLength":0,"numberOfReplicas":1,"replicationFactor":1}]}]}"#).unwrap();
        let cluster = J::parse(r#"{"statistics":[],"synchronized":true}"#).unwrap();
        let c = checks(&facts(Some(&nodes), Some(&cluster)));
        assert!(c.iter().all(|x| x.severity == Severity::Ok), "{c:?}");
        for id in [
            "ready",
            "nodes",
            "readonly_shards",
            "indexing",
            "replicas",
            "auth",
        ] {
            find(&c, id);
        }
        // One node: no warning about single replicas.
        assert!(c.iter().all(|x| x.id != "single_replica"));
    }

    #[test]
    fn read_only_shards_come_with_their_fix() {
        let nodes = J::parse(SICK).unwrap();
        let cluster = J::parse(r#"{"synchronized":false}"#).unwrap();
        let c = checks(&facts(Some(&nodes), Some(&cluster)));
        let ro = find(&c, "readonly_shards");
        assert_eq!(ro.severity, Severity::Critical);
        // Each shard once, though two nodes hold Article/s1.
        assert_eq!(ro.objects, ["Article/s1", "Book/acme"]);
        assert_eq!(
            ro.fix.as_deref(),
            Some("PUT /v1/schema/Article/shards/s1\n{\"status\": \"READY\"}\n\nPUT /v1/schema/Book/shards/acme\n{\"status\": \"READY\"}")
        );
        let nodes_check = find(&c, "nodes");
        assert_eq!(nodes_check.severity, Severity::Critical);
        assert_eq!(nodes_check.objects, ["n2 (UNAVAILABLE)"]);
        assert_eq!(find(&c, "operational_mode").objects, ["n1 (ReadOnly)"]);
        assert_eq!(find(&c, "raft").severity, Severity::Warning);
        let ix = find(&c, "indexing");
        assert_eq!(ix.severity, Severity::Info);
        assert!(ix.title.starts_with("42 vectores"), "{}", ix.title);
        assert_eq!(ix.objects, ["Article/s2", "Book/acme"]);
        assert!(find(&c, "batch_queue").title.starts_with('3'));
        let r = find(&c, "replicas");
        assert_eq!(r.severity, Severity::Warning);
        assert_eq!(r.objects, ["Article/s1 (1 de 2)"]);
        assert_eq!(find(&c, "single_replica").objects, ["Book"]);
    }

    #[test]
    fn not_ready_not_alive_and_the_key() {
        let mut f = facts(None, None);
        f.ready = Some(503);
        let c = checks(&f);
        let r = find(&c, "ready");
        assert_eq!(r.severity, Severity::Critical);
        assert!(r.detail.contains("HTTP 503"));
        assert_eq!(find(&c, "nodes").severity, Severity::Info);
        f.live = None;
        assert_eq!(find(&checks(&f), "live").severity, Severity::Critical);
        let mut f = facts(None, None);
        f.has_key = false;
        assert_eq!(find(&checks(&f), "anonymous").severity, Severity::Warning);
        let mut f = facts(None, None);
        f.https = false;
        assert_eq!(find(&checks(&f), "plain_http").severity, Severity::Warning);
    }
}
