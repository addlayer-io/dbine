//! `Session::monitor` for Qdrant: `GET /telemetry?details_level=3` (the
//! process, its memory, every collection's shards and the requests it
//! served), `GET /metrics` (threads, files, memory maps, page faults,
//! running optimizations and snapshots), `GET /quotas` (disk use) and, for
//! the collections that are optimizing now, `GET /collections/<c>/optimizations`.
//! An endpoint the key can't read (a key scoped to some collections sees
//! neither telemetry nor metrics) leaves a note.

use crate::prom::{self, Sample};
use crate::QdrantSession;
use dbine_driver::monitor::{Metric, MetricUnit, MonitorSnapshot, MonitorTable};
use dbine_driver::Result;
use dbine_driver_elasticsearch::json::J;

/// Rows a table keeps.
const MAX_ROWS: usize = 200;
/// Collections whose running optimizations are read, at most.
pub(crate) const MAX_OPTIMIZING: usize = 20;

/// What the monitor read, each `None` when the server refused it.
#[derive(Default)]
pub struct Inputs<'a> {
    /// The `result` of `GET /telemetry?details_level=3`.
    pub telemetry: Option<&'a J>,
    pub metrics: Option<&'a [Sample]>,
    /// The `result` of `GET /quotas`.
    pub quotas: Option<&'a J>,
    /// `(collection, result of GET /collections/<c>/optimizations)`.
    pub optimizations: &'a [(String, J)],
    /// Now, Unix milliseconds.
    pub now_ms: i64,
}

/// A number of `v`.
pub(crate) fn num(v: Option<&J>) -> Option<f64> {
    match v? {
        J::Num(n) => n.as_f64(),
        _ => None,
    }
}

fn total(values: impl IntoIterator<Item = Option<f64>>) -> Option<f64> {
    let v: Vec<f64> = values.into_iter().flatten().collect();
    (!v.is_empty()).then(|| v.iter().sum())
}

/// A cell: numbers and text as they are, the rest as compact JSON.
pub(crate) fn cell(v: Option<&J>) -> serde_json::Value {
    match v {
        None | Some(J::Null) => serde_json::Value::Null,
        Some(other) => other.cell(),
    }
}

/// RFC 3339 → Unix milliseconds.
pub(crate) fn millis(v: Option<&J>) -> Option<i64> {
    let t = v?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(t)
        .ok()
        .map(|d| d.timestamp_millis())
}

/// Bytes in GiB or MiB, for the facts.
fn size_text(bytes: f64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes / GIB)
    } else {
        format!("{:.0} MiB", bytes / (1024.0 * 1024.0))
    }
}

/// Every collection of the telemetry.
fn collections(t: Option<&J>) -> &[J] {
    t.and_then(|t| t.at(&["collections", "collections"]))
        .and_then(J::as_arr)
        .unwrap_or_default()
}

/// The local shards of a telemetry collection.
fn local_shards(c: &J) -> Vec<&J> {
    c.get("shards")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.get("local"))
        .collect()
}

/// Sum of a number at `path` over every local shard of every collection.
fn over_shards(t: Option<&J>, path: &[&str]) -> Option<f64> {
    total(
        collections(t)
            .iter()
            .flat_map(local_shards)
            .map(|s| num(s.at(path))),
    )
}

/// The worst status of the shards: red, then yellow, then grey, else green.
fn worst_status(shards: &[&J]) -> Option<String> {
    let statuses: Vec<String> = shards
        .iter()
        .filter_map(|s| s.get("status").and_then(J::as_str))
        .map(str::to_string)
        .collect();
    ["red", "yellow", "grey", "green"]
        .iter()
        .find(|w| statuses.iter().any(|s| s == *w))
        .map(|s| s.to_string())
        .or_else(|| statuses.into_iter().next())
}

/// `(request, status, count, avg µs, max µs, total µs)` of REST and gRPC.
type RequestRow = (String, String, f64, Option<f64>, Option<f64>, Option<f64>);

fn request_rows(t: Option<&J>) -> Vec<RequestRow> {
    let mut out = Vec::new();
    for (api, prefix) in [("rest", ""), ("grpc", "gRPC ")] {
        let Some(J::Obj(endpoints)) = t.and_then(|t| t.at(&["requests", api, "responses"])) else {
            continue;
        };
        for (endpoint, by_status) in endpoints {
            let Some(J::Obj(by_status)) = Some(by_status) else {
                continue;
            };
            for (status, s) in by_status {
                let Some(count) = num(s.get("count")) else {
                    continue;
                };
                let avg = num(s.get("avg_duration_micros"));
                let total = num(s.get("total_duration_micros")).or(avg.map(|a| a * count));
                out.push((
                    format!("{prefix}{endpoint}"),
                    status.clone(),
                    count,
                    avg,
                    num(s.get("max_duration_micros")),
                    total,
                ));
            }
        }
    }
    out
}

/// The snapshot from what was read.
pub fn build(version: &str, i: &Inputs) -> MonitorSnapshot {
    let mut s = MonitorSnapshot::default();
    let t = i.telemetry;
    let m = i.metrics.unwrap_or_default();
    let app = |path: &[&str]| t.and_then(|t| t.at(&[&["app"], path].concat()));

    // Facts.
    s.info.push(("Versión".into(), version.to_string()));
    if let Some(start) = app(&["startup"]).and_then(J::as_str) {
        s.info.push(("Inicio".into(), start.to_string()));
    }
    if let Some(id) = t.and_then(|t| t.get("id")).and_then(J::as_str) {
        s.info.push(("Instancia".into(), id.to_string()));
    }
    if let Some(d) = app(&["system", "distribution"]).and_then(J::as_str) {
        let v = app(&["system", "distribution_version"])
            .map(J::text)
            .unwrap_or_default();
        let docker = app(&["system", "is_docker"]).and_then(J::as_bool) == Some(true);
        s.info.push((
            "Sistema".into(),
            format!("{d} {v}{}", if docker { " (Docker)" } else { "" })
                .trim()
                .to_string(),
        ));
    }
    let cores = num(app(&["system", "cores"]));
    if let Some(c) = cores {
        s.info.push(("Núcleos".into(), format!("{c}")));
    }
    // `ram_size` is in KiB.
    let ram = num(app(&["system", "ram_size"])).map(|k| k * 1024.0);
    if let Some(r) = ram {
        s.info.push(("Memoria del equipo".into(), size_text(r)));
    }
    if let Some(d) = num(app(&["system", "disk_size"])) {
        s.info.push(("Disco".into(), size_text(d)));
    }
    if let Some(mode) = app(&["low_memory_mode"]).and_then(J::as_str) {
        s.info
            .push(("Modo de poca memoria".into(), mode.to_string()));
    }
    let cluster = t.and_then(|t| t.get("cluster"));
    let clustered = cluster.and_then(|c| c.get("enabled")).and_then(J::as_bool);
    let status = cluster.and_then(|c| c.get("status"));
    match (clustered, status) {
        (Some(true), Some(st)) => s.info.push((
            "Cluster".into(),
            format!(
                "{} nodos; este ({}) es {}",
                st.get("number_of_peers").map(J::text).unwrap_or_default(),
                st.get("peer_id").map(J::text).unwrap_or_default(),
                st.get("role").map(J::text).unwrap_or_default()
            ),
        )),
        (Some(true), None) => s.info.push(("Cluster".into(), "activado".into())),
        (Some(false), _) => s.info.push(("Cluster".into(), "desactivado".into())),
        (None, _) => {}
    }

    // CPU.
    let cpu = num(app(&["system", "cpu_cores_used"])).or(prom::sum(m, "cpu_cores_used"));
    s.metrics.push(
        Metric::new(
            "cpu",
            "CPU del servidor",
            "CPU",
            MetricUnit::Percent,
            cpu.zip(cores.filter(|c| *c > 0.0)).map(|(u, c)| u / c * 100.0),
        )
        .max(Some(100.0))
        .help("Núcleos que usa Qdrant ahora, como parte de todos los del equipo o del contenedor (100 = todos ocupados). Si se mantiene alto, las búsquedas y las optimizaciones compiten por la CPU.")
        .source("GET /telemetry: app.system.cpu_cores_used ÷ app.system.cores"),
    );

    // Memory.
    let mem = |key: &str, prom_name: &str| {
        num(t.and_then(|t| t.at(&["memory", key]))).or(prom::sum(m, prom_name))
    };
    s.metrics.push(
        Metric::new(
            "mem_used",
            "Memoria residente",
            "Memoria",
            MetricUnit::Bytes,
            mem("resident_bytes", "memory_resident_bytes"),
        )
        .max(ram)
        .help("Memoria física que ocupa el proceso, sobre la del equipo: los vectores, índices y payloads que tiene cargados. Cerca del máximo, guardá vectores en disco (on_disk) o cuantizalos.")
        .source("GET /telemetry: memory.resident_bytes; max: app.system.ram_size"),
    );
    s.metrics.push(
        Metric::new(
            "mem_allocated",
            "Memoria asignada",
            "Memoria",
            MetricUnit::Bytes,
            mem("allocated_bytes", "memory_allocated_bytes"),
        )
        .help("Memoria que Qdrant pidió a su asignador (jemalloc) y está usando.")
        .source("GET /telemetry: memory.allocated_bytes"),
    );
    s.metrics.push(
        Metric::new(
            "mem_retained",
            "Memoria retenida",
            "Memoria",
            MetricUnit::Bytes,
            mem("retained_bytes", "memory_retained_bytes"),
        )
        .help("Memoria que el asignador ya liberó pero todavía no devolvió al sistema operativo.")
        .source("GET /telemetry: memory.retained_bytes"),
    );

    // Activity.
    let rows = request_rows(t);
    let (requests, class) = if rows.is_empty() {
        let by_status = |first: char| {
            total(
                m.iter()
                    .filter(|x| x.name == "rest_responses_total")
                    .filter(|x| x.label("status").is_some_and(|st| st.starts_with(first)))
                    .map(|x| Some(x.value)),
            )
            .or(prom::sum(m, "rest_responses_total").map(|_| 0.0))
        };
        (
            total([
                prom::sum(m, "rest_responses_total"),
                prom::sum(m, "grpc_responses_total"),
            ]),
            [by_status('4'), by_status('5')],
        )
    } else {
        let by_status = |first: char| {
            Some(
                rows.iter()
                    .filter(|r| !r.0.starts_with("gRPC ") && r.1.starts_with(first))
                    .map(|r| r.2)
                    .sum(),
            )
        };
        (
            Some(rows.iter().map(|r| r.2).sum()),
            [by_status('4'), by_status('5')],
        )
    };
    s.metrics.push(
        Metric::new("requests", "Pedidos", "Actividad", MetricUnit::Count, requests)
            .counter()
            .help("Pedidos REST y gRPC que atendió el servidor: búsquedas, lecturas, escrituras y administración.")
            .source("GET /telemetry: requests.rest.responses + requests.grpc.responses (count)"),
    );
    s.metrics.push(
        Metric::new("http_4xx", "Respuestas 4xx", "Actividad", MetricUnit::Count, class[0])
            .counter()
            .help("Pedidos REST rechazados por el servidor (400 a 499): cuerpos inválidos, colecciones que no existen o claves sin permiso (401, 403). Un aumento repentino suele ser un cliente mal configurado.")
            .source("GET /telemetry: requests.rest.responses[*][4xx].count"),
    );
    s.metrics.push(
        Metric::new("http_5xx", "Respuestas 5xx", "Actividad", MetricUnit::Count, class[1])
            .counter()
            .help("Pedidos REST que fallaron en el servidor (500 a 599). Deberían ser cero; si aparecen, buscá la causa en el log de Qdrant.")
            .source("GET /telemetry: requests.rest.responses[*][5xx].count"),
    );
    let count: f64 = rows.iter().map(|r| r.2).sum();
    let micros = total(rows.iter().map(|r| r.5));
    s.metrics.push(
        Metric::new(
            "request_time",
            "Tiempo medio por pedido",
            "Actividad",
            MetricUnit::Millis,
            micros.filter(|_| count > 0.0).map(|us| us / count / 1000.0),
        )
        .help("Tiempo medio que tardó el servidor en resolver cada pedido desde que arrancó, sin contar la red. Los pedidos más lentos están en la tabla de pedidos.")
        .source("GET /telemetry: requests.*.responses (total_duration_micros ÷ count)"),
    );

    // Data.
    let numbered = num(t.and_then(|t| t.at(&["collections", "number_of_collections"])))
        .or(prom::sum(m, "collections_total"));
    s.metrics.push(
        Metric::new(
            "collections",
            "Colecciones",
            "Datos",
            MetricUnit::Count,
            numbered,
        )
        .help("Colecciones del servidor.")
        .source("GET /telemetry: collections.number_of_collections"),
    );
    s.metrics.push(
        Metric::new(
            "points",
            "Puntos",
            "Datos",
            MetricUnit::Count,
            over_shards(t, &["num_points"]).or(prom::sum(m, "collection_points")),
        )
        .help("Puntos de todas las colecciones (aproximado: Qdrant los suma por segmento).")
        .source("GET /telemetry: collections.collections[*].shards[*].local.num_points"),
    );
    s.metrics.push(
        Metric::new(
            "vectors",
            "Vectores",
            "Datos",
            MetricUnit::Count,
            over_shards(t, &["num_vectors"]).or(prom::sum(m, "collections_vector_total")),
        )
        .help("Vectores guardados, de todos los nombres: un punto con varios vectores cuenta varias veces.")
        .source("GET /telemetry: collections.collections[*].shards[*].local.num_vectors"),
    );
    s.metrics.push(
        Metric::new(
            "vectors_bytes",
            "Tamaño de los vectores",
            "Almacenamiento",
            MetricUnit::Bytes,
            over_shards(t, &["vectors_size_bytes"]),
        )
        .help("Estimación de Qdrant del espacio que ocupan los vectores (sin índices ni cuantización).")
        .source("GET /telemetry: collections.collections[*].shards[*].local.vectors_size_bytes"),
    );
    s.metrics.push(
        Metric::new(
            "payload_bytes",
            "Tamaño de los payloads",
            "Almacenamiento",
            MetricUnit::Bytes,
            over_shards(t, &["payloads_size_bytes"]),
        )
        .help("Estimación de Qdrant del espacio que ocupan los payloads de los puntos.")
        .source("GET /telemetry: collections.collections[*].shards[*].local.payloads_size_bytes"),
    );
    if let Some(disk) = num(i
        .quotas
        .and_then(|q| q.at(&["usage", "disk_usage_percent"])))
    {
        s.metrics.push(
            Metric::new("disk", "Disco usado", "Almacenamiento", MetricUnit::Percent, Some(disk))
                .max(Some(100.0))
                .help("Parte ocupada del sistema de archivos donde Qdrant guarda los datos. Lleno, las escrituras y las optimizaciones fallan.")
                .source("GET /quotas: usage.disk_usage_percent"),
        );
    }

    // Optimization.
    let running = prom::sum(m, "collection_running_optimizations").or_else(|| {
        (!i.optimizations.is_empty()).then(|| {
            i.optimizations
                .iter()
                .map(|(_, o)| o.get("running").and_then(J::as_arr).map_or(0, <[J]>::len) as f64)
                .sum()
        })
    });
    s.metrics.push(
        Metric::new(
            "optimizations_running",
            "Optimizaciones en curso",
            "Optimización",
            MetricUnit::Count,
            running,
        )
        .help("Optimizaciones que corren ahora: unir segmentos, limpiar puntos borrados o armar el índice HNSW. Mientras corren, la colección está en amarillo y busca más lento.")
        .source("GET /metrics: collection_running_optimizations"),
    );
    s.metrics.push(
        Metric::new(
            "optimizations",
            "Optimizaciones terminadas",
            "Optimización",
            MetricUnit::Count,
            over_shards(t, &["optimizations", "optimizations", "count"]),
        )
        .counter()
        .help("Optimizaciones que terminaron desde el arranque. Su ritmo sigue al de las escrituras.")
        .source("GET /telemetry: collections.collections[*].shards[*].local.optimizations.optimizations.count"),
    );
    s.metrics.push(
        Metric::new(
            "optimization_failures",
            "Optimizaciones fallidas",
            "Optimización",
            MetricUnit::Count,
            over_shards(t, &["optimizations", "optimizations", "fail_count"]),
        )
        .counter()
        .help("Optimizaciones que no terminaron desde el arranque: canceladas porque la colección cambió, o con error (mirá el estado del optimizador en el chequeo de salud).")
        .source("GET /telemetry: collections.collections[*].shards[*].local.optimizations.optimizations.fail_count"),
    );
    s.metrics.push(
        Metric::new(
            "update_queue",
            "Cola de actualizaciones",
            "Optimización",
            MetricUnit::Count,
            over_shards(t, &["update_queue", "length"]).or(prom::sum(m, "collection_update_queue_length")),
        )
        .help("Escrituras recibidas que todavía no se aplicaron. Si crece sin bajar, el servidor no da abasto con las escrituras.")
        .source("GET /telemetry: collections.collections[*].shards[*].local.update_queue.length"),
    );

    // Snapshots.
    let snapshots = |key: &str, prom_name: &str| {
        prom::sum(m, prom_name).or_else(|| {
            total(
                t.and_then(|t| t.at(&["collections", "snapshots"]))
                    .and_then(J::as_arr)
                    .unwrap_or_default()
                    .iter()
                    .map(|x| num(x.get(key))),
            )
        })
    };
    s.metrics.push(
        Metric::new(
            "snapshots_running",
            "Snapshots en curso",
            "Snapshots",
            MetricUnit::Count,
            snapshots("running_snapshots", "snapshot_creation_running"),
        )
        .help("Snapshots que se están creando ahora.")
        .source("GET /metrics: snapshot_creation_running"),
    );
    s.metrics.push(
        Metric::new(
            "snapshot_recoveries",
            "Restauraciones en curso",
            "Snapshots",
            MetricUnit::Count,
            snapshots("running_snapshot_recovery", "snapshot_recovery_running"),
        )
        .help("Colecciones que se están restaurando ahora desde un snapshot.")
        .source("GET /metrics: snapshot_recovery_running"),
    );

    // The process.
    /// Key, label, metric, its ceiling's metric, counter, help.
    type ProcessMetric<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, bool, &'a str);
    let process: [ProcessMetric; 4] = [
        ("threads", "Hilos", "process_threads", None, false, "Hilos del proceso de Qdrant: los de búsqueda, los de optimización y los del servidor HTTP y gRPC."),
        ("open_files", "Archivos abiertos", "process_open_fds", Some("process_max_fds"), false, "Descriptores de archivo abiertos (segmentos, WAL, conexiones), sobre el límite del proceso. Cerca del límite, Qdrant no puede abrir segmentos nuevos: subí ulimit -n."),
        ("mmaps", "Mapeos de memoria", "process_open_mmaps", Some("system_max_mmaps"), false, "Archivos mapeados en memoria, sobre el máximo del sistema (vm.max_map_count). Con muchas colecciones o segmentos se acerca al límite; pasado, Qdrant falla al abrir datos."),
        ("page_faults", "Fallos de página mayores", "process_major_page_faults_total", None, true, "Veces que el sistema tuvo que leer del disco algo mapeado que no estaba en memoria. Con vectores en disco es normal; si su ritmo sube mucho, falta memoria para lo que se busca."),
    ];
    for (key, label, name, max, counter, help) in process {
        if let Some(v) = prom::sum(m, name) {
            let mut metric = Metric::new(key, label, "Servidor", MetricUnit::Count, Some(v))
                .max(max.and_then(|x| prom::sum(m, x)))
                .help(help)
                .source(&match max {
                    Some(x) => format!("GET /metrics: {name}; max: {x}"),
                    None => format!("GET /metrics: {name}"),
                });
            if counter {
                metric = metric.counter();
            }
            s.metrics.push(metric);
        }
    }
    let started = millis(app(&["startup"]));
    s.metrics.push(
        Metric::new(
            "uptime",
            "Tiempo activo",
            "Servidor",
            MetricUnit::Seconds,
            started.map(|st| ((i.now_ms - st).max(0) / 1000) as f64),
        )
        .help("Tiempo desde que arrancó el servidor. Si vuelve a cero, se reinició.")
        .source("GET /telemetry: app.startup"),
    );

    // The cluster.
    if clustered == Some(true) {
        let st = |k: &str| num(status.and_then(|x| x.get(k)));
        s.metrics.push(
            Metric::new(
                "peers",
                "Nodos del cluster",
                "Replicación",
                MetricUnit::Count,
                st("number_of_peers"),
            )
            .help("Nodos que forman el cluster, según el consenso.")
            .source("GET /telemetry: cluster.status.number_of_peers"),
        );
        s.metrics.push(
            Metric::new(
                "pending_operations",
                "Operaciones de consenso pendientes",
                "Replicación",
                MetricUnit::Count,
                st("pending_operations"),
            )
            .help("Cambios del cluster (colecciones, réplicas, alias) que esperan el acuerdo de los nodos. Si no bajan, algún nodo no responde.")
            .source("GET /telemetry: cluster.status.pending_operations"),
        );
        s.metrics.push(
            Metric::new(
                "dead_replicas",
                "Réplicas muertas",
                "Replicación",
                MetricUnit::Count,
                prom::sum(m, "collection_dead_replicas"),
            )
            .help("Réplicas de shards marcadas como muertas: sus datos no se leen ni se escriben hasta que se recuperan.")
            .source("GET /metrics: collection_dead_replicas"),
        );
    }

    // Tables.
    s.tables
        .push(optimizations_table(i.optimizations, i.now_ms));
    let mut c = MonitorTable::new(
        "collections",
        "Colecciones",
        &[
            "colección",
            "estado",
            "puntos",
            "vectores",
            "tamaño de vectores",
            "tamaño de payloads",
            "optimizaciones",
            "fallidas",
            "cola",
        ],
    );
    let all = collections(t);
    for col in all.iter().take(MAX_ROWS) {
        let shards = local_shards(col);
        let sum = |path: &[&str]| -> serde_json::Value {
            total(shards.iter().map(|s| num(s.at(path))))
                .map(|v| serde_json::json!(v as u64))
                .unwrap_or(serde_json::Value::Null)
        };
        c.rows.push(vec![
            cell(col.get("id")),
            worst_status(&shards).map_or(serde_json::Value::Null, serde_json::Value::String),
            sum(&["num_points"]),
            sum(&["num_vectors"]),
            sum(&["vectors_size_bytes"]),
            sum(&["payloads_size_bytes"]),
            sum(&["optimizations", "optimizations", "count"]),
            sum(&["optimizations", "optimizations", "fail_count"]),
            sum(&["update_queue", "length"]),
        ]);
    }
    if all.len() > MAX_ROWS {
        s.notes.push(format!(
            "La tabla de colecciones muestra {MAX_ROWS} de {}.",
            all.len()
        ));
    }
    s.tables.push(c);
    let mut r = MonitorTable::new(
        "requests",
        "Pedidos por endpoint",
        &[
            "pedido",
            "estado",
            "cantidad",
            "promedio (ms)",
            "máximo (ms)",
        ],
    );
    let mut rows = rows;
    rows.sort_by(|a, b| b.2.total_cmp(&a.2));
    let ms = |us: Option<f64>| {
        us.map(|v| serde_json::json!((v / 10.0).round() / 100.0))
            .unwrap_or(serde_json::Value::Null)
    };
    for (endpoint, status, count, avg, max, _) in rows.into_iter().take(MAX_ROWS) {
        r.rows.push(vec![
            serde_json::Value::String(endpoint),
            serde_json::Value::String(status),
            serde_json::json!(count as u64),
            ms(avg),
            ms(max),
        ]);
    }
    s.tables.push(r);
    s
}

/// The optimizations running now.
pub(crate) fn optimizations_table(optimizations: &[(String, J)], now_ms: i64) -> MonitorTable {
    let mut t = MonitorTable::new(
        "optimizations",
        "Optimizaciones en curso",
        &[
            "colección",
            "optimizador",
            "segmentos",
            "puntos",
            "progreso",
            "inicio",
            "duración (s)",
        ],
    );
    for (collection, o) in optimizations {
        for run in o.get("running").and_then(J::as_arr).unwrap_or_default() {
            let segments = run.get("segments").and_then(J::as_arr).unwrap_or_default();
            let points: f64 = segments
                .iter()
                .filter_map(|x| num(x.get("points_count")))
                .sum();
            let started = run.at(&["progress", "started_at"]);
            t.rows.push(vec![
                serde_json::Value::String(collection.clone()),
                cell(run.get("optimizer")),
                serde_json::json!(segments.len()),
                serde_json::json!(points as u64),
                progress(run.get("progress")).map_or(serde_json::Value::Null, |p| {
                    serde_json::json!(format!("{p:.0} %"))
                }),
                cell(started),
                millis(started)
                    .map(|st| serde_json::json!((now_ms - st).max(0) / 1000))
                    .unwrap_or(serde_json::Value::Null),
            ]);
        }
    }
    t
}

/// How far a progress tree is, 0–100: the done/total of its deepest step
/// that counts them and hasn't finished.
pub(crate) fn progress(tree: Option<&J>) -> Option<f64> {
    let tree = tree?;
    for child in tree.get("children").and_then(J::as_arr).unwrap_or_default() {
        if child.get("finished_at").is_none() {
            if let Some(p) = progress(Some(child)) {
                return Some(p);
            }
        }
    }
    match (num(tree.get("done")), num(tree.get("total"))) {
        (Some(d), Some(t)) if t > 0.0 && tree.get("finished_at").is_none() => Some(d / t * 100.0),
        _ => None,
    }
}

/// The collections optimizing now: by the metrics' running optimizations,
/// else by a yellow shard in the telemetry.
pub fn optimizing(metrics: Option<&[Sample]>, telemetry: Option<&J>) -> Vec<String> {
    if let Some(m) = metrics {
        let busy = prom::by_label(m, "collection_running_optimizations", "id");
        if !busy.is_empty() {
            return busy
                .into_iter()
                .filter(|(_, n)| *n > 0.0)
                .map(|(c, _)| c)
                .collect();
        }
    }
    collections(telemetry)
        .iter()
        .filter(|c| worst_status(&local_shards(c)).as_deref() == Some("yellow"))
        .filter_map(|c| c.get("id").and_then(J::as_str).map(str::to_string))
        .collect()
}

/// Now, Unix milliseconds.
pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl QdrantSession {
    /// `/metrics`, parsed.
    pub(crate) async fn metrics(&self) -> Result<Vec<Sample>> {
        match self.call("GET", "/metrics", None).await? {
            J::Str(text) => Ok(prom::parse(&text)),
            _ => Ok(Vec::new()),
        }
    }

    /// The running optimizations of `collections` (at most [`MAX_OPTIMIZING`]).
    pub(crate) async fn running_optimizations(&self, collections: &[String]) -> Vec<(String, J)> {
        let mut out = Vec::new();
        for c in collections.iter().take(MAX_OPTIMIZING) {
            let path = format!("/collections/{}/optimizations", crate::collection::seg(c));
            if let Ok(o) = self.get(&path).await {
                out.push((c.clone(), o));
            }
        }
        out
    }

    pub(crate) async fn monitor_snapshot(&self) -> Result<MonitorSnapshot> {
        let mut refused = Vec::new();
        let telemetry = match self.get("/telemetry?details_level=3").await {
            Ok(t) => Some(t),
            Err(e) => {
                refused.push(format!("/telemetry ({e})"));
                None
            }
        };
        let metrics = match self.metrics().await {
            Ok(m) => Some(m),
            Err(e) => {
                refused.push(format!("/metrics ({e})"));
                None
            }
        };
        // Before 1.18 there are no quotas: nothing to say.
        let quotas = self.get("/quotas").await.ok();
        let busy = optimizing(metrics.as_deref(), telemetry.as_ref());
        let optimizations = self.running_optimizations(&busy).await;
        let mut s = build(
            &self.version,
            &Inputs {
                telemetry: telemetry.as_ref(),
                metrics: metrics.as_deref(),
                quotas: quotas.as_ref(),
                optimizations: &optimizations,
                now_ms: now_ms(),
            },
        );
        s.notes.push(
            "Qdrant no informa las conexiones abiertas ni los aciertos de caché: la memoria residente y los fallos de página mayores muestran si los datos entran en memoria."
                .into(),
        );
        if busy.len() > MAX_OPTIMIZING {
            s.notes.push(format!(
                "Se muestran las optimizaciones de {MAX_OPTIMIZING} de las {} colecciones que optimizan ahora.",
                busy.len()
            ));
        }
        if !refused.is_empty() {
            s.notes.push(format!(
                "No se pudieron leer (hace falta una clave de lectura o de administración de todo el servidor; una clave por colección no ve la telemetría ni las métricas): {}.",
                refused.join("; ")
            ));
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    pub(crate) const TELEMETRY: &str = r#"{"id":"28b9","app":{"name":"qdrant","version":"1.20.2",
      "system":{"distribution":"debian","distribution_version":"13","is_docker":true,"cores":4,"cpu_cores_used":1.0,"ram_size":1000,"disk_size":2147483648},
      "startup":"2026-11-28T21:00:00.000Z","low_memory_mode":"disabled"},
      "collections":{"number_of_collections":2,
        "collections":[
          {"id":"demo","shards":[{"id":0,"local":{"status":"green","num_points":20,"num_vectors":40,"vectors_size_bytes":1000,"payloads_size_bytes":200,
             "optimizations":{"status":"ok","optimizations":{"count":3,"fail_count":1,"avg_duration_micros":1000.0}},"update_queue":{"length":2}}}],"transfers":[]},
          {"id":"busy","shards":[{"id":0,"local":{"status":"yellow","num_points":5,"num_vectors":5,"vectors_size_bytes":50,"payloads_size_bytes":0,
             "optimizations":{"status":"ok","optimizations":{"count":1,"fail_count":0}},"update_queue":{"length":0}}},
             {"id":1,"local":{"status":"green","num_points":5,"num_vectors":5,"vectors_size_bytes":50,"payloads_size_bytes":10}}]}],
        "snapshots":[{"id":"demo","running_snapshots":1,"running_snapshot_recovery":0}]},
      "cluster":{"enabled":false},
      "requests":{"rest":{"responses":{
          "GET /collections":{"200":{"count":10,"avg_duration_micros":100.0,"max_duration_micros":900.0,"total_duration_micros":1000}},
          "POST /collections/{collection_name}/points/query":{"200":{"count":4,"avg_duration_micros":2000.0,"total_duration_micros":8000},"400":{"count":1,"avg_duration_micros":50.0,"total_duration_micros":50}},
          "GET /x":{"500":{"count":2,"avg_duration_micros":10.0,"total_duration_micros":20}}}},
        "grpc":{"responses":{"/qdrant.Points/Search":{"0":{"count":3,"avg_duration_micros":10.0,"total_duration_micros":30}}}}},
      "memory":{"active_bytes":300,"allocated_bytes":200,"resident_bytes":400,"retained_bytes":100}}"#;

    const METRICS: &str = "process_threads 67\nprocess_open_fds 100\nprocess_max_fds 20480\nprocess_open_mmaps 586\nsystem_max_mmaps 262144\nprocess_major_page_faults_total 881\ncollection_running_optimizations{id=\"demo\"} 0\ncollection_running_optimizations{id=\"busy\"} 1\nsnapshot_creation_running{id=\"demo\"} 1\nsnapshot_recovery_running{id=\"demo\"} 0\n";

    const OPTIMIZING: &str = r#"{"summary":{"queued_optimizations":1,"queued_segments":2,"queued_points":4000,"idle_segments":0},
      "running":[{"uuid":"bbc5","optimizer":"indexing","status":"optimizing",
        "segments":[{"uuid":"a","points_count":2000},{"uuid":"b","points_count":2000}],
        "progress":{"name":"Segment Optimizing","started_at":"2026-11-28T21:59:58Z","children":[{"name":"vector_index","done":1000,"total":4000}]}}]}"#;

    fn metric<'a>(s: &'a MonitorSnapshot, key: &str) -> &'a Metric {
        s.metrics.iter().find(|m| m.key == key).unwrap_or_else(|| {
            panic!(
                "no metric {key}: {:?}",
                s.metrics.iter().map(|m| &m.key).collect::<Vec<_>>()
            )
        })
    }

    fn table<'a>(s: &'a MonitorSnapshot, key: &str) -> &'a MonitorTable {
        s.tables
            .iter()
            .find(|t| t.key == key)
            .unwrap_or_else(|| panic!("no table {key}"))
    }

    fn now() -> i64 {
        chrono::DateTime::parse_from_rfc3339("2026-11-28T22:00:00Z")
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn metrics_from_telemetry_and_metrics() {
        let t = j(TELEMETRY);
        let m = prom::parse(METRICS);
        let opt = [("busy".to_string(), j(OPTIMIZING))];
        let s = build(
            "Qdrant 1.20.2",
            &Inputs {
                telemetry: Some(&t),
                metrics: Some(&m),
                quotas: Some(&j(
                    r#"{"config":{"enabled":false},"usage":{"resident_memory_percent":2,"disk_usage_percent":4}}"#,
                )),
                optimizations: &opt,
                now_ms: now(),
            },
        );
        // A quarter of the cores.
        assert_eq!(metric(&s, "cpu").value, Some(25.0));
        assert_eq!(metric(&s, "cpu").max, Some(100.0));
        let mem = metric(&s, "mem_used");
        assert_eq!((mem.value, mem.max), (Some(400.0), Some(1_024_000.0)));
        // REST and gRPC requests, a counter; the errors by class.
        let req = metric(&s, "requests");
        assert!(req.counter);
        assert_eq!(req.value, Some(20.0));
        assert_eq!(metric(&s, "http_4xx").value, Some(1.0));
        assert_eq!(metric(&s, "http_5xx").value, Some(2.0));
        // Time per request since start: 9,100 µs over 20 requests.
        assert_eq!(metric(&s, "request_time").value, Some(0.455));
        assert_eq!(metric(&s, "collections").value, Some(2.0));
        assert_eq!(metric(&s, "points").value, Some(30.0));
        assert_eq!(metric(&s, "vectors").value, Some(50.0));
        assert_eq!(metric(&s, "vectors_bytes").value, Some(1100.0));
        assert_eq!(metric(&s, "payload_bytes").value, Some(210.0));
        assert_eq!(metric(&s, "disk").value, Some(4.0));
        assert_eq!(metric(&s, "optimizations_running").value, Some(1.0));
        assert!(metric(&s, "optimizations").counter);
        assert_eq!(metric(&s, "optimizations").value, Some(4.0));
        assert_eq!(metric(&s, "optimization_failures").value, Some(1.0));
        assert_eq!(metric(&s, "update_queue").value, Some(2.0));
        assert_eq!(metric(&s, "snapshots_running").value, Some(1.0));
        assert_eq!(metric(&s, "threads").value, Some(67.0));
        let fds = metric(&s, "open_files");
        assert_eq!((fds.value, fds.max), (Some(100.0), Some(20480.0)));
        assert_eq!(metric(&s, "mmaps").max, Some(262_144.0));
        assert!(metric(&s, "page_faults").counter);
        assert_eq!(metric(&s, "uptime").value, Some(3600.0));
        // Every metric says what it is and where it comes from.
        assert!(s
            .metrics
            .iter()
            .all(|m| m.help.is_some() && m.source.is_some()));
        // No cluster: no cluster metrics.
        assert!(!s.metrics.iter().any(|m| m.key == "peers"));

        // The running optimizations, with their progress.
        let o = table(&s, "optimizations");
        assert_eq!(o.rows.len(), 1);
        assert_eq!(o.rows[0][0], serde_json::json!("busy"));
        assert_eq!(o.rows[0][1], serde_json::json!("indexing"));
        assert_eq!(o.rows[0][2], serde_json::json!(2));
        assert_eq!(o.rows[0][3], serde_json::json!(4000));
        assert_eq!(o.rows[0][4], serde_json::json!("25 %"));
        // The collections, the worst shard's status.
        let c = table(&s, "collections");
        assert_eq!(c.rows.len(), 2);
        assert_eq!(c.rows[1][0], serde_json::json!("busy"));
        assert_eq!(c.rows[1][1], serde_json::json!("yellow"));
        assert_eq!(c.rows[1][2], serde_json::json!(10));
        // The requests, most frequent first.
        let r = table(&s, "requests");
        assert_eq!(r.rows[0][0], serde_json::json!("GET /collections"));
        assert_eq!(r.rows[0][2], serde_json::json!(10));
        assert!(r
            .rows
            .iter()
            .any(|row| row[0] == serde_json::json!("gRPC /qdrant.Points/Search")));
        // Facts.
        let info = |k: &str| s.info.iter().find(|(l, _)| l == k).map(|(_, v)| v.as_str());
        assert_eq!(info("Versión"), Some("Qdrant 1.20.2"));
        assert_eq!(info("Núcleos"), Some("4"));
        assert_eq!(info("Cluster"), Some("desactivado"));
        assert!(info("Sistema").unwrap().contains("debian 13"));
        assert!(s.notes.is_empty(), "{:?}", s.notes);
    }

    #[test]
    fn what_was_refused_is_a_note_and_metrics_stand_in() {
        let m = prom::parse("memory_resident_bytes 5\ncollections_total 3\ncollection_points{id=\"a\"} 7\ncpu_cores_used 0.5\nrest_responses_total{method=\"GET\",endpoint=\"/\",status=\"200\"} 4\nrest_responses_total{method=\"GET\",endpoint=\"/\",status=\"503\"} 1\n");
        let s = build(
            "Qdrant 1.9.0",
            &Inputs {
                telemetry: None,
                metrics: Some(&m),
                now_ms: now(),
                ..Default::default()
            },
        );
        assert_eq!(metric(&s, "mem_used").value, Some(5.0));
        assert_eq!(metric(&s, "collections").value, Some(3.0));
        assert_eq!(metric(&s, "points").value, Some(7.0));
        assert_eq!(metric(&s, "requests").value, Some(5.0));
        assert_eq!(metric(&s, "http_5xx").value, Some(1.0));
        // Without the cores, CPU can't be a share.
        assert_eq!(metric(&s, "cpu").value, None);

        let s = build(
            "Qdrant 1.9.0",
            &Inputs {
                now_ms: now(),
                ..Default::default()
            },
        );
        assert!(s.tables.iter().all(|t| t.rows.is_empty()));
        assert_eq!(
            s.info[0],
            ("Versión".to_string(), "Qdrant 1.9.0".to_string())
        );
    }

    #[test]
    fn a_cluster_adds_its_figures() {
        let t = j(
            r#"{"app":{"system":{"cores":2}},"cluster":{"enabled":true,"status":{"number_of_peers":3,"term":7,"commit":120,"pending_operations":2,"role":"Leader","is_voter":true,"peer_id":11,"consensus_thread_status":{"consensus_thread_status":"working"}}}}"#,
        );
        let m = prom::parse("collection_dead_replicas 1\n");
        let s = build(
            "Qdrant",
            &Inputs {
                telemetry: Some(&t),
                metrics: Some(&m),
                now_ms: now(),
                ..Default::default()
            },
        );
        assert_eq!(metric(&s, "peers").value, Some(3.0));
        assert_eq!(metric(&s, "pending_operations").value, Some(2.0));
        assert_eq!(metric(&s, "dead_replicas").value, Some(1.0));
        let info = |k: &str| s.info.iter().find(|(l, _)| l == k).map(|(_, v)| v.clone());
        assert_eq!(
            info("Cluster").as_deref(),
            Some("3 nodos; este (11) es Leader")
        );
    }

    #[test]
    fn collections_that_optimize() {
        let m = prom::parse(METRICS);
        assert_eq!(optimizing(Some(&m), None), ["busy"]);
        let t = j(TELEMETRY);
        // Without metrics, the collections with a yellow shard.
        assert_eq!(optimizing(None, Some(&t)), ["busy"]);
        assert!(optimizing(None, None).is_empty());
    }
}
