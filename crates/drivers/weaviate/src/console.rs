//! The console's script: gRPC searches, GraphQL queries and REST requests,
//! one after the other.
//!
//! ```text
//! # a comment
//! SEARCH
//! {"collection": "Article", "limit": 5, "nearVector": {"vector": [0.1, 0.2]}}
//!
//! AGGREGATE {"collection": "Article", "objectsCount": true}
//!
//! {
//!   Get {
//!     Article(limit: 5) { title _additional { id } }
//!   }
//! }
//!
//! GET /v1/schema/Article
//!
//! POST /v1/objects
//! {"class": "Article", "properties": {"title": "Hola"}}
//! ```
//!
//! - **`SEARCH` and `AGGREGATE`** send Weaviate's gRPC `Search` and
//!   `Aggregate` (its search API since GraphQL is deprecated): the keyword,
//!   then the `SearchRequest` or `AggregateRequest` as JSON (proto3 JSON,
//!   the form grpcurl takes), on the same line or below it, up to a blank
//!   line once its braces close, like a REST body.
//! - **GraphQL** (Weaviate's own query language: `Get`, `Aggregate`,
//!   `Explore`) starts at a line that begins with `{` or with `query`,
//!   `mutation`, `subscription` or `fragment`, and ends where its braces
//!   close. Blank lines inside it don't end it; `fragment` definitions right
//!   after it go with it.
//! - **REST** is the Kibana-style request the Elasticsearch, Solr and Qdrant
//!   consoles take: a `METHOD /path?query` line and an optional JSON body
//!   below it, up to a blank line once the body's braces close. A `{` right
//!   under the request line is its body; after a whole body, a `{` starts a
//!   GraphQL query.
//! - Lines that start with `SELECT`, `SHOW`, `DESCRIBE` or `DESC` are SQL,
//!   which Weaviate doesn't have (refused with a hint). Whole lines starting
//!   with `#` or `//` between units are comments.

use dbine_driver::{ScriptStatement, StatementKind};
use dbine_driver_elasticsearch::console::Request;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unit {
    Rest(Request),
    /// The GraphQL document's text, as written.
    Graphql(String),
    /// gRPC's `Search`: the `SearchRequest` as JSON.
    Search(String),
    /// gRPC's `Aggregate`: the `AggregateRequest` as JSON.
    Aggregate(String),
    Sql(String),
}

/// A unit with where it is in the script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    pub unit: Unit,
    /// Byte offset of its first non-blank character.
    pub offset: usize,
    /// 1-based line of that character.
    pub line: u32,
    /// Where it ends: its last non-blank line's end.
    pub end: usize,
}

/// A line that's none of them, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub offset: usize,
    pub line: u32,
    pub end: usize,
}

const METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"];
/// The gRPC calls: a keyword and the request as JSON.
const GRPC: &[&str] = &["SEARCH", "AGGREGATE"];
const SQL_WORDS: &[&str] = &["SELECT", "SHOW", "DESCRIBE", "DESC"];
const GQL_WORDS: &[&str] = &["query", "mutation", "subscription", "fragment"];

/// The line's first word (letters only) and what follows it.
fn first_word(line: &str) -> (&str, &str) {
    let t = line.trim_start();
    let n = t
        .char_indices()
        .find(|(_, c)| !c.is_ascii_alphabetic())
        .map_or(t.len(), |(i, _)| i);
    (&t[..n], &t[n..])
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') || t.starts_with("//")
}

fn method_of(line: &str) -> Option<String> {
    let (w, rest) = first_word(line);
    let w = w.to_ascii_uppercase();
    // After `SEARCH`: nothing, or the JSON's start.
    let after = rest.trim_start();
    let grpc = GRPC.contains(&w.as_str()) && (after.is_empty() || after.starts_with('{'));
    ((METHODS.contains(&w.as_str()) && (rest.is_empty() || rest.starts_with(char::is_whitespace)))
        || grpc)
        .then_some(w)
}

fn is_sql_start(line: &str) -> bool {
    let (w, rest) = first_word(line);
    SQL_WORDS.contains(&w.to_ascii_uppercase().as_str())
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
}

/// A GraphQL keyword starting the line (`query`, `fragment`…).
fn gql_word(line: &str) -> Option<&str> {
    let (w, rest) = first_word(line);
    let ends = rest
        .chars()
        .next()
        .is_none_or(|c| !(c == '_' || c.is_ascii_alphanumeric()));
    (GQL_WORDS.contains(&w) && ends).then_some(w)
}

fn is_gql_start(line: &str) -> bool {
    line.trim_start().starts_with('{') || gql_word(line).is_some()
}

/// Net `{`/`[` depth of a JSON text, ignoring those inside its strings.
fn json_depth(text: &str) -> i64 {
    let (mut d, mut in_str, mut esc) = (0i64, false, false);
    for c in text.chars() {
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' => d += 1,
            '}' | ']' => d -= 1,
            _ => {}
        }
    }
    d
}

/// The braces of a GraphQL text read line by line, outside its strings,
/// block strings and comments.
#[derive(Default)]
struct Braces {
    depth: i64,
    opened: bool,
    in_block: bool,
}

impl Braces {
    fn feed(&mut self, line: &str) {
        let mut chars = line.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if self.in_block {
                if line[i..].starts_with("\\\"\"\"") {
                    chars.nth(2);
                } else if line[i..].starts_with("\"\"\"") {
                    self.in_block = false;
                    chars.nth(1);
                }
                continue;
            }
            match c {
                '#' => return,
                '"' if line[i..].starts_with("\"\"\"") => {
                    self.in_block = true;
                    chars.nth(1);
                }
                '"' => {
                    // To the closing quote, escapes skipped.
                    while let Some((_, s)) = chars.next() {
                        match s {
                            '\\' => {
                                chars.next();
                            }
                            '"' => break,
                            _ => {}
                        }
                    }
                }
                '{' => {
                    self.depth += 1;
                    self.opened = true;
                }
                '}' => self.depth -= 1,
                _ => {}
            }
        }
    }

    fn closed(&self) -> bool {
        self.opened && self.depth <= 0 && !self.in_block
    }
}

enum Cur {
    None,
    Rest(String, String, Vec<String>),
    /// The query's lines, its braces, and whether only blank or comment
    /// lines came after it closed (a `fragment` may still follow).
    Gql(Vec<String>, Braces),
    Sql(Vec<String>),
    /// A line that's none of them (its message), and the lines after it
    /// up to a blank line or the next unit.
    Bad(String),
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    line: u32,
    end: usize,
}

fn finish(cur: Cur, at: Span, out: &mut Vec<Result<Located, ParseError>>) {
    let unit = match cur {
        Cur::None => return,
        Cur::Bad(message) => {
            out.push(Err(ParseError {
                message,
                offset: at.start,
                line: at.line,
                end: at.end,
            }));
            return;
        }
        Cur::Rest(method, _, body) if GRPC.contains(&method.as_str()) => {
            let body = body.join("\n");
            let body = body.trim();
            if body.is_empty() {
                out.push(Err(ParseError {
                    message: format!(
                        "Línea {}: después de {method} va el pedido en JSON, por ejemplo {method} {{\"collection\": \"<Colección>\", \"limit\": 10}}.",
                        at.line
                    ),
                    offset: at.start,
                    line: at.line,
                    end: at.end,
                }));
                return;
            }
            if method == "SEARCH" {
                Unit::Search(body.to_string())
            } else {
                Unit::Aggregate(body.to_string())
            }
        }
        Cur::Rest(method, path, body) => {
            let body = body.join("\n");
            let body = body.trim();
            let mut path = path;
            if !path.starts_with('/') {
                path.insert(0, '/');
            }
            Unit::Rest(Request {
                method,
                path,
                body: (!body.is_empty()).then(|| body.to_string()),
            })
        }
        Cur::Gql(lines, braces) => {
            if !braces.closed() {
                out.push(Err(ParseError {
                    message: format!(
                        "Línea {}: la consulta GraphQL no cierra sus llaves.",
                        at.line
                    ),
                    offset: at.start,
                    line: at.line,
                    end: at.end,
                }));
                return;
            }
            Unit::Graphql(lines.join("\n").trim().to_string())
        }
        Cur::Sql(lines) => {
            let s = lines.join("\n");
            let s = s.trim().trim_end_matches(';').trim();
            if s.is_empty() {
                return;
            }
            Unit::Sql(s.to_string())
        }
    };
    out.push(Ok(Located {
        unit,
        offset: at.start,
        line: at.line,
        end: at.end,
    }));
}

/// Every unit of the script in order, and an `Err` for each line that's
/// none of them (the scan goes on after it).
fn scan(text: &str) -> Vec<Result<Located, ParseError>> {
    let mut out = Vec::new();
    let mut cur = Cur::None;
    let mut at = Span {
        start: 0,
        line: 1,
        end: 0,
    };
    let mut pos = 0usize;
    for (n, raw) in text.split_inclusive('\n').enumerate() {
        let start = pos;
        pos += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let here = Span {
            start: start + (line.len() - line.trim_start().len()),
            line: n as u32 + 1,
            end: start + line.trim_end().len(),
        };
        let blank = line.trim().is_empty();
        // An open query takes every line, its comments too.
        if let Cur::Gql(lines, braces) = &mut cur {
            if !braces.closed() {
                lines.push(line.to_string());
                braces.feed(line);
                if !blank {
                    at.end = here.end;
                }
                continue;
            }
            if blank || is_comment(line) {
                continue;
            }
            if gql_word(line) == Some("fragment") {
                // Blank lines between them go with the query.
                let gap = text[at.end..here.start].matches('\n').count();
                lines.extend(std::iter::repeat_n(String::new(), gap.saturating_sub(1)));
                lines.push(line.to_string());
                braces.feed(line);
                at.end = here.end;
                continue;
            }
        }
        if is_comment(line) && !matches!(cur, Cur::Rest(..) | Cur::Sql(_)) {
            continue;
        }
        // Inside an open JSON body anything but a request line is the body.
        if let Cur::Rest(_, _, body) = &mut cur {
            if json_depth(&body.join("\n")) > 0 && method_of(line).is_none() {
                body.push(line.to_string());
                if !blank {
                    at.end = here.end;
                }
                continue;
            }
            if is_comment(line) {
                continue;
            }
        }
        if blank {
            finish(std::mem::replace(&mut cur, Cur::None), at, &mut out);
            continue;
        }
        let rest_waits_body =
            matches!(&cur, Cur::Rest(_, _, body) if body.iter().all(|l| l.trim().is_empty()));
        let starts_gql =
            is_gql_start(line) && !(rest_waits_body && line.trim_start().starts_with('{'));
        if let Some(m) = method_of(line) {
            finish(std::mem::replace(&mut cur, Cur::None), at, &mut out);
            let path = line.trim_start()[m.len()..].trim().to_string();
            at = here;
            if GRPC.contains(&m.as_str()) {
                // The JSON may start on the keyword's line.
                let body = if path.is_empty() {
                    Vec::new()
                } else {
                    vec![path]
                };
                cur = Cur::Rest(m, String::new(), body);
                continue;
            }
            cur = if path.is_empty() {
                Cur::Bad(format!("Línea {}: falta la ruta después de {m}.", n + 1))
            } else {
                Cur::Rest(m, path, Vec::new())
            };
            continue;
        }
        if starts_gql && !matches!(cur, Cur::Sql(_)) {
            finish(std::mem::replace(&mut cur, Cur::None), at, &mut out);
            let mut braces = Braces::default();
            braces.feed(line);
            cur = Cur::Gql(vec![line.to_string()], braces);
            at = here;
            continue;
        }
        if is_sql_start(line) && !matches!(cur, Cur::Sql(_)) {
            finish(std::mem::replace(&mut cur, Cur::None), at, &mut out);
            cur = Cur::Sql(Vec::new());
            at = here;
        }
        at.end = here.end;
        match &mut cur {
            Cur::Rest(_, _, body) => body.push(line.to_string()),
            Cur::Sql(lines) => {
                lines.push(line.to_string());
                if line.trim_end().ends_with(';') {
                    // Without its `;`.
                    at.end = start + line.trim_end().trim_end_matches(';').trim_end().len();
                    finish(std::mem::replace(&mut cur, Cur::None), at, &mut out);
                }
            }
            Cur::Bad(_) | Cur::Gql(..) => {}
            Cur::None => {
                cur = Cur::Bad(format!(
                    "Línea {}: se esperaba una búsqueda (SEARCH {{ … }}), una consulta GraphQL ({{ Get {{ … }} }}) o una petición (GET /v1/…, POST /v1/…): {}",
                    n + 1,
                    line.trim()
                ));
                at = here;
            }
        }
    }
    finish(cur, at, &mut out);
    out
}

/// The units of `text`; `Err` at the first line that's none of them.
pub fn parse_located(text: &str) -> Result<Vec<Located>, ParseError> {
    scan(text).into_iter().collect()
}

/// The script cut into the units `execute` runs and numbers, at the same
/// places as [`parse_located`]; a line that's none of them is still a unit
/// (the rest of the script keeps its lenses), and running it reports why.
pub fn split(text: &str) -> Vec<ScriptStatement> {
    scan(text)
        .into_iter()
        .map(|r| {
            let (start, end, line) = match r {
                Ok(l) => (l.offset, l.end, l.line),
                Err(e) => (e.offset, e.end, e.line),
            };
            ScriptStatement {
                text: text[start..end].to_string(),
                start,
                end,
                line,
                kind: StatementKind::Sql,
                repeat: 1,
                error: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<Unit> {
        parse_located(text)
            .unwrap()
            .into_iter()
            .map(|l| l.unit)
            .collect()
    }

    fn rest(method: &str, path: &str, body: Option<&str>) -> Unit {
        Unit::Rest(Request {
            method: method.into(),
            path: path.into(),
            body: body.map(str::to_string),
        })
    }

    const SCRIPT: &str = "# the schema\nGET /v1/schema\n\n{\n  Get {\n\n    Article(where: {path: [\"t\"], operator: Equal, valueText: \"}\"}) { title } # a } in a comment\n  }\n}\n\nPOST /v1/objects\n{\n  \"class\": \"Article\"\n}\nquery Q { Aggregate { Article { meta { count } } } }\n\nfragment F on Article { title }\nDELETE v1/objects/Article/1\nSELECT * FROM x;\n";

    #[test]
    fn graphql_and_rest_one_after_the_other() {
        let got = units(SCRIPT);
        assert_eq!(got.len(), 6, "{got:#?}");
        assert_eq!(got[0], rest("GET", "/v1/schema", None));
        let Unit::Graphql(q) = &got[1] else {
            panic!("{:?}", got[1])
        };
        assert!(q.starts_with("{\n  Get {\n\n    Article("), "{q}");
        assert!(q.ends_with("  }\n}"), "{q}");
        assert_eq!(
            got[2],
            rest(
                "POST",
                "/v1/objects",
                Some("{\n  \"class\": \"Article\"\n}")
            )
        );
        // A query right after a whole body; its fragment goes with it.
        assert_eq!(
            got[3],
            Unit::Graphql(
                "query Q { Aggregate { Article { meta { count } } } }\n\nfragment F on Article { title }"
                    .into()
            )
        );
        assert_eq!(got[4], rest("DELETE", "/v1/objects/Article/1", None));
        // SQL is its own unit, refused when it runs.
        assert_eq!(got[5], Unit::Sql("SELECT * FROM x".into()));
    }

    #[test]
    fn each_unit_knows_where_it_is() {
        let all = parse_located(SCRIPT).unwrap();
        let at: Vec<(u32, &str)> = all
            .iter()
            .map(|l| (l.line, &SCRIPT[l.offset..l.end]))
            .collect();
        assert_eq!(at[0], (2, "GET /v1/schema"));
        assert_eq!(at[1].0, 4);
        assert!(at[1].1.starts_with('{') && at[1].1.ends_with('}'));
        assert_eq!(at[2].0, 11);
        assert!(at[2].1.starts_with("POST /v1/objects\n{"));
        assert_eq!(at[3].0, 15);
        assert!(at[3].1.ends_with("fragment F on Article { title }"));
        assert_eq!(at[4], (18, "DELETE v1/objects/Article/1"));
        assert_eq!(at[5], (19, "SELECT * FROM x"));
        // `split` cuts at the same places.
        let s = split(SCRIPT);
        assert_eq!(s.len(), 6);
        for (st, l) in s.iter().zip(&all) {
            assert_eq!((st.start, st.end, st.line), (l.offset, l.end, l.line));
        }
    }

    #[test]
    fn a_brace_under_a_request_line_is_its_body() {
        assert_eq!(
            units("PUT /v1/schema/A\n{\"description\": \"x\"}\n{ Get { A { x } } }"),
            [
                rest("PUT", "/v1/schema/A", Some("{\"description\": \"x\"}")),
                Unit::Graphql("{ Get { A { x } } }".into())
            ]
        );
        // A blank line inside an open body doesn't end it.
        assert_eq!(
            units("POST /v1/batch/objects\n{\"objects\": [\n\n]}"),
            [rest(
                "POST",
                "/v1/batch/objects",
                Some("{\"objects\": [\n\n]}")
            )]
        );
        // One-line queries, one after the other.
        assert_eq!(
            units("{ Get { A { x } } }\n{ Get { B { y } } }"),
            [
                Unit::Graphql("{ Get { A { x } } }".into()),
                Unit::Graphql("{ Get { B { y } } }".into())
            ]
        );
        assert_eq!(
            units("mutation { x }"),
            [Unit::Graphql("mutation { x }".into())]
        );
    }

    #[test]
    fn searches_and_aggregates_take_their_json_below_or_on_their_line() {
        let script = "SEARCH\n{\n  \"collection\": \"A\",\n\n  \"limit\": 2\n}\nAGGREGATE {\"collection\": \"A\",\n  \"objectsCount\": true}\n\nsearch {\"collection\": \"B\"}\n# the next one\nSEARCH\n# its body below\n{\"collection\": \"C\"}\nGET /v1/meta";
        assert_eq!(
            units(script),
            [
                Unit::Search("{\n  \"collection\": \"A\",\n\n  \"limit\": 2\n}".into()),
                Unit::Aggregate("{\"collection\": \"A\",\n  \"objectsCount\": true}".into()),
                Unit::Search("{\"collection\": \"B\"}".into()),
                Unit::Search("{\"collection\": \"C\"}".into()),
                rest("GET", "/v1/meta", None),
            ]
        );
        let at: Vec<u32> = parse_located(script)
            .unwrap()
            .iter()
            .map(|l| l.line)
            .collect();
        assert_eq!(at, [1, 7, 10, 12, 15]);
        // Without its JSON, or with something else after the keyword.
        let e = parse_located("SEARCH\n\nGET /v1/meta").unwrap_err();
        assert!(e.message.contains("JSON"), "{}", e.message);
        assert!(parse_located("SEARCH Article").is_err());
        // `SEARCH` isn't a REST method.
        assert!(parse_located("SEARCH /v1/objects").is_err());
    }

    #[test]
    fn what_is_neither_is_an_error_at_its_line() {
        let e = parse_located("GET /v1/meta\n\nhola mundo\n").unwrap_err();
        assert_eq!(e.line, 3);
        assert!(e.message.contains("Línea 3"), "{}", e.message);
        assert!(e.message.contains("GraphQL"), "{}", e.message);
        // A method without its path, or a query never closed.
        assert!(parse_located("GET\n").is_err());
        let e = parse_located("{ Get { A { x }\n").unwrap_err();
        assert!(e.message.contains("llaves"), "{}", e.message);
        // `split` keeps cutting after it, without an error of its own.
        let s = split("GET /v1/meta\n\nhola\n\nGET /v1/schema");
        assert_eq!(s.len(), 3);
        assert_eq!(s[1].text, "hola");
        assert!(s.iter().all(|x| x.error.is_none()));
        assert!(parse_located("# only a comment\n\n").unwrap().is_empty());
    }
}
