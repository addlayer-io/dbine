//! `Session::monitor` for Weaviate: `GET /v1/nodes?output=verbose` (each
//! node's status, objects, shards and batch queue, and each shard's vector
//! indexing), `GET /v1/cluster/statistics` (the Raft cluster: leader, terms,
//! indexes) and, when the connection names its port, the Prometheus
//! metrics: memory, CPU, requests, query times, the indexing queue. Weaviate
//! serves those on a port of their own (2112 by default) and only with
//! `PROMETHEUS_MONITORING_ENABLED=true`; without the port the snapshot says
//! what it would add. An endpoint the key can't read leaves a note.

use crate::prom::{self, Sample};
use crate::WeaviateSession;
use dbine_driver::monitor::{Metric, MetricUnit, MonitorSnapshot, MonitorTable};
use dbine_driver::Result;
use dbine_driver_elasticsearch::json::J;
use std::time::Duration;

/// Rows a table keeps.
const MAX_ROWS: usize = 200;

/// The note of a connection without the metrics port.
pub const NO_METRICS_PORT: &str = "La memoria, la CPU, las peticiones y los tiempos de las consultas vienen de las métricas de Prometheus de Weaviate, que se sirven en otro puerto: arrancá el servidor con PROMETHEUS_MONITORING_ENABLED=true y completá «Puerto de métricas» en la conexión (2112 por omisión).";

/// The Prometheus metrics, as far as they could be read.
pub enum Metrics<'a> {
    /// The connection has no metrics port.
    NoPort,
    /// The port didn't answer: where it was asked, and why.
    Failed(&'a str, &'a str),
    Read(&'a [Sample]),
}

/// What the monitor read, each `None` when the server refused it.
pub struct Inputs<'a> {
    pub version: &'a str,
    /// `GET /v1/nodes?output=verbose`.
    pub nodes: Option<&'a J>,
    /// `GET /v1/cluster/statistics`.
    pub cluster: Option<&'a J>,
    pub metrics: Metrics<'a>,
}

fn num(v: Option<&J>) -> Option<f64> {
    match v? {
        J::Num(n) => n.as_f64(),
        J::Str(s) => s.parse().ok(),
        _ => None,
    }
}

fn total(values: impl IntoIterator<Item = Option<f64>>) -> Option<f64> {
    let v: Vec<f64> = values.into_iter().flatten().collect();
    (!v.is_empty()).then(|| v.iter().sum())
}

fn cell(v: Option<&J>) -> serde_json::Value {
    match v {
        None | Some(J::Null) => serde_json::Value::Null,
        Some(other) => other.cell(),
    }
}

/// Every node of `/v1/nodes`.
pub fn nodes(n: Option<&J>) -> &[J] {
    n.and_then(|n| n.get("nodes"))
        .and_then(J::as_arr)
        .unwrap_or_default()
}

/// Every shard of every node, with its node's name.
pub fn shards(n: Option<&J>) -> Vec<(String, &J)> {
    nodes(n)
        .iter()
        .flat_map(|node| {
            let name = node.get("name").map(J::text).unwrap_or_default();
            node.get("shards")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .map(move |s| (name.clone(), s))
        })
        .collect()
}

fn over_nodes(n: Option<&J>, path: &[&str]) -> Option<f64> {
    total(nodes(n).iter().map(|x| num(x.at(path))))
}

/// Count of shards whose `vectorIndexingStatus` is `status`.
fn shards_in(n: Option<&J>, status: &str) -> Option<f64> {
    n.map(|_| {
        shards(n)
            .iter()
            .filter(|(_, s)| s.get("vectorIndexingStatus").and_then(J::as_str) == Some(status))
            .count() as f64
    })
}

/// Sum of `<name>_sum` over sum of `<name>_count`, of the samples that
/// pass `keep`; `None` without any.
fn average(m: &[Sample], name: &str, keep: &dyn Fn(&Sample) -> bool) -> Option<f64> {
    let pick = |suffix: &str| {
        total(
            m.iter()
                .filter(|s| s.name == format!("{name}{suffix}") && keep(s) && s.value.is_finite())
                .map(|s| Some(s.value)),
        )
    };
    let (sum, count) = (pick("_sum")?, pick("_count")?);
    (count > 0.0).then(|| sum / count)
}

fn by_status(m: &[Sample], first: char) -> Option<f64> {
    prom::sum(m, "weaviate_http_request_duration_seconds_count").map(|_| {
        m.iter()
            .filter(|s| s.name == "weaviate_http_request_duration_seconds_count")
            .filter(|s| s.label("status_code").is_some_and(|c| c.starts_with(first)))
            .map(|s| s.value)
            .sum()
    })
}

fn push_prometheus(s: &mut MonitorSnapshot, m: &[Sample]) {
    let cores = prom::sum(m, "go_sched_gomaxprocs_threads").filter(|c| *c > 0.0);
    s.metrics.push(
        Metric::new(
            "cpu",
            "CPU del servidor",
            "CPU",
            MetricUnit::Percent,
            prom::sum(m, "process_cpu_seconds_total")
                .zip(cores)
                .map(|(t, c)| t * 100.0 / c),
        )
        .counter()
        .max(Some(100.0))
        .help("Parte de las CPU que Weaviate puede usar (GOMAXPROCS) que está ocupada (100 = todas). Si se mantiene alta, las búsquedas, la indexación y los lotes compiten por ellas.")
        .source("Prometheus: process_cpu_seconds_total ÷ go_sched_gomaxprocs_threads"),
    );
    // GOMEMLIMIT unset is "no limit" (the largest int64).
    let limit = prom::sum(m, "go_gc_gomemlimit_bytes").filter(|l| *l < 1e15);
    s.metrics.push(
        Metric::new(
            "mem_resident",
            "Memoria residente",
            "Memoria",
            MetricUnit::Bytes,
            prom::sum(m, "process_resident_memory_bytes"),
        )
        .max(limit)
        .help("Memoria física que ocupa el proceso: sobre todo los índices vectoriales (HNSW vive en memoria) y sus cachés. El máximo es GOMEMLIMIT cuando está fijado. Cerca del límite, comprimí los vectores (PQ, BQ, SQ, RQ) o usá un índice flat o dynamic.")
        .source("Prometheus: process_resident_memory_bytes; max: go_gc_gomemlimit_bytes"),
    );
    s.metrics.push(
        Metric::new(
            "mem_heap",
            "Memoria en uso (heap)",
            "Memoria",
            MetricUnit::Bytes,
            prom::sum(m, "go_memstats_heap_inuse_bytes"),
        )
        .help("Memoria que el proceso de Go tiene asignada a objetos vivos ahora.")
        .source("Prometheus: go_memstats_heap_inuse_bytes"),
    );
    s.metrics.push(
        Metric::new(
            "goroutines",
            "Goroutines",
            "Memoria",
            MetricUnit::Count,
            prom::sum(m, "go_goroutines"),
        )
        .help("Tareas concurrentes del proceso. Un número que solo crece suele ser peticiones que no terminan.")
        .source("Prometheus: go_goroutines"),
    );
    s.metrics.push(
        Metric::new(
            "requests",
            "Peticiones",
            "Actividad",
            MetricUnit::Count,
            total([
                prom::sum(m, "weaviate_http_request_duration_seconds_count"),
                prom::sum(m, "weaviate_grpc_server_request_duration_seconds_count"),
            ]),
        )
        .counter()
        .help("Peticiones REST, GraphQL y gRPC que atendió el servidor.")
        .source("Prometheus: weaviate_http_request_duration_seconds_count + weaviate_grpc_server_request_duration_seconds_count"),
    );
    s.metrics.push(
        Metric::new("http_4xx", "Respuestas 4xx", "Actividad", MetricUnit::Count, by_status(m, '4'))
            .counter()
            .help("Peticiones HTTP rechazadas (400 a 499): cuerpos inválidos, colecciones que no existen, claves sin permiso (401, 403). Un aumento repentino suele ser un cliente mal configurado.")
            .source("Prometheus: weaviate_http_request_duration_seconds_count{status_code=4xx}"),
    );
    s.metrics.push(
        Metric::new("http_5xx", "Respuestas 5xx", "Actividad", MetricUnit::Count, by_status(m, '5'))
            .counter()
            .help("Peticiones HTTP que fallaron en el servidor (500 a 599). Deberían ser cero; si aparecen, buscá la causa en el log de Weaviate.")
            .source("Prometheus: weaviate_http_request_duration_seconds_count{status_code=5xx}"),
    );
    s.metrics.push(
        Metric::new(
            "request_time",
            "Tiempo medio por petición HTTP",
            "Actividad",
            MetricUnit::Millis,
            average(m, "weaviate_http_request_duration_seconds", &|_| true).map(|s| s * 1000.0),
        )
        .help("Tiempo medio que tardó el servidor en cada petición HTTP desde que arrancó, sin contar la red.")
        .source("Prometheus: weaviate_http_request_duration_seconds (sum ÷ count)"),
    );
    s.metrics.push(
        Metric::new(
            "queries",
            "Consultas",
            "Búsqueda",
            MetricUnit::Count,
            prom::sum(m, "queries_durations_ms_count"),
        )
        .counter()
        .help("Búsquedas que resolvió el servidor (Get y Aggregate por GraphQL o gRPC).")
        .source("Prometheus: queries_durations_ms_count"),
    );
    s.metrics.push(
        Metric::new(
            "query_time",
            "Tiempo medio por consulta",
            "Búsqueda",
            MetricUnit::Millis,
            average(m, "queries_durations_ms", &|_| true),
        )
        .help("Tiempo medio de cada búsqueda desde que arrancó el servidor. La tabla de consultas lo da por colección y por tipo.")
        .source("Prometheus: queries_durations_ms (sum ÷ count)"),
    );
    s.metrics.push(
        Metric::new(
            "batch_objects",
            "Objetos escritos en lotes",
            "Escritura",
            MetricUnit::Count,
            prom::sum(m, "batch_objects_processed_total"),
        )
        .counter()
        .help("Objetos que entraron por /v1/batch/objects o por gRPC.")
        .source("Prometheus: batch_objects_processed_total"),
    );
    s.metrics.push(
        Metric::new(
            "index_queue",
            "Cola de indexación asíncrona",
            "Indexación",
            MetricUnit::Count,
            prom::sum(m, "queue_size"),
        )
        .help("Vectores que esperan entrar al índice (con ASYNC_INDEXING). Mientras la cola no está vacía, las búsquedas no ven esos objetos por vector.")
        .source("Prometheus: queue_size"),
    );
    s.metrics.push(
        Metric::new(
            "tombstones",
            "Borrados pendientes en los índices",
            "Indexación",
            MetricUnit::Count,
            prom::sum(m, "vector_index_tombstones"),
        )
        .help("Nodos de HNSW marcados como borrados que la limpieza todavía no sacó. Muchos hacen las búsquedas más lentas hasta que pasa la limpieza.")
        .source("Prometheus: vector_index_tombstones"),
    );
    s.metrics.push(
        Metric::new(
            "memtables",
            "Memtables del LSM",
            "Almacenamiento",
            MetricUnit::Bytes,
            prom::sum(m, "lsm_memtable_size"),
        )
        .help("Escrituras recientes en memoria que todavía no pasaron a un segmento en disco.")
        .source("Prometheus: lsm_memtable_size"),
    );
    s.metrics.push(
        Metric::new(
            "segments",
            "Segmentos del LSM",
            "Almacenamiento",
            MetricUnit::Count,
            prom::sum(m, "lsm_active_segments"),
        )
        .help("Segmentos en disco de todos los shards. Crecen con las escrituras y bajan cuando se compactan.")
        .source("Prometheus: lsm_active_segments"),
    );
    s.metrics.push(
        Metric::new(
            "open_files",
            "Archivos abiertos",
            "Almacenamiento",
            MetricUnit::Count,
            prom::sum(m, "process_open_fds"),
        )
        .max(prom::sum(m, "process_max_fds"))
        .help("Descriptores de archivo abiertos, sobre el máximo del proceso. Cada segmento del LSM abre los suyos: si se acerca al máximo, subí el límite (ulimit -n).")
        .source("Prometheus: process_open_fds; max: process_max_fds"),
    );
    for (key, label, name) in [
        (
            "net_in",
            "Red recibida",
            "process_network_receive_bytes_total",
        ),
        (
            "net_out",
            "Red enviada",
            "process_network_transmit_bytes_total",
        ),
    ] {
        s.metrics.push(
            Metric::new(key, label, "Red", MetricUnit::Bytes, prom::sum(m, name))
                .counter()
                .source(&format!("Prometheus: {name}")),
        );
    }

    // Queries by collection and type.
    let mut t = MonitorTable::new(
        "queries",
        "Consultas por colección",
        &["Colección", "Tipo", "Cantidad", "Promedio (ms)"],
    );
    let mut seen: Vec<(String, String)> = Vec::new();
    for x in m.iter().filter(|x| x.name == "queries_durations_ms_count") {
        let key = (
            x.label("class_name").unwrap_or("").to_string(),
            x.label("query_type").unwrap_or("").to_string(),
        );
        if !seen.contains(&key) {
            seen.push(key);
        }
    }
    for (class, kind) in seen.iter().take(MAX_ROWS) {
        let keep = |x: &Sample| {
            x.label("class_name") == Some(class.as_str())
                && x.label("query_type") == Some(kind.as_str())
        };
        let count: f64 = m
            .iter()
            .filter(|x| x.name == "queries_durations_ms_count" && keep(x))
            .map(|x| x.value)
            .sum();
        t.rows.push(vec![
            class.as_str().into(),
            kind.as_str().into(),
            dbine_driver::json_f64(count),
            average(m, "queries_durations_ms", &keep)
                .map_or(serde_json::Value::Null, dbine_driver::json_f64),
        ]);
    }
    if !t.rows.is_empty() {
        s.tables.push(t);
    }

    // HTTP requests by route.
    let mut t = MonitorTable::new(
        "requests",
        "Peticiones HTTP",
        &["Método", "Ruta", "Estado", "Cantidad", "Promedio (ms)"],
    );
    let mut rows: Vec<(String, String, String, f64)> = m
        .iter()
        .filter(|x| x.name == "weaviate_http_request_duration_seconds_count" && x.value > 0.0)
        .map(|x| {
            (
                x.label("method").unwrap_or("").to_string(),
                x.label("route").unwrap_or("").to_string(),
                x.label("status_code").unwrap_or("").to_string(),
                x.value,
            )
        })
        .collect();
    rows.sort_by(|a, b| b.3.total_cmp(&a.3));
    for (method, route, status, count) in rows.into_iter().take(MAX_ROWS) {
        let keep = |x: &Sample| {
            x.label("method") == Some(method.as_str())
                && x.label("route") == Some(route.as_str())
                && x.label("status_code") == Some(status.as_str())
        };
        t.rows.push(vec![
            method.as_str().into(),
            route.as_str().into(),
            status.as_str().into(),
            dbine_driver::json_f64(count),
            average(m, "weaviate_http_request_duration_seconds", &keep)
                .map_or(serde_json::Value::Null, |s| {
                    dbine_driver::json_f64(s * 1000.0)
                }),
        ]);
    }
    if !t.rows.is_empty() {
        s.tables.push(t);
    }
}

/// The snapshot from what was read.
pub fn build(i: &Inputs) -> MonitorSnapshot {
    let mut s = MonitorSnapshot::default();
    let n = i.nodes;
    s.info.push(("Versión".into(), i.version.to_string()));
    let all = nodes(n);
    if n.is_some() {
        s.info.push(("Nodos".into(), all.len().to_string()));
    }
    let stats = i
        .cluster
        .and_then(|c| c.get("statistics"))
        .and_then(J::as_arr)
        .unwrap_or_default();
    if let Some(leader) = stats
        .iter()
        .find_map(|x| x.get("leaderId").and_then(J::as_str))
    {
        s.info
            .push(("Líder del cluster".into(), leader.to_string()));
    }
    if let Some(sync) = i
        .cluster
        .and_then(|c| c.get("synchronized"))
        .and_then(J::as_bool)
    {
        s.info.push((
            "Nodos sincronizados".into(),
            if sync { "sí" } else { "no" }.into(),
        ));
    }

    // Cluster.
    let healthy = n.map(|_| {
        all.iter()
            .filter(|x| x.get("status").and_then(J::as_str) == Some("HEALTHY"))
            .count() as f64
    });
    s.metrics.push(
        Metric::new("nodes_healthy", "Nodos sanos", "Cluster", MetricUnit::Count, healthy)
            .max(n.map(|_| all.len() as f64))
            .help("Nodos cuyo estado es HEALTHY, sobre todos los del cluster. Uno UNHEALTHY o UNAVAILABLE deja sin servir sus shards si no tienen réplicas.")
            .source("GET /v1/nodes: nodes[*].status"),
    );

    // Data.
    s.metrics.push(
        Metric::new("objects", "Objetos", "Datos", MetricUnit::Count, over_nodes(n, &["stats", "objectCount"]))
            .help("Objetos de todas las colecciones y tenants cargados (Weaviate actualiza la cuenta cada pocos segundos).")
            .source("GET /v1/nodes?output=verbose: nodes[*].stats.objectCount"),
    );
    s.metrics.push(
        Metric::new(
            "shards",
            "Shards",
            "Datos",
            MetricUnit::Count,
            over_nodes(n, &["stats", "shardCount"]),
        )
        .help("Shards de todos los nodos: cada tenant de una colección con tenants es uno.")
        .source("GET /v1/nodes?output=verbose: nodes[*].stats.shardCount"),
    );

    // Writing.
    s.metrics.push(
        Metric::new(
            "batch_queue",
            "Cola de lotes",
            "Escritura",
            MetricUnit::Count,
            over_nodes(n, &["batchStats", "queueLength"]),
        )
        .help("Lotes que esperan que el servidor los procese. Una cola que crece dice que los clientes escriben más rápido de lo que Weaviate indexa.")
        .source("GET /v1/nodes: nodes[*].batchStats.queueLength"),
    );
    s.metrics.push(
        Metric::new(
            "batch_rate",
            "Objetos por segundo en lotes",
            "Escritura",
            MetricUnit::Count,
            over_nodes(n, &["batchStats", "ratePerSecond"]),
        )
        .help("Objetos por segundo que procesan los lotes ahora, según el servidor.")
        .source("GET /v1/nodes: nodes[*].batchStats.ratePerSecond"),
    );

    // Indexing.
    s.metrics.push(
        Metric::new(
            "vector_queue",
            "Vectores por indexar",
            "Indexación",
            MetricUnit::Count,
            n.map(|_| {
                shards(n)
                    .iter()
                    .filter_map(|(_, x)| num(x.get("vectorQueueLength")))
                    .sum()
            }),
        )
        .help("Vectores que esperan entrar al índice de su shard. Mientras no llegan, las búsquedas por vector no los encuentran.")
        .source("GET /v1/nodes?output=verbose: shards[*].vectorQueueLength"),
    );
    s.metrics.push(
        Metric::new(
            "shards_indexing",
            "Shards indexando",
            "Indexación",
            MetricUnit::Count,
            shards_in(n, "INDEXING"),
        )
        .help("Shards que están armando su índice vectorial.")
        .source("GET /v1/nodes?output=verbose: shards[*].vectorIndexingStatus = INDEXING"),
    );
    s.metrics.push(
        Metric::new(
            "shards_readonly",
            "Shards de solo lectura",
            "Indexación",
            MetricUnit::Count,
            shards_in(n, "READONLY"),
        )
        .help("Shards que no aceptan escrituras: Weaviate los pone así cuando el disco se llena o tras un error. El chequeo de salud ofrece volverlos a READY.")
        .source("GET /v1/nodes?output=verbose: shards[*].vectorIndexingStatus = READONLY"),
    );

    match i.metrics {
        Metrics::Read(m) => push_prometheus(&mut s, m),
        Metrics::NoPort => s.notes.push(NO_METRICS_PORT.into()),
        Metrics::Failed(url, e) => s.notes.push(format!(
            "No se pudieron leer las métricas de Prometheus en {url}: {e}. Revisá que el servidor tenga PROMETHEUS_MONITORING_ENABLED=true y que el puerto de métricas de la conexión sea el suyo."
        )),
    }

    // Tables.
    if n.is_some() {
        let mut t = MonitorTable::new(
            "nodes",
            "Nodos",
            &[
                "Nodo",
                "Estado",
                "Versión",
                "Modo",
                "Objetos",
                "Shards",
                "Cola de lotes",
                "Objetos por segundo",
            ],
        );
        for x in all.iter().take(MAX_ROWS) {
            t.rows.push(vec![
                cell(x.get("name")),
                cell(x.get("status")),
                cell(x.get("version")),
                cell(x.get("operationalMode")),
                cell(x.at(&["stats", "objectCount"])),
                cell(x.at(&["stats", "shardCount"])),
                cell(x.at(&["batchStats", "queueLength"])),
                cell(x.at(&["batchStats", "ratePerSecond"])),
            ]);
        }
        s.tables.push(t);
        let mut t = MonitorTable::new(
            "shards",
            "Shards",
            &[
                "Nodo",
                "Colección",
                "Shard",
                "Objetos",
                "Índice vectorial",
                "Vectores por indexar",
                "Comprimido",
                "Cargado",
                "Réplicas",
            ],
        );
        for (node, x) in shards(n).into_iter().take(MAX_ROWS) {
            t.rows.push(vec![
                node.into(),
                cell(x.get("class")),
                cell(x.get("name")),
                cell(x.get("objectCount")),
                cell(x.get("vectorIndexingStatus")),
                cell(x.get("vectorQueueLength")),
                cell(x.get("compressed")),
                cell(x.get("loaded")),
                cell(x.get("numberOfReplicas")),
            ]);
        }
        s.tables.push(t);
    } else {
        s.notes.push("La clave de la conexión no puede leer los nodos (GET /v1/nodes, permiso read_nodes): faltan sus objetos, shards y colas.".into());
    }
    if i.cluster.is_some() {
        let mut t = MonitorTable::new(
            "raft",
            "Cluster (Raft)",
            &[
                "Nodo",
                "Estado",
                "Rol",
                "Líder",
                "Término",
                "Índice aplicado",
                "Índice confirmado",
                "Votante",
                "Listo",
            ],
        );
        for x in stats.iter().take(MAX_ROWS) {
            t.rows.push(vec![
                cell(x.get("name")),
                cell(x.get("status")),
                cell(x.at(&["raft", "state"])),
                cell(x.get("leaderId")),
                cell(x.at(&["raft", "term"])),
                cell(x.at(&["raft", "appliedIndex"])),
                cell(x.at(&["raft", "commitIndex"])),
                cell(x.get("isVoter")),
                cell(x.get("ready")),
            ]);
        }
        s.tables.push(t);
    } else {
        s.notes.push("La clave de la conexión no puede leer el estado del cluster (GET /v1/cluster/statistics, permiso read_cluster).".into());
    }
    s
}

/// `http://<host of base>:<port>/metrics`: Weaviate serves its metrics in
/// plain HTTP, on their own port, without the API key.
pub fn metrics_url(base: &str, port: u16) -> Option<String> {
    let mut u = reqwest::Url::parse(base).ok()?;
    u.set_scheme("http").ok()?;
    u.set_port(Some(port)).ok()?;
    u.set_path("/metrics");
    u.set_query(None);
    Some(u.to_string())
}

impl WeaviateSession {
    /// The Prometheus metrics: `Ok(None)` without a metrics port.
    async fn prometheus(&self) -> std::result::Result<Option<Vec<Sample>>, (String, String)> {
        let Some(url) = &self.metrics_url else {
            return Ok(None);
        };
        let fail = |e: String| (url.clone(), e);
        // Without the connection's API key: the metrics port asks for none.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| fail(e.to_string()))?;
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| fail(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| fail(e.to_string()))?;
        if status >= 400 {
            return Err(fail(format!("HTTP {status}")));
        }
        Ok(Some(prom::parse(&text)))
    }

    pub(crate) async fn monitor_snapshot(&self) -> Result<MonitorSnapshot> {
        let nodes = self.get("/v1/nodes?output=verbose").await.ok();
        let cluster = self.get("/v1/cluster/statistics").await.ok();
        let prometheus = self.prometheus().await;
        let metrics = match &prometheus {
            Ok(None) => Metrics::NoPort,
            Ok(Some(m)) => Metrics::Read(m),
            Err((url, e)) => Metrics::Failed(url, e),
        };
        Ok(build(&Inputs {
            version: &self.version,
            nodes: nodes.as_ref(),
            cluster: cluster.as_ref(),
            metrics,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODES: &str = r#"{"nodes":[
      {"batchStats":{"queueLength":2,"ratePerSecond":27},"gitHash":"4026ba9","name":"node1","operationalMode":"ReadWrite",
       "shards":[{"class":"Article","compressed":false,"loaded":true,"name":"s1","numberOfReplicas":1,"objectCount":10,"vectorIndexingStatus":"READY","vectorQueueLength":3},
                 {"class":"Article","compressed":true,"loaded":true,"name":"s2","numberOfReplicas":1,"objectCount":5,"vectorIndexingStatus":"READONLY","vectorQueueLength":0}],
       "stats":{"objectCount":15,"shardCount":2},"status":"HEALTHY","version":"1.41.0"},
      {"batchStats":{"queueLength":0,"ratePerSecond":0},"name":"node2","shards":null,"stats":{"objectCount":0,"shardCount":0},"status":"UNHEALTHY","version":"1.41.0"}]}"#;

    const CLUSTER: &str = r#"{"statistics":[{"bootstrapped":true,"isVoter":true,"leaderId":"node1","name":"node1","raft":{"appliedIndex":"248","commitIndex":"248","state":"Leader","term":"2"},"ready":true,"status":"HEALTHY"}],"synchronized":true}"#;

    const METRICS: &str = r#"# HELP process_cpu_seconds_total x
process_cpu_seconds_total 12
go_sched_gomaxprocs_threads 4
go_gc_gomemlimit_bytes 9.223372036854776e+18
process_resident_memory_bytes 2.5e8
go_memstats_heap_inuse_bytes 1e8
go_goroutines 300
weaviate_http_request_duration_seconds_count{method="POST",route="/v1/graphql",status_code="200"} 8
weaviate_http_request_duration_seconds_sum{method="POST",route="/v1/graphql",status_code="200"} 0.4
weaviate_http_request_duration_seconds_count{method="GET",route="/v1/schema/{className}",status_code="404"} 2
weaviate_http_request_duration_seconds_sum{method="GET",route="/v1/schema/{className}",status_code="404"} 0.1
weaviate_http_request_duration_seconds_count{method="GET",route="/v1/meta",status_code="500"} 0
weaviate_grpc_server_request_duration_seconds_count{method="/weaviate.v1.Weaviate/Search"} 5
queries_durations_ms_count{class_name="Article",query_type="get_graphql"} 4
queries_durations_ms_sum{class_name="Article",query_type="get_graphql"} 20
queries_durations_ms_count{class_name="Book",query_type="aggregate"} 1
queries_durations_ms_sum{class_name="Book",query_type="aggregate"} 2
batch_objects_processed_total{class_name="Article"} 15
queue_size{class_name="Article",shard_name="s1"} 3
vector_index_tombstones{class_name="Article",shard_name="s1"} 1
lsm_memtable_size{class_name="Article",path="a"} 1024
lsm_active_segments{class_name="Article",path="a"} 3
process_open_fds 40
process_max_fds 1024
process_network_receive_bytes_total 5000
process_network_transmit_bytes_total 7000
"#;

    fn metric<'a>(s: &'a MonitorSnapshot, key: &str) -> &'a Metric {
        s.metrics
            .iter()
            .find(|m| m.key == key)
            .unwrap_or_else(|| panic!("no {key}"))
    }

    fn table<'a>(s: &'a MonitorSnapshot, key: &str) -> &'a MonitorTable {
        s.tables
            .iter()
            .find(|t| t.key == key)
            .unwrap_or_else(|| panic!("no {key}"))
    }

    #[test]
    fn the_nodes_and_the_cluster_without_metrics() {
        let nodes = J::parse(NODES).unwrap();
        let cluster = J::parse(CLUSTER).unwrap();
        let s = build(&Inputs {
            version: "Weaviate 1.41.0",
            nodes: Some(&nodes),
            cluster: Some(&cluster),
            metrics: Metrics::NoPort,
        });
        assert_eq!(s.info[0], ("Versión".into(), "Weaviate 1.41.0".into()));
        assert!(s.info.contains(&("Nodos".into(), "2".into())));
        assert!(s
            .info
            .contains(&("Líder del cluster".into(), "node1".into())));
        assert!(s
            .info
            .contains(&("Nodos sincronizados".into(), "sí".into())));
        let healthy = metric(&s, "nodes_healthy");
        assert_eq!((healthy.value, healthy.max), (Some(1.0), Some(2.0)));
        assert_eq!(metric(&s, "objects").value, Some(15.0));
        assert_eq!(metric(&s, "shards").value, Some(2.0));
        assert_eq!(metric(&s, "batch_queue").value, Some(2.0));
        assert_eq!(metric(&s, "batch_rate").value, Some(27.0));
        assert_eq!(metric(&s, "vector_queue").value, Some(3.0));
        assert_eq!(metric(&s, "shards_readonly").value, Some(1.0));
        assert_eq!(metric(&s, "shards_indexing").value, Some(0.0));
        assert_eq!(table(&s, "nodes").rows.len(), 2);
        let shards = table(&s, "shards");
        assert_eq!(shards.rows.len(), 2);
        assert_eq!(shards.rows[1][4], serde_json::json!("READONLY"));
        assert_eq!(table(&s, "raft").rows[0][2], serde_json::json!("Leader"));
        // Without the port: what it would add, and how.
        assert_eq!(s.notes, [NO_METRICS_PORT]);
        assert!(s.metrics.iter().all(|m| m.key != "cpu"));
    }

    #[test]
    fn the_prometheus_metrics_when_the_port_answers() {
        let nodes = J::parse(NODES).unwrap();
        let m = prom::parse(METRICS);
        let s = build(&Inputs {
            version: "Weaviate 1.41.0",
            nodes: Some(&nodes),
            cluster: None,
            metrics: Metrics::Read(&m),
        });
        let cpu = metric(&s, "cpu");
        assert!(cpu.counter && cpu.max == Some(100.0));
        assert_eq!(cpu.value, Some(300.0));
        let mem = metric(&s, "mem_resident");
        // An unset GOMEMLIMIT is no maximum.
        assert_eq!((mem.value, mem.max), (Some(2.5e8), None));
        assert_eq!(metric(&s, "requests").value, Some(15.0));
        assert_eq!(metric(&s, "http_4xx").value, Some(2.0));
        assert_eq!(metric(&s, "http_5xx").value, Some(0.0));
        let avg = metric(&s, "request_time").value.unwrap();
        assert!((avg - 50.0).abs() < 1e-9, "{avg}");
        assert_eq!(metric(&s, "queries").value, Some(5.0));
        assert_eq!(metric(&s, "query_time").value, Some(22.0 / 5.0));
        assert_eq!(metric(&s, "index_queue").value, Some(3.0));
        assert_eq!(metric(&s, "tombstones").value, Some(1.0));
        let fds = metric(&s, "open_files");
        assert_eq!((fds.value, fds.max), (Some(40.0), Some(1024.0)));
        assert!(metric(&s, "net_in").counter);
        let q = table(&s, "queries");
        assert_eq!(q.rows[0][0], serde_json::json!("Article"));
        assert_eq!(q.rows[0][3], serde_json::json!(5.0));
        let r = table(&s, "requests");
        // Busiest first, routes that served nothing left out.
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0][1], serde_json::json!("/v1/graphql"));
        // The cluster wasn't readable: a note, no table.
        assert!(s.tables.iter().all(|t| t.key != "raft"));
        assert!(
            s.notes.iter().any(|n| n.contains("read_cluster")),
            "{:?}",
            s.notes
        );
    }

    #[test]
    fn a_metrics_port_that_doesnt_answer_says_so() {
        let s = build(&Inputs {
            version: "Weaviate 1.41.0",
            nodes: None,
            cluster: None,
            metrics: Metrics::Failed("http://h:2112/metrics", "connection refused"),
        });
        assert!(
            s.notes[0].contains("http://h:2112/metrics")
                && s.notes[0].contains("connection refused")
        );
        assert!(s.notes.iter().any(|n| n.contains("read_nodes")));
        assert_eq!(metric(&s, "objects").value, None);
        assert_eq!(metric(&s, "nodes_healthy").value, None);
    }

    #[test]
    fn the_metrics_url_is_the_servers_host_on_its_own_port() {
        assert_eq!(
            metrics_url("https://w.example.com:8443", 2112).as_deref(),
            Some("http://w.example.com:2112/metrics")
        );
        assert_eq!(
            metrics_url("http://127.0.0.1:25067", 25075).as_deref(),
            Some("http://127.0.0.1:25075/metrics")
        );
        assert_eq!(metrics_url("not a url", 2112), None);
    }
}
