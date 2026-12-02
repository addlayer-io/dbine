//! Where a console request goes. Pinecone has two planes: the control
//! plane (`api.pinecone.io`, or the connection's host) lists, creates,
//! configures and deletes indexes, collections, backups and restore jobs;
//! each index answers its records' requests on its own host (the data
//! plane, which DBine finds with `describe_index`).
//!
//! The console writes both on one surface: a data-plane request goes under
//! its index, `/indexes/<index>/<operation>` (`POST /indexes/movies/query`
//! is `POST https://<movies' host>/query`), where the operation is one of
//! the data plane's ([`DATA`]); every other path, `/indexes/<index>/backups`
//! included, is the control plane's.
//!
//! A record request that names no namespace goes to the tab's: the
//! connection's database is the namespace ([`with_namespace`]). DBine adds
//! one parameter of its own, `fetch=true` on `GET …/vectors/list`: the
//! listed ids' records are fetched too (see `records`).

use crate::index::seg;
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::console::Request;
use dbine_driver_elasticsearch::json::J;

/// The data plane's operations: the first segment after `/indexes/<index>/`.
pub const DATA: &[&str] = &[
    "query",
    "vectors",
    "describe_index_stats",
    "namespaces",
    "bulk",
    "records",
    "namespace-aliases",
    "documents",
];

/// The API version of document indexes and namespace aliases.
pub const DOCUMENTS_VERSION: &str = "2026-07";

/// The API version a data-plane request needs when it isn't the
/// connection's: API 2026-07's own paths (a document index's records,
/// `/namespaces/<namespace>/documents/…`, and the namespace aliases).
/// Everything else goes with the connection's version, the one the legacy
/// vector indexes answer.
pub fn version_for(data_path: &str) -> Option<&'static str> {
    let only = data_path.split('?').next().unwrap_or_default();
    let segments: Vec<&str> = only.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["namespaces", _, "documents", ..] | ["namespace-aliases", ..] => Some(DOCUMENTS_VERSION),
        _ => None,
    }
}

/// The plane a request goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plane {
    Control,
    /// The data plane of this index.
    Data(String),
}

/// A request on its plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    pub plane: Plane,
    /// Upper case.
    pub method: String,
    /// The path on its plane, with its query string.
    pub path: String,
    pub body: Option<String>,
}

impl Routed {
    /// The path without the query string.
    pub fn path_only(&self) -> &str {
        self.path.split('?').next().unwrap_or("")
    }
}

/// The plane and path of a console request.
pub fn route(req: &Request) -> Result<Routed> {
    let path = if req.path.starts_with('/') {
        req.path.clone()
    } else {
        format!("/{}", req.path)
    };
    let (only, query) = match path.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (path.clone(), None),
    };
    let segments: Vec<&str> = only.split('/').filter(|s| !s.is_empty()).collect();
    let control = || Routed {
        plane: Plane::Control,
        method: req.method.to_ascii_uppercase(),
        path: path.clone(),
        body: req.body.clone(),
    };
    match segments.as_slice() {
        ["indexes", index, op, ..] if DATA.contains(op) => {
            let rest = segments[2..].join("/");
            let mut p = format!("/{rest}");
            if only.ends_with('/') {
                p.push('/');
            }
            if let Some(q) = query {
                p.push('?');
                p.push_str(&q);
            }
            Ok(Routed {
                plane: Plane::Data(index.to_string()),
                method: req.method.to_ascii_uppercase(),
                path: p,
                body: req.body.clone(),
            })
        }
        [op, ..] if DATA.contains(op) => {
            let p = segments.join("/");
            Err(Error::Query(format!(
                "Las peticiones de registros van a un índice: escribí /indexes/<índice>/{p} (DBine las manda al host de ese índice)."
            )))
        }
        _ => Ok(control()),
    }
}

/// The data-plane operations that read or write records of one namespace,
/// with the namespace in the body (`POST`) or in the query string (`GET`).
const IN_BODY: &[&str] = &[
    "/query",
    "/vectors/upsert",
    "/vectors/update",
    "/vectors/delete",
    "/vectors/fetch_by_metadata",
];
const IN_QUERY: &[&str] = &["/vectors/fetch", "/vectors/list"];

/// The request with the namespace `ns` (`""`: the default one) when it
/// reads or writes records and names none.
pub fn with_namespace(r: &mut Routed, ns: &str) {
    if r.plane == Plane::Control {
        return;
    }
    // A document index's request written without its namespace (DBine's
    // shorthand): the namespace goes in the path, `__default__` for the
    // default one.
    if r.path.starts_with("/documents/") {
        let ns = if ns.is_empty() {
            crate::index::DEFAULT_NAMESPACE
        } else {
            ns
        };
        r.path = format!("/namespaces/{}{}", seg(ns), r.path);
        return;
    }
    if ns.is_empty() {
        return;
    }
    let op = r.path_only().trim_end_matches('/').to_string();
    if r.method == "POST" && IN_BODY.contains(&op.as_str()) {
        let body = r.body.as_deref().map(str::trim).unwrap_or("");
        let parsed = if body.is_empty() {
            Some(J::Obj(Vec::new()))
        } else {
            J::parse(body).ok()
        };
        if let Some(J::Obj(mut o)) = parsed {
            if o.iter().any(|(k, _)| k == "namespace") {
                return;
            }
            o.push(("namespace".into(), J::Str(ns.to_string())));
            r.body = Some(J::Obj(o).compact());
        }
    } else if r.method == "GET"
        && IN_QUERY.contains(&op.as_str())
        && param(&r.path, "namespace").is_none()
    {
        r.path = add_param(&r.path, "namespace", ns);
    }
}

/// Takes DBine's `fetch=true` and `limit` off a document index's
/// `POST …/documents/list`: the documents to list and fetch, when `fetch`
/// was there (100 without a limit).
pub fn take_documents_fetch(r: &mut Routed) -> Option<usize> {
    let only = r.path_only().trim_end_matches('/').to_string();
    if r.method != "POST"
        || !(only.starts_with("/namespaces/") && only.ends_with("/documents/list"))
    {
        return None;
    }
    let fetch = param(&r.path, "fetch")?;
    let limit = param(&r.path, "limit").and_then(|l| l.parse::<usize>().ok());
    r.path = remove_param(&remove_param(&r.path, "fetch"), "limit");
    (fetch.eq_ignore_ascii_case("true") || fetch == "1").then(|| limit.unwrap_or(100).max(1))
}

/// Takes DBine's `fetch=true` off a `GET …/vectors/list`: whether it was
/// there.
pub fn take_fetch_flag(r: &mut Routed) -> bool {
    if r.method != "GET" || r.path_only().trim_end_matches('/') != "/vectors/list" {
        return false;
    }
    let Some(v) = param(&r.path, "fetch") else {
        return false;
    };
    r.path = remove_param(&r.path, "fetch");
    v.eq_ignore_ascii_case("true") || v == "1"
}

/// A query-string parameter's value, percent-decoded.
pub fn param(path: &str, key: &str) -> Option<String> {
    let q = path.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (decode(k) == key).then(|| decode(v))
    })
}

/// `path` with `key=value` added (the value percent-encoded).
pub fn add_param(path: &str, key: &str, value: &str) -> String {
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{path}{sep}{key}={}", seg(value))
}

/// `path` without `key`.
pub fn remove_param(path: &str, key: &str) -> String {
    let Some((p, q)) = path.split_once('?') else {
        return path.to_string();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|kv| !kv.is_empty() && decode(kv.split('=').next().unwrap_or("")) != key)
        .collect();
    if kept.is_empty() {
        p.to_string()
    } else {
        format!("{p}?{}", kept.join("&"))
    }
}

/// Percent-decoding of a query value (`+` is a space).
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(x) => {
                    out.push(x);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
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
    fn index_paths_go_to_their_data_plane() {
        let r = route(&req("POST", "/indexes/movies/query", Some("{\"topK\":3}"))).unwrap();
        assert_eq!(r.plane, Plane::Data("movies".into()));
        assert_eq!(r.path, "/query");
        assert_eq!(r.body.as_deref(), Some("{\"topK\":3}"));
        let r = route(&req(
            "GET",
            "/indexes/movies/vectors/fetch?ids=a&ids=b",
            None,
        ))
        .unwrap();
        assert_eq!(
            (r.plane, r.path.as_str()),
            (Plane::Data("movies".into()), "/vectors/fetch?ids=a&ids=b")
        );
        let r = route(&req(
            "POST",
            "/indexes/movies/records/namespaces/en/search",
            None,
        ))
        .unwrap();
        assert_eq!(r.path, "/records/namespaces/en/search");
        for p in [
            "describe_index_stats",
            "namespaces",
            "bulk/imports",
            "vectors/upsert",
        ] {
            let r = route(&req("POST", &format!("/indexes/m/{p}"), None)).unwrap();
            assert_eq!(r.plane, Plane::Data("m".into()), "{p}");
        }
    }

    #[test]
    fn the_rest_is_the_control_plane() {
        for (m, p) in [
            ("GET", "/indexes"),
            ("GET", "/indexes/movies"),
            ("PATCH", "/indexes/movies"),
            ("DELETE", "/indexes/movies"),
            ("POST", "/indexes"),
            ("POST", "/indexes/create-for-model"),
            ("GET", "/indexes/movies/backups"),
            ("POST", "/indexes/movies/backups"),
            ("GET", "/collections"),
            ("GET", "/backups/abc"),
            ("GET", "/restore-jobs"),
        ] {
            let r = route(&req(m, p, None)).unwrap();
            assert_eq!(r.plane, Plane::Control, "{m} {p}");
            assert_eq!(r.path, p);
        }
        // A data operation without its index says how to write it.
        let e = route(&req("POST", "/query", None)).unwrap_err().to_string();
        assert!(e.contains("/indexes/<índice>/query"), "{e}");
        let e = route(&req("GET", "/vectors/list", None))
            .unwrap_err()
            .to_string();
        assert!(e.contains("/indexes/<índice>/vectors/list"), "{e}");
    }

    #[test]
    fn record_requests_take_the_tabs_namespace() {
        let mut r = route(&req("POST", "/indexes/m/query", Some("{\"topK\":3}"))).unwrap();
        with_namespace(&mut r, "en");
        assert_eq!(
            J::parse(r.body.as_deref().unwrap()).unwrap().compact(),
            r#"{"topK":3,"namespace":"en"}"#
        );
        // One the request names wins.
        let mut r = route(&req(
            "POST",
            "/indexes/m/vectors/upsert",
            Some("{\"namespace\":\"\",\"vectors\":[]}"),
        ))
        .unwrap();
        with_namespace(&mut r, "en");
        assert_eq!(
            r.body.as_deref(),
            Some("{\"namespace\":\"\",\"vectors\":[]}")
        );
        // GETs take it in the query string, encoded.
        let mut r = route(&req("GET", "/indexes/m/vectors/list?limit=5", None)).unwrap();
        with_namespace(&mut r, "a b&c");
        assert_eq!(r.path, "/vectors/list?limit=5&namespace=a%20b%26c");
        let mut r = route(&req("GET", "/indexes/m/vectors/fetch", None)).unwrap();
        with_namespace(&mut r, "en");
        assert_eq!(r.path, "/vectors/fetch?namespace=en");
        let mut r = route(&req(
            "GET",
            "/indexes/m/vectors/fetch?ids=a&namespace=x",
            None,
        ))
        .unwrap();
        with_namespace(&mut r, "en");
        assert_eq!(r.path, "/vectors/fetch?ids=a&namespace=x");
        // The default namespace adds nothing; other requests are left as they are.
        let mut r = route(&req("POST", "/indexes/m/query", Some("{}"))).unwrap();
        with_namespace(&mut r, "");
        assert_eq!(r.body.as_deref(), Some("{}"));
        for (m, p) in [
            ("POST", "/indexes/m/describe_index_stats"),
            ("GET", "/indexes/m/namespaces"),
            ("GET", "/indexes"),
        ] {
            let mut r = route(&req(m, p, Some("{}"))).unwrap();
            let before = r.clone();
            with_namespace(&mut r, "en");
            assert_eq!(r, before, "{m} {p}");
        }
        // A write without a body gets one with the namespace.
        let mut r = route(&req("POST", "/indexes/m/vectors/delete", None)).unwrap();
        with_namespace(&mut r, "en");
        assert_eq!(r.body.as_deref(), Some("{\"namespace\":\"en\"}"));
    }

    #[test]
    fn dbines_fetch_flag_comes_off_the_list() {
        let mut r = route(&req(
            "GET",
            "/indexes/m/vectors/list?limit=5&fetch=true&prefix=a",
            None,
        ))
        .unwrap();
        assert!(take_fetch_flag(&mut r));
        assert_eq!(r.path, "/vectors/list?limit=5&prefix=a");
        let mut r = route(&req("GET", "/indexes/m/vectors/list?limit=5", None)).unwrap();
        assert!(!take_fetch_flag(&mut r));
        let mut r = route(&req("GET", "/indexes/m/vectors/list?fetch=false", None)).unwrap();
        assert!(!take_fetch_flag(&mut r));
        assert_eq!(r.path, "/vectors/list");
        // Only on the list.
        let mut r = route(&req(
            "GET",
            "/indexes/m/vectors/fetch?ids=a&fetch=true",
            None,
        ))
        .unwrap();
        assert!(!take_fetch_flag(&mut r));
        assert_eq!(
            param("/x?a=1&b=two%20words&c", "b").as_deref(),
            Some("two words")
        );
        assert_eq!(param("/x?a=1", "c"), None);
        assert_eq!(add_param("/x", "k", "v/1"), "/x?k=v%2F1");
        assert_eq!(remove_param("/x?a=1&b=2&a=3", "a"), "/x?b=2");
        assert_eq!(remove_param("/x?a=1", "a"), "/x");
    }
}
