//! Milvus's management port (9091 by default): `/metrics` (Prometheus),
//! `/healthz` and the WebUI's API under `/api/v1` (`_cluster/info`, the
//! connected clients, the slow-query log, the index-build, compaction and
//! import tasks). The REST API v2 has none of them, so it's a connection
//! field of its own ([`FIELD`]), empty by default: Zilliz Cloud doesn't
//! expose it, and a cluster exposes it per component (the proxy's).

use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use dbine_driver_elasticsearch::tls::HttpTls;
use std::time::Duration;

/// The connection field: the port, or the whole URL.
pub const FIELD: &str = "management";

/// Why a feature that needs the management port can't run without it.
pub const MISSING: &str = "Falta el puerto de administración de Milvus en la conexión (9091 en una instalación estándar, o su URL completa, por ejemplo http://servidor:9091): de ahí salen las métricas, los procesos, el profiler y las tareas de índices. La API REST v2 no las da, y Zilliz Cloud no expone ese puerto.";

/// The management port's base URL from the field's value: a port is on
/// the connection's host over plain HTTP, even when the connection uses
/// TLS, because Milvus serves that port without it; a URL or `host:port`
/// is used as written. `None` when it's empty.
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

/// The management port of a session: its base URL and the client that
/// asks it.
pub struct Port {
    pub url: String,
    client: reqwest::Client,
}

impl Port {
    /// The port from the field's value (see [`url`]), or `None`. Milvus
    /// serves it without its authentication, so the session's credentials
    /// (the `session` client sends them) go there only over https: over
    /// plain HTTP anyone on the way would read them.
    pub fn new(
        option: Option<&str>,
        base: &str,
        tls: &HttpTls,
        session: &reqwest::Client,
    ) -> Result<Option<Port>> {
        let Some(url) = url(option, base) else {
            return Ok(None);
        };
        let client = if http::url_https(&url) == Some(true) {
            session.clone()
        } else {
            http::client(tls, http::Auth::None)?
        };
        Ok(Some(Port { url, client }))
    }

    /// Over plain HTTP: what it answers crosses the network readable.
    pub fn plain_http(&self) -> bool {
        http::url_https(&self.url) != Some(true)
    }
}

impl crate::MilvusSession {
    /// A `GET` of the management port, as text.
    pub(crate) async fn admin_text(&self, path: &str) -> Result<String> {
        let Some(Port { url: base, client }) = self.admin.as_ref() else {
            return Err(Error::Unsupported(MISSING.into()));
        };
        let (status, body) = http::send(
            client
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

    /// A local stand-in for Milvus, the REST API and the management port
    /// on one listener: it answers every request (one per connection) and
    /// keeps each request line with whether it carried `Authorization`.
    async fn fake_milvus() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut got = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i;
                        }
                        match sock.read(&mut buf).await {
                            Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                            _ => return,
                        }
                    };
                    let head = String::from_utf8_lossy(&got[..head_end]).to_lowercase();
                    let line = head.lines().next().unwrap_or_default().to_string();
                    let auth = head.lines().any(|l| l.starts_with("authorization:"));
                    let body_len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    while got.len() < head_end + 4 + body_len {
                        match sock.read(&mut buf).await {
                            Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                            _ => break,
                        }
                    }
                    let body = if line.contains(" /v2/vectordb/") {
                        r#"{"code":0,"data":[]}"#
                    } else {
                        "{}"
                    };
                    log.lock().unwrap().push((line, auth));
                    let _ = sock
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                });
            }
        });
        (port, seen)
    }

    /// The management port answers without Milvus's authentication, and a
    /// bare port is plain HTTP: the session's credentials never go there.
    #[tokio::test]
    async fn the_management_port_over_http_gets_no_credentials() {
        let (port, seen) = fake_milvus().await;
        let mut options = std::collections::BTreeMap::new();
        options.insert(FIELD.to_string(), port.to_string());
        let cfg = dbine_driver::ConnectionConfig {
            driver: "milvus".into(),
            host: format!("http://127.0.0.1:{port}"),
            username: Some("root".into()),
            password: Some("s3cret".into()),
            options,
            ..Default::default()
        };
        let driver = crate::drivers().remove(0);
        let mut s = driver.connect(&cfg, None).await.unwrap();
        s.processes().await.unwrap();
        let seen = seen.lock().unwrap().clone();
        // The REST API gets them, so the fake does see the header.
        assert!(
            seen.iter()
                .any(|(l, auth)| l.starts_with("post /v2/vectordb/") && *auth),
            "{seen:?}"
        );
        let admin: Vec<_> = seen
            .iter()
            .filter(|(l, _)| l.starts_with("get /api/v1/") || l.starts_with("get /metrics"))
            .collect();
        assert!(!admin.is_empty(), "{seen:?}");
        assert!(admin.iter().all(|(_, auth)| !auth), "{admin:?}");
    }
}
