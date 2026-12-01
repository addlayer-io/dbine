//! The vector databases' HTTP consoles, `METHOD /path` plus a JSON body:
//! Qdrant, Chroma, Milvus and Pinecone, and Weaviate, whose console also
//! takes gRPC searches (`SEARCH {…}`) and GraphQL queries. Each rule reads
//! the engine's own request forms. What an engine refuses or bounds by
//! itself isn't flagged (checked against each server): a Qdrant, Chroma,
//! Milvus or Weaviate delete without a filter is refused or deletes
//! nothing, and their searches and scrolls have a default limit (Qdrant
//! 10, Chroma's query 10, Milvus 100, Weaviate its configured one;
//! Pinecone requires `topK`).

use super::console::{keyed, requests, Request};
use super::lex::{closing, tokens, Options, Tok, C};
use super::mongo::is_key;
use super::Finding;

/// The consoles' tokens: `#` and `//` comment out a whole line.
fn console_tokens(script: &str) -> Vec<Tok<'_>> {
    tokens(
        script,
        Options {
            line_start_comments: true,
            ..Options::default()
        },
    )
}

/// The path's segments, without its query string.
fn segments(path: &str) -> Vec<&str> {
    let path = path.split_whitespace().next().unwrap_or("");
    let path = path.split(['?', '#']).next().unwrap_or("");
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// The request's method in capitals.
fn method(r: &Request) -> String {
    r.method.text.to_ascii_uppercase()
}

/// The request's JSON body: the bracket group that starts on the line
/// under it (after a blank line, a `{` is another unit: Weaviate's GraphQL).
fn json<'s, 't>(script: &str, r: &Request<'s, 't>) -> &'t [Tok<'s>] {
    match r.body.first() {
        Some(f)
            if (f.p('{') || f.p('[')) && script[r.path_end..f.start].matches('\n').count() <= 1 =>
        {
            &r.body[..(closing(r.body, 0) + 1).min(r.body.len())]
        }
        _ => &[],
    }
}

/// A finding over the request's line, its message showing the call.
fn whole(script: &str, rule: &'static str, r: &Request) -> Finding {
    let end = r.method.start + script[r.method.start..r.path_end].trim_end().len();
    Finding::new(rule, r.method.start, end).param("call", format!("{} {}", method(r), r.path))
}

/// The value of `key` among the members of the object at `open`.
pub(super) fn member(t: &[Tok], open: usize, key: &str) -> Option<usize> {
    if !t.get(open)?.p('{') {
        return None;
    }
    let d = t[open].depth + 1;
    (open + 1..closing(t, open).min(t.len()))
        .find(|&k| t[k].depth == d && is_key(t, k, key))
        .map(|k| k + 2)
        .filter(|&v| v < t.len())
}

/// A filter that matches everything: `{}`, or only empty clauses
/// (`{"must": [], "should": [], "must_not": []}`: Qdrant deletes every
/// point with any of them).
fn empty_filter(t: &[Tok], open: usize) -> bool {
    if !t.get(open).is_some_and(|x| x.p('{')) {
        return false;
    }
    let close = closing(t, open);
    let mut k = open + 1;
    while k < close {
        let clause = ["must", "should", "must_not"]
            .iter()
            .any(|c| is_key(t, k, c))
            && t.get(k + 2).is_some_and(|x| x.p('['))
            && t.get(k + 3).is_some_and(|x| x.p(']'));
        if !clause {
            return false;
        }
        k += 4;
        if t.get(k).is_some_and(|x| x.p(',')) {
            k += 1;
        }
    }
    close < t.len()
}

fn is_true(t: &[Tok], at: Option<usize>) -> bool {
    at.is_some_and(|v| t[v].is("true"))
}

pub(super) fn lint_qdrant(script: &str, out: &mut Vec<Finding>) {
    let t = console_tokens(script);
    for r in requests(script, &t) {
        let m = method(&r);
        let s = segments(r.path);
        match s.as_slice() {
            ["collections", _] if m == "DELETE" => out.push(whole(script, "drop-collection", &r)),
            ["collections", _, "points", "batch"] if m != "GET" => {
                // {"operations": [{"delete": {"filter": {}}}, …]}
                let b = json(script, &r);
                let d = b.first().map_or(0, |x| x.depth) + 4;
                if keyed(b, "filter").any(|k| b[k].depth == d && empty_filter(b, k + 2)) {
                    out.push(whole(script, "write-all", &r));
                }
            }
            ["collections", _, "points", "delete" | "payload"]
            | ["collections", _, "points", "payload", "delete" | "clear"]
            | ["collections", _, "points", "vectors", "delete"]
                if m != "GET" =>
            {
                let b = json(script, &r);
                if member(b, 0, "filter").is_some_and(|v| empty_filter(b, v)) {
                    out.push(whole(script, "write-all", &r));
                }
            }
            _ => {}
        }
    }
}

pub(super) fn lint_chroma(script: &str, out: &mut Vec<Finding>) {
    let t = console_tokens(script);
    for r in requests(script, &t) {
        let m = method(&r);
        let all = segments(r.path);
        // The full path (/api/v2/tenants/<t>/…) or the console's short one.
        let mut s = all.as_slice();
        if let ["api", "v2", rest @ ..] = s {
            s = rest;
        }
        if let ["tenants", _, rest @ ..] = s {
            s = rest;
        }
        match s {
            // A database goes with its collections.
            ["collections", _] | ["databases", _] | ["databases", _, "collections", _]
                if m == "DELETE" =>
            {
                out.push(whole(script, "drop-collection", &r))
            }
            // get without a limit or a filter returns every record.
            ["collections", _, "get"] | ["databases", _, "collections", _, "get"]
                if m == "POST" =>
            {
                let b = json(script, &r);
                let bounded = ["limit", "ids", "where", "where_document"]
                    .iter()
                    .any(|k| member(b, 0, k).is_some());
                if !bounded {
                    out.push(whole(script, "read-all", &r));
                }
            }
            _ => {}
        }
    }
}

pub(super) fn lint_milvus(script: &str, out: &mut Vec<Finding>) {
    let t = console_tokens(script);
    for r in requests(script, &t) {
        let s = segments(r.path);
        // A partition goes with its entities; an index keeps them, and a
        // database must be empty to be dropped.
        if method(&r) == "POST"
            && matches!(s.as_slice(), [.., "collections" | "partitions", "drop"])
        {
            out.push(whole(script, "drop-collection", &r));
        }
    }
}

pub(super) fn lint_pinecone(script: &str, out: &mut Vec<Finding>) {
    let t = console_tokens(script);
    for r in requests(script, &t) {
        let m = method(&r);
        let s = segments(r.path);
        match s.as_slice() {
            ["indexes", _] | ["indexes", _, "namespaces", _] if m == "DELETE" => {
                out.push(whole(script, "drop-collection", &r))
            }
            [.., "vectors" | "documents", op @ ("delete" | "update")] if m == "POST" => {
                let b = json(script, &r);
                let all = *op == "delete"
                    && (is_true(b, member(b, 0, "deleteAll"))
                        || is_true(b, member(b, 0, "delete_all")));
                if all || member(b, 0, "filter").is_some_and(|v| empty_filter(b, v)) {
                    out.push(whole(script, "write-all", &r));
                }
            }
            _ => {}
        }
    }
}

/// The search arguments and fields that make Weaviate call a model module
/// (a vectorizer, a generative model, a reranker, a question answerer):
/// GraphQL's and gRPC's `SearchRequest` (proto3 JSON takes both spellings).
const MODEL_KEYS: &[&str] = &[
    "nearText",
    "near_text",
    "nearImage",
    "near_image",
    "nearAudio",
    "near_audio",
    "nearVideo",
    "near_video",
    "nearDepth",
    "near_depth",
    "nearThermal",
    "near_thermal",
    "nearIMU",
    "nearImu",
    "near_imu",
    "ask",
    "generative",
    "rerank",
];

/// GraphQL's `_additional` fields that call one: `generate(…)`, `rerank(…)`.
const MODEL_FIELDS: &[&str] = &["generate", "rerank"];

/// A hybrid search vectorizes its query unless it brings the vector.
const HYBRID_KEYS: &[&str] = &["hybrid", "hybridSearch", "hybrid_search"];
const VECTOR_KEYS: &[&str] = &[
    "vector",
    "vectors",
    "vectorBytes",
    "vector_bytes",
    "nearVector",
    "near_vector",
];

/// REST's search API (`POST /v1/search/<C>/<search>`).
const MODEL_SEARCHES: &[&str] = &[
    "near-text",
    "near-image",
    "near-audio",
    "near-video",
    "near-depth",
    "near-thermal",
    "near-imu",
];

fn brings_vector(t: &[Tok], open: usize) -> bool {
    VECTOR_KEYS.iter().any(|k| member(t, open, k).is_some())
}

pub(super) fn lint_weaviate(script: &str, out: &mut Vec<Finding>) {
    let t = console_tokens(script);
    // The bodies of REST requests that aren't searches: an object's
    // properties or a collection's settings can be named like a search.
    let mut skip: Vec<(usize, usize)> = Vec::new();
    for r in requests(script, &t) {
        let m = method(&r);
        let s = segments(r.path);
        let b = json(script, &r);
        match s.as_slice() {
            ["v1", "schema", _] | ["v1", "schema", _, "tenants"] if m == "DELETE" => {
                out.push(whole(script, "drop-collection", &r))
            }
            // Without where Weaviate refuses it ("empty match.where
            // clause"); Like "*" on the id is its documented delete-all.
            ["v1", "batch", "objects"] if m == "DELETE" => {
                let w = member(b, 0, "match").and_then(|o| member(b, o, "where"));
                let like = w
                    .and_then(|w| member(b, w, "operator"))
                    .is_some_and(|v| b[v].k == C::Str && b[v].body() == "Like");
                let everything = w
                    .and_then(|w| member(b, w, "valueText").or_else(|| member(b, w, "valueString")))
                    .is_some_and(|v| {
                        let p = b[v].body();
                        b[v].k == C::Str && !p.is_empty() && p.bytes().all(|c| c == b'*')
                    });
                if like && everything {
                    out.push(whole(script, "write-all", &r));
                }
            }
            ["v1", "search", _, kind] if m == "POST" => {
                let model =
                    MODEL_SEARCHES.contains(kind) || (*kind == "hybrid" && !brings_vector(b, 0));
                if model {
                    out.push(whole(script, "model-call", &r));
                }
            }
            _ => {}
        }
        if !matches!(s.as_slice(), ["v1", "search", ..]) {
            if let (Some(f), Some(l)) = (b.first(), b.last()) {
                skip.push((f.start, l.end));
            }
        }
    }
    let mut skipped = skip.iter().peekable();
    for i in 0..t.len() {
        let x = &t[i];
        while skipped.next_if(|s| s.1 <= x.start).is_some() {}
        if skipped.peek().is_some_and(|s| s.0 <= x.start) {
            continue;
        }
        let name = if x.k == C::Str { x.body() } else { x.text };
        let key = matches!(x.k, C::Str | C::Word) && is_key(&t, i, name);
        let call = (key && MODEL_KEYS.contains(&name))
            || (key && HYBRID_KEYS.contains(&name) && !brings_vector(&t, i + 2))
            || (x.k == C::Word
                && MODEL_FIELDS.contains(&name)
                && t.get(i + 1).is_some_and(|n| n.p('(')));
        if call {
            out.push(Finding::new("model-call", x.start, x.end).param("call", name));
        }
    }
}
