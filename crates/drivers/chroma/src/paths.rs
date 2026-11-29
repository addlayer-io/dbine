//! Console paths. Chroma's own (`/api/v2/...`) go as they are; shorter ones
//! are relative to the connection, so a script runs on whichever database
//! the tab is on:
//!
//! - `/collections…` and `/collections_count`: under the connection's tenant
//!   and database (`/api/v2/tenants/<t>/databases/<d>/collections…`);
//! - `/databases…`: under its tenant (`/api/v2/tenants/<t>/databases…`);
//! - anything else (`/version`, `/heartbeat`, `/auth/identity`,
//!   `/tenants/<t>`…): under `/api/v2`.
//!
//! Chroma names a collection by its id (a UUID) in every request about its
//! records and in `PUT`; a path may name it by its name instead, and the
//! session looks the id up ([`needs_id`]).

/// The API every path goes under.
pub const API: &str = "/api/v2";

/// A path segment, percent-encoded.
pub fn seg(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `/api/v2/tenants/<t>/databases/<d>/collections`: where a database's
/// collections are.
pub fn collections(tenant: &str, database: &str) -> String {
    format!("{}/collections", database_path(tenant, database))
}

/// `/api/v2/tenants/<t>/databases/<d>`.
pub fn database_path(tenant: &str, database: &str) -> String {
    format!("{API}/tenants/{}/databases/{}", seg(tenant), seg(database))
}

/// The path Chroma takes for a console path (see the module's docs).
pub fn absolute(path: &str, tenant: &str, database: &str) -> String {
    if path == API || path.starts_with(&format!("{API}/")) || path.starts_with(&format!("{API}?")) {
        return path.to_string();
    }
    let first = path
        .trim_start_matches('/')
        .split(['/', '?'])
        .next()
        .unwrap_or_default();
    match first {
        "collections" | "collections_count" => {
            format!("{}{path}", database_path(tenant, database))
        }
        "databases" => format!("{API}/tenants/{}{path}", seg(tenant)),
        _ => format!("{API}{path}"),
    }
}

/// Text in the 8-4-4-4-12 form of a UUID.
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The segments of a path, without its query string.
fn segments(path: &str) -> Vec<&str> {
    path.split('?')
        .next()
        .unwrap_or_default()
        .split('/')
        .filter(|s| !s.is_empty())
        .collect()
}

/// `api/v2/tenants/<t>/databases/<d>/collections/<c>…`: the length of the
/// head up to `collections`.
const HEAD: usize = 7;

fn is_collections_head(s: &[&str]) -> bool {
    s.len() >= HEAD
        && s[0] == "api"
        && s[1] == "v2"
        && s[2] == "tenants"
        && s[4] == "databases"
        && s[6] == "collections"
}

/// A request about one collection whose path names it where Chroma wants
/// its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByName {
    /// `/api/v2/tenants/<t>/databases/<d>/collections`.
    pub collections: String,
    pub name: String,
    /// What follows the name (`/get`, `/count?x=1`), or `""`.
    pub rest: String,
}

/// Where `path` (an [`absolute`] one) names a collection by name in a
/// request that needs its id: everything under it, and `PUT` on it (`GET`
/// and `DELETE` of the collection itself take the name).
pub fn needs_id(method: &str, path: &str) -> Option<ByName> {
    let (collections, name) = collection_of(path)?;
    if name == "by-id" || is_uuid(&name) {
        return None;
    }
    // What follows the name, with the query string.
    let rest = path
        .strip_prefix(&format!("{collections}/{name}"))?
        .to_string();
    let on_itself = rest
        .split('?')
        .next()
        .unwrap_or_default()
        .trim_matches('/')
        .is_empty();
    if on_itself && !method.eq_ignore_ascii_case("PUT") {
        return None;
    }
    Some(ByName {
        collections,
        name,
        rest,
    })
}

/// The collection an [`absolute`] path is about: its collections path and
/// the name or id the path gives.
pub fn collection_of(path: &str) -> Option<(String, String)> {
    let s = segments(path);
    if !is_collections_head(&s) || s.len() <= HEAD {
        return None;
    }
    Some((format!("/{}", s[..HEAD].join("/")), s[HEAD].to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: &str = "/api/v2/tenants/default_tenant/databases/default_database";

    #[test]
    fn short_paths_go_under_the_connections_tenant_and_database() {
        let abs = |p: &str| absolute(p, "default_tenant", "default_database");
        assert_eq!(abs("/collections"), format!("{DB}/collections"));
        assert_eq!(
            abs("/collections/docs/get"),
            format!("{DB}/collections/docs/get")
        );
        assert_eq!(
            abs("/collections?limit=5"),
            format!("{DB}/collections?limit=5")
        );
        assert_eq!(abs("/collections_count"), format!("{DB}/collections_count"));
        assert_eq!(
            abs("/databases"),
            "/api/v2/tenants/default_tenant/databases"
        );
        assert_eq!(
            abs("/databases/other"),
            "/api/v2/tenants/default_tenant/databases/other"
        );
        assert_eq!(abs("/version"), "/api/v2/version");
        assert_eq!(abs("/auth/identity"), "/api/v2/auth/identity");
        assert_eq!(abs("/tenants/acme"), "/api/v2/tenants/acme");
        // Chroma's own paths, as they are.
        assert_eq!(
            abs("/api/v2/tenants/t/databases/d/collections"),
            "/api/v2/tenants/t/databases/d/collections"
        );
        // A tenant or database with characters a path can't take.
        assert_eq!(
            absolute("/collections", "my tenant", "db/1"),
            "/api/v2/tenants/my%20tenant/databases/db%2F1/collections"
        );
        assert_eq!(
            collections("t", "d"),
            "/api/v2/tenants/t/databases/d/collections"
        );
    }

    #[test]
    fn uuids() {
        assert!(is_uuid("d41160cb-665e-4df2-9404-a4e4b3a97773"));
        assert!(is_uuid("D41160CB-665E-4DF2-9404-A4E4B3A97773"));
        assert!(!is_uuid("d41160cb665e4df29404a4e4b3a97773"));
        assert!(!is_uuid("docs"));
        assert!(!is_uuid("d41160cb-665e-4df2-9404-a4e4b3a9777x"));
    }

    #[test]
    fn requests_on_a_collections_records_name_it_by_id() {
        let by = needs_id("POST", &format!("{DB}/collections/docs/get")).unwrap();
        assert_eq!(by.collections, format!("{DB}/collections"));
        assert_eq!(by.name, "docs");
        assert_eq!(by.rest, "/get");
        let by = needs_id(
            "GET",
            &format!("{DB}/collections/docs/count?read_level=index_only"),
        )
        .unwrap();
        assert_eq!(by.rest, "/count?read_level=index_only");
        let by = needs_id("PUT", &format!("{DB}/collections/docs")).unwrap();
        assert_eq!(by.rest, "");
        // The collection itself, by name: as Chroma takes it.
        assert_eq!(needs_id("GET", &format!("{DB}/collections/docs")), None);
        assert_eq!(needs_id("DELETE", &format!("{DB}/collections/docs")), None);
        // Already an id, by-id, or not about one collection.
        assert_eq!(
            needs_id(
                "POST",
                &format!("{DB}/collections/d41160cb-665e-4df2-9404-a4e4b3a97773/get")
            ),
            None
        );
        assert_eq!(needs_id("GET", &format!("{DB}/collections/by-id/x")), None);
        assert_eq!(needs_id("POST", &format!("{DB}/collections")), None);
        assert_eq!(needs_id("GET", "/api/v2/version"), None);
    }

    #[test]
    fn the_collection_a_path_is_about() {
        assert_eq!(
            collection_of(&format!("{DB}/collections/docs/query")),
            Some((format!("{DB}/collections"), "docs".into()))
        );
        assert_eq!(
            collection_of(&format!("{DB}/collections/docs?x=1")),
            Some((format!("{DB}/collections"), "docs".into()))
        );
        assert_eq!(collection_of(&format!("{DB}/collections")), None);
        assert_eq!(collection_of(&format!("{DB}/collections_count")), None);
        assert_eq!(collection_of("/api/v2/version"), None);
    }
}
