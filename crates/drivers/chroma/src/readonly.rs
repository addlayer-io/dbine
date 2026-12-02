//! Read-only connections: the console requests that only read. An
//! allowlist, never a list of what writes: anything not named here is
//! refused. It looks at the path Chroma gets ([`crate::paths::absolute`]).

/// What may follow `/collections/<c>/` in a read sent with `POST`.
const POST_READS: &[&str] = &["get", "query", "search"];

/// Whether `method` on `path` only reads: any `GET` of the API, and `POST`
/// to a collection's `get`, `query` and `search`. A path a URL parser could
/// read another way (dot segments, encoded or back slashes, empty segments,
/// a fragment) is refused whatever its method.
pub fn allows(method: &str, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or_default();
    let path = path.strip_suffix('/').unwrap_or(path);
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace();
    if rest.is_empty() || rest.contains(unsafe_char) {
        return false;
    }
    let s: Vec<&str> = rest.split('/').collect();
    if s.iter().any(|x| x.is_empty() || *x == "." || *x == "..") {
        return false;
    }
    if s.len() < 2 || s[0] != "api" || s[1] != "v2" {
        return false;
    }
    match method.to_ascii_uppercase().as_str() {
        "GET" => true,
        // tenants/<t>/databases/<d>/collections/<c>/<read>
        "POST" => {
            s.len() == 9
                && s[2] == "tenants"
                && s[4] == "databases"
                && s[6] == "collections"
                && POST_READS.contains(&s[8])
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: &str = "/api/v2/tenants/default_tenant/databases/default_database";

    #[test]
    fn reads_pass() {
        for (m, p) in [
            ("GET", "/api/v2/version".to_string()),
            ("GET", "/api/v2/heartbeat".to_string()),
            ("GET", "/api/v2/auth/identity".to_string()),
            (
                "GET",
                "/api/v2/tenants/default_tenant/databases".to_string(),
            ),
            ("GET", format!("{DB}/collections")),
            ("GET", format!("{DB}/collections?limit=5")),
            ("GET", format!("{DB}/collections/docs")),
            ("GET", format!("{DB}/collections/docs/count")),
            ("GET", format!("{DB}/collections_count")),
            ("POST", format!("{DB}/collections/docs/get")),
            ("POST", format!("{DB}/collections/docs/query")),
            ("POST", format!("{DB}/collections/docs/search")),
            ("post", format!("{DB}/collections/docs/get/")),
        ] {
            assert!(allows(m, &p), "{m} {p}");
        }
    }

    #[test]
    fn writes_and_anything_else_are_refused() {
        for (m, p) in [
            ("POST", format!("{DB}/collections")),
            ("PUT", format!("{DB}/collections/docs")),
            ("DELETE", format!("{DB}/collections/docs")),
            ("POST", format!("{DB}/collections/docs/add")),
            ("POST", format!("{DB}/collections/docs/upsert")),
            ("POST", format!("{DB}/collections/docs/update")),
            ("POST", format!("{DB}/collections/docs/delete")),
            ("POST", format!("{DB}/collections/docs/fork")),
            ("POST", format!("{DB}/collections/docs/functions/attach")),
            (
                "POST",
                "/api/v2/tenants/default_tenant/databases".to_string(),
            ),
            ("DELETE", DB.to_string()),
            ("POST", "/api/v2/tenants".to_string()),
            ("PATCH", "/api/v2/tenants/default_tenant".to_string()),
            ("POST", "/api/v2/reset".to_string()),
            ("HEAD", format!("{DB}/collections")),
            ("OPTIONS", format!("{DB}/collections")),
            // Outside the API, and paths a URL parser could read another way.
            ("GET", "/other".to_string()),
            ("POST", format!("{DB}/collections/docs/get/../delete")),
            ("POST", format!("{DB}/collections/docs/./delete")),
            ("POST", format!("{DB}/collections/docs/%2e%2e/delete")),
            ("POST", format!("{DB}/collections/docs%2Fdelete")),
            ("POST", format!("{DB}/collections/docs\\delete")),
            ("GET", format!("{DB}/../../reset")),
            ("POST", format!("/{DB}/collections/docs/get")),
            ("POST", format!("{DB}/collections//get")),
            ("POST", format!("{DB}/collections/docs/get#x")),
            ("POST", format!("{DB}/collections/docs/get/x")),
        ] {
            assert!(!allows(m, &p), "{m} {p}");
        }
    }
}
