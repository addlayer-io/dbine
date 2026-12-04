//! Read-only connections: the console requests that only read. An
//! allowlist, never a list of what writes: anything not named here is
//! refused.

use dbine_driver_elasticsearch::console::{self, Command, Request};

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each request [`allows`] refuses, and any SQL
/// (Qdrant has no SQL: the driver refuses it, so it asks too). `None` when the console doesn't parse.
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

/// What may follow `/collections/<name>/` in a read sent with `POST`.
const POST_READS: &[&str] = &[
    "points",
    "points/scroll",
    "points/count",
    "points/query",
    "points/query/batch",
    "points/query/groups",
    "points/search",
    "points/search/batch",
    "points/search/groups",
    "points/search/matrix/pairs",
    "points/search/matrix/offsets",
    "points/recommend",
    "points/recommend/batch",
    "points/recommend/groups",
    "points/discover",
    "points/discover/batch",
    "facet",
];

/// Whether `req` only reads: any `GET`, and `POST` to the endpoints that
/// search, count or fetch points. A path a URL parser could read another way
/// (dot segments, encoded or back slashes, empty segments, a fragment) is
/// refused whatever its method.
pub fn allows(req: &Request) -> bool {
    let path = req.path.split('?').next().unwrap_or_default();
    let path = path.strip_suffix('/').unwrap_or(path);
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace();
    if rest.is_empty() || rest.contains(unsafe_char) {
        return false;
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return false;
    }
    match req.method.to_ascii_uppercase().as_str() {
        "GET" => true,
        "POST" => {
            segments.len() > 2
                && segments[0] == "collections"
                && POST_READS.contains(&segments[2..].join("/").as_str())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        let s = "GET /collections\n\nPOST /collections/demo/points/query\n{}\n\nPUT /collections/demo\n{}\n\nPOST /collections/demo/points/delete\n{}\n\nSELECT 1";
        assert_eq!(change_lines(changes(s)), [6, 9, 12]);
        assert_eq!(
            change_lines(changes(
                "GET /collections\n\nPOST /collections/demo/points/query\n{}"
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
    fn reads_pass() {
        for (m, p) in [
            ("GET", "/collections"),
            ("GET", "/collections/demo"),
            ("GET", "/collections/demo/points/1"),
            ("GET", "/aliases"),
            ("GET", "/collections/demo/aliases"),
            ("GET", "/telemetry"),
            ("GET", "/metrics"),
            ("GET", "/collections/demo/snapshots"),
            ("POST", "/collections/demo/points/scroll"),
            ("POST", "/collections/demo/points/query"),
            ("POST", "/collections/demo/points/query/batch"),
            ("POST", "/collections/demo/points/query/groups"),
            ("POST", "/collections/demo/points/search"),
            ("POST", "/collections/demo/points/search/batch"),
            ("POST", "/collections/demo/points/search/groups"),
            ("POST", "/collections/demo/points/search/matrix/pairs"),
            ("POST", "/collections/demo/points/search/matrix/offsets"),
            ("POST", "/collections/demo/points/recommend"),
            ("POST", "/collections/demo/points/recommend/batch"),
            ("POST", "/collections/demo/points/discover"),
            ("POST", "/collections/demo/points/count"),
            ("POST", "/collections/demo/points"),
            ("POST", "/collections/demo/facet"),
            ("post", "/collections/demo/points/scroll/?timeout=5"),
        ] {
            assert!(allows(&req(m, p)), "{m} {p}");
        }
    }

    #[test]
    fn writes_and_anything_else_are_refused() {
        for (m, p) in [
            ("PUT", "/collections/demo"),
            ("PATCH", "/collections/demo"),
            ("DELETE", "/collections/demo"),
            ("PUT", "/collections/demo/points"),
            ("POST", "/collections/demo/points/delete"),
            ("POST", "/collections/demo/points/payload"),
            ("PUT", "/collections/demo/points/payload"),
            ("POST", "/collections/demo/points/payload/delete"),
            ("POST", "/collections/demo/points/payload/clear"),
            ("PUT", "/collections/demo/points/vectors"),
            ("POST", "/collections/demo/points/vectors/delete"),
            ("POST", "/collections/demo/points/batch"),
            ("PUT", "/collections/demo/index"),
            ("POST", "/collections/demo/snapshots"),
            ("POST", "/collections/demo/snapshots/upload"),
            ("PUT", "/collections/demo/snapshots/recover"),
            ("POST", "/collections/aliases"),
            ("POST", "/snapshots"),
            ("POST", "/collections/demo/cluster"),
            ("HEAD", "/collections"),
            ("OPTIONS", "/collections"),
            // Paths whose meaning a URL parser could change on the way.
            ("POST", "/collections/demo/points/scroll/../delete"),
            ("POST", "/collections/demo/points/./delete"),
            ("POST", "/collections/demo/points/%2e%2e/delete"),
            ("POST", "/collections/demo%2Fpoints/delete"),
            ("POST", "/collections/demo\\points/delete"),
            ("GET", "/collections/demo/../../snapshots/x?y"),
            ("POST", "collections/demo/points/scroll"),
            ("POST", "//collections/demo/points/scroll"),
            ("POST", "/collections//points/scroll"),
            ("POST", "/collections/demo/points/scroll#x"),
        ] {
            assert!(!allows(&req(m, p)), "{m} {p}");
        }
    }
}
