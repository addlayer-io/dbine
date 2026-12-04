//! Read-only connections: what only reads. An allowlist, never a list of
//! what writes: anything not named here is refused.
//!
//! - gRPC's `SEARCH` and `AGGREGATE`: Weaviate's `Search` and `Aggregate`
//!   calls only read (the console sends them nowhere else).
//! - GraphQL: queries only (`{ … }` or `query`), fragments with them; a
//!   `mutation` or `subscription` is refused, and so is a text this reader
//!   can't parse (the server might read it another way).
//! - REST: `GET` and `HEAD`, and the `POST`s that only read: GraphQL sent
//!   through `/v1/graphql` (and `/v1/graphql/batch`) with queries only, the
//!   REST search API (`/v1/search/<C>/…`, `/v1/aggregate/<C>`), an object's
//!   validation and a role's permission check.
//!
//! That guard is lexical. What the server itself enforces is narrower:
//! gRPC's `Search` has no way to write, and Weaviate's GraphQL has no
//! mutations at all, so one `SEARCH` sent to `Search` ([`enforced_search`])
//! or one GraphQL query sent to `/v1/graphql` ([`enforced_graphql`]) reads
//! whatever its text: what `Session::run_read_only` runs without approval.
//! A search that makes Weaviate call a model (a vectorizer, a generative
//! model, a reranker: billed to the user's provider) is still asked for
//! (see [`SEARCH_FREE`]).

use crate::gql::{self, OpKind};
use dbine_driver_elasticsearch::console::Request;
use dbine_driver_elasticsearch::json::J;

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: a REST request [`rest_reads`] refuses, a GraphQL
/// document that isn't only queries ([`graphql_reads`]), and SQL (Weaviate
/// has none: the driver refuses it). `SEARCH` and `AGGREGATE` only read.
/// `None` when the console doesn't parse.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    use crate::console::Unit;
    let units = crate::console::parse_located(text).ok()?;
    Some(
        units
            .iter()
            .filter_map(|l| {
                let keyword = match &l.unit {
                    Unit::Rest(r) if !rest_reads(r) => format!("{} {}", r.method, r.path_only()),
                    Unit::Graphql(g) if !graphql_reads(g) => "GraphQL".to_string(),
                    Unit::Sql(s) => s.split_whitespace().next().unwrap_or("SQL").to_uppercase(),
                    _ => return None,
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
            // REST's search API (a preview from Weaviate 1.39).
            ["v1", "search", _, _] | ["v1", "aggregate", _] => true,
            ["v1", "authz", "roles", _, "has-permission"] => true,
            _ => false,
        },
        _ => false,
    }
}

/// Why a read that isn't a search nor GraphQL goes through approval.
pub const NOT_GRAPHQL: &str = "Weaviate asegura en el servidor que una lectura no escriba solo cuando es una búsqueda SEARCH (el Search de su API gRPC) o una consulta GraphQL, que no tienen cómo escribir: una petición REST o un AGGREGATE dependen de la clave de la conexión, que DBine no puede comprobar, y se aprueban antes de correr.";

/// Why a query with lines around it goes through approval.
pub const NOT_WHOLE: &str = "Weaviate corre sin aprobación solo un texto que sea entero una búsqueda SEARCH o una consulta GraphQL, sin comentarios ni otras líneas fuera de ella: así el servidor recibe exactamente lo que DBine revisó. Este se aprueba antes de correr.";

/// The fields of gRPC's `SearchRequest` that read stored data and compute
/// on it: a search using only these runs without approval. Their messages
/// hold no model call either (a unit test walks them).
pub const SEARCH_FREE: &[&str] = &[
    "collection",
    "tenant",
    "consistency_level",
    "properties",
    "metadata",
    "group_by",
    "limit",
    "offset",
    "autocut",
    "after",
    "sort_by",
    "filters",
    "bm25_search",
    "near_vector",
    "near_object",
    "uses_123_api",
    "uses_125_api",
    "uses_127_api",
];

/// The fields that make Weaviate call a model module (a vectorizer for a
/// text, an image or other media, a hybrid search's query, a generative
/// model, a reranker), billed to the user's provider, and `boost`, which
/// nobody reviewed for that: a search using one is approved first.
pub const SEARCH_ASKS: &[&str] = &[
    "hybrid_search",
    "near_text",
    "near_image",
    "near_audio",
    "near_video",
    "near_depth",
    "near_thermal",
    "near_imu",
    "generative",
    "rerank",
    "boost",
];

/// The JSON of a text that is one `SEARCH` and nothing else (the keyword,
/// then its request; CRLF line ends and the blanks around it aside):
/// `None` when it isn't one.
pub fn search_body(text: &str) -> Option<String> {
    let t = text.replace("\r\n", "\n");
    let t = t.trim();
    let rest = t
        .get(..6)
        .filter(|k| k.eq_ignore_ascii_case("SEARCH"))
        .map(|_| &t[6..])?;
    if !rest.starts_with(char::is_whitespace) && !rest.starts_with('{') {
        return None;
    }
    Some(rest.trim().to_string())
}

/// The one `SEARCH` of `text` that `Session::run_read_only` sends to gRPC's
/// `Search`, which can't write whatever it asks; `Unsupported` (approved
/// first) when it uses a field not on [`SEARCH_FREE`]. Like
/// [`enforced_graphql`], the text must be the search whole.
pub fn enforced_search(text: &str) -> dbine_driver::Result<crate::grpc::proto::SearchRequest> {
    use crate::console::{parse_located, Unit};
    use crate::grpc::json::{dynamic, SEARCH_REQUEST};
    use dbine_driver::Error;
    let units = parse_located(text).map_err(|e| Error::Query(e.message))?;
    let [one] = units.as_slice() else {
        return Err(Error::Query(
            "Una lectura admite una sola búsqueda SEARCH.".into(),
        ));
    };
    let Unit::Search(body) = &one.unit else {
        return Err(Error::Unsupported(NOT_GRAPHQL.into()));
    };
    if search_body(text).as_deref() != Some(body.trim()) {
        return Err(Error::Unsupported(NOT_WHOLE.into()));
    }
    let m = dynamic(SEARCH_REQUEST, body).map_err(|e| {
        Error::Query(format!(
            "No es un SearchRequest de Weaviate en JSON: {}",
            e.message
        ))
    })?;
    if let Some((f, _)) = m.fields().find(|(f, _)| !SEARCH_FREE.contains(&f.name())) {
        let model = SEARCH_ASKS.contains(&f.name()) && f.name() != "boost";
        return Err(Error::Unsupported(if model {
            format!(
                "Esta búsqueda usa {}, que hace que Weaviate llame a un modelo (un vectorizador, un modelo generativo o un reranker) y eso lo cobra el proveedor: se aprueba antes de correr.",
                f.json_name()
            )
        } else {
            format!(
                "Esta búsqueda usa {}, que DBine no revisó para correr sin aprobación: se aprueba antes de correr.",
                f.json_name()
            )
        }));
    }
    <crate::grpc::proto::SearchRequest as prost::Message>::decode(
        prost::Message::encode_to_vec(&m).as_slice(),
    )
    .map_err(|e| Error::Query(e.to_string()))
}

/// The one GraphQL query of `text` that `Session::run_read_only` sends to
/// `/v1/graphql`, whatever it says: Weaviate's GraphQL schema has no
/// mutation and no subscription type (`__schema { mutationType }` is null),
/// so nothing sent there can write. A REST request, even
/// `POST /v1/graphql`, is `Unsupported` (approved first), and so is
/// anything but exactly one unit.
///
/// The unit has to be the whole text (CRLF line ends and the blanks around
/// it aside): MCP's approval-free check (the app's `mcp::reads::graphql`)
/// reads the text it was given as GraphQL, so the server must get that
/// text. Comment lines the console leaves out of the unit could make the
/// two read it differently (a carriage return alone ends a GraphQL comment
/// but not a console line): `Unsupported`, approved first.
pub fn enforced_graphql(text: &str) -> dbine_driver::Result<String> {
    use crate::console::{parse_located, Unit};
    use dbine_driver::Error;
    let units = parse_located(text).map_err(|e| Error::Query(e.message))?;
    let [one] = units.as_slice() else {
        return Err(Error::Query(
            "Una lectura admite una sola consulta GraphQL.".into(),
        ));
    };
    match &one.unit {
        Unit::Graphql(q) => {
            let q = q.trim();
            if q != text.replace("\r\n", "\n").trim() {
                return Err(Error::Unsupported(NOT_WHOLE.into()));
            }
            Ok(q.to_string())
        }
        Unit::Rest(_) | Unit::Sql(_) | Unit::Search(_) | Unit::Aggregate(_) => {
            Err(Error::Unsupported(NOT_GRAPHQL.into()))
        }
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
        let s = "GET /v1/schema\n\n{ Get { A { x } } }\n\nSEARCH {\"collection\": \"A\"}\n\nDELETE /v1/schema/A\n\nmutation { x }\n\nAGGREGATE {\"collection\": \"A\"}";
        assert_eq!(change_lines(changes(s)), [7, 9]);
        assert_eq!(
            change_lines(changes("GET /v1/meta\n\n{ Get { A { x } } }")),
            Vec::<u32>::new()
        );
    }

    #[test]
    fn only_one_graphql_query_is_enforced_by_the_server() {
        use dbine_driver::Error;
        let q = "{ Get { A(limit: 2) { x } } }";
        assert_eq!(enforced_graphql(q).unwrap(), q);
        assert_eq!(enforced_graphql(&format!("\n  {q}  \n")).unwrap(), q);
        // Even text that says mutation: the server has none, it's refused there.
        assert_eq!(
            enforced_graphql("mutation { x }").unwrap(),
            "mutation { x }"
        );
        let multi = "query A { Get { A { x } } }\nquery B { Aggregate { A { meta { count } } } }";
        // Two operations are two units of the console: two statements.
        assert!(matches!(enforced_graphql(multi), Err(Error::Query(_))));
        // REST, even GraphQL through REST, goes through approval.
        for rest in [
            "GET /v1/schema",
            "POST /v1/graphql\n{\"query\": \"{ Get { A { x } } }\"}",
            "DELETE /v1/schema/A",
        ] {
            match enforced_graphql(rest) {
                Err(Error::Unsupported(m)) => assert!(m.contains("GraphQL"), "{m}"),
                other => panic!("{rest}: {other:?}"),
            }
        }
        // One unit only.
        assert!(matches!(
            enforced_graphql(&format!("{q}\n\n{q}")),
            Err(Error::Query(_))
        ));
        assert!(matches!(enforced_graphql("   "), Err(Error::Query(_))));
        assert!(matches!(
            enforced_graphql("SELECT 1"),
            Err(Error::Unsupported(_))
        ));
    }

    /// The app checks the text it was given (MCP's approval-free reads):
    /// the server must get that text, not a unit cut out of it. Lines the
    /// console leaves out of the unit (comments around it) are refused,
    /// approved first.
    #[test]
    fn only_a_text_that_is_the_whole_query_is_enforced() {
        use dbine_driver::Error;
        for text in [
            "# a note\n{ Get { A { x } } }",
            "{ Get { A { x } } }\n# after it",
            "// a note\n{ Get { A { x } } }",
            // A carriage return alone ends a GraphQL comment, not a console
            // line: the app reads a `where` with a block string, the console
            // a `nearText` query between two comment lines.
            "# c\r{ Get { A(where: {path: [\"t\"], operator: Equal, valueText: \"\"\"\n{ Get { A(nearText: {concepts: [\"x\"]}) { t } } }\n# \"\"\"}) { t } } }",
        ] {
            match enforced_graphql(text) {
                Err(Error::Unsupported(m)) => assert!(m.contains("GraphQL"), "{m}"),
                other => panic!("{text:?}: {other:?}"),
            }
        }
        // Comments inside the query are part of it; CRLF line ends and the
        // blanks around it don't change the text.
        let inside = "{\n  # the books\n  Get { A { x } }\n}";
        assert_eq!(enforced_graphql(inside).unwrap(), inside);
        assert_eq!(
            enforced_graphql("\r\n{ Get {\r\n  A { x } } }\r\n").unwrap(),
            "{ Get {\n  A { x } } }"
        );
    }

    /// Every field of `SearchRequest` is classified, once; the messages the
    /// free ones hold reach no search a model computes.
    #[test]
    fn every_search_field_is_classified_and_the_free_ones_call_no_model() {
        use crate::grpc::json::{descriptor, SEARCH_REQUEST};
        use prost_reflect::{Kind, MessageDescriptor};
        let d = descriptor(SEARCH_REQUEST);
        let fields: Vec<String> = d.fields().map(|f| f.name().to_string()).collect();
        let mut classified: Vec<String> = SEARCH_FREE
            .iter()
            .chain(SEARCH_ASKS)
            .map(|s| s.to_string())
            .collect();
        classified.sort();
        let mut sorted = fields.clone();
        sorted.sort();
        assert_eq!(
            sorted, classified,
            "classify the new fields of SearchRequest"
        );
        assert!(SEARCH_FREE.iter().all(|f| !SEARCH_ASKS.contains(f)));
        // The message types under the free fields, at any depth.
        let model = [
            "weaviate.v1.Hybrid",
            "weaviate.v1.NearTextSearch",
            "weaviate.v1.NearImageSearch",
            "weaviate.v1.NearAudioSearch",
            "weaviate.v1.NearVideoSearch",
            "weaviate.v1.NearDepthSearch",
            "weaviate.v1.NearThermalSearch",
            "weaviate.v1.NearIMUSearch",
            "weaviate.v1.GenerativeSearch",
            "weaviate.v1.Rerank",
        ];
        let mut seen: Vec<String> = Vec::new();
        let mut todo: Vec<MessageDescriptor> = d
            .fields()
            .filter(|f| SEARCH_FREE.contains(&f.name()))
            .filter_map(|f| match f.kind() {
                Kind::Message(m) => Some(m),
                _ => None,
            })
            .collect();
        while let Some(m) = todo.pop() {
            if seen.contains(&m.full_name().to_string()) {
                continue;
            }
            seen.push(m.full_name().to_string());
            for f in m.fields() {
                if let Kind::Message(x) = f.kind() {
                    todo.push(x);
                }
            }
        }
        for m in model {
            assert!(!seen.iter().any(|s| s == m), "{m} under a free field");
        }
        assert!(seen.iter().any(|s| s == "weaviate.v1.NearVector"));
        assert!(seen.iter().any(|s| s == "weaviate.v1.Filters"));
    }

    #[test]
    fn only_one_whole_search_without_models_is_enforced() {
        use dbine_driver::Error;
        let free = r#"SEARCH {"collection": "A", "limit": 3, "nearVector": {"vector": [0.1, 0.2]}, "filters": {"operator": "OPERATOR_EQUAL", "target": {"property": "n"}, "valueInt": 1}, "bm25Search": {"query": "x"}, "sortBy": [{"path": ["n"]}], "groupBy": {"path": ["n"], "numberOfGroups": 2, "objectsPerGroup": 1}, "metadata": {"uuid": true, "distance": true, "vectors": ["v"]}, "properties": {"nonRefProperties": ["n"]}, "tenant": "t", "consistency_level": "CONSISTENCY_LEVEL_ONE", "offset": 1, "autocut": 1, "after": "", "nearObject": {"id": "x"}}"#;
        let req = enforced_search(free).unwrap();
        assert_eq!((req.collection.as_str(), req.limit), ("A", 3));
        assert_eq!(
            enforced_search("\r\nsearch\r\n{\"collection\": \"A\"}\r\n")
                .unwrap()
                .collection,
            "A"
        );
        // A model's search, a field nobody reviewed.
        for (field, why) in [
            (r#""nearText": {"query": ["x"]}"#, "nearText"),
            (r#""near_text": {"query": ["x"]}"#, "nearText"),
            (r#""hybridSearch": {"query": "x"}"#, "hybridSearch"),
            (r#""nearImage": {"image": "aGk="}"#, "nearImage"),
            (r#""generative": {"single": {"prompt": "x"}}"#, "generative"),
            (r#""rerank": {"property": "t", "query": "x"}"#, "rerank"),
            (r#""boost": {"weight": 1}"#, "boost"),
        ] {
            match enforced_search(&format!("SEARCH {{\"collection\": \"A\", {field}}}")) {
                Err(Error::Unsupported(m)) => assert!(m.contains(why), "{m}"),
                other => panic!("{field}: {other:?}"),
            }
        }
        // Lines around it, two units, another kind, JSON that isn't one.
        for text in [
            "# a note\nSEARCH {\"collection\": \"A\"}",
            "SEARCH {\"collection\": \"A\"}\n// after",
            "AGGREGATE {\"collection\": \"A\", \"objectsCount\": true}",
            "GET /v1/schema",
        ] {
            assert!(
                matches!(enforced_search(text), Err(Error::Unsupported(_))),
                "{text}"
            );
        }
        for text in [
            "SEARCH {\"collection\": \"A\"}\n\nSEARCH {\"collection\": \"B\"}",
            "SEARCH {\"collection\": \"A\", \"nearVectr\": {}}",
            "SEARCH {\"collection\": \"A\"",
        ] {
            assert!(enforced_search(text).is_err(), "{text}");
        }
        assert_eq!(search_body("SEARCH{\"a\":1}").as_deref(), Some("{\"a\":1}"));
        assert_eq!(search_body("SEARCHES {}"), None);
        assert_eq!(search_body("{ Get { A { x } } }"), None);
    }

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
            (
                "POST",
                "/v1/search/A/near-vector",
                Some(r#"{"vector":[1]}"#),
            ),
            ("POST", "/v1/search/A/bm25", Some(r#"{"query":"x"}"#)),
            ("POST", "/v1/aggregate/A", Some("{}")),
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
            ("POST", "/v1/search/A/near-vector/x", Some("{}")),
            ("PUT", "/v1/search/A/bm25", Some("{}")),
        ] {
            assert!(!rest_reads(&req(m, p, b)), "{m} {p}");
        }
    }
}
