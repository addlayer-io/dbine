//! `Session::monitor` for Chroma, from what its API gives: the heartbeat's
//! round trip, the healthcheck (executor and log client ready), the
//! pre-flight checks (the largest batch, base64), the key's identity, the
//! tenant's databases and, for the connection's database, its collections
//! with their counts and settings and, when the server reports it (Chroma
//! Cloud), how much of each is still unindexed (`indexing_status`): the
//! figure and its column appear only then. Chroma has no `/metrics` and no
//! telemetry: there is no CPU, memory or connection figure to show, and a
//! note says so.

use crate::server::{CloudReads, Listed};
use crate::ChromaSession;
use dbine_driver::monitor::{Metric, MetricUnit, MonitorSnapshot, MonitorTable};
use dbine_driver::Result;
use dbine_driver_elasticsearch::json::J;

/// Rows the collections' table keeps.
pub const MAX_ROWS: usize = 200;
/// Collections whose records are counted on every refresh, at most.
pub const MAX_COUNTED: usize = 20;

/// What the monitor read, each `None` when the server refused it.
#[derive(Default)]
pub struct Inputs<'a> {
    pub version: &'a str,
    pub tenant: &'a str,
    pub database: &'a str,
    pub heartbeat_ms: Option<f64>,
    /// `GET /api/v2/healthcheck`.
    pub health: Option<&'a J>,
    /// `GET /api/v2/pre-flight-checks`.
    pub preflight: Option<&'a J>,
    /// `GET /api/v2/auth/identity`.
    pub identity: Option<&'a J>,
    /// The tenant's databases.
    pub databases: Option<usize>,
    /// `collections_count` of the database.
    pub total_collections: Option<u64>,
    /// Its collections, the first [`MAX_COUNTED`] counted.
    pub collections: &'a [Listed],
    pub cloud: Option<&'a CloudReads>,
    /// What couldn't be read, `path (error)`.
    pub refused: &'a [String],
}

fn ready(v: Option<&J>) -> Option<String> {
    v.and_then(J::as_bool).map(|ok| {
        if ok {
            "listo".to_string()
        } else {
            "no está listo".to_string()
        }
    })
}

/// A number of `v`.
fn num(v: Option<&J>) -> Option<f64> {
    match v? {
        J::Num(n) => n.as_f64(),
        _ => None,
    }
}

/// A collection's index and its space: `hnsw` or `spann` (Chroma Cloud).
pub fn index_of(info: &J) -> (Option<&'static str>, Option<String>) {
    let config = info.get("configuration_json");
    let set = |k: &str| {
        config
            .and_then(|c| c.get(k))
            .filter(|v| v.as_obj().is_some())
    };
    match (set("hnsw"), set("spann")) {
        (_, Some(s)) => (Some("spann"), s.get("space").map(J::text)),
        (Some(h), None) => (Some("hnsw"), h.get("space").map(J::text)),
        (None, None) => (None, None),
    }
}

fn cell(v: Option<serde_json::Value>) -> serde_json::Value {
    v.unwrap_or(serde_json::Value::Null)
}

pub fn build(i: &Inputs) -> MonitorSnapshot {
    let mut s = MonitorSnapshot::default();

    // Facts.
    s.info
        .push(("Versión de la API".into(), i.version.to_string()));
    s.info.push(("Tenant".into(), i.tenant.to_string()));
    s.info
        .push(("Base de datos".into(), i.database.to_string()));
    if let Some(v) = ready(i.health.and_then(|h| h.get("is_executor_ready"))) {
        s.info.push(("Ejecutor".into(), v));
    }
    if let Some(v) = ready(i.health.and_then(|h| h.get("is_log_client_ready"))) {
        s.info.push(("Registro de escrituras".into(), v));
    }
    if let Some(n) = i.preflight.and_then(|p| p.get("max_batch_size")) {
        s.info
            .push(("Registros por pedido, como máximo".into(), n.text()));
    }
    if let Some(b) = i
        .preflight
        .and_then(|p| p.get("supports_base64_encoding"))
        .and_then(J::as_bool)
    {
        s.info.push((
            "Embeddings en base64".into(),
            if b { "sí" } else { "no" }.into(),
        ));
    }
    if let Some(u) = i
        .identity
        .and_then(|w| w.get("user_id"))
        .and_then(J::as_str)
        .filter(|u| !u.is_empty())
    {
        s.info.push(("Usuario de la clave".into(), u.to_string()));
    }
    if let Some(dbs) = i
        .identity
        .and_then(|w| w.get("databases"))
        .and_then(J::as_arr)
    {
        let names: Vec<String> = dbs.iter().map(J::text).collect();
        s.info.push(("Bases de la clave".into(), names.join(", ")));
    }

    // Activity.
    s.metrics.push(
        Metric::new(
            "heartbeat_ms",
            "Latencia del servidor",
            "Actividad",
            MetricUnit::Millis,
            i.heartbeat_ms,
        )
        .help("Lo que tarda Chroma en contestar el heartbeat, ida y vuelta desde DBine: la red más el servidor. Si sube y se queda alto, el servidor está ocupado o la red, lenta.")
        .source("GET /api/v2/heartbeat: tiempo de ida y vuelta"),
    );

    // Storage.
    s.metrics.push(
        Metric::new(
            "collections",
            "Colecciones",
            "Almacenamiento",
            MetricUnit::Count,
            i.total_collections.map(|n| n as f64),
        )
        .help("Colecciones de la base de la conexión.")
        .source("GET /api/v2/tenants/<tenant>/databases/<base>/collections_count"),
    );
    let counted: Vec<u64> = i.collections.iter().filter_map(|c| c.count).collect();
    s.metrics.push(
        Metric::new(
            "records",
            "Registros",
            "Almacenamiento",
            MetricUnit::Count,
            (!counted.is_empty()).then(|| counted.iter().sum::<u64>() as f64),
        )
        .help("Registros de las colecciones de la base: la suma de lo que cuenta cada una.")
        .source("GET …/collections/<id>/count de cada colección"),
    );
    s.metrics.push(
        Metric::new(
            "databases",
            "Bases de datos",
            "Almacenamiento",
            MetricUnit::Count,
            i.databases.map(|n| n as f64),
        )
        .help("Bases de datos del tenant de la conexión.")
        .source("GET /api/v2/tenants/<tenant>/databases"),
    );

    // Chroma Cloud: what its indexes have yet to take in.
    let unindexed = |name: &str| {
        i.cloud.and_then(|c| {
            c.indexing
                .iter()
                .find(|(n, _)| n == name)
                .and_then(|(_, st)| st.get("num_unindexed_ops").and_then(J::as_u64))
        })
    };
    let indexing = i.cloud.map(|c| c.indexing.as_slice()).unwrap_or_default();
    if !indexing.is_empty() {
        let total: f64 = indexing
            .iter()
            .filter_map(|(_, st)| num(st.get("num_unindexed_ops")))
            .sum();
        s.metrics.push(
            Metric::new(
                "unindexed_ops",
                "Operaciones sin indexar",
                "Índices",
                MetricUnit::Count,
                Some(total),
            )
            .help("Escrituras que Chroma Cloud todavía no pasó a los índices: las búsquedas las recorren una por una hasta que entran. Si crece sin parar, el indexado no da abasto.")
            .source("GET …/collections/<id>/indexing_status: num_unindexed_ops"),
        );
    }

    // The collections; what is left to index only where the server says.
    // (The columns stay one literal list: the translation catalog reads
    // them from it.)
    let mut t = MonitorTable::new(
        "collections",
        "Colecciones",
        &[
            "colección",
            "registros",
            "dimensión",
            "índice",
            "distancia",
            "sin indexar",
        ],
    );
    if indexing.is_empty() {
        t.columns.pop();
    }
    for c in i.collections.iter().take(MAX_ROWS) {
        let (index, space) = index_of(&c.info);
        let mut row = vec![
            serde_json::Value::String(c.name.clone()),
            cell(c.count.map(serde_json::Value::from)),
            cell(c.dimension().map(serde_json::Value::from)),
            cell(index.map(serde_json::Value::from)),
            cell(space.map(serde_json::Value::from)),
        ];
        if !indexing.is_empty() {
            row.push(cell(unindexed(&c.name).map(serde_json::Value::from)));
        }
        t.rows.push(row);
    }
    s.tables.push(t);

    s.notes.push(
        "Chroma no tiene métricas del proceso ni telemetría (no expone /metrics): no hay CPU, memoria, conexiones ni pedidos por segundo que mostrar."
            .into(),
    );
    let total = i
        .total_collections
        .map(|n| n as usize)
        .unwrap_or(i.collections.len())
        .max(i.collections.len());
    if total > MAX_COUNTED {
        s.notes.push(format!(
            "Se cuentan los registros de {MAX_COUNTED} de {total} colecciones."
        ));
    }
    if i.collections.len() > MAX_ROWS {
        s.notes.push(format!(
            "La tabla de colecciones muestra {MAX_ROWS} de {}.",
            i.collections.len()
        ));
    }
    if !i.refused.is_empty() {
        s.notes
            .push(format!("No se pudieron leer: {}.", i.refused.join("; ")));
    }
    s
}

impl ChromaSession {
    pub(crate) async fn monitor_snapshot(&self) -> Result<MonitorSnapshot> {
        let mut refused = Vec::new();
        let mut read = |path: &str, r: Result<J>| match r {
            Ok(j) => Some(j),
            Err(e) => {
                refused.push(format!("{path} ({e})"));
                None
            }
        };
        let api = crate::paths::API;
        let heartbeat_ms = self.heartbeat_ms().await.ok();
        // The healthcheck answers 503 with its findings when not ready.
        let health = match self.raw_get(&format!("{api}/healthcheck")).await {
            Ok((_, j @ J::Obj(_))) => Some(j),
            Ok((status, _)) => read(
                "/api/v2/healthcheck",
                Err(dbine_driver::Error::Query(format!("HTTP {status}"))),
            ),
            Err(e) => read("/api/v2/healthcheck", Err(e)),
        };
        let preflight = read(
            "/api/v2/pre-flight-checks",
            self.call("GET", &format!("{api}/pre-flight-checks"), None)
                .await,
        );
        let identity = read(
            "/api/v2/auth/identity",
            self.call("GET", &format!("{api}/auth/identity"), None)
                .await,
        );
        let databases = self.list_databases_of_tenant().await.ok().map(|d| d.len());
        let total = self.collections_count(&self.database).await.ok();
        let mut collections = match self.listed(&self.database).await {
            Ok(l) => l,
            Err(e) => {
                refused.push(format!("{} ({e})", self.collections()));
                Vec::new()
            }
        };
        self.count_some(&self.database, &mut collections, MAX_COUNTED)
            .await;
        let cloud = self
            .cloud_reads(&self.database, &collections, MAX_COUNTED)
            .await;
        Ok(build(&Inputs {
            version: &self.version,
            tenant: &self.tenant,
            database: &self.database,
            heartbeat_ms,
            health: health.as_ref(),
            preflight: preflight.as_ref(),
            identity: identity.as_ref(),
            databases,
            total_collections: total,
            collections: &collections,
            cloud: Some(&cloud),
            refused: &refused,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn listed(name: &str, info: &str, count: Option<u64>) -> Listed {
        Listed {
            name: name.into(),
            info: j(info),
            count,
        }
    }

    fn metric<'a>(s: &'a MonitorSnapshot, key: &str) -> &'a Metric {
        s.metrics
            .iter()
            .find(|m| m.key == key)
            .unwrap_or_else(|| panic!("no metric {key}"))
    }

    fn info<'a>(s: &'a MonitorSnapshot, label: &str) -> Option<&'a str> {
        s.info
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn what_the_api_gives_and_what_it_doesnt() {
        let list = [
            listed(
                "docs",
                r#"{"id":"1","name":"docs","dimension":3,"configuration_json":{"hnsw":{"space":"cosine"},"spann":null}}"#,
                Some(7),
            ),
            listed(
                "empty",
                r#"{"id":"2","name":"empty","dimension":null,"configuration_json":{"hnsw":null,"spann":{"space":"ip"}}}"#,
                Some(0),
            ),
            listed("big", r#"{"id":"3","name":"big"}"#, None),
        ];
        let health = j(r#"{"is_executor_ready":true,"is_log_client_ready":false}"#);
        let pre = j(r#"{"max_batch_size":5461,"supports_base64_encoding":true}"#);
        let who = j(r#"{"user_id":"","tenant":"default_tenant","databases":["default_database"]}"#);
        let s = build(&Inputs {
            version: "Chroma 1.0.0",
            tenant: "default_tenant",
            database: "default_database",
            heartbeat_ms: Some(1.5),
            health: Some(&health),
            preflight: Some(&pre),
            identity: Some(&who),
            databases: Some(2),
            total_collections: Some(25),
            collections: &list,
            cloud: Some(&CloudReads {
                local: true,
                ..Default::default()
            }),
            refused: &[],
        });
        assert_eq!(metric(&s, "heartbeat_ms").value, Some(1.5));
        assert_eq!(metric(&s, "heartbeat_ms").unit, MetricUnit::Millis);
        assert_eq!(metric(&s, "collections").value, Some(25.0));
        assert_eq!(metric(&s, "databases").value, Some(2.0));
        // The records counted: those of the collections read.
        assert_eq!(metric(&s, "records").value, Some(7.0));
        assert!(s
            .metrics
            .iter()
            .all(|m| m.help.is_some() && m.source.is_some()));
        // No unindexed figure, column or note where the server has none.
        assert!(!s.metrics.iter().any(|m| m.key == "unindexed_ops"));
        assert_eq!(info(&s, "Versión de la API"), Some("Chroma 1.0.0"));
        assert_eq!(info(&s, "Tenant"), Some("default_tenant"));
        assert_eq!(info(&s, "Ejecutor"), Some("listo"));
        assert_eq!(info(&s, "Registro de escrituras"), Some("no está listo"));
        assert_eq!(info(&s, "Registros por pedido, como máximo"), Some("5461"));
        assert_eq!(info(&s, "Embeddings en base64"), Some("sí"));
        assert_eq!(info(&s, "Bases de la clave"), Some("default_database"));
        assert_eq!(info(&s, "Usuario de la clave"), None);
        let t = &s.tables[0];
        assert_eq!(t.key, "collections");
        assert_eq!(
            t.columns,
            ["colección", "registros", "dimensión", "índice", "distancia"]
        );
        assert_eq!(
            t.rows[0],
            [
                serde_json::json!("docs"),
                serde_json::json!(7),
                serde_json::json!(3),
                serde_json::json!("hnsw"),
                serde_json::json!("cosine"),
            ]
        );
        assert_eq!(t.rows[1][3], "spann");
        assert_eq!(t.rows[1][4], "ip");
        assert!(t.rows[2][1].is_null() && t.rows[2][2].is_null());
        // What Chroma doesn't report, and what was left out, said.
        assert!(
            s.notes.iter().any(|n| n.contains("/metrics")),
            "{:?}",
            s.notes
        );
        assert!(!s.notes.iter().any(|n| n.contains("indexing_status")));
        assert!(!s.notes.iter().any(|n| n.contains("Chroma Cloud")));
        assert!(
            s.notes.iter().any(|n| n.contains("20 de 25")),
            "{:?}",
            s.notes
        );
    }

    #[test]
    fn chroma_cloud_says_what_is_left_to_index() {
        let list = [listed(
            "docs",
            r#"{"id":"1","name":"docs","dimension":3}"#,
            Some(10),
        )];
        let cloud = CloudReads {
            indexing: vec![(
                "docs".into(),
                j(
                    r#"{"op_indexing_progress":0.75,"num_unindexed_ops":4,"num_indexed_ops":12,"total_ops":16}"#,
                ),
            )],
            ..Default::default()
        };
        let who = j(r#"{"user_id":"u-1","tenant":"acme","databases":["*"]}"#);
        let s = build(&Inputs {
            version: "Chroma 1.0.0",
            tenant: "acme",
            database: "prod",
            identity: Some(&who),
            total_collections: Some(1),
            collections: &list,
            cloud: Some(&cloud),
            refused: &["/api/v2/healthcheck (boom)".to_string()],
            ..Default::default()
        });
        assert_eq!(metric(&s, "unindexed_ops").value, Some(4.0));
        assert_eq!(s.tables[0].columns[5], "sin indexar");
        assert_eq!(s.tables[0].rows[0][5], serde_json::json!(4));
        assert_eq!(info(&s, "Usuario de la clave"), Some("u-1"));
        assert!(!s.notes.iter().any(|n| n.contains("indexing_status")));
        assert!(
            s.notes.iter().any(|n| n.contains("healthcheck")),
            "{:?}",
            s.notes
        );
        // A heartbeat that didn't answer has no value.
        assert_eq!(metric(&s, "heartbeat_ms").value, None);
    }
}
