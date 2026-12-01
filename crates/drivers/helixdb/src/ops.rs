//! The server's state: the Monitor, the health checks and the properties.
//!
//! A local server reports its liveness and storage (`GET /healthz`: mode,
//! storage, index runtime, held-back index work) and diagnoses its setup
//! (`GET /v2/diagnostics`: storage durability, cache, memory, index
//! publication, recent queries that need an index or scan without a
//! limit). The counts come from one read grouping by `$label`. A Helix
//! Cloud gateway serves neither of the first two: its dashboard shows them.

use crate::native::Entity;
use dbine_driver::health::{HealthCheck, Severity};
use dbine_driver::monitor::{Metric, MetricUnit, MonitorSnapshot, MonitorTable};
use dbine_driver::{DatabaseProperties, PropertyInfo};
use dbine_driver_elasticsearch::json::J;

/// The counts of the labels: `(nodes, edges, node labels, edge labels)`.
pub fn totals(counts: &[(Entity, String, u64)]) -> (u64, u64, u64, u64) {
    let mut t = (0, 0, 0, 0);
    for (e, _, n) in counts {
        match e {
            Entity::Node => {
                t.0 += n;
                t.2 += 1;
            }
            Entity::Edge => {
                t.1 += n;
                t.3 += 1;
            }
        }
    }
    t
}

fn text(j: Option<&J>, key: &str) -> Option<String> {
    j.and_then(|h| h.get(key)).map(J::text)
}

/// The diagnostics' checks: `(id, category, status, summary, detail, fix)`.
fn diagnostic_checks(diagnostics: Option<&J>) -> Vec<[String; 6]> {
    diagnostics
        .and_then(|d| d.get("checks"))
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .map(|c| {
            ["id", "category", "status", "summary", "detail", "fix"]
                .map(|k| c.get(k).map(J::text).unwrap_or_default())
        })
        .collect()
}

/// The Monitor's snapshot. `health` and `diagnostics` are `None` on a
/// Helix Cloud gateway; `query_ms` the server's time for the counts.
pub fn snapshot(
    health: Option<&J>,
    diagnostics: Option<&J>,
    counts: &[(Entity, String, u64)],
    query_ms: Option<f64>,
) -> MonitorSnapshot {
    let (nodes, edges, node_labels, edge_labels) = totals(counts);
    let mut s = MonitorSnapshot::default();
    let count = |key: &str, label: &str, group: &str, v: u64| {
        Metric::new(key, label, group, MetricUnit::Count, Some(v as f64))
    };
    s.metrics.push(count("nodes", "Nodos", "Datos", nodes));
    s.metrics.push(count("edges", "Aristas", "Datos", edges));
    s.metrics.push(count(
        "node_labels",
        "Etiquetas de nodos",
        "Datos",
        node_labels,
    ));
    s.metrics.push(count(
        "edge_labels",
        "Etiquetas de aristas",
        "Datos",
        edge_labels,
    ));
    s.metrics.push(Metric::new(
        "count_ms",
        "Tiempo del servidor para contar las etiquetas",
        "Consultas",
        MetricUnit::Millis,
        query_ms,
    ));
    let mut labels = MonitorTable::new("labels", "Etiquetas", &["etiqueta", "tipo", "elementos"]);
    for (e, name, n) in counts {
        // HelixDB's own words for them.
        let kind = match e {
            Entity::Node => "node",
            Entity::Edge => "edge",
        };
        labels.rows.push(vec![
            serde_json::Value::String(name.clone()),
            serde_json::Value::String(kind.into()),
            serde_json::Value::from(*n),
        ]);
    }
    let Some(h) = health else {
        s.notes.push(crate::unsupported::CLOUD_DIAGNOSTICS.into());
        return s;
    };
    s.metrics.push(Metric::new(
        "blocked_index_entities",
        "Elementos con trabajo de índice retenido",
        "Índices",
        MetricUnit::Count,
        h.get("blocked_index_entity_count")
            .and_then(J::as_u64)
            .map(|n| n as f64),
    ));
    s.metrics.push(Metric::new(
        "uptime",
        "Tiempo desde que abrió la base",
        "Servidor",
        MetricUnit::Seconds,
        diagnostics
            .and_then(|d| d.get("uptime_secs"))
            .and_then(J::as_u64)
            .map(|n| n as f64),
    ));
    for (label, key) in [
        ("Modo", "mode"),
        ("Almacenamiento", "storage"),
        ("Índices", "index_runtime"),
    ] {
        if let Some(v) = text(Some(h), key) {
            s.info.push((label.into(), v));
        }
    }
    s.info.push((
        "Listo para consultas".into(),
        if h.get("ready").and_then(J::as_bool) == Some(true) {
            "sí"
        } else {
            "no"
        }
        .into(),
    ));
    if !labels.rows.is_empty() {
        s.tables.push(labels);
    }
    let mut diag = MonitorTable::new(
        "diagnostics",
        "Diagnóstico del servidor",
        &["control", "estado", "resumen", "detalle"],
    );
    for [id, _, status, summary, detail, _] in diagnostic_checks(diagnostics) {
        diag.rows.push(
            [id, status, summary, detail]
                .into_iter()
                .map(serde_json::Value::String)
                .collect(),
        );
    }
    if !diag.rows.is_empty() {
        s.tables.push(diag);
    }
    s.notes.push(
        "HelixDB no informa por su API el uso de CPU, de memoria ni las conexiones abiertas."
            .into(),
    );
    s
}

/// The health checks.
pub fn checks(health: Option<&J>, diagnostics: Option<&J>) -> Vec<HealthCheck> {
    let Some(h) = health else {
        return vec![HealthCheck::new(
            "cloud",
            "Servidor",
            "Helix Cloud muestra la salud del servidor en su panel.",
            Severity::Info,
        )
        .detail(crate::unsupported::CLOUD_DIAGNOSTICS)];
    };
    let mut out = Vec::new();
    let ready = h.get("ready").and_then(J::as_bool) == Some(true);
    let storage = text(Some(h), "storage").unwrap_or_default();
    out.push(if ready {
        HealthCheck::new(
            "ready",
            "Servidor",
            "HelixDB está listo para recibir consultas.",
            Severity::Ok,
        )
    } else {
        HealthCheck::new(
            "ready",
            "Servidor",
            "HelixDB no está listo para recibir consultas.",
            Severity::Critical,
        )
        .detail(format!(
            "El almacenamiento está en estado {storage}. «fenced»: otro servidor abrió el mismo almacenamiento como escritor, y este hay que reiniciarlo cuando el otro termine. «failed»: falló el almacenamiento, y reiniciar puede resolverlo."
        ))
    });
    let blocked = h
        .get("blocked_index_entity_count")
        .and_then(J::as_u64)
        .unwrap_or(0);
    out.push(if blocked == 0 {
        HealthCheck::new(
            "blocked_index_entities",
            "Índices",
            "Ningún elemento tiene trabajo de índice retenido.",
            Severity::Ok,
        )
    } else {
        HealthCheck::new(
            "blocked_index_entities",
            "Índices",
            format!("Elementos con trabajo de índice retenido: {blocked}."),
            Severity::Warning,
        )
        .detail(
            "El servidor no puede publicar en sus índices vectoriales o de texto el trabajo de esos elementos: no entra en los límites actuales (por ejemplo, después de bajarlos) o falla siempre igual. El registro del servidor nombra cada uno.",
        )
    });
    for [id, category, status, summary, detail, fix] in diagnostic_checks(diagnostics) {
        let severity = match status.as_str() {
            "pass" => Severity::Ok,
            "warn" => Severity::Warning,
            "fail" => Severity::Critical,
            _ => Severity::Info,
        };
        let detail = if fix.is_empty() {
            detail
        } else {
            format!("{detail}\n{fix}")
        };
        out.push(HealthCheck::new(&id, &category, summary, severity).detail(detail));
    }
    out
}

/// The server's facts, read-only.
pub fn properties(
    health: Option<&J>,
    diagnostics: Option<&J>,
    counts: &[(Entity, String, u64)],
    cypher: bool,
) -> DatabaseProperties {
    let (nodes, edges, node_labels, edge_labels) = totals(counts);
    let info = |group: &str, label: &str, value: String| PropertyInfo {
        group: group.into(),
        label: label.into(),
        value,
    };
    let mut out = vec![
        info("", "API", "v2".into()),
        info("", "Cypher y SQL", if cypher { "sí" } else { "no" }.into()),
        info("Datos", "Nodos", nodes.to_string()),
        info("Datos", "Aristas", edges.to_string()),
        info("Datos", "Etiquetas de nodos", node_labels.to_string()),
        info("Datos", "Etiquetas de aristas", edge_labels.to_string()),
    ];
    match health {
        Some(h) => {
            for (label, key) in [
                ("Modo", "mode"),
                ("Almacenamiento", "storage"),
                ("Índices", "index_runtime"),
                (
                    "Elementos con trabajo de índice retenido",
                    "blocked_index_entity_count",
                ),
            ] {
                if let Some(v) = text(Some(h), key) {
                    out.push(info("Servidor", label, v));
                }
            }
            if let Some(up) = diagnostics
                .and_then(|d| d.get("uptime_secs"))
                .and_then(J::as_u64)
            {
                out.push(info(
                    "Servidor",
                    "Segundos desde que abrió la base",
                    up.to_string(),
                ));
            }
        }
        None => out.push(info("Servidor", "Servidor", "Helix Cloud".into())),
    }
    DatabaseProperties {
        info: out,
        ..DatabaseProperties::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health() -> J {
        J::parse(r#"{"blocked_index_entity_count":2,"index_runtime":"ready","mode":"writer","ready":true,"storage":"open"}"#).unwrap()
    }

    fn diagnostics() -> J {
        J::parse(r#"{"uptime_secs":120,"checks":[
          {"id":"storage.durability","category":"storage","summary":"Data is kept in memory only","status":"warn","detail":"In-memory storage loses every write.","fix":"Set HELIX_DATA_DIR."},
          {"id":"indexes.publication","category":"indexes","summary":"Vector and text indexes are caught up","status":"pass","detail":"No index operations are queued."},
          {"id":"queries.missing_indexes","category":"queries","summary":"Queries use indexes","status":"skip","detail":"No queries have run."},
          {"id":"cache.space","category":"cache","summary":"Cache disk full","status":"fail","detail":"No room."}
        ]}"#).unwrap()
    }

    fn counts() -> Vec<(Entity, String, u64)> {
        vec![
            (Entity::Node, "Doc".into(), 10),
            (Entity::Node, "User".into(), 5),
            (Entity::Edge, "CITES".into(), 7),
        ]
    }

    #[test]
    fn totals_by_entity() {
        assert_eq!(totals(&counts()), (15, 7, 2, 1));
    }

    #[test]
    fn the_monitor() {
        let s = snapshot(Some(&health()), Some(&diagnostics()), &counts(), Some(1.5));
        let value = |k: &str| s.metrics.iter().find(|m| m.key == k).and_then(|m| m.value);
        assert_eq!(value("nodes"), Some(15.0));
        assert_eq!(value("edges"), Some(7.0));
        assert_eq!(value("node_labels"), Some(2.0));
        assert_eq!(value("blocked_index_entities"), Some(2.0));
        assert_eq!(value("uptime"), Some(120.0));
        assert_eq!(value("count_ms"), Some(1.5));
        assert!(s.info.iter().any(|(_, v)| v == "writer"));
        let t = s.tables.iter().find(|t| t.key == "diagnostics").unwrap();
        assert_eq!(t.rows.len(), 4);
        assert!(!s.notes.is_empty());
        // A Helix Cloud gateway: the counts, and why there's nothing else.
        let cloud = snapshot(None, None, &counts(), None);
        assert!(cloud.metrics.iter().any(|m| m.key == "nodes"));
        assert!(cloud.tables.is_empty());
        assert!(cloud.notes.iter().any(|n| n.contains("Helix Cloud")));
    }

    #[test]
    fn the_health_checks() {
        let c = checks(Some(&health()), Some(&diagnostics()));
        let sev = |id: &str| c.iter().find(|x| x.id == id).map(|x| x.severity);
        assert_eq!(sev("ready"), Some(Severity::Ok));
        assert_eq!(sev("blocked_index_entities"), Some(Severity::Warning));
        assert_eq!(sev("storage.durability"), Some(Severity::Warning));
        assert_eq!(sev("indexes.publication"), Some(Severity::Ok));
        assert_eq!(sev("queries.missing_indexes"), Some(Severity::Info));
        assert_eq!(sev("cache.space"), Some(Severity::Critical));
        let d = c.iter().find(|x| x.id == "storage.durability").unwrap();
        assert!(d.detail.contains("HELIX_DATA_DIR"), "{}", d.detail);
        // Not ready: storage fenced.
        let fenced = J::parse(r#"{"ready":false,"storage":"fenced","mode":"writer","index_runtime":"ready","blocked_index_entity_count":0}"#).unwrap();
        let c = checks(Some(&fenced), None);
        assert_eq!(
            c.iter().find(|x| x.id == "ready").map(|x| x.severity),
            Some(Severity::Critical)
        );
        // Cloud: one note.
        let c = checks(None, None);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].severity, Severity::Info);
    }

    #[test]
    fn the_properties() {
        let p = properties(Some(&health()), Some(&diagnostics()), &counts(), true);
        assert!(p.fields.is_empty());
        let has =
            |label: &str, value: &str| p.info.iter().any(|i| i.label == label && i.value == value);
        assert!(has("Modo", "writer"), "{:?}", p.info);
        assert!(has("Nodos", "15"), "{:?}", p.info);
        assert!(has("Etiquetas de aristas", "1"), "{:?}", p.info);
        assert!(has("Cypher y SQL", "sí"), "{:?}", p.info);
    }
}
