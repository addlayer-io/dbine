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
//!
//! `Session::run_read_only` (the reads MCP and the assistant run without
//! asking) sends a native read rebuilt by [`enforced`]: `"request_type":
//! "read"` and the read batch, once each, so the server reads it as a read
//! whatever else the text repeats.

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

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: a request whose [`request`] verdict isn't a plain
/// read, and every Cypher or SQL statement, whose read check needs the
/// server's explain. `None` when the console doesn't parse.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    use crate::console::Unit;
    let units = crate::console::parse_located(text).ok()?;
    Some(
        units
            .iter()
            .filter_map(|l| {
                let keyword = match &l.unit {
                    Unit::Rest(r) if request(r) != Verdict::Read => {
                        format!("{} {}", r.method, r.path_only())
                    }
                    Unit::Rest(_) => return None,
                    Unit::Cypher(s) | Unit::Sql(s) => {
                        s.split_whitespace().next().unwrap_or("…").to_uppercase()
                    }
                };
                Some(dbine_driver::Change {
                    keyword,
                    start: l.offset,
                    end: l.end,
                    line: l.line,
                })
            })
            .collect(),
    )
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

/// A native read as `Session::run_read_only` sends it, so that the server enforces it whatever
/// else the text holds: `POST /v2/query`, `"request_type": "read"` first, the read batch alone
/// under `query`, and every other key once (the last of each, as [`request`] and serde_json
/// read a repeated one).
/// `None`: not a native read [`request`] runs (a write, a GET, an explain), or one with a query
/// string, whose parameters DBine doesn't know.
pub fn enforced(req: &Request) -> Option<Request> {
    let path = req.path_only();
    let path = path.strip_suffix('/').unwrap_or(path);
    if path != "/v2/query" || req.path.contains('?') || request(req) != Verdict::Read {
        return None;
    }
    let body = J::parse(req.body.as_deref()?).ok()?;
    let read = body.at(&["query", "read"])?.clone();
    let mut out: Vec<(String, J)> = vec![("request_type".into(), J::Str("read".into()))];
    for (k, v) in body.as_obj()? {
        if k == "request_type" {
            continue;
        }
        let v = if k == "query" {
            J::Obj(vec![("read".into(), read.clone())])
        } else {
            v.clone()
        };
        out.push((k.clone(), v));
    }
    Some(Request {
        method: "POST".into(),
        path: "/v2/query".into(),
        body: Some(J::Obj(out).compact()),
    })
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

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        let read = r#"{"request_type":"read","query":{"read":{"entries":[],"returns":[]}}}"#;
        let write = r#"{"request_type":"write","query":{"write":{"entries":[],"returns":[]}}}"#;
        let s = format!("GET /healthz\n\nPOST /v2/query\n{read}\n\nPOST /v2/query\n{write}\n\nMATCH (n) RETURN n;\nSELECT 1;");
        assert_eq!(change_lines(changes(&s)), [6, 9, 10]);
        assert_eq!(change_lines(changes("GET /healthz")), Vec::<u32>::new());
    }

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

    /// What `run_read_only` sends for a native read: `POST /v2/query` with `request_type` read
    /// and only the read batch, once each, whatever else the text repeats or holds.
    #[test]
    fn enforced_native_reads_are_rebuilt_as_reads() {
        let read = r#"{"request_type":"read","query_name":"q","query":{"read":{"entries":[],"returns":["a"]}}}"#;
        let sent = enforced(&req("POST", "/v2/query", Some(read))).unwrap();
        assert_eq!(
            (sent.method.as_str(), sent.path.as_str()),
            ("POST", "/v2/query")
        );
        assert_eq!(
            sent.body.as_deref(),
            Some(
                r#"{"request_type":"read","query_name":"q","query":{"read":{"entries":[],"returns":["a"]}}}"#
            )
        );
        // A repeated key: the last one counts (as serde_json reads it), and goes once.
        let twice = r#"{"request_type":"write","query":{"write":{"entries":[3]}},"request_type":"read","query":{"read":{"entries":[1]}}}"#;
        assert_eq!(
            enforced(&req("POST", "/v2/query", Some(twice)))
                .unwrap()
                .body
                .as_deref(),
            Some(r#"{"request_type":"read","query":{"read":{"entries":[1]}}}"#)
        );
        // `request_type` after the batch: still first in what goes.
        let late = r#"{"query":{"read":{"entries":[]}},"request_type":"read"}"#;
        assert_eq!(
            enforced(&req("post", "/v2/query/", Some(late)))
                .unwrap()
                .body
                .as_deref(),
            Some(r#"{"request_type":"read","query":{"read":{"entries":[]}}}"#)
        );
        // Not a native read: a write, a query string, another path, no body.
        let write = r#"{"request_type":"write","query":{"write":{"entries":[]}}}"#;
        assert_eq!(enforced(&req("POST", "/v2/query", Some(write))), None);
        let write_last = r#"{"request_type":"read","request_type":"write","query":{"read":{}}}"#;
        assert_eq!(enforced(&req("POST", "/v2/query", Some(write_last))), None);
        let both =
            r#"{"request_type":"read","query":{"read":{"entries":[]},"write":{"entries":[]}}}"#;
        assert_eq!(enforced(&req("POST", "/v2/query", Some(both))), None);
        assert_eq!(enforced(&req("POST", "/v2/query?x=1", Some(read))), None);
        assert_eq!(enforced(&req("POST", "/v2/cypher", Some(read))), None);
        assert_eq!(enforced(&req("GET", "/healthz", None)), None);
        assert_eq!(enforced(&req("POST", "/v2/query", None)), None);
        assert_eq!(enforced(&req("POST", "/v2/query", Some("[1]"))), None);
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
