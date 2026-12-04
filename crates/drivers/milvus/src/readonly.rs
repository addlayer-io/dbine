//! Read-only connections: the console requests that only read. An
//! allowlist, never a list of what writes: anything not named here is
//! refused, `collections/load` and `release` included (they change what
//! the server holds in memory).

use dbine_driver_elasticsearch::console::{self, Command, Request};

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each request [`allows`] refuses, and any SQL
/// (Milvus has no SQL here: the driver refuses it, so it asks too). `None` when the console doesn't parse.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    let cmds = console::parse_located(text).ok()?;
    Some(
        cmds.iter()
            .filter(|c| match &c.command {
                Command::Http(r) => !allows(r),
                Command::Sql(_) => true,
            })
            .map(console::Located::change)
            .collect(),
    )
}

/// The endpoints (after `/v2/vectordb/`) that only read.
pub const READS: &[&str] = &[
    "collections/list",
    "collections/has",
    "collections/describe",
    "collections/get_stats",
    "collections/get_load_state",
    "collections/get_compaction_state",
    "databases/list",
    "databases/describe",
    "partitions/list",
    "partitions/has",
    "partitions/get_stats",
    "indexes/list",
    "indexes/describe",
    "aliases/list",
    "aliases/describe",
    "entities/query",
    "entities/get",
    "entities/search",
    "entities/hybrid_search",
    "entities/advanced_search",
    "users/list",
    "users/describe",
    "roles/list",
    "roles/describe",
    "privilege_groups/list",
    "resource_groups/list",
    "resource_groups/describe",
    "jobs/import/list",
    "jobs/import/describe",
    "jobs/import/get_progress",
    "segments/describe",
    "quotacenter/describe",
    "requests/running/list",
    "snapshots/list",
    "snapshots/describe",
    "common/run_analyzer",
];

/// The endpoint a request names (`collections/list`), from
/// `/v2/vectordb/collections/list` or the short `/collections/list`.
/// `None` for a path that isn't one, or that a URL parser could read
/// another way (dot segments, encoded or back slashes, empty segments, a
/// query string or a fragment).
pub fn endpoint(path: &str) -> Option<String> {
    let rest = path.strip_prefix('/')?;
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#' | '?') || c.is_control() || c.is_whitespace();
    if rest.is_empty() || rest.contains(unsafe_char) {
        return None;
    }
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let segments: Vec<&str> = rest.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return None;
    }
    let tail = match segments.as_slice() {
        ["v2", "vectordb", tail @ ..] if !tail.is_empty() => tail,
        ["v2", ..] | ["v1", ..] => return None,
        all => all,
    };
    Some(tail.join("/"))
}

/// Whether `req` only reads: `POST` to one of [`READS`].
pub fn allows(req: &Request) -> bool {
    req.method.eq_ignore_ascii_case("POST")
        && endpoint(&req.path).is_some_and(|e| READS.contains(&e.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        let s = "POST /v2/vectordb/collections/list\n{}\n\nPOST /v2/vectordb/entities/query\n{}\n\nPOST /v2/vectordb/collections/drop\n{}\n\nGET /v2/vectordb/collections/list";
        assert_eq!(change_lines(changes(s)), [7, 10]);
        assert_eq!(
            change_lines(changes(
                "POST /v2/vectordb/collections/list\n{}\n\nPOST /v2/vectordb/entities/query\n{}"
            )),
            Vec::<u32>::new()
        );
        assert!(changes("GE /x").is_none());
    }

    fn req(method: &str, path: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            body: None,
        }
    }

    #[test]
    fn endpoints_long_and_short() {
        assert_eq!(
            endpoint("/v2/vectordb/entities/query").as_deref(),
            Some("entities/query")
        );
        assert_eq!(
            endpoint("/entities/query/").as_deref(),
            Some("entities/query")
        );
        assert_eq!(endpoint("/v2/vectordb"), None);
        assert_eq!(endpoint("/v1/vector/collections"), None);
        assert_eq!(endpoint("/entities/query?x=1"), None);
    }

    #[test]
    fn reads_pass() {
        for p in [
            "/v2/vectordb/collections/list",
            "/v2/vectordb/collections/describe",
            "/v2/vectordb/collections/get_load_state",
            "/v2/vectordb/databases/list",
            "/v2/vectordb/indexes/describe",
            "/v2/vectordb/aliases/list",
            "/v2/vectordb/partitions/list",
            "/v2/vectordb/entities/query",
            "/v2/vectordb/entities/get",
            "/v2/vectordb/entities/search",
            "/v2/vectordb/entities/hybrid_search",
            "/v2/vectordb/users/list",
            "/v2/vectordb/roles/describe",
            "/entities/search",
        ] {
            assert!(allows(&req("POST", p)), "{p}");
        }
        assert!(allows(&req("post", "/collections/list")));
    }

    #[test]
    fn writes_and_anything_else_are_refused() {
        for (m, p) in [
            ("POST", "/v2/vectordb/collections/create"),
            ("POST", "/v2/vectordb/collections/drop"),
            ("POST", "/v2/vectordb/collections/load"),
            ("POST", "/v2/vectordb/collections/release"),
            ("POST", "/v2/vectordb/collections/rename"),
            ("POST", "/v2/vectordb/collections/alter_properties"),
            ("POST", "/v2/vectordb/collections/compact"),
            ("POST", "/v2/vectordb/collections/flush"),
            ("POST", "/v2/vectordb/collections/truncate"),
            ("POST", "/v2/vectordb/collections/fields/add"),
            ("POST", "/v2/vectordb/entities/insert"),
            ("POST", "/v2/vectordb/entities/upsert"),
            ("POST", "/v2/vectordb/entities/delete"),
            ("POST", "/v2/vectordb/indexes/create"),
            ("POST", "/v2/vectordb/indexes/drop"),
            ("POST", "/v2/vectordb/aliases/create"),
            ("POST", "/v2/vectordb/aliases/alter"),
            ("POST", "/v2/vectordb/partitions/create"),
            ("POST", "/v2/vectordb/databases/create"),
            ("POST", "/v2/vectordb/users/create"),
            ("POST", "/v2/vectordb/roles/grant_privilege"),
            ("POST", "/v2/vectordb/jobs/import/create"),
            ("POST", "/v2/vectordb/requests/running/cancel"),
            ("GET", "/v2/vectordb/collections/list"),
            ("PUT", "/v2/vectordb/collections/list"),
            ("POST", "/v1/vector/insert"),
            // Paths whose meaning a URL parser could change on the way.
            ("POST", "/v2/vectordb/entities/query/../delete"),
            ("POST", "/v2/vectordb/entities/./delete"),
            ("POST", "/v2/vectordb/entities/%2e%2e/delete"),
            ("POST", "/v2/vectordb/entities%2Fdelete"),
            ("POST", "/v2/vectordb/entities\\delete"),
            ("POST", "//v2/vectordb/entities/query"),
            ("POST", "/v2/vectordb//entities/query"),
            ("POST", "/v2/vectordb/entities/query#x"),
            ("POST", "/v2/vectordb/entities/query?x"),
            ("POST", "v2/vectordb/entities/query"),
        ] {
            assert!(!allows(&req(m, p)), "{m} {p}");
        }
    }
}
