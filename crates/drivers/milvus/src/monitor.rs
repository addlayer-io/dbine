//! `Session::monitor` for Milvus. The REST API v2 gives the machine
//! (`quotacenter/describe`: CPU, memory and disk of each node, and the
//! stored binlogs) and the collections (`collections/describe` for the
//! load state, `collections/get_stats` for the entities). The management
//! port (see [`crate::admin`]) adds `/metrics` (requests, latency, search
//! and write counts, segments, index builds, compactions, imports) and
//! `/api/v1/_cluster/info` and `_cluster/clients` (the nodes and the
//! connected SDK clients). Without it, a note says what's missing.

use crate::prom::{self, Sample};
use dbine_driver::monitor::{Metric, MetricUnit, MonitorSnapshot, MonitorTable};
use dbine_driver_elasticsearch::json::J;
use serde_json::{json, Value};

/// Collections the table reads (two requests each), at most.
pub const MAX_COLLECTIONS: usize = 50;
/// Rows a table keeps.
const MAX_ROWS: usize = 200;
/// Milvus reports a disk in GB (10^9 bytes).
const GB: f64 = 1e9;

/// A collection as the monitor read it.
#[derive(Debug, Clone, Default)]
pub struct CollectionRow {
    pub database: String,
    pub name: String,
    /// `LoadStateLoaded`, `LoadStateNotLoad`…
    pub load: Option<String>,
    pub rows: Option<u64>,
}

/// What the monitor read, each `None` when it couldn't.
#[derive(Default)]
pub struct Inputs<'a> {
    /// The `data` of `quotacenter/describe`, parsed (Milvus sends it as a
    /// JSON text).
    pub quota: Option<&'a J>,
    /// `/metrics` of the management port.
    pub metrics: Option<&'a [Sample]>,
    /// `/api/v1/_cluster/info`.
    pub cluster: Option<&'a J>,
    /// `/api/v1/_cluster/clients`.
    pub clients: Option<&'a J>,
    pub collections: &'a [CollectionRow],
    /// Collections on the server (`collections` may hold fewer).
    pub total_collections: Option<usize>,
    pub databases: Option<usize>,
    /// Now, Unix milliseconds.
    pub now_ms: i64,
}

pub(crate) fn num(v: Option<&J>) -> Option<f64> {
    match v? {
        J::Num(n) => n.as_f64(),
        J::Str(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn total(values: impl IntoIterator<Item = Option<f64>>) -> Option<f64> {
    let v: Vec<f64> = values.into_iter().flatten().collect();
    (!v.is_empty()).then(|| v.iter().sum())
}

/// The sum of the samples named `name` whose labels match `keep`.
fn sum_where(m: &[Sample], name: &str, keep: impl Fn(&Sample) -> bool) -> Option<f64> {
    total(
        m.iter()
            .filter(|s| s.name == name && s.value.is_finite() && keep(s))
            .map(|s| Some(s.value)),
    )
}

/// The nodes of `_cluster/info`: their `infos`.
fn nodes(cluster: Option<&J>) -> Vec<&J> {
    cluster
        .and_then(|c| c.get("nodes_info"))
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|n| n.get("infos"))
        .collect()
}

/// The hardware of the proxy (it's every node's in a standalone server):
/// `_cluster/info`'s, else `quotacenter/describe`'s.
fn hardware<'a>(i: &Inputs<'a>) -> Option<&'a J> {
    let from_cluster = nodes(i.cluster)
        .into_iter()
        .find(|n| n.get("type").and_then(J::as_str) == Some("proxy"))
        .or_else(|| nodes(i.cluster).into_iter().next())
        .and_then(|n| n.get("hardware_infos"));
    from_cluster.or_else(|| {
        ["ProxyMetrics", "QueryNodeMetrics", "DataNodeMetrics"]
            .iter()
            .find_map(|k| match i.quota?.get(k)? {
                J::Obj(by_node) => by_node.first().and_then(|(_, n)| n.get("Hms")),
                _ => None,
            })
    })
}

/// `2026-11-29 06:11:50.5 +0000 UTC m=+1.5` (a node's `created_time`) →
/// Unix milliseconds.
pub(crate) fn node_time(text: &str) -> Option<i64> {
    let head = text.get(..19)?;
    chrono::NaiveDateTime::parse_from_str(head, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|t| t.and_utc().timestamp_millis())
}

fn text(v: Option<&J>) -> Value {
    match v {
        None | Some(J::Null) => Value::Null,
        Some(J::Str(s)) if s.is_empty() => Value::Null,
        Some(other) => other.cell(),
    }
}

/// The snapshot from what was read.
pub fn build(version: &str, i: &Inputs) -> MonitorSnapshot {
    let mut s = MonitorSnapshot::default();
    let m = i.metrics.unwrap_or_default();
    let hw = hardware(i);
    let hwn = |k: &str| num(hw.and_then(|h| h.get(k)));
    let all_nodes = nodes(i.cluster);
    let proxy = all_nodes
        .iter()
        .find(|n| n.get("type").and_then(J::as_str) == Some("proxy"))
        .or(all_nodes.first())
        .copied();
    let system = |k: &str| {
        proxy
            .and_then(|p| p.at(&["system_info", k]))
            .and_then(J::as_str)
            .filter(|v| !v.is_empty())
    };

    // Facts.
    s.info.push(("Versión".into(), version.to_string()));
    if let Some(mode) = system("deploy_mode") {
        s.info.push(("Modo".into(), mode.to_string()));
    }
    if let Some(b) = system("build_time") {
        s.info.push(("Compilación".into(), b.to_string()));
    }
    if let Some(start) = proxy
        .and_then(|p| p.get("created_time"))
        .and_then(J::as_str)
        .and_then(|t| t.get(..19))
    {
        s.info.push(("Inicio".into(), format!("{start} UTC")));
    }
    let cores = hwn("cpu_core_count");
    if let Some(c) = cores {
        s.info.push(("Núcleos".into(), format!("{c}")));
    }
    let ram = hwn("memory");
    if let Some(r) = ram {
        s.info.push((
            "Memoria del equipo".into(),
            format!("{:.1} GiB", r / 1024f64.powi(3)),
        ));
    }

    // CPU and memory.
    s.metrics.push(
        Metric::new("cpu", "CPU del servidor", "CPU", MetricUnit::Percent, hwn("cpu_core_usage"))
            .max(Some(100.0))
            .help("Parte de la CPU del equipo o del contenedor que está en uso (100 = todos los núcleos ocupados). Si se mantiene alta, las búsquedas, la carga de colecciones y la construcción de índices compiten por ella.")
            .source("quotacenter/describe o /api/v1/_cluster/info: hardware_infos.cpu_core_usage"),
    );
    s.metrics.push(
        Metric::new("mem_used", "Memoria en uso", "Memoria", MetricUnit::Bytes, hwn("memory_usage"))
            .max(ram)
            .help("Memoria que usa Milvus, sobre la del equipo o el límite del contenedor: las colecciones cargadas, sus índices y los segmentos en crecimiento. Cerca del máximo, liberá colecciones que no se consultan (collections/release) o usá índices en disco o mmap.")
            .source("quotacenter/describe: hardware_infos.memory_usage; max: hardware_infos.memory"),
    );
    if let Some(heap) = prom::sum(m, "go_memstats_heap_inuse_bytes") {
        s.metrics.push(
            Metric::new("go_heap", "Memoria de Go en uso", "Memoria", MetricUnit::Bytes, Some(heap))
                .help("Memoria del heap de Go del proceso (la coordinación, el proxy y los buffers); los índices y segmentos cargados están aparte, en la memoria nativa.")
                .source("GET /metrics: go_memstats_heap_inuse_bytes"),
        );
    }

    // Storage.
    let disk = hwn("disk").map(|d| d * GB);
    s.metrics.push(
        Metric::new("disk", "Disco usado", "Almacenamiento", MetricUnit::Bytes, hwn("disk_usage").map(|d| d * GB))
            .max(disk)
            .help("Espacio usado del disco local de Milvus (sus archivos temporales, la caché de segmentos y, en una instalación con almacenamiento local, los datos). Lleno, la carga de colecciones y las escrituras fallan.")
            .source("quotacenter/describe: hardware_infos.disk_usage; max: hardware_infos.disk (GB)"),
    );
    let binlogs = num(i
        .quota
        .and_then(|q| q.at(&["DataCoordMetrics", "TotalBinlogSize"])))
    .or(prom::sum(m, "milvus_datacoord_stored_binlog_size"));
    s.metrics.push(
        Metric::new("binlog_bytes", "Datos guardados", "Almacenamiento", MetricUnit::Bytes, binlogs)
            .help("Tamaño de los datos de las colecciones en el almacenamiento de objetos (los binlogs de los segmentos guardados), sin los índices.")
            .source("quotacenter/describe: DataCoordMetrics.TotalBinlogSize"),
    );
    if let Some(ix) = prom::sum(m, "milvus_datacoord_stored_index_files_size") {
        s.metrics.push(
            Metric::new(
                "index_bytes",
                "Archivos de índices",
                "Almacenamiento",
                MetricUnit::Bytes,
                Some(ix),
            )
            .help("Tamaño de los índices guardados en el almacenamiento de objetos.")
            .source("GET /metrics: milvus_datacoord_stored_index_files_size"),
        );
    }
    let growing = total(match i.quota.and_then(|q| q.get("QueryNodeMetrics")) {
        Some(J::Obj(by_node)) => by_node
            .iter()
            .map(|(_, n)| num(n.get("GrowingSegmentsSize")))
            .collect(),
        _ => Vec::new(),
    });
    s.metrics.push(
        Metric::new("growing_bytes", "Segmentos en crecimiento", "Memoria", MetricUnit::Bytes, growing)
            .help("Datos recién escritos que todavía están en memoria, en segmentos que no se sellaron. Crecen con las escrituras y bajan cuando Milvus los guarda (o con collections/flush).")
            .source("quotacenter/describe: QueryNodeMetrics.*.GrowingSegmentsSize"),
    );

    // Data.
    s.metrics.push(
        Metric::new(
            "databases",
            "Bases de datos",
            "Datos",
            MetricUnit::Count,
            i.databases.map(|d| d as f64),
        )
        .help("Bases de datos del servidor.")
        .source("databases/list"),
    );
    let collections =
        prom::sum(m, "milvus_datacoord_collection_num").or(i.total_collections.map(|t| t as f64));
    s.metrics.push(
        Metric::new(
            "collections",
            "Colecciones",
            "Datos",
            MetricUnit::Count,
            collections,
        )
        .help("Colecciones de todas las bases.")
        .source("collections/list en cada base"),
    );
    let complete = i
        .total_collections
        .is_some_and(|t| t <= i.collections.len());
    let loaded = complete.then(|| {
        i.collections
            .iter()
            .filter(|c| c.load.as_deref() == Some("LoadStateLoaded"))
            .count() as f64
    });
    s.metrics.push(
        Metric::new("loaded", "Colecciones cargadas", "Datos", MetricUnit::Count, loaded)
            .max(collections)
            .help("Colecciones cargadas en memoria: solo en ellas se consulta y se busca, y cada una ocupa memoria hasta que se libera.")
            .source("collections/describe: load"),
    );
    let entities = prom::sum(m, "milvus_datacoord_stored_rows_num").or_else(|| {
        complete
            .then(|| total(i.collections.iter().map(|c| c.rows.map(|r| r as f64))))
            .flatten()
    });
    s.metrics.push(
        Metric::new("entities", "Entidades", "Datos", MetricUnit::Count, entities)
            .help("Entidades guardadas en todas las colecciones (sin las que todavía están en segmentos en crecimiento).")
            .source("GET /metrics: milvus_datacoord_stored_rows_num, o collections/get_stats de cada colección"),
    );
    if let Some(seg) = sum_where(m, "milvus_datacoord_segment_num", |x| {
        x.label("segment_state") != Some("Dropped")
    }) {
        s.metrics.push(
            Metric::new("segments", "Segmentos", "Datos", MetricUnit::Count, Some(seg))
                .help("Segmentos vivos (en crecimiento, sellados y guardados). Muchos segmentos chicos hacen más lentas las búsquedas: la compactación los une.")
                .source("GET /metrics: milvus_datacoord_segment_num (sin los Dropped)"),
        );
    }

    // Activity.
    if !m.is_empty() {
        let status = |want: &'static str| move |x: &Sample| x.label("status") == Some(want);
        s.metrics.push(
            Metric::new("requests", "Pedidos", "Actividad", MetricUnit::Count, sum_where(m, "milvus_proxy_req_count", status("total")))
                .counter()
                .help("Pedidos que atendió el proxy (gRPC y REST): búsquedas, consultas, escrituras y administración.")
                .source("GET /metrics: milvus_proxy_req_count{status=\"total\"}"),
        );
        s.metrics.push(
            Metric::new("request_failures", "Pedidos fallidos", "Actividad", MetricUnit::Count, sum_where(m, "milvus_proxy_req_count", status("fail")).or(Some(0.0)))
                .counter()
                .help("Pedidos que el servidor rechazó o no pudo resolver: colecciones que no existen o no están cargadas, filtros inválidos, falta de privilegios. Un aumento repentino suele ser un cliente mal configurado.")
                .source("GET /metrics: milvus_proxy_req_count{status=\"fail\"}"),
        );
        let count = prom::sum(m, "milvus_proxy_req_latency_count");
        let sum = prom::sum(m, "milvus_proxy_req_latency_sum");
        s.metrics.push(
            Metric::new("request_time", "Tiempo medio por pedido", "Actividad", MetricUnit::Millis, sum.zip(count.filter(|c| *c > 0.0)).map(|(s, c)| s / c))
                .help("Tiempo medio que tardó el proxy en resolver cada pedido desde que arrancó, sin contar la red. Los más lentos quedan en el registro de consultas lentas (el profiler).")
                .source("GET /metrics: milvus_proxy_req_latency_sum ÷ milvus_proxy_req_latency_count"),
        );
        type Kind<'a> = (&'a str, &'a str, &'a str, &'a str);
        let kinds: [Kind; 4] = [
            (
                "searches",
                "Búsquedas",
                "DQLSearch",
                "Búsquedas por similitud (entities/search, hybrid_search).",
            ),
            (
                "queries",
                "Consultas",
                "DQLQuery",
                "Consultas por filtro (entities/query, entities/get).",
            ),
            (
                "inserts",
                "Escrituras",
                "DMLInsert",
                "Pedidos de insert y upsert.",
            ),
            (
                "deletes",
                "Borrados",
                "DMLDelete",
                "Pedidos de borrado de entidades.",
            ),
        ];
        for (key, label, ty, help) in kinds {
            let v = sum_where(m, "milvus_proxy_rate_limit_req_count", |x| {
                x.label("msg_type") == Some(ty) && x.label("status") == Some("total")
            });
            s.metrics.push(
                Metric::new(key, label, "Actividad", MetricUnit::Count, v)
                    .counter()
                    .help(help)
                    .source(&format!(
                        "GET /metrics: milvus_proxy_rate_limit_req_count{{msg_type=\"{ty}\"}}"
                    )),
            );
        }
        let limited = sum_where(m, "milvus_proxy_rate_limit_req_count", |x| {
            !matches!(x.label("status"), Some("total" | "success"))
        });
        s.metrics.push(
            Metric::new("rate_limited", "Pedidos frenados por cuota", "Actividad", MetricUnit::Count, limited.or(Some(0.0)))
                .counter()
                .help("Pedidos que Milvus rechazó por los límites de cuota (quotaAndLimits): demasiadas escrituras o búsquedas por segundo, o memoria o disco cerca del tope.")
                .source("GET /metrics: milvus_proxy_rate_limit_req_count (status distinto de total y success)"),
        );

        // Background work.
        let index_jobs = |states: &'static [&'static str]| {
            sum_where(m, "milvus_datacoord_task_count", move |x| {
                x.label("task_type") == Some("JobTypeIndexJob")
                    && x.label("task_state").is_some_and(|st| states.contains(&st))
            })
        };
        s.metrics.push(
            Metric::new("index_builds", "Índices por armar", "Tareas", MetricUnit::Count, index_jobs(&["JobStateInit", "JobStateInProgress", "JobStateRetry"]))
                .help("Tareas de construcción de índices pendientes o en curso: cada segmento nuevo se indexa aparte. Mientras tanto, las búsquedas sobre esas entidades son por fuerza bruta.")
                .source("GET /metrics: milvus_datacoord_task_count{task_type=\"JobTypeIndexJob\"}"),
        );
        s.metrics.push(
            Metric::new("index_failures", "Índices fallidos", "Tareas", MetricUnit::Count, index_jobs(&["JobStateFailed"]))
                .help("Tareas de construcción de índices que fallaron. La razón está en el chequeo de salud (indexes/describe: failReason).")
                .source("GET /metrics: milvus_datacoord_task_count{task_state=\"JobStateFailed\"}"),
        );
        let compactions = sum_where(m, "milvus_datacoord_compaction_task_num", |x| {
            matches!(x.label("status"), Some("executing" | "pending"))
        })
        .map(|v| v.max(0.0));
        s.metrics.push(
            Metric::new("compactions", "Compactaciones en curso", "Tareas", MetricUnit::Count, compactions)
                .help("Compactaciones pendientes o en curso: unen segmentos chicos y quitan lo borrado.")
                .source("GET /metrics: milvus_datacoord_compaction_task_num{status=\"executing\"|\"pending\"}"),
        );
        let imports = sum_where(m, "milvus_datacoord_import_jobs", |x| {
            !matches!(x.label("import_state"), Some("Completed" | "Failed"))
        });
        s.metrics.push(
            Metric::new(
                "imports",
                "Importaciones en curso",
                "Tareas",
                MetricUnit::Count,
                imports,
            )
            .help("Trabajos de importación masiva (jobs/import) que todavía no terminaron.")
            .source("GET /metrics: milvus_datacoord_import_jobs"),
        );
        if let Some(g) = prom::sum(m, "go_goroutines") {
            s.metrics.push(
                Metric::new("goroutines", "Goroutines", "Servidor", MetricUnit::Count, Some(g))
                    .help("Goroutines del proceso de Milvus. Si crecen sin parar, algo quedó trabado; mirá el log del servidor.")
                    .source("GET /metrics: go_goroutines"),
            );
        }
    }
    let started = proxy
        .and_then(|p| p.get("created_time"))
        .and_then(J::as_str)
        .and_then(node_time);
    s.metrics.push(
        Metric::new(
            "uptime",
            "Tiempo activo",
            "Servidor",
            MetricUnit::Seconds,
            started.map(|st| ((i.now_ms - st).max(0) / 1000) as f64),
        )
        .help("Tiempo desde que arrancó el proxy. Si vuelve a cero, se reinició.")
        .source("GET /api/v1/_cluster/info: created_time del proxy"),
    );
    if !all_nodes.is_empty() {
        s.metrics.push(
            Metric::new("nodes", "Componentes", "Servidor", MetricUnit::Count, Some(all_nodes.len() as f64))
                .help("Componentes del servidor (proxy, coordinadores, nodos de datos y de consultas). En un servidor standalone corren todos en el mismo proceso.")
                .source("GET /api/v1/_cluster/info"),
        );
    }

    // Tables.
    let mut c = MonitorTable::new(
        "collections",
        "Colecciones",
        &["base", "colección", "carga", "entidades"],
    );
    for col in i.collections.iter().take(MAX_ROWS) {
        c.rows.push(vec![
            json!(col.database),
            json!(col.name),
            col.load
                .as_deref()
                .map_or(Value::Null, |l| json!(load_text(l))),
            col.rows.map_or(Value::Null, |r| json!(r)),
        ]);
    }
    s.tables.push(c);

    let mut n = MonitorTable::new(
        "nodes",
        "Componentes",
        &[
            "componente",
            "tipo",
            "dirección",
            "CPU (%)",
            "memoria",
            "versión",
            "error",
        ],
    );
    for node in all_nodes.iter().take(MAX_ROWS) {
        let hw = node.get("hardware_infos");
        n.rows.push(vec![
            text(node.get("name")),
            text(node.get("type")),
            text(hw.and_then(|h| h.get("ip"))),
            num(hw.and_then(|h| h.get("cpu_core_usage")))
                .map_or(Value::Null, |v| json!((v * 10.0).round() / 10.0)),
            text(hw.and_then(|h| h.get("memory_usage"))),
            text(node.at(&["system_info", "build_version"])),
            text(node.get("error_reason")),
        ]);
    }
    s.tables.push(n);

    let mut cl = MonitorTable::new(
        "clients",
        "Clientes conectados",
        &[
            "SDK",
            "versión",
            "usuario",
            "equipo",
            "hora del cliente",
            "última actividad",
        ],
    );
    for client in i
        .clients
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .take(MAX_ROWS)
    {
        cl.rows.push(vec![
            text(client.get("sdk_type")),
            text(client.get("sdk_version")),
            text(client.get("user")),
            text(client.get("host")),
            text(client.get("local_time")),
            text(client.at(&["reserved", "last_active_time"])),
        ]);
    }
    s.tables.push(cl);

    let mut r = MonitorTable::new(
        "requests",
        "Pedidos por tipo",
        &["pedido", "cantidad", "fallidos", "promedio (ms)"],
    );
    let counts = prom::by_label(
        &m.iter()
            .filter(|x| x.label("status") == Some("total"))
            .cloned()
            .collect::<Vec<_>>(),
        "milvus_proxy_req_count",
        "function_name",
    );
    let fails = prom::by_label(
        &m.iter()
            .filter(|x| x.label("status") == Some("fail"))
            .cloned()
            .collect::<Vec<_>>(),
        "milvus_proxy_req_count",
        "function_name",
    );
    let lat_sum = prom::by_label(m, "milvus_proxy_req_latency_sum", "function_name");
    let lat_count = prom::by_label(m, "milvus_proxy_req_latency_count", "function_name");
    let get = |v: &[(String, f64)], k: &str| v.iter().find(|(n, _)| n == k).map(|(_, x)| *x);
    let mut counts = counts;
    counts.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (f, count) in counts.into_iter().take(MAX_ROWS) {
        let avg = get(&lat_sum, &f)
            .zip(get(&lat_count, &f).filter(|c| *c > 0.0))
            .map(|(s, c)| json!((s / c * 100.0).round() / 100.0));
        r.rows.push(vec![
            json!(f),
            json!(count as u64),
            json!(get(&fails, &f).unwrap_or(0.0) as u64),
            avg.unwrap_or(Value::Null),
        ]);
    }
    s.tables.push(r);
    s
}

/// A load state as the tables say it.
pub fn load_text(state: &str) -> &str {
    match state {
        "LoadStateLoaded" => "cargada",
        "LoadStateLoading" => "cargando",
        "LoadStateNotLoad" => "sin cargar",
        "LoadStateNotExist" => "no existe",
        other => other,
    }
}

/// Now, Unix milliseconds.
pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl crate::MilvusSession {
    /// `quotacenter/describe`'s data: a JSON text in a string.
    pub(crate) async fn quota(&self) -> dbine_driver::Result<J> {
        let data = self
            .data("quotacenter/describe", &J::Obj(Vec::new()))
            .await?;
        Ok(match &data {
            J::Str(t) => J::parse(t).unwrap_or(J::Null),
            _ => data,
        })
    }

    /// Every database's collections, by database and name; `None` when a
    /// database's list was refused.
    pub(crate) async fn every_collection(&self) -> (Vec<(String, String)>, Option<usize>) {
        let dbs = match self.names("databases/list", &J::Obj(Vec::new())).await {
            Ok(d) if !d.is_empty() => d,
            _ => vec![self.database.clone()],
        };
        let count = dbs.len();
        let mut out = Vec::new();
        for db in dbs {
            let Ok(answer) = self
                .send(&format!("{}/collections/list", crate::PREFIX), "{}", &db)
                .await
            else {
                continue;
            };
            let mut names: Vec<String> = answer
                .get("data")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .map(J::text)
                .collect();
            names.sort_by_key(|n| n.to_lowercase());
            out.extend(names.into_iter().map(|n| (db.clone(), n)));
        }
        (out, Some(count))
    }

    /// A collection's load state and entities, in database `db`.
    pub(crate) async fn collection_row(&self, db: &str, name: &str) -> CollectionRow {
        let body = crate::named(name).compact();
        let describe = self
            .send(
                &format!("{}/collections/describe", crate::PREFIX),
                &body,
                db,
            )
            .await
            .ok();
        let stats = self
            .send(
                &format!("{}/collections/get_stats", crate::PREFIX),
                &body,
                db,
            )
            .await
            .ok();
        CollectionRow {
            database: db.to_string(),
            name: name.to_string(),
            load: describe
                .as_ref()
                .and_then(|d| d.at(&["data", "load"]))
                .and_then(J::as_str)
                .map(str::to_string),
            rows: stats
                .as_ref()
                .and_then(|s| num(s.at(&["data", "rowCount"])))
                .map(|r| r as u64),
        }
    }

    pub(crate) async fn monitor_snapshot(&self) -> dbine_driver::Result<MonitorSnapshot> {
        let mut refused = Vec::new();
        let quota = match self.quota().await {
            Ok(q) => Some(q),
            Err(e) => {
                refused.push(format!("quotacenter/describe ({e})"));
                None
            }
        };
        let (all, databases) = self.every_collection().await;
        let mut collections = Vec::new();
        for (db, name) in all.iter().take(MAX_COLLECTIONS) {
            collections.push(self.collection_row(db, name).await);
        }
        let (metrics, cluster, clients) = if self.admin.is_some() {
            let metrics = match self.admin_metrics().await {
                Ok(m) => Some(m),
                Err(e) => {
                    refused.push(format!("/metrics ({e})"));
                    None
                }
            };
            (
                metrics,
                self.admin_json("_cluster/info").await.ok(),
                self.admin_json("_cluster/clients").await.ok(),
            )
        } else {
            (None, None, None)
        };
        let mut s = build(
            &self.version,
            &Inputs {
                quota: quota.as_ref(),
                metrics: metrics.as_deref(),
                cluster: cluster.as_ref(),
                clients: clients.as_ref(),
                collections: &collections,
                total_collections: Some(all.len()),
                databases,
                now_ms: now_ms(),
            },
        );
        if self.admin.is_none() {
            s.notes.push("Sin el puerto de administración (9091) en la conexión, el Monitor muestra solo lo que da la API REST: la máquina, el espacio y las colecciones. Los pedidos, su tiempo, las tareas de fondo, los componentes y los clientes conectados salen de ese puerto.".into());
        }
        if all.len() > MAX_COLLECTIONS {
            s.notes.push(format!(
                "La tabla de colecciones muestra {MAX_COLLECTIONS} de {}, en orden alfabético por base.",
                all.len()
            ));
        }
        if !refused.is_empty() {
            s.notes
                .push(format!("No se pudieron leer: {}.", refused.join("; ")));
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

    pub const QUOTA: &str = r#"{"QueryNodeMetrics":{"1":{"Hms":{"ip":"10.0.0.1:21123","cpu_core_count":4,"cpu_core_usage":25.5,"memory":8000000000,"memory_usage":2000000000,"disk":100,"disk_usage":40},"GrowingSegmentsSize":1200}},
      "ProxyMetrics":{"1":{"Hms":{"ip":"10.0.0.1:19529","cpu_core_count":4,"cpu_core_usage":25.5,"memory":8000000000,"memory_usage":2000000000,"disk":100,"disk_usage":40},"Rms":[{"Label":"DQLSearch","Rate":0}]}},
      "DataCoordMetrics":{"TotalBinlogSize":180965,"CollectionBinlogSize":{"1":180965}}}"#;

    pub const CLUSTER: &str = r#"{"nodes_info":[
      {"identifier":1,"infos":{"has_error":false,"error_reason":"","name":"proxy1","type":"proxy",
        "hardware_infos":{"ip":"10.0.0.1:19529","cpu_core_count":4,"cpu_core_usage":12.34,"memory":8000000000,"memory_usage":3000000000,"disk":100,"disk_usage":50},
        "system_info":{"deploy_mode":"STANDALONE","build_version":"2.6-20261106-72b062dd99","build_time":"Fri Nov  6 08:55:57 UTC 2026"},
        "created_time":"2026-11-28 21:00:00.528942925 +0000 UTC m=+1.500772893"}},
      {"identifier":1,"infos":{"name":"querynode1","type":"querynode","hardware_infos":{"ip":"10.0.0.1:21123","cpu_core_usage":0,"memory_usage":1},"system_info":{"build_version":"2.6-20261106-72b062dd99"}}}]}"#;

    const METRICS: &str = r#"go_goroutines 599
go_memstats_heap_inuse_bytes 1.15e+08
milvus_datacoord_collection_num 3
milvus_datacoord_stored_rows_num{collection_name="a",db_name="default",segment_state="Flushed"} 3000
milvus_datacoord_stored_rows_num{collection_name="b",db_name="x",segment_state="Flushed"} 7
milvus_datacoord_stored_index_files_size{collection_id="1"} 509612
milvus_datacoord_segment_num{segment_state="Dropped"} 44
milvus_datacoord_segment_num{segment_state="Flushed"} 2
milvus_datacoord_segment_num{segment_state="Growing"} 1
milvus_proxy_req_count{function_name="Search",status="total"} 10
milvus_proxy_req_count{function_name="Search",status="success"} 9
milvus_proxy_req_count{function_name="Search",status="fail"} 1
milvus_proxy_req_count{function_name="ShowCollections",status="total"} 30
milvus_proxy_req_count{function_name="ShowCollections",status="success"} 30
milvus_proxy_req_latency_sum{function_name="Search",node_id="1"} 50
milvus_proxy_req_latency_count{function_name="Search",node_id="1"} 10
milvus_proxy_req_latency_sum{function_name="ShowCollections",node_id="1"} 30
milvus_proxy_req_latency_count{function_name="ShowCollections",node_id="1"} 30
milvus_proxy_rate_limit_req_count{msg_type="DQLSearch",status="total"} 10
milvus_proxy_rate_limit_req_count{msg_type="DQLSearch",status="success"} 9
milvus_proxy_rate_limit_req_count{msg_type="DQLSearch",status="fail"} 1
milvus_proxy_rate_limit_req_count{msg_type="DMLInsert",status="total"} 4
milvus_datacoord_task_count{task_state="JobStateInProgress",task_type="JobTypeIndexJob"} 2
milvus_datacoord_task_count{task_state="JobStateFailed",task_type="JobTypeIndexJob"} 1
milvus_datacoord_task_count{task_state="JobStateInProgress",task_type="JobTypeStatsJob"} 5
milvus_datacoord_compaction_task_num{status="executing"} 2
milvus_datacoord_compaction_task_num{status="executing",node_id="1"} -2
milvus_datacoord_compaction_task_num{status="pending"} 1
milvus_datacoord_import_jobs{import_state="Importing"} 1
milvus_datacoord_import_jobs{import_state="Completed"} 4
"#;

    fn metric<'a>(s: &'a MonitorSnapshot, key: &str) -> &'a Metric {
        s.metrics.iter().find(|m| m.key == key).unwrap_or_else(|| {
            panic!(
                "no metric {key}: {:?}",
                s.metrics.iter().map(|m| &m.key).collect::<Vec<_>>()
            )
        })
    }

    fn table<'a>(s: &'a MonitorSnapshot, key: &str) -> &'a MonitorTable {
        s.tables.iter().find(|t| t.key == key).unwrap()
    }

    fn now() -> i64 {
        node_time("2026-11-28 22:00:00").unwrap()
    }

    fn rows() -> Vec<CollectionRow> {
        vec![
            CollectionRow {
                database: "default".into(),
                name: "a".into(),
                load: Some("LoadStateLoaded".into()),
                rows: Some(3000),
            },
            CollectionRow {
                database: "x".into(),
                name: "b".into(),
                load: Some("LoadStateNotLoad".into()),
                rows: Some(7),
            },
        ]
    }

    #[test]
    fn from_the_rest_api_alone() {
        let q = j(QUOTA);
        let cols = rows();
        let s = build(
            "Milvus 2.6.27",
            &Inputs {
                quota: Some(&q),
                collections: &cols,
                total_collections: Some(2),
                databases: Some(2),
                now_ms: now(),
                ..Default::default()
            },
        );
        assert_eq!(metric(&s, "cpu").value, Some(25.5));
        let mem = metric(&s, "mem_used");
        assert_eq!((mem.value, mem.max), (Some(2e9), Some(8e9)));
        // Disk in GB.
        let disk = metric(&s, "disk");
        assert_eq!((disk.value, disk.max), (Some(40e9), Some(100e9)));
        assert_eq!(metric(&s, "binlog_bytes").value, Some(180_965.0));
        assert_eq!(metric(&s, "growing_bytes").value, Some(1200.0));
        assert_eq!(metric(&s, "databases").value, Some(2.0));
        assert_eq!(metric(&s, "collections").value, Some(2.0));
        assert_eq!(metric(&s, "loaded").value, Some(1.0));
        assert_eq!(metric(&s, "entities").value, Some(3007.0));
        // No management port: no request counters.
        assert!(!s.metrics.iter().any(|m| m.key == "requests"));
        assert_eq!(metric(&s, "uptime").value, None);
        let c = table(&s, "collections");
        assert_eq!(
            c.rows[1],
            vec![json!("x"), json!("b"), json!("sin cargar"), json!(7)]
        );
        assert!(s
            .metrics
            .iter()
            .all(|m| m.help.is_some() && m.source.is_some()));
        let info = |k: &str| s.info.iter().find(|(l, _)| l == k).map(|(_, v)| v.clone());
        assert_eq!(info("Núcleos").as_deref(), Some("4"));
        // A partial read counts no total.
        let s = build(
            "Milvus",
            &Inputs {
                quota: Some(&q),
                collections: &cols,
                total_collections: Some(90),
                ..Default::default()
            },
        );
        assert_eq!(metric(&s, "loaded").value, None);
        assert_eq!(metric(&s, "entities").value, None);
    }

    #[test]
    fn with_the_management_port() {
        let q = j(QUOTA);
        let m = prom::parse(METRICS);
        let cl = j(CLUSTER);
        let clients = j(
            r#"[{"sdk_type":"Python","sdk_version":"2.6.2","local_time":"2026-11-28 21:59:00","user":"root","host":"10.0.0.9","reserved":{"last_active_time":"2026-11-28 21:59:30"}}]"#,
        );
        let s = build(
            "Milvus 2.6.27",
            &Inputs {
                quota: Some(&q),
                metrics: Some(&m),
                cluster: Some(&cl),
                clients: Some(&clients),
                collections: &rows(),
                total_collections: Some(2),
                databases: Some(2),
                now_ms: now(),
            },
        );
        // The cluster's proxy over the quota center.
        assert_eq!(metric(&s, "cpu").value, Some(12.34));
        assert_eq!(metric(&s, "mem_used").value, Some(3e9));
        assert_eq!(metric(&s, "go_heap").value, Some(1.15e8));
        assert_eq!(metric(&s, "collections").value, Some(3.0));
        assert_eq!(metric(&s, "entities").value, Some(3007.0));
        assert_eq!(metric(&s, "index_bytes").value, Some(509_612.0));
        assert_eq!(metric(&s, "segments").value, Some(3.0));
        let req = metric(&s, "requests");
        assert!(req.counter);
        assert_eq!(req.value, Some(40.0));
        assert_eq!(metric(&s, "request_failures").value, Some(1.0));
        assert_eq!(metric(&s, "request_time").value, Some(2.0));
        assert_eq!(metric(&s, "searches").value, Some(10.0));
        assert_eq!(metric(&s, "inserts").value, Some(4.0));
        assert_eq!(metric(&s, "rate_limited").value, Some(1.0));
        assert_eq!(metric(&s, "index_builds").value, Some(2.0));
        assert_eq!(metric(&s, "index_failures").value, Some(1.0));
        assert_eq!(metric(&s, "compactions").value, Some(1.0));
        assert_eq!(metric(&s, "imports").value, Some(1.0));
        assert_eq!(metric(&s, "goroutines").value, Some(599.0));
        assert_eq!(metric(&s, "uptime").value, Some(3600.0));
        assert_eq!(metric(&s, "nodes").value, Some(2.0));
        assert!(s
            .metrics
            .iter()
            .all(|m| m.help.is_some() && m.source.is_some()));
        let n = table(&s, "nodes");
        assert_eq!(n.rows.len(), 2);
        assert_eq!(n.rows[0][0], json!("proxy1"));
        assert_eq!(n.rows[0][3], json!(12.3));
        assert_eq!(n.rows[0][5], json!("2.6-20261106-72b062dd99"));
        let c = table(&s, "clients");
        assert_eq!(c.rows[0][0], json!("Python"));
        assert_eq!(c.rows[0][5], json!("2026-11-28 21:59:30"));
        // Most frequent first, with the failures and the average.
        let r = table(&s, "requests");
        assert_eq!(
            r.rows[0],
            vec![json!("ShowCollections"), json!(30), json!(0), json!(1.0)]
        );
        assert_eq!(
            r.rows[1],
            vec![json!("Search"), json!(10), json!(1), json!(5.0)]
        );
        let info = |k: &str| s.info.iter().find(|(l, _)| l == k).map(|(_, v)| v.clone());
        assert_eq!(info("Modo").as_deref(), Some("STANDALONE"));
        assert_eq!(info("Inicio").as_deref(), Some("2026-11-28 21:00:00 UTC"));
    }

    #[test]
    fn node_times() {
        assert_eq!(
            node_time("2026-11-28 22:00:00.1 +0000 UTC m=+1.5"),
            node_time("2026-11-28 22:00:00")
        );
        assert_eq!(node_time("ayer"), None);
    }
}
