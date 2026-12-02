//! "Propiedades" of the server's one database ([`dbine_driver::Session::database_properties`]):
//! what the server says about itself (version, start, collections, memory
//! and disk use, cluster) and the one setting the API changes at runtime,
//! the resource quotas (`GET /quotas`, `PUT /quotas`, Qdrant 1.18 on).
//!
//! `PUT /quotas` replaces the whole configuration, so the quotas are one
//! JSON field and the request carries all of it, exactly as it runs: one
//! field per limit would send only the changed one and reset the rest.

use crate::QdrantSession;
use dbine_driver::{DatabaseProperties, Error, Field, FieldKind, PropertyInfo, Result};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// The quotas' field.
pub const QUOTAS: &str = "quotas";

/// The properties: `quotas`, the `result` of `GET /quotas` (`None`: a
/// server without quotas); `telemetry`, of `GET /telemetry`.
pub fn properties(version: &str, quotas: Option<&J>, telemetry: Option<&J>) -> DatabaseProperties {
    let mut p = DatabaseProperties::default();
    let fact = |label: &str, value: String| PropertyInfo {
        group: String::new(),
        label: label.into(),
        value,
    };
    p.info.push(fact("Versión", version.to_string()));
    let t = |path: &[&str]| telemetry.and_then(|t| t.at(path));
    if let Some(start) = t(&["app", "startup"]) {
        p.info.push(fact("Inicio", start.text()));
    }
    if let Some(n) = t(&["collections", "number_of_collections"]) {
        p.info.push(fact("Colecciones", n.text()));
    }
    match t(&["cluster", "enabled"]).and_then(J::as_bool) {
        Some(true) => p.info.push(fact("Cluster", "activado".into())),
        Some(false) => p.info.push(fact("Cluster", "desactivado".into())),
        None => {}
    }
    let Some(q) = quotas else {
        p.info.push(fact(
            "Cuotas",
            "este servidor no tiene cuotas de recursos (llegan con Qdrant 1.18)".into(),
        ));
        return p;
    };
    for (key, label) in [
        ("resident_memory_percent", "Memoria usada"),
        ("disk_usage_percent", "Disco usado"),
    ] {
        if let Some(v) = q.at(&["usage", key]).filter(|v| !matches!(v, J::Null)) {
            p.info.push(fact(label, format!("{} %", v.text())));
        }
    }
    p.fields.push(
        Field::new(QUOTAS, "Cuotas de recursos (JSON)", FieldKind::Textarea)
            .group("Cuotas")
            .help("enabled (si se aplican), max_resident_memory_percent y max_disk_usage_percent (de 1 a 100; null = sin límite) y release_margin_percent (puntos por debajo del límite para volver a aceptar escrituras; null = el de Qdrant). PUT /quotas reemplaza la configuración entera y la reparte a todos los nodos."),
    );
    let config = q.get("config").cloned().unwrap_or(J::Obj(Vec::new()));
    p.values.insert(QUOTAS.into(), config.pretty());
    p.warnings.insert(
        QUOTAS.into(),
        "Con enabled en true, el servidor rechaza las escrituras que consumen memoria o disco mientras el nodo pase el límite.".into(),
    );
    p
}

/// The quotas of `text`, checked.
fn quotas(text: &str) -> Result<J> {
    let bad = |why: String| Error::Query(format!("cuotas: {why}"));
    let q = J::parse(text.trim()).map_err(|e| bad(format!("JSON inválido: {e}")))?;
    let J::Obj(entries) = &q else {
        return Err(bad("tienen que ser un objeto JSON".into()));
    };
    for (k, v) in entries {
        let percent = |min: u64| match v {
            J::Null => true,
            J::Num(n) => n.as_u64().is_some_and(|x| (min..=100).contains(&x)),
            _ => false,
        };
        let ok = match k.as_str() {
            "enabled" => matches!(v, J::Bool(_)),
            "max_resident_memory_percent" | "max_disk_usage_percent" => percent(1),
            "release_margin_percent" => percent(0),
            other => {
                return Err(bad(format!(
                    "«{other}» no es una cuota de Qdrant (enabled, max_resident_memory_percent, max_disk_usage_percent, release_margin_percent)"
                )))
            }
        };
        if !ok {
            return Err(bad(format!(
                "«{k}»: «{}» no es un valor válido",
                v.compact()
            )));
        }
    }
    Ok(q)
}

/// The request that applies `changes` (only [`QUOTAS`]).
pub fn alter_script(database: &str, changes: &BTreeMap<String, String>) -> Result<String> {
    if database != "default" {
        return Err(Error::Query(format!(
            "Qdrant tiene una sola base, «default»; «{database}» no existe"
        )));
    }
    let mut out = String::new();
    for (key, value) in changes {
        if key != QUOTAS {
            return Err(Error::Query(format!(
                "«{key}» no es una propiedad que Qdrant cambie"
            )));
        }
        out.push_str(&format!("PUT /quotas\n{}\n", quotas(value)?.pretty()));
    }
    Ok(out)
}

impl QdrantSession {
    pub(crate) async fn server_properties(&self, database: &str) -> Result<DatabaseProperties> {
        if database != "default" {
            return Err(Error::Query(format!(
                "Qdrant tiene una sola base, «default»; «{database}» no existe"
            )));
        }
        let telemetry = self.get("/telemetry").await.ok();
        // Before 1.18 there's no /quotas: facts only.
        let quotas = self.get("/quotas").await.ok();
        Ok(properties(
            &self.version,
            quotas.as_ref(),
            telemetry.as_ref(),
        ))
    }

    pub(crate) async fn alter_server(
        &self,
        database: &str,
        changes: &BTreeMap<String, String>,
    ) -> Result<()> {
        let script = alter_script(database, changes)?;
        if script.is_empty() {
            return Ok(());
        }
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden cambiar las cuotas.".into(),
            ));
        }
        let body = quotas(&changes[QUOTAS])?;
        self.call("PUT", "/quotas", Some(&body.compact())).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn changes(v: &str) -> BTreeMap<String, String> {
        [(QUOTAS.to_string(), v.to_string())].into_iter().collect()
    }

    #[test]
    fn facts_and_the_quotas() {
        let q = j(
            r#"{"config":{"enabled":false,"max_disk_usage_percent":90},"usage":{"resident_memory_percent":2,"disk_usage_percent":4}}"#,
        );
        let t = j(
            r#"{"app":{"startup":"2026-11-28T21:24:45.750Z"},"collections":{"number_of_collections":3},"cluster":{"enabled":false}}"#,
        );
        let p = properties("Qdrant 1.20.2", Some(&q), Some(&t));
        assert_eq!(p.fields.len(), 1);
        assert_eq!(p.fields[0].key, QUOTAS);
        assert!(matches!(p.fields[0].kind, FieldKind::Textarea));
        let value = j(&p.values[QUOTAS]);
        assert_eq!(
            value.get("max_disk_usage_percent").and_then(J::as_u64),
            Some(90)
        );
        assert_eq!(value.get("enabled").and_then(J::as_bool), Some(false));
        assert!(p.warnings.contains_key(QUOTAS));
        let info = |l: &str| {
            p.info
                .iter()
                .find(|i| i.label == l)
                .map(|i| i.value.as_str())
        };
        assert_eq!(info("Versión"), Some("Qdrant 1.20.2"));
        assert_eq!(info("Colecciones"), Some("3"));
        assert_eq!(info("Memoria usada"), Some("2 %"));
        assert_eq!(info("Disco usado"), Some("4 %"));
        assert_eq!(info("Cluster"), Some("desactivado"));
        // A server without quotas: facts only.
        let p = properties("Qdrant 1.9.0", None, None);
        assert!(p.fields.is_empty() && p.values.is_empty());
        assert!(p.info.iter().any(|i| i.label == "Cuotas"));
    }

    #[test]
    fn the_script_carries_all_the_quotas() {
        let s = alter_script(
            "default",
            &changes(r#"{"enabled": true, "max_resident_memory_percent": 85, "max_disk_usage_percent": null}"#),
        )
        .unwrap();
        assert_eq!(
            s,
            "PUT /quotas\n{\n  \"enabled\": true,\n  \"max_resident_memory_percent\": 85,\n  \"max_disk_usage_percent\": null\n}\n"
        );
        for bad in [
            "[]",
            "nope",
            r#"{"enabled": "yes"}"#,
            r#"{"max_disk_usage_percent": 0}"#,
            r#"{"max_disk_usage_percent": 101}"#,
            r#"{"release_margin_percent": -1}"#,
            r#"{"other": 1}"#,
        ] {
            assert!(alter_script("default", &changes(bad)).is_err(), "{bad}");
        }
        assert!(alter_script("default", &changes(r#"{"release_margin_percent": 0}"#)).is_ok());
        // Another key, or another database.
        let other: BTreeMap<String, String> =
            [("x".to_string(), "1".to_string())].into_iter().collect();
        assert!(alter_script("default", &other).is_err());
        assert!(alter_script("demo", &changes("{}")).is_err());
    }
}
