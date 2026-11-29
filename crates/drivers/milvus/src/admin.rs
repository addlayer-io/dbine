//! Milvus's management port (9091 by default): `/metrics` (Prometheus),
//! `/healthz` and the WebUI's API under `/api/v1` (`_cluster/info`, the
//! connected clients, the slow-query log, the index-build, compaction and
//! import tasks). The REST API v2 has none of them, so it's a connection
//! field of its own ([`FIELD`]), empty by default: Zilliz Cloud doesn't
//! expose it, and a cluster exposes it per component (the proxy's).

use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use std::time::Duration;

/// The connection field: the port, or the whole URL.
pub const FIELD: &str = "management";

/// Why a feature that needs the management port can't run without it.
pub const MISSING: &str = "Falta el puerto de administración de Milvus en la conexión (9091 en una instalación estándar, o su URL completa, por ejemplo http://servidor:9091): de ahí salen las métricas, los procesos, el profiler y las tareas de índices. La API REST v2 no las da, y Zilliz Cloud no expone ese puerto.";

/// The management port's base URL from the field's value: a port is on
/// the connection's host over plain HTTP (Milvus serves it without TLS);
/// a URL or `host:port` is used as written. `None` when it's empty.
pub fn url(option: Option<&str>, base: &str) -> Option<String> {
    let v = option.map(str::trim).filter(|v| !v.is_empty())?;
    if v.chars().all(|c| c.is_ascii_digit()) {
        let rest = base.split_once("://").map_or(base, |(_, r)| r);
        let authority = rest.split('/').next().unwrap_or(rest);
        let host = match authority.rsplit_once(']') {
            // `[::1]:19530`
            Some((h, _)) => format!("{h}]"),
            None => authority
                .rsplit_once(':')
                .map_or(authority, |(h, _)| h)
                .to_string(),
        };
        return Some(format!("http://{host}:{v}"));
    }
    let v = v.trim_end_matches('/');
    if v.contains("://") {
        Some(v.to_string())
    } else {
        Some(format!("http://{v}"))
    }
}

impl crate::MilvusSession {
    /// A `GET` of the management port, as text.
    pub(crate) async fn admin_text(&self, path: &str) -> Result<String> {
        let Some(base) = self.admin.as_deref() else {
            return Err(Error::Unsupported(MISSING.into()));
        };
        let (status, body) = http::send(
            self.client
                .get(format!("{base}{path}"))
                .timeout(Duration::from_secs(20)),
        )
        .await
        .map_err(|e| {
            Error::Query(format!(
                "No se pudo leer el puerto de administración de Milvus ({base}): {e}"
            ))
        })?;
        if status >= 400 {
            return Err(Error::Query(format!(
                "El puerto de administración de Milvus ({base}{path}) respondió HTTP {status}: {}",
                http::clip(body.trim(), 200)
            )));
        }
        Ok(body)
    }

    /// A `GET` of the WebUI's API (`/api/v1/<path>`), as JSON.
    pub(crate) async fn admin_json(&self, path: &str) -> Result<J> {
        let text = self.admin_text(&format!("/api/v1/{path}")).await?;
        J::parse(&text).map_err(|_| {
            Error::Query(format!(
                "El puerto de administración no respondió como Milvus en /api/v1/{path}: {}",
                http::clip(text.trim(), 200)
            ))
        })
    }

    /// `/metrics`, parsed.
    pub(crate) async fn admin_metrics(&self) -> Result<Vec<crate::prom::Sample>> {
        Ok(crate::prom::parse(&self.admin_text("/metrics").await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_or_the_url() {
        let base = "https://milvus.example.com:19530";
        assert_eq!(url(None, base), None);
        assert_eq!(url(Some("  "), base), None);
        // A port: the connection's host, over plain HTTP.
        assert_eq!(
            url(Some("9091"), base).as_deref(),
            Some("http://milvus.example.com:9091")
        );
        assert_eq!(
            url(Some("25066"), "http://127.0.0.1:25065").as_deref(),
            Some("http://127.0.0.1:25066")
        );
        assert_eq!(
            url(Some("9091"), "http://[::1]:19530").as_deref(),
            Some("http://[::1]:9091")
        );
        // A URL or host:port, as written.
        assert_eq!(
            url(Some("https://proxy:9091/"), base).as_deref(),
            Some("https://proxy:9091")
        );
        assert_eq!(
            url(Some("proxy.internal:9091"), base).as_deref(),
            Some("http://proxy.internal:9091")
        );
    }
}
