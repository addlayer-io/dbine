//! `Session::monitor` for Pinecone: what the project's indexes report about
//! themselves. Each index's description (`GET /indexes`: its state, where
//! it runs, its read capacity) and its stats (`POST /describe_index_stats`
//! on its host: records per namespace, how full a pod index is, how full
//! dedicated read nodes are). Pinecone's API gives no CPU, memory, latency
//! or request rates: those are the project's Prometheus metrics, whose
//! scrape targets DBine finds (`GET /prometheus/projects/<id>/metrics/discover`)
//! when the connection gives the project's id.

use crate::index::{seg, Deployment, IndexInfo, DEFAULT_NAMESPACE};
use crate::PineconeSession;
use dbine_driver::monitor::{Metric, MetricUnit, MonitorSnapshot, MonitorTable};
use dbine_driver::Result;
use dbine_driver_elasticsearch::json::J;
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;

/// What the monitor read.
pub struct Inputs<'a> {
    /// What `server_version` says.
    pub version: &'a str,
    /// The control plane's URL.
    pub control: &'a str,
    pub project_id: Option<&'a str>,
    pub indexes: &'a [Arc<IndexInfo>],
    /// `(index, its describe_index_stats)`, for the indexes that answered.
    pub stats: &'a [(String, J)],
    /// The Prometheus scrape targets, when they were read.
    pub targets: Option<&'a J>,
    /// What couldn't be read, already in Spanish.
    pub notes: Vec<String>,
}

/// Rows a table keeps.
const MAX_ROWS: usize = 200;

const STATS: &str = "POST /describe_index_stats";

/// The deployment as the table shows it.
fn deployment(i: &IndexInfo) -> &'static str {
    match i.deployment {
        Deployment::Serverless => "serverless",
        Deployment::Pod => "pods",
        Deployment::Byoc => "BYOC",
        Deployment::Unknown => "",
    }
}

/// The read capacity's mode and state (`Dedicated, Ready`).
pub fn read_capacity(i: &IndexInfo) -> Option<String> {
    let rc = i.spec()?.get("read_capacity")?;
    let mode = rc.get("mode").map(J::text).unwrap_or_default();
    match rc.at(&["status", "state"]).map(J::text) {
        Some(s) if !s.is_empty() => Some(format!("{mode}, {s}")),
        _ => Some(mode).filter(|m| !m.is_empty()),
    }
}

pub fn num(j: &J, key: &str) -> Option<f64> {
    match j.get(key)? {
        J::Num(n) => n.as_f64(),
        J::Str(s) => s.parse().ok(),
        _ => None,
    }
}

/// The namespaces of a stats answer, `__default__` for `""`.
pub fn namespaces(stats: &J) -> Vec<(String, u64)> {
    stats
        .get("namespaces")
        .and_then(J::as_obj)
        .map(|o| {
            o.iter()
                .map(|(n, v)| {
                    let name = if n.is_empty() {
                        DEFAULT_NAMESPACE.to_string()
                    } else {
                        n.clone()
                    };
                    (name, v.get("vectorCount").and_then(J::as_u64).unwrap_or(0))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn build(i: Inputs) -> MonitorSnapshot {
    let mut s = MonitorSnapshot::default();
    s.info.push(("Versión".into(), i.version.to_string()));
    s.info
        .push(("Plano de control".into(), i.control.to_string()));
    if let Some(p) = i.project_id {
        s.info.push(("Proyecto".into(), p.to_string()));
    }
    let stats_of = |name: &str| i.stats.iter().find(|(n, _)| n == name).map(|(_, j)| j);

    let not_ready = i.indexes.iter().filter(|x| !x.ready).count();
    let records: u64 = i
        .stats
        .iter()
        .filter_map(|(_, j)| j.get("totalVectorCount").and_then(J::as_u64))
        .sum();
    let mut all_ns: Vec<String> = i
        .stats
        .iter()
        .flat_map(|(_, j)| namespaces(j).into_iter().map(|(n, _)| n))
        .collect();
    all_ns.sort();
    all_ns.dedup();
    let max_of = |key: &str, pods: bool| -> Option<f64> {
        i.indexes
            .iter()
            .filter(|x| (x.deployment == Deployment::Pod) == pods)
            .filter_map(|x| stats_of(&x.name).and_then(|j| num(j, key)))
            .map(|f| (f * 10_000.0).round() / 100.0)
            .reduce(f64::max)
    };
    s.metrics.push(
        Metric::new(
            "indexes",
            "Índices",
            "Índices",
            MetricUnit::Count,
            Some(i.indexes.len() as f64),
        )
        .help("Los índices del proyecto que ve la clave de API.")
        .source("GET /indexes"),
    );
    s.metrics.push(
        Metric::new(
            "indexes_not_ready",
            "Índices que no están listos",
            "Índices",
            MetricUnit::Count,
            Some(not_ready as f64),
        )
        .help("Índices que se están creando, cambiando de tamaño o borrando: mientras tanto, Pinecone no atiende sus registros.")
        .source("GET /indexes: status.ready"),
    );
    s.metrics.push(
        Metric::new(
            "records",
            "Registros",
            "Datos",
            MetricUnit::Count,
            Some(records as f64),
        )
        .help("Los registros de todos los índices, en todos sus namespaces.")
        .source(&format!("{STATS}: totalVectorCount")),
    );
    s.metrics.push(
        Metric::new(
            "namespaces",
            "Namespaces",
            "Datos",
            MetricUnit::Count,
            Some(all_ns.len() as f64),
        )
        .help("Los namespaces distintos entre todos los índices.")
        .source(&format!("{STATS}: namespaces")),
    );
    if let Some(v) = max_of("indexFullness", true) {
        s.metrics.push(
            Metric::new("pod_fullness", "Ocupación del índice de pods más lleno", "Almacenamiento", MetricUnit::Percent, Some(v))
                .max(Some(100.0))
                .help("Cuánto de sus pods usa el índice de pods más lleno. Cerca del 100 %, Pinecone rechaza las escrituras: se agranda el tipo de pod.")
                .source(&format!("{STATS}: indexFullness")),
        );
    }
    if let Some(v) = max_of("memory_fullness", false) {
        s.metrics.push(
            Metric::new("memory_fullness", "Memoria de los nodos de lectura", "Capacidad de lectura", MetricUnit::Percent, Some(v))
                .max(Some(100.0))
                .help("La memoria usada de los nodos de lectura dedicados más llenos. Cerca del 100 %, hacen falta más shards.")
                .source(&format!("{STATS}: memory_fullness")),
        );
    }
    if let Some(v) = max_of("storage_fullness", false) {
        s.metrics.push(
            Metric::new("storage_fullness", "Almacenamiento de los nodos de lectura", "Capacidad de lectura", MetricUnit::Percent, Some(v))
                .max(Some(100.0))
                .help("El disco usado de los nodos de lectura dedicados más llenos. Cerca del 100 %, hacen falta más shards.")
                .source(&format!("{STATS}: storage_fullness")),
        );
    }

    let mut t = MonitorTable::new(
        "indexes",
        "Índices",
        &[
            "Índice",
            "Despliegue",
            "Estado",
            "Dimensión",
            "Métrica",
            "Registros",
            "Namespaces",
            "Ocupación",
            "Capacidad de lectura",
            "Protección contra borrado",
        ],
    );
    let mut sorted: Vec<&Arc<IndexInfo>> = i.indexes.iter().collect();
    sorted.sort_by_key(|x| x.name.to_lowercase());
    for x in sorted.iter().take(MAX_ROWS) {
        let st = stats_of(&x.name);
        let fullness = st
            .filter(|_| x.deployment == Deployment::Pod)
            .and_then(|j| num(j, "indexFullness"))
            .map(|f| json!(format!("{:.0} %", f * 100.0)))
            .unwrap_or(Value::Null);
        t.rows.push(vec![
            json!(x.name),
            json!(deployment(x)),
            json!(x.state),
            x.dimension.map(|d| json!(d)).unwrap_or(Value::Null),
            json!(x.metric),
            st.and_then(|j| j.get("totalVectorCount"))
                .and_then(J::as_u64)
                .map(|n| json!(n))
                .unwrap_or(Value::Null),
            st.map(|j| json!(namespaces(j).len()))
                .unwrap_or(Value::Null),
            fullness,
            read_capacity(x).map(|r| json!(r)).unwrap_or(Value::Null),
            x.raw
                .get("deletion_protection")
                .and_then(J::as_str)
                .map(|d| json!(d))
                .unwrap_or(Value::Null),
        ]);
    }
    s.tables.push(t);

    let mut ns = MonitorTable::new(
        "namespaces",
        "Namespaces",
        &["Índice", "Namespace", "Registros"],
    );
    let mut rows: Vec<(String, String, u64)> = i
        .stats
        .iter()
        .flat_map(|(index, j)| {
            namespaces(j)
                .into_iter()
                .map(move |(n, c)| (index.clone(), n, c))
        })
        .collect();
    rows.sort();
    ns.rows = rows
        .into_iter()
        .take(MAX_ROWS)
        .map(|(a, b, c)| vec![json!(a), json!(b), json!(c)])
        .collect();
    s.tables.push(ns);

    if let Some(targets) = i.targets.and_then(J::as_arr) {
        let mut prom = MonitorTable::new(
            "prometheus",
            "Destinos de Prometheus",
            &["Destino", "Etiquetas"],
        );
        for t in targets {
            let labels = t.get("labels").map(J::compact).unwrap_or_default();
            for url in t.get("targets").and_then(J::as_arr).unwrap_or_default() {
                prom.rows.push(vec![json!(url.text()), json!(labels)]);
            }
        }
        s.tables.push(prom);
    }

    s.notes.extend(i.notes);
    s.notes.push(
        "Pinecone no da por su API el uso de CPU o memoria, las latencias ni los pedidos por segundo: están en las métricas de Prometheus del proyecto."
            .into(),
    );
    if i.project_id.is_none() {
        s.notes.push(
            "Para ver dónde leer las métricas de Prometheus, escribí el ID del proyecto en las opciones avanzadas de la conexión."
                .into(),
        );
    }
    s
}

impl PineconeSession {
    /// The stats of every ready index, read a few at a time; the failures as
    /// notes.
    pub(crate) async fn all_stats(
        &self,
        indexes: &[Arc<IndexInfo>],
    ) -> (Vec<(String, J)>, Vec<String>) {
        let this: &PineconeSession = self;
        let ready: Vec<Arc<IndexInfo>> = indexes.iter().filter(|i| i.ready).cloned().collect();
        let found: Vec<std::result::Result<(String, J), String>> = futures::stream::iter(ready)
            .map(|i| async move {
                match this
                    .data_call(&i, "POST", "/describe_index_stats", Some("{}"))
                    .await
                {
                    Ok(j) => Ok((i.name.clone(), j)),
                    Err(e) => Err(format!("{}: {e}", i.name)),
                }
            })
            .buffer_unordered(crate::PARALLEL)
            .collect()
            .await;
        let (mut ok, mut bad) = (Vec::new(), Vec::new());
        for f in found {
            match f {
                Ok(x) => ok.push(x),
                Err(e) => bad.push(format!("No se pudieron leer las estadísticas de {e}")),
            }
        }
        ok.sort_by(|a, b| a.0.cmp(&b.0));
        bad.sort();
        (ok, bad)
    }

    pub(crate) async fn monitor_snapshot(&self) -> Result<MonitorSnapshot> {
        let indexes = self.list_indexes().await?;
        let (stats, mut notes) = self.all_stats(&indexes).await;
        let targets = match &self.project_id {
            Some(p) => match self
                .control_call(
                    "GET",
                    &format!("/prometheus/projects/{}/metrics/discover", seg(p)),
                    None,
                )
                .await
            {
                Ok(t) => Some(t),
                Err(e) => {
                    notes.push(format!(
                        "No se pudieron leer los destinos de Prometheus del proyecto: {e}"
                    ));
                    None
                }
            },
            None => None,
        };
        Ok(build(Inputs {
            version: &self.version,
            control: &self.control,
            project_id: self.project_id.as_deref(),
            indexes: &indexes,
            stats: &stats,
            targets: targets.as_ref(),
            notes,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn metric(s: &MonitorSnapshot, key: &str) -> Option<f64> {
        s.metrics
            .iter()
            .find(|m| m.key == key)
            .and_then(|m| m.value)
    }

    fn indexes() -> Vec<Arc<IndexInfo>> {
        [
            r#"{"name":"movies","host":"h1","dimension":3,"metric":"cosine","spec":{"serverless":{"cloud":"aws","region":"us-east-1","read_capacity":{"mode":"Dedicated","dedicated":{"node_type":"b1"},"status":{"state":"Ready","current_replicas":1,"current_shards":2}}}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"enabled"}"#,
            r#"{"name":"films","host":"h2","dimension":8,"metric":"dotproduct","spec":{"pod":{"environment":"us-east-1-aws","pod_type":"p1.x1","pods":1}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"disabled"}"#,
            r#"{"name":"new","host":"h3","dimension":8,"metric":"euclidean","spec":{"serverless":{}},"status":{"ready":false,"state":"Initializing"}}"#,
        ]
        .iter()
        .map(|s| Arc::new(IndexInfo::parse(&j(s))))
        .collect()
    }

    #[test]
    fn the_snapshot_of_the_indexes() {
        let ix = indexes();
        let stats = vec![
            (
                "movies".to_string(),
                j(
                    r#"{"namespaces":{"":{"vectorCount":10},"en":{"vectorCount":5}},"dimension":3,"indexFullness":0,"totalVectorCount":15,"memory_fullness":0.25,"storage_fullness":0.5}"#,
                ),
            ),
            (
                "films".to_string(),
                j(
                    r#"{"namespaces":{"en":{"vectorCount":100}},"dimension":8,"indexFullness":0.82,"totalVectorCount":100}"#,
                ),
            ),
        ];
        let targets = j(
            r#"[{"targets":["https://us-west2-aws-adkl.svc.pinecone.io/projects/p1/metrics/export"],"labels":{"project_id":"p1"}}]"#,
        );
        let s = build(Inputs {
            version: "Pinecone (API 2026-04)",
            control: "https://api.pinecone.io",
            project_id: Some("p1"),
            indexes: &ix,
            stats: &stats,
            targets: Some(&targets),
            notes: vec!["films: x".into()],
        });
        assert_eq!(metric(&s, "indexes"), Some(3.0));
        assert_eq!(metric(&s, "indexes_not_ready"), Some(1.0));
        assert_eq!(metric(&s, "records"), Some(115.0));
        assert_eq!(metric(&s, "namespaces"), Some(2.0));
        // The fullest pod index, and the fullest dedicated read nodes.
        assert_eq!(metric(&s, "pod_fullness"), Some(82.0));
        assert_eq!(metric(&s, "memory_fullness"), Some(25.0));
        assert_eq!(metric(&s, "storage_fullness"), Some(50.0));
        assert!(s
            .metrics
            .iter()
            .all(|m| m.help.is_some() && m.source.is_some()));
        let t = s.tables.iter().find(|t| t.key == "indexes").unwrap();
        assert_eq!(t.rows.len(), 3);
        assert_eq!(t.rows[0][0], serde_json::json!("films"));
        let ns = s.tables.iter().find(|t| t.key == "namespaces").unwrap();
        let rows: Vec<(String, String, u64)> = ns
            .rows
            .iter()
            .map(|r| {
                (
                    r[0].as_str().unwrap().to_string(),
                    r[1].as_str().unwrap().to_string(),
                    r[2].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("films".to_string(), "en".to_string(), 100),
                ("movies".to_string(), "__default__".to_string(), 10),
                ("movies".to_string(), "en".to_string(), 5)
            ]
        );
        let prom = s.tables.iter().find(|t| t.key == "prometheus").unwrap();
        assert_eq!(prom.rows.len(), 1);
        assert!(s.info.iter().any(|(k, v)| k == "Proyecto" && v == "p1"));
        assert!(s.notes.iter().any(|n| n == "films: x"));
        assert!(s.notes.iter().any(|n| n.contains("Prometheus")));
    }

    #[test]
    fn without_the_project_it_says_how_to_find_the_metrics() {
        let s = build(Inputs {
            version: "Pinecone (API 2025-01)",
            control: "http://127.0.0.1:25076",
            project_id: None,
            indexes: &[],
            stats: &[],
            targets: None,
            notes: Vec::new(),
        });
        assert_eq!(metric(&s, "indexes"), Some(0.0));
        assert_eq!(metric(&s, "pod_fullness"), None);
        assert!(
            s.notes.iter().any(|n| n.contains("ID del proyecto")),
            "{:?}",
            s.notes
        );
        assert!(!s.tables.iter().any(|t| t.key == "prometheus"));
    }

    #[tokio::test]
    async fn the_session_reads_every_index_and_the_targets() {
        let m = mock::serve(|host, r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/indexes") => (
                200,
                format!(r#"{{"indexes":[{},{}]}}"#, mock::serverless("movies", host), mock::pod("films", host)),
            ),
            ("POST", "/describe_index_stats") => (
                200,
                r#"{"namespaces":{"en":{"vectorCount":2}},"dimension":3,"indexFullness":0.1,"totalVectorCount":2}"#.into(),
            ),
            ("GET", "/prometheus/projects/0ce9acea-7e07-4eb3-aa61-3a24f11e29aa/metrics/discover") => {
                (200, r#"[{"targets":["https://x/metrics/export"],"labels":{}}]"#.into())
            }
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        let snap = s.monitor_snapshot().await.unwrap();
        assert_eq!(metric(&snap, "records"), Some(4.0));
        assert_eq!(m.sent("POST", "/describe_index_stats").len(), 2);
        assert!(snap.tables.iter().any(|t| t.key == "prometheus"));
    }
}
