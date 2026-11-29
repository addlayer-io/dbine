//! The monitor (`Session::monitor`): LanceDB is embedded, with no server's
//! CPU, memory, sessions or queries to measure, so the dashboard shows what
//! its tables' manifests say: tables, rows, bytes, fragments, deleted rows
//! and rows no index covers yet, in total and per table.

use crate::facts::Facts;
use dbine_driver::{Metric, MetricUnit, MonitorSnapshot, MonitorTable};

pub const NOTE: &str = "LanceDB es una base embebida: no hay un servidor con CPU, memoria, sesiones ni consultas que medir. El monitor muestra los archivos de las tablas, como los cuenta su manifiesto.";

fn metric(key: &str, label: &str, group: &str, unit: MetricUnit, value: u64, help: &str) -> Metric {
    Metric {
        key: key.into(),
        label: label.into(),
        group: group.into(),
        unit,
        value: Some(value as f64),
        max: None,
        counter: false,
        help: Some(help.into()),
        source: Some("Table::stats() y list_indices() de LanceDB".into()),
    }
}

pub fn snapshot(facts: &[Facts], info: Vec<(String, String)>, cut: bool) -> MonitorSnapshot {
    let sum = |f: &dyn Fn(&Facts) -> u64| facts.iter().map(f).sum::<u64>();
    let metrics = vec![
        metric("tables", "Tablas", "Tablas", MetricUnit::Count, facts.len() as u64, "Las tablas del namespace."),
        metric("rows", "Filas", "Tablas", MetricUnit::Count, sum(&|f| f.rows), "Las filas vivas de todas las tablas."),
        metric("bytes", "Tamaño", "Almacenamiento", MetricUnit::Bytes, sum(&|f| f.bytes), "Lo que ocupan los archivos de datos y de índices; no cuenta las versiones viejas que la limpieza todavía no borró."),
        metric("fragments", "Fragmentos", "Almacenamiento", MetricUnit::Count, sum(&|f| f.fragments), "Los fragmentos (archivos de filas) de todas las tablas: cada escritura agrega al menos uno."),
        metric("small_fragments", "Fragmentos chicos", "Almacenamiento", MetricUnit::Count, sum(&|f| f.small_fragments), "Los fragmentos que una compactación (OPTIMIZE … COMPACT) uniría."),
        metric("deleted_rows", "Filas borradas en disco", "Almacenamiento", MetricUnit::Count, sum(&|f| f.deleted.unwrap_or(0)), "Filas borradas que siguen en los archivos hasta la próxima compactación."),
        metric("indexes", "Índices", "Índices", MetricUnit::Count, sum(&|f| f.indexes.len() as u64), "Los índices vectoriales, escalares y de texto completo."),
        metric("unindexed_rows", "Filas sin indexar", "Índices", MetricUnit::Count, sum(&|f| f.unindexed()), "Filas agregadas después de armar un índice, que las búsquedas recorren aparte; OPTIMIZE … INDEX las suma."),
    ];
    let columns = [
        "Tabla",
        "Filas",
        "Tamaño (bytes)",
        "Fragmentos",
        "Fragmentos chicos",
        "Filas borradas",
        "Índices",
        "Filas sin indexar",
        "Versión",
    ]
    .iter()
    .map(|c| c.to_string())
    .collect();
    let rows = facts
        .iter()
        .map(|f| {
            vec![
                f.name.clone().into(),
                f.rows.into(),
                f.bytes.into(),
                f.fragments.into(),
                f.small_fragments.into(),
                f.deleted.map_or(serde_json::Value::Null, Into::into),
                (f.indexes.len() as u64).into(),
                f.unindexed().into(),
                f.version.into(),
            ]
        })
        .collect();
    let mut notes = vec![NOTE.to_string()];
    if cut {
        notes.push(format!(
            "Se muestran las primeras {} tablas del namespace.",
            crate::facts::MAX_TABLES
        ));
    }
    MonitorSnapshot {
        metrics,
        tables: vec![MonitorTable {
            key: "tables".into(),
            title: "Tablas".into(),
            columns,
            rows,
        }],
        info,
        notes,
    }
}

impl crate::LanceSession {
    /// Where the connection points, for the monitor and the properties.
    pub(crate) fn place_facts(&self) -> Vec<(String, String)> {
        let place = match self.place {
            crate::config::Place::Local => "carpeta de esta computadora",
            crate::config::Place::ObjectStore => "almacenamiento de objetos",
            crate::config::Place::Remote => "LanceDB Cloud / Enterprise",
        };
        vec![
            ("Ubicación".into(), self.uri.clone()),
            ("Lugar".into(), place.into()),
            ("Namespace".into(), crate::namespace::name_of(&self.ns)),
            ("Cliente".into(), crate::config::version_text(&self.place)),
        ]
    }

    pub(crate) async fn monitor_snapshot(&self) -> dbine_driver::Result<MonitorSnapshot> {
        let (facts, cut) = self.all_facts().await?;
        Ok(snapshot(&facts, self.place_facts(), cut))
    }
}
