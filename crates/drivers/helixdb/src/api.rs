//! HelixDB's HTTP API: sending requests, and its errors.
//!
//! Every endpoint answers errors as `{"error": "<code>", "msg": "…"}`;
//! Cypher and SQL errors add `details` with the byte span of the statement
//! they point at.

use dbine_driver::{Error, Result, ScriptError};
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;

/// The header that picks the database behind a Helix Cloud shared
/// gateway.
pub const DATABASE_HEADER: &str = "X-Helix-Database-Id";

/// The server's error, as one line: its message, its code and the status.
pub fn error_text(status: u16, body: &str) -> String {
    let parsed = J::parse(body).ok();
    let msg = parsed
        .as_ref()
        .and_then(|j| j.get("msg"))
        .map(J::text)
        .filter(|m| !m.is_empty());
    let code = parsed
        .as_ref()
        .and_then(|j| j.get("error"))
        .map(J::text)
        .filter(|c| !c.is_empty());
    match (msg, code) {
        (Some(m), Some(c)) => format!("{m} ({c}, HTTP {status})"),
        (Some(m), None) => format!("{m} (HTTP {status})"),
        (None, Some(c)) => format!("{c} (HTTP {status})"),
        (None, None) => {
            let text = http::clip(body.trim(), 300);
            if text.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("{text} (HTTP {status})")
            }
        }
    }
}

/// The server's error code (`index_not_found`, `syntax_error`…).
pub fn error_code(body: &str) -> Option<String> {
    J::parse(body)
        .ok()
        .and_then(|j| j.get("error").map(J::text))
        .filter(|c| !c.is_empty())
}

/// The error of an answer of 400 and up: with its code, and with its place
/// in the statement when a Cypher or SQL error gives one (`details.span`,
/// UTF-8 bytes of the statement).
pub fn error_of(status: u16, body: &str) -> Error {
    let text = error_text(status, body);
    let parsed = J::parse(body).ok();
    let start = parsed
        .as_ref()
        .and_then(|j| j.at(&["details", "span", "start"]))
        .and_then(J::as_u64);
    match (error_code(body), start) {
        (Some(code), Some(start)) => Error::Statement(Box::new(
            ScriptError::new(text)
                .with_code(code)
                .at_offset(start as usize),
        )),
        (Some(code), None) => Error::Statement(Box::new(ScriptError::new(text).with_code(code))),
        _ => Error::Query(text),
    }
}

/// Times a retryable conflict is sent again.
const RETRIES: u32 = 4;

/// An error HelixDB says can be sent again (`"retryable": true`).
pub fn retryable(body: &str) -> bool {
    J::parse(body)
        .ok()
        .and_then(|j| j.get("retryable").and_then(J::as_bool))
        == Some(true)
}

/// How a session talks to the server.
#[derive(Clone)]
pub struct Api {
    pub client: reqwest::Client,
    /// `http(s)://host:port`, without a trailing `/`.
    pub base: String,
    /// The Helix Cloud database (`X-Helix-Database-Id`), when the gateway
    /// is a shared one.
    pub database: Option<String>,
}

impl Api {
    /// Sends a request and reads the whole answer, whatever its status. A
    /// conflict HelixDB marks `retryable` (it committed nothing: another
    /// transaction touched the same data, or the index worker is behind)
    /// is sent again, as HelixDB asks, a few times with a growing pause.
    pub async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, String)> {
        let (status, text, _) = self.send_timed(method, path, body).await?;
        Ok((status, text))
    }

    /// [`Api::send`], with the server's own time for the request (its
    /// `Server-Timing` header, every phase added up, in milliseconds).
    pub async fn send_timed(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, String, Option<f64>)> {
        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| Error::Query(format!("Método HTTP no válido: {method}")))?;
        let mut pause = std::time::Duration::from_millis(50);
        for attempt in 0.. {
            let mut rb = self
                .client
                .request(m.clone(), format!("{}{path}", self.base));
            if let Some(db) = &self.database {
                rb = rb.header(DATABASE_HEADER, db);
            }
            if let Some(b) = body {
                rb = rb
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(b.to_string());
            }
            let resp = rb.send().await.map_err(http::net_err)?;
            let status = resp.status().as_u16();
            let timing = resp
                .headers()
                .get("server-timing")
                .and_then(|v| v.to_str().ok())
                .and_then(crate::plan::server_timing);
            let text = resp.text().await.map_err(http::net_err)?;
            if attempt < RETRIES && (status == 409 || status == 429) && retryable(&text) {
                tokio::time::sleep(pause).await;
                pause *= 2;
                continue;
            }
            return Ok((status, text, timing));
        }
        unreachable!("the loop returns")
    }

    /// Sends a request; an answer of 400 and up is the server's error.
    pub async fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<J> {
        let (status, text) = self.send(method, path, body).await?;
        if status >= 400 {
            return Err(error_of(status, &text));
        }
        if text.trim().is_empty() {
            return Ok(J::Null);
        }
        Ok(J::parse(&text).unwrap_or(J::Str(text)))
    }

    /// A native query (`POST /v2/query`).
    pub async fn query(&self, body: &J) -> Result<J> {
        self.call("POST", "/v2/query", Some(&body.compact())).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_texts() {
        assert_eq!(
            error_text(
                404,
                r#"{"error":"index_not_found","msg":"planner error: missing Node vector index for `Doc.e`"}"#
            ),
            "planner error: missing Node vector index for `Doc.e` (index_not_found, HTTP 404)"
        );
        assert_eq!(error_text(405, ""), "HTTP 405");
        assert_eq!(error_text(502, "Bad gateway"), "Bad gateway (HTTP 502)");
    }

    #[test]
    fn retryable_errors() {
        assert!(retryable(
            r#"{"error":"transaction_conflict","msg":"x","retryable":true}"#
        ));
        assert!(!retryable(
            r#"{"error":"unique_constraint_violation","msg":"x","retryable":false}"#
        ));
        assert!(!retryable(r#"{"error":"syntax_error","msg":"x"}"#));
    }

    #[test]
    fn cypher_errors_point_at_the_statement() {
        let body = r#"{"error":"syntax_error","msg":"unexpected token","details":{"detail":"unexpected_token","phase":"compile","span":{"start":9,"end":12}}}"#;
        let Error::Statement(se) = error_of(400, body) else {
            panic!("a statement error")
        };
        assert_eq!(se.offset, Some(9));
        assert_eq!(se.code.as_deref(), Some("syntax_error"));
        let Error::Statement(se) = error_of(
            409,
            r#"{"error":"unique_constraint_violation","msg":"x","retryable":false}"#,
        ) else {
            panic!("a statement error")
        };
        assert_eq!(se.offset, None);
        assert!(matches!(error_of(500, "boom"), Error::Query(_)));
    }
}
