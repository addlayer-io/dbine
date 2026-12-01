//! Which HelixDB reads may run without asking (docs/mcp.md, "Reads"): one native query (the v2
//! operation tree) with `"request_type": "read"`. HelixDB runs a read batch as a read and refuses
//! any mutation in it on the server ("contains a persistent mutation"), and the driver's
//! `run_read_only` sends the batch as a read, whatever else its text holds (its `request_type`
//! first, the read batch alone). Its operations read the graph and compute on it, and none
//! reaches a model, a file or the network: a vector search takes its query vector as a value.
//!
//! Cypher and SQL go to the user's approval: HelixDB plans a statement as a read or a write
//! (`/v2/cypher/explain`), but doesn't run it in a read-only transaction, so nothing on the
//! server holds it to the plan.
//!
//! The text has to be the query alone, as the driver's console reads one: a JSON object, or a
//! `POST /v2/query` line with the object right below it. A query string, a comment, a second
//! unit, a key twice in any object (`serde_json` keeps the last; this check doesn't guess which
//! one the server reads) or text this check can't read goes to the user's approval: it only ever
//! adds approval.

use serde::de::{Deserialize, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

/// The JSON of a text that is one native query, as the driver's console cuts it: the object on
/// its own, or below a `POST /v2/query` line (the request line, then the object on the next one).
fn native_body(text: &str) -> Option<&str> {
    let t = text.trim();
    if t.starts_with('{') {
        return Some(t);
    }
    let (line, rest) = t.split_once('\n')?;
    let mut words = line.split_whitespace();
    let (method, path) = (words.next()?, words.next()?);
    if words.next().is_some()
        || !method.eq_ignore_ascii_case("POST")
        || !matches!(path, "/v2/query" | "/v2/query/")
    {
        return None;
    }
    let body = rest.trim_start_matches([' ', '\t', '\r']);
    body.starts_with('{').then(|| body.trim_end())
}

/// A JSON document with no key twice in any of its objects.
struct Unique;

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, _: bool) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_str<E>(self, _: &str) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Unique, A::Error> {
                while s.next_element::<Unique>()?.is_some() {}
                Ok(Unique)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Unique, A::Error> {
                let mut keys: Vec<String> = Vec::new();
                while let Some(k) = m.next_key::<String>()? {
                    if keys.contains(&k) {
                        return Err(A::Error::custom(format!("{k} twice")));
                    }
                    m.next_value::<Unique>()?;
                    keys.push(k);
                }
                Ok(Unique)
            }
        }
        d.deserialize_any(V)
    }
}

/// Whether a HelixDB read may skip the approval: `Ok` when the text is one native query whose
/// `request_type` is `read` and whose `query` holds the read batch alone; `Err` says why not.
pub(crate) fn approval_free(query: &str) -> Result<(), String> {
    let Some(body) = native_body(query) else {
        return Err("not one native query (Cypher and SQL aren't enforced reads)".into());
    };
    serde_json::from_str::<Unique>(body).map_err(|e| format!("not one JSON object: {e}"))?;
    let v: Value = serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?;
    if v.get("request_type").and_then(Value::as_str) != Some("read") {
        return Err("request_type isn't read".into());
    }
    match v.get("query").and_then(Value::as_object) {
        Some(q) if q.len() == 1 && q.get("read").is_some_and(Value::is_object) => Ok(()),
        _ => Err("query isn't the read batch alone".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::approval_free;

    const READ: &str = r#"{"request_type":"read","query":{"read":{"entries":[{"query":{"name":"hits","root":{"value_map":{"input":{"vector_search_nodes":{"label":"Doc","property":"emb","query_vector":{"value":{"f32_array":[0,1]}},"k":{"literal":2}}},"properties":["title"]}}}}],"returns":["hits"]}}}"#;

    /// One native read batch, on its own or below its request line: traversals, filters,
    /// aggregates, vector and text searches over stored data.
    #[test]
    fn mcp_helixdb_native_reads_are_approval_free() {
        let pretty = "{\n  \"request_type\": \"read\",\n  \"query_name\": \"docs\",\n  \"query\": {\"read\": {\"entries\": [{\"query\": {\"name\": \"n\", \"root\": {\"count\": {\"input\": {\"nodes_where\": {\"predicate\": {\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"Doc\"}}}}}}}}}}], \"returns\": [\"n\"]}}\n}";
        for q in [
            READ.to_string(),
            format!("  {READ}\n"),
            format!("POST /v2/query\n{READ}"),
            format!("post /v2/query/\r\n{READ}\r\n"),
            pretty.to_string(),
            format!("POST /v2/query\n{pretty}"),
        ] {
            assert_eq!(approval_free(&q), Ok(()), "{q}");
        }
    }

    /// A write, a batch that isn't the read alone, Cypher, SQL, other requests and anything this
    /// check can't read the way the server does ask first.
    #[test]
    fn mcp_helixdb_everything_else_asks() {
        let write = r#"{"request_type":"write","query":{"write":{"entries":[{"query":{"name":"w","root":{"add_n":{"label":"Doc","properties":[]}}}}],"returns":["w"]}}}"#;
        for q in [
            // Writes, and a read type over a write batch or next to one.
            write.to_string(),
            format!("POST /v2/query\n{write}"),
            r#"{"request_type":"read","query":{"write":{"entries":[]}}}"#.into(),
            r#"{"request_type":"read","query":{"read":{"entries":[]},"write":{"entries":[]}}}"#.into(),
            r#"{"request_type":"read","query":{"read":[]}}"#.into(),
            r#"{"query":{"read":{"entries":[]}}}"#.into(),
            r#"{"request_type":"READ","query":{"read":{"entries":[]}}}"#.into(),
            // A key twice, anywhere: which one the server reads isn't this check's guess.
            r#"{"request_type":"write","request_type":"read","query":{"read":{"entries":[]}}}"#.into(),
            r#"{"request_type":"read","query":{"read":{"entries":[]}},"query":{"write":{"entries":[]}}}"#.into(),
            r#"{"request_type":"read","query":{"read":{"entries":[{"query":{"name":"a","name":"b"}}]}}}"#.into(),
            // Cypher and SQL: planned as reads or writes, not run in a read-only transaction.
            "MATCH (d:Doc) RETURN d.title".into(),
            "SELECT title FROM Doc".into(),
            "POST /v2/cypher\n{\"query\":\"MATCH (d) RETURN d\"}".into(),
            "POST /v2/sql\n{\"query\":\"SELECT 1\"}".into(),
            "POST /v2/cypher/explain\n{\"query\":\"MATCH (d) RETURN d\"}".into(),
            // Other requests, a query string, the body not right below its line.
            "GET /healthz".into(),
            "GET /v2/diagnostics".into(),
            format!("POST /v2/query?x=1\n{READ}"),
            format!("PUT /v2/query\n{READ}"),
            format!("POST /v2/query\n\n{READ}"),
            format!("POST /v2/query {READ}"),
            format!("POST  /v2/query extra\n{READ}"),
            // More than the query: a comment, a second unit, trailing text.
            format!("// docs\n{READ}"),
            format!("{READ}\n{READ}"),
            format!("{READ}\nMATCH (n) DETACH DELETE n"),
            format!("{READ};"),
            "{".into(),
            String::new(),
        ] {
            assert!(approval_free(&q).is_err(), "{q}");
        }
    }
}
