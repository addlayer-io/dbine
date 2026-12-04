//! Read-only connections: the console requests that only read. An
//! allowlist, never a list of what writes: anything not named here is
//! refused.

use dbine_driver_elasticsearch::console::{self, Command, Request};

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each request [`allows`] refuses, and any SQL
/// (Pinecone has no SQL: the driver refuses it, so it asks too). `None` when the console doesn't parse.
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

/// What may follow `/indexes/<index>/` in a read sent with `POST`: a
/// search, the index's stats, a fetch by metadata, a search of an
/// integrated index's records.
const POST_READS: &[&str] = &["query", "describe_index_stats", "vectors/fetch_by_metadata"];

/// Whether `req` only reads: any `GET` (Pinecone's `GET`s list, describe or
/// fetch), and `POST` to the endpoints that search or fetch. A path a URL
/// parser could read another way (dot segments, encoded or back slashes,
/// empty segments, a fragment) is refused whatever its method.
pub fn allows(req: &Request) -> bool {
    let path = req.path.split('?').next().unwrap_or_default();
    let path = path.strip_suffix('/').unwrap_or(path);
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace();
    if rest.is_empty() || rest.contains(unsafe_char) || req.path.contains('#') {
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
        "POST" => match segments.as_slice() {
            ["indexes", _, "records", "namespaces", _, "search"] => true,
            // A document index's reads (API 2026-07), with the namespace in
            // the path or DBine's shorthand for the tab's.
            ["indexes", _, "namespaces", _, "documents", op] | ["indexes", _, "documents", op] => {
                matches!(*op, "search" | "fetch" | "list")
            }
            ["indexes", _, op @ ..] => POST_READS.contains(&op.join("/").as_str()),
            _ => false,
        },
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
        let s = "GET /indexes\n\nPOST /indexes/movies/query\n{}\n\nPOST /indexes\n{}\n\nDELETE /indexes/movies";
        assert_eq!(change_lines(changes(s)), [6, 9]);
        assert_eq!(
            change_lines(changes("GET /indexes\n\nPOST /indexes/movies/query\n{}")),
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
            ("GET", "/indexes"),
            ("GET", "/indexes/movies"),
            ("GET", "/collections"),
            ("GET", "/backups"),
            ("GET", "/restore-jobs"),
            ("GET", "/indexes/movies/backups"),
            ("GET", "/indexes/movies/vectors/fetch?ids=a"),
            ("GET", "/indexes/movies/vectors/list?limit=5&fetch=true"),
            ("GET", "/indexes/movies/namespaces"),
            ("GET", "/indexes/movies/bulk/imports"),
            ("GET", "/indexes/movies/describe_index_stats"),
            ("POST", "/indexes/movies/query"),
            ("POST", "/indexes/movies/describe_index_stats"),
            ("POST", "/indexes/movies/vectors/fetch_by_metadata"),
            ("POST", "/indexes/movies/records/namespaces/en/search"),
            ("post", "/indexes/movies/query/"),
        ] {
            assert!(allows(&req(m, p)), "{m} {p}");
        }
    }

    #[test]
    fn writes_and_anything_else_are_refused() {
        for (m, p) in [
            ("POST", "/indexes"),
            ("POST", "/indexes/create-for-model"),
            ("PATCH", "/indexes/movies"),
            ("DELETE", "/indexes/movies"),
            ("POST", "/indexes/movies/backups"),
            ("POST", "/collections"),
            ("DELETE", "/collections/c"),
            ("POST", "/backups/b/create-index"),
            ("POST", "/indexes/movies/vectors/upsert"),
            ("POST", "/indexes/movies/vectors/update"),
            ("POST", "/indexes/movies/vectors/delete"),
            ("POST", "/indexes/movies/namespaces"),
            ("DELETE", "/indexes/movies/namespaces/en"),
            ("POST", "/indexes/movies/bulk/imports"),
            ("DELETE", "/indexes/movies/bulk/imports/1"),
            ("POST", "/indexes/movies/records/namespaces/en/upsert"),
            ("POST", "/embed"),
            ("HEAD", "/indexes"),
            ("PUT", "/indexes/movies"),
            // Paths whose meaning a URL parser could change on the way.
            ("POST", "/indexes/movies/query/../vectors/delete"),
            ("POST", "/indexes/movies/./vectors/delete"),
            ("POST", "/indexes/movies/%2e%2e/vectors/delete"),
            ("POST", "/indexes/movies%2Fvectors/delete"),
            ("POST", "/indexes/movies\\vectors/delete"),
            ("GET", "/indexes/../collections/x?y"),
            ("POST", "indexes/movies/query"),
            ("POST", "//indexes/movies/query"),
            ("POST", "/indexes//query"),
            ("POST", "/indexes/movies/query#x"),
        ] {
            assert!(!allows(&req(m, p)), "{m} {p}");
        }
    }
}
