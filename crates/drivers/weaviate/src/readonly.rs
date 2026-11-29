//! Read-only connections: what only reads. An allowlist, never a list of
//! what writes: anything not named here is refused.
//!
//! - GraphQL: queries only (`{ … }` or `query`), fragments with them; a
//!   `mutation` or `subscription` is refused, and so is a text this reader
//!   can't parse (the server might read it another way).
//! - REST: `GET` and `HEAD`, and the `POST`s that only read: GraphQL sent
//!   through `/v1/graphql` (and `/v1/graphql/batch`) with queries only, an
//!   object's validation and a role's permission check.

use crate::gql::{self, OpKind};
use dbine_driver_elasticsearch::console::Request;
use dbine_driver_elasticsearch::json::J;

/// Whether a GraphQL document only reads.
pub fn graphql_reads(text: &str) -> bool {
    match gql::parse(text) {
        Ok(defs) => gql::operations(&defs).all(|(k, _)| k == OpKind::Query),
        Err(_) => false,
    }
}

/// The path's segments, or `None` when a URL parser could read it another
/// way (dot segments, encoded or back slashes, empty segments, a fragment).
fn safe_segments(path: &str) -> Option<Vec<&str>> {
    let path = path.split('?').next().unwrap_or_default();
    let path = path.strip_suffix('/').unwrap_or(path);
    let rest = path.strip_prefix('/')?;
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace();
    if rest.is_empty() || rest.contains(unsafe_char) {
        return None;
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return None;
    }
    Some(segments)
}

/// The GraphQL texts of a `/v1/graphql` body: one `{"query": …}`, or a
/// list of them (`/batch`).
fn graphql_bodies(body: Option<&str>) -> Option<Vec<String>> {
    let j = J::parse(body?).ok()?;
    let one = |q: &J| q.get("query").and_then(J::as_str).map(str::to_string);
    match &j {
        J::Arr(items) => items.iter().map(one).collect(),
        other => Some(vec![one(other)?]),
    }
}

/// Whether a REST request only reads.
pub fn rest_reads(req: &Request) -> bool {
    let Some(segments) = safe_segments(&req.path) else {
        return false;
    };
    match req.method.to_ascii_uppercase().as_str() {
        "GET" | "HEAD" => true,
        "POST" => match segments.as_slice() {
            ["v1", "graphql"] | ["v1", "graphql", "batch"] => graphql_bodies(req.body.as_deref())
                .is_some_and(|qs| !qs.is_empty() && qs.iter().all(|q| graphql_reads(q))),
            ["v1", "objects", "validate"] => true,
            ["v1", "authz", "roles", _, "has-permission"] => true,
            _ => false,
        },
        _ => false,
    }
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
    fn graphql_queries_pass_and_mutations_dont() {
        assert!(graphql_reads("{ Get { A { x } } }"));
        assert!(graphql_reads(
            "query Q { Get { A { ...F } } }\nfragment F on A { x }"
        ));
        assert!(graphql_reads("{ Aggregate { A { meta { count } } } }"));
        assert!(!graphql_reads("mutation { x }"));
        assert!(!graphql_reads("{ Get { A { x } } } mutation M { y }"));
        assert!(!graphql_reads("subscription { x }"));
        // Not read as GraphQL: refused, whatever the server would make of it.
        assert!(!graphql_reads("{ Get { A { x }"));
        assert!(!graphql_reads(""));
    }

    #[test]
    fn rest_reads_pass() {
        for (m, p, b) in [
            ("GET", "/v1/schema", None),
            ("GET", "/v1/schema/A/tenants", None),
            ("GET", "/v1/objects?class=A&limit=5", None),
            (
                "GET",
                "/v1/objects/A/00000000-0000-0000-0000-000000000001",
                None,
            ),
            (
                "HEAD",
                "/v1/objects/A/00000000-0000-0000-0000-000000000001",
                None,
            ),
            ("GET", "/v1/nodes?output=verbose", None),
            ("GET", "/v1/meta", None),
            ("get", "/v1/backups/filesystem/", None),
            (
                "POST",
                "/v1/graphql",
                Some(r#"{"query":"{ Get { A { x } } }"}"#),
            ),
            (
                "POST",
                "/v1/graphql/batch",
                Some(
                    r#"[{"query":"{ Get { A { x } } }"},{"query":"query { Aggregate { A { meta { count } } } }"}]"#,
                ),
            ),
            ("POST", "/v1/objects/validate", Some(r#"{"class":"A"}"#)),
            ("POST", "/v1/authz/roles/viewer/has-permission", Some("{}")),
        ] {
            assert!(rest_reads(&req(m, p, b)), "{m} {p}");
        }
    }

    #[test]
    fn writes_and_anything_else_are_refused() {
        for (m, p, b) in [
            ("POST", "/v1/schema", Some("{}")),
            ("PUT", "/v1/schema/A", Some("{}")),
            ("DELETE", "/v1/schema/A", None),
            ("POST", "/v1/schema/A/properties", Some("{}")),
            ("POST", "/v1/schema/A/tenants", Some("[]")),
            ("PUT", "/v1/schema/A/tenants", Some("[]")),
            ("DELETE", "/v1/schema/A/tenants", Some("[]")),
            ("POST", "/v1/objects", Some("{}")),
            ("PUT", "/v1/objects/A/1", Some("{}")),
            ("PATCH", "/v1/objects/A/1", Some("{}")),
            ("DELETE", "/v1/objects/A/1", None),
            ("POST", "/v1/objects/A/1/references/by", Some("{}")),
            ("POST", "/v1/batch/objects", Some("{}")),
            ("DELETE", "/v1/batch/objects", Some("{}")),
            ("POST", "/v1/batch/references", Some("[]")),
            ("POST", "/v1/backups/filesystem", Some("{}")),
            ("POST", "/v1/backups/filesystem/b1/restore", Some("{}")),
            ("POST", "/v1/authz/roles", Some("{}")),
            ("POST", "/v1/users/db/x", None),
            ("POST", "/v1/graphql", Some(r#"{"query":"mutation { x }"}"#)),
            ("POST", "/v1/graphql", Some(r#"{"query":"{ Get { A"}"#)),
            ("POST", "/v1/graphql", Some("not json")),
            ("POST", "/v1/graphql", None),
            (
                "POST",
                "/v1/graphql/batch",
                Some(r#"[{"query":"{ a }"},{"query":"mutation { b }"}]"#),
            ),
            ("OPTIONS", "/v1/schema", None),
            // Paths whose meaning a URL parser could change on the way.
            ("GET", "/v1/objects/../schema", None),
            (
                "POST",
                "/v1/objects/validate/../../batch/objects",
                Some("{}"),
            ),
            ("POST", "/v1/objects/%2e%2e/batch", Some("{}")),
            ("POST", "/v1/graphql%2F..", Some("{}")),
            ("POST", "/v1\\graphql", Some("{}")),
            ("POST", "v1/objects/validate", Some("{}")),
            ("POST", "//v1/objects/validate", Some("{}")),
            ("POST", "/v1/objects/validate#x", Some("{}")),
        ] {
            assert!(!rest_reads(&req(m, p, b)), "{m} {p}");
        }
    }
}
