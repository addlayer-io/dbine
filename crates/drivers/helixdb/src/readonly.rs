//! Read-only connections: what the console may run. An allowlist, never a
//! list of what writes: anything not named here is refused.
//!
//! - A native query with `"request_type": "read"`: HelixDB itself refuses a
//!   read batch that holds a mutation ("contains a persistent mutation"),
//!   so the server enforces it.
//! - A Cypher or SQL statement whose plan HelixDB reports as a read
//!   (`POST /v2/cypher/explain` or `/v2/sql/explain`, `"effect": "Read"`):
//!   the server works out the effect from the statement, so the driver
//!   asks it before running the statement.
//! - The explains themselves (they plan without running) and the health and
//!   diagnostics `GET`s.

use dbine_driver_elasticsearch::console::Request;
use dbine_driver_elasticsearch::json::J;

/// What a read-only connection does with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It only reads: run it.
    Read,
    /// Run it only if this explain (path and body) says it reads.
    Explain(&'static str, String),
    Refused,
}

const GETS: &[&str] = &["/healthz", "/readyz", "/health", "/v2/diagnostics"];

/// A path a URL parser could read another way (dot segments, encoded or
/// back slashes, a fragment, blanks).
fn odd(path: &str) -> bool {
    path.contains(|c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace())
        || path.split('/').any(|s| s == "." || s == "..")
        || path.contains("//")
}

/// The verdict for a console request.
pub fn request(req: &Request) -> Verdict {
    let path = req.path_only();
    let path = path
        .strip_suffix('/')
        .filter(|p| !p.is_empty())
        .unwrap_or(path);
    if odd(&req.path) {
        return Verdict::Refused;
    }
    match (req.method.to_ascii_uppercase().as_str(), path) {
        ("GET", p) if GETS.contains(&p) => Verdict::Read,
        ("POST", "/v2/query") => {
            let read = req
                .body
                .as_deref()
                .and_then(|b| J::parse(b).ok())
                .is_some_and(|b| {
                    b.get("request_type").and_then(J::as_str) == Some("read")
                        && b.at(&["query", "read"]).is_some()
                        && b.at(&["query", "write"]).is_none()
                });
            if read {
                Verdict::Read
            } else {
                Verdict::Refused
            }
        }
        ("POST", "/v2/cypher/explain" | "/v2/sql/explain") => Verdict::Read,
        ("POST", "/v2/cypher") => {
            Verdict::Explain("/v2/cypher/explain", req.body.clone().unwrap_or_default())
        }
        ("POST", "/v2/sql") => {
            Verdict::Explain("/v2/sql/explain", req.body.clone().unwrap_or_default())
        }
        _ => Verdict::Refused,
    }
}

/// The explain of a Cypher (`sql`: false) or SQL statement.
pub fn statement(text: &str, sql: bool) -> Verdict {
    let body = J::Obj(vec![("query".into(), J::Str(text.to_string()))]).compact();
    let path = if sql {
        "/v2/sql/explain"
    } else {
        "/v2/cypher/explain"
    };
    Verdict::Explain(path, body)
}

/// Whether an explain's answer is a read (`"effect": "Read"`).
pub fn reads(explain: &J) -> bool {
    explain.get("effect").and_then(J::as_str) == Some("Read")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, body: Option<&str>) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            body: body.map(str::to_string),
        }
    }

    #[test]
    fn native_reads_and_writes() {
        let read = r#"{"request_type":"read","query":{"read":{"entries":[],"returns":[]}}}"#;
        let write = r#"{"request_type":"write","query":{"write":{"entries":[],"returns":[]}}}"#;
        assert_eq!(
            request(&req("POST", "/v2/query", Some(read))),
            Verdict::Read
        );
        assert_eq!(
            request(&req("POST", "/v2/query", Some(write))),
            Verdict::Refused
        );
        assert_eq!(request(&req("POST", "/v2/query", None)), Verdict::Refused);
        assert_eq!(
            request(&req("POST", "/v2/query", Some("{"))),
            Verdict::Refused
        );
        // `request_type` and the batch must both be the read's.
        let mixed = r#"{"request_type":"read","query":{"write":{"entries":[]}}}"#;
        assert_eq!(
            request(&req("POST", "/v2/query", Some(mixed))),
            Verdict::Refused
        );
        assert_eq!(
            request(&req("POST", "/v2/query?x=1", Some(read))),
            Verdict::Read
        );
        assert_eq!(
            request(&req("PUT", "/v2/query", Some(read))),
            Verdict::Refused
        );
    }

    #[test]
    fn cypher_and_sql_go_through_their_explain() {
        let body = r#"{"query":"MATCH (n) RETURN n"}"#;
        assert_eq!(
            request(&req("POST", "/v2/cypher", Some(body))),
            Verdict::Explain("/v2/cypher/explain", body.into())
        );
        assert_eq!(
            request(&req("POST", "/v2/sql", Some(body))),
            Verdict::Explain("/v2/sql/explain", body.into())
        );
        assert_eq!(
            request(&req("POST", "/v2/cypher/explain", Some(body))),
            Verdict::Read
        );
        assert_eq!(
            request(&req("POST", "/v2/sql/explain", Some(body))),
            Verdict::Read
        );
        assert_eq!(
            statement("MATCH (n) RETURN n", false),
            Verdict::Explain(
                "/v2/cypher/explain",
                r#"{"query":"MATCH (n) RETURN n"}"#.into()
            )
        );
        assert_eq!(
            statement("SELECT 1", true),
            Verdict::Explain("/v2/sql/explain", r#"{"query":"SELECT 1"}"#.into())
        );
    }

    #[test]
    fn gets_and_odd_paths() {
        assert_eq!(request(&req("GET", "/healthz", None)), Verdict::Read);
        assert_eq!(
            request(&req("GET", "/v2/diagnostics?audit=labels", None)),
            Verdict::Read
        );
        assert_eq!(request(&req("GET", "/v2/other", None)), Verdict::Refused);
        assert_eq!(
            request(&req("POST", "/v2/../v2/query", Some("{}"))),
            Verdict::Refused
        );
        assert_eq!(
            request(&req("POST", "/v2/%71uery", Some("{}"))),
            Verdict::Refused
        );
    }

    #[test]
    fn explain_effects() {
        assert!(reads(
            &J::parse(r#"{"effect":"Read","operators":[]}"#).unwrap()
        ));
        assert!(!reads(&J::parse(r#"{"effect":"Write"}"#).unwrap()));
        assert!(!reads(&J::parse(r#"{}"#).unwrap()));
    }
}
