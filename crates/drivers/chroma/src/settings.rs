//! "Comparar configuración" (docs/config-compare.md) on Chroma: what its
//! API reports about the server, which is little. `GET /api/v2/version`
//! gives the API's version, and `GET /api/v2/pre-flight-checks` the limits
//! clients ask for before writing (`max_batch_size`,
//! `supports_base64_encoding`), both read-only. The rest of its
//! configuration (the server's YAML file and its `CHROMA_…` variables:
//! port, persistence, CORS, telemetry…) isn't readable through the API,
//! and a Chroma database has no settings of its own, only its name.
//!
//! No script: nothing in the API changes the server's configuration.

use crate::{paths, ChromaSession};
use dbine_driver::settings::{ServerSettings, Setting, SCOPE_SERVER};
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::J;

/// Why there's no script.
pub const NO_SCRIPT: &str = "Chroma no cambia su configuración por la API: se fija en el archivo de configuración del servidor o en sus variables CHROMA_… al arrancar.";

/// The settings of the pre-flight checks' answer.
pub fn read_preflight(preflight: &J) -> Vec<Setting> {
    let J::Obj(o) = preflight else {
        return Vec::new();
    };
    o.iter()
        .filter(|(_, v)| v.is_scalar() && !matches!(v, J::Null))
        .map(|(k, v)| Setting {
            scope: SCOPE_SERVER.into(),
            category: Some("pre-flight-checks".into()),
            kind: Some(
                match v {
                    J::Bool(_) => "bool",
                    J::Num(n) if !n.is_f64() => "integer",
                    J::Num(_) => "real",
                    _ => "string",
                }
                .into(),
            ),
            // What the server works out (from its storage's limits) and
            // reports; nothing sets it.
            read_only: true,
            ..Setting::server(k.clone(), Some(v.text()))
        })
        .collect()
}

/// Chroma Cloud answers on `api.trychroma.com`.
fn edition(base: &str) -> Option<String> {
    base.to_ascii_lowercase()
        .contains("trychroma.com")
        .then(|| "Chroma Cloud".into())
}

impl ChromaSession {
    pub(crate) async fn settings(&self, database: Option<&str>) -> Result<ServerSettings> {
        let api = paths::API;
        let version = self.call("GET", &format!("{api}/version"), None).await?;
        let mut out = ServerSettings {
            version: version.text(),
            edition: edition(&self.base),
            ..Default::default()
        };
        match self
            .call("GET", &format!("{api}/pre-flight-checks"), None)
            .await
        {
            Ok(p) => out.settings = read_preflight(&p),
            Err(Error::Query(e)) => out.notes.push(format!(
                "No se pudieron leer los límites del servidor (GET /api/v2/pre-flight-checks): {e}"
            )),
            Err(e) => return Err(e),
        }
        out.notes.push(format!(
            "Chroma informa la versión de su API v2 ({}), no la del servidor.",
            out.version
        ));
        out.notes.push(
            "Chroma no expone por la API su configuración (el archivo del servidor o sus variables CHROMA_…: puerto, persistencia, CORS, telemetría…): solo los límites que informa a los clientes."
                .into(),
        );
        if database.is_some() {
            out.notes
                .push("Una base de Chroma no tiene configuración propia, solo su nombre.".into());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_read_only() {
        let p = J::parse(r#"{"max_batch_size":5461,"supports_base64_encoding":true,"x":null}"#)
            .unwrap();
        let got = read_preflight(&p);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "max_batch_size");
        assert_eq!(got[0].value.as_deref(), Some("5461"));
        assert_eq!(got[0].kind.as_deref(), Some("integer"));
        assert!(got.iter().all(|s| s.read_only && s.scope == SCOPE_SERVER));
        assert_eq!(got[1].kind.as_deref(), Some("bool"));
        assert!(read_preflight(&J::Null).is_empty());
    }

    #[test]
    fn cloud_edition() {
        assert_eq!(
            edition("https://api.trychroma.com").as_deref(),
            Some("Chroma Cloud")
        );
        assert_eq!(edition("http://localhost:8000"), None);
    }
}
