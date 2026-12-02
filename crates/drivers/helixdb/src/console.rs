//! The console's script: Cypher and SQL statements, native queries and HTTP
//! requests, one after the other.
//!
//! ```text
//! // a comment
//! MATCH (d:Doc)-[:CITES]->(e:Doc) RETURN d.title, e.title LIMIT 10;
//!
//! SELECT title FROM Doc WHERE year > 2020;
//!
//! {"request_type": "read", "query": {"read": {"entries": […], "returns": ["hits"]}}}
//!
//! POST /v2/query
//! {"request_type": "write", "query": {"write": {…}}}
//!
//! GET /v2/diagnostics
//! ```
//!
//! - **Cypher** is the default: a statement starts at any other line and ends
//!   at a `;` outside its strings and comments, at a blank line, or before a
//!   request line. HelixDB runs it at `POST /v2/cypher`.
//! - **SQL** starts with `SELECT`, `INSERT`, `UPDATE`, `DELETE` or `TRUNCATE`
//!   and ends like Cypher; HelixDB translates it at `POST /v2/sql`.
//! - **A JSON object** on its own is a native query (the v2 operation tree),
//!   sent to `POST /v2/query`. It ends where its braces close.
//! - **HTTP** is the Kibana-style request the Elasticsearch and Qdrant
//!   consoles take: a `METHOD /path?query` line (the path in one piece) and
//!   an optional JSON body right below it, which ends where its braces
//!   close. A line that isn't `{` or `[` right after the request line starts
//!   the next unit.
//! - Whole lines starting with `#`, `//` or `--` between units are comments.

use dbine_driver::{ScriptStatement, StatementKind};
use dbine_driver_elasticsearch::console::Request;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unit {
    Rest(Request),
    /// The statement's text, without its `;`.
    Cypher(String),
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
    /// Where it ends: its last non-blank character, without a `;`.
    pub end: usize,
}

/// A request line without its path, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub offset: usize,
    pub line: u32,
    pub end: usize,
}

const METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"];
const SQL_WORDS: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"];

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
    t.starts_with('#') || t.starts_with("//") || t.starts_with("--")
}

/// What a line that starts a unit is.
enum Start {
    /// `METHOD /path`: the method and the path.
    Request(String, String),
    /// A method alone: its message.
    NoPath(String),
    /// Any other line.
    Statement,
}

fn start_of(line: &str, number: usize) -> Start {
    let (w, rest) = first_word(line);
    let upper = w.to_ascii_uppercase();
    if !METHODS.contains(&upper.as_str()) {
        return Start::Statement;
    }
    let path = rest.trim();
    if path.is_empty() {
        return Start::NoPath(format!("Línea {number}: falta la ruta después de {upper}."));
    }
    // `DELETE FROM t…` is SQL: a request's path has no blanks.
    if !rest.starts_with(char::is_whitespace) || path.contains(char::is_whitespace) {
        return Start::Statement;
    }
    Start::Request(upper, path.to_string())
}

fn is_sql_start(text: &str) -> bool {
    let (w, rest) = first_word(text);
    SQL_WORDS.contains(&w.to_ascii_uppercase().as_str())
        && rest
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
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

/// Where a Cypher or SQL statement's scan is.
#[derive(Default, Clone, Copy)]
struct Lex {
    quote: Option<char>,
    escaped: bool,
    block: bool,
    /// SQL: `--` starts a comment (in Cypher it's an undirected relationship).
    sql: bool,
}

impl Lex {
    /// Inside a string or a block comment: a blank line or a request line
    /// doesn't end the statement there.
    fn open(&self) -> bool {
        self.quote.is_some() || self.block
    }

    /// The byte offset (in `line`) of the first `;` outside strings and
    /// comments, scanning from `from`; the state is kept for the next line.
    fn semicolon(&mut self, line: &str, from: usize) -> Option<usize> {
        let bytes = line.as_bytes();
        let mut i = from;
        while i < bytes.len() {
            let c = bytes[i];
            if self.block {
                if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    self.block = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(q) = self.quote {
                if self.escaped {
                    self.escaped = false;
                } else if c == b'\\' && q != '`' {
                    self.escaped = true;
                } else if c as char == q {
                    self.quote = None;
                }
                i += 1;
                continue;
            }
            match c {
                b'\'' | b'"' | b'`' => self.quote = Some(c as char),
                b'/' if bytes.get(i + 1) == Some(&b'/') => return None,
                b'-' if bytes.get(i + 1) == Some(&b'-') && self.sql => return None,
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    self.block = true;
                    i += 2;
                    continue;
                }
                b';' => return Some(i),
                _ => {}
            }
            i += 1;
        }
        None
    }
}

enum Cur {
    None,
    /// A request: method, path, body lines, and whether its body opened.
    Req(String, String, Vec<String>, bool),
    /// A statement: its scan (SQL or Cypher).
    Stmt(Lex),
    Bad(String),
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    line: u32,
    end: usize,
}

fn finish(text: &str, cur: Cur, at: Span, out: &mut Vec<Result<Located, ParseError>>) {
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
        Cur::Req(method, mut path, body, _) => {
            let body = body.join("\n");
            let body = body.trim();
            if !path.starts_with('/') {
                path.insert(0, '/');
            }
            Unit::Rest(Request {
                method,
                path,
                body: (!body.is_empty()).then(|| body.to_string()),
            })
        }
        Cur::Stmt(lex) => {
            let s = text[at.start..at.end].trim();
            if s.is_empty() {
                return;
            }
            if lex.sql {
                Unit::Sql(s.to_string())
            } else {
                Unit::Cypher(s.to_string())
            }
        }
    };
    out.push(Ok(Located {
        unit,
        offset: at.start,
        line: at.line,
        end: at.end,
    }));
}

/// The units of a script, in order. `Err` for a request line without its
/// path (the scan goes on after it).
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
        let line_start = pos;
        pos += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let number = n + 1;
        let blank = line.trim().is_empty();
        let trimmed_end = line_start + line.trim_end().len();
        // A request's body, or the end of the request.
        if let Cur::Req(_, _, body, opened) = &mut cur {
            let depth = json_depth(&body.join("\n"));
            let body_line = if *opened {
                depth > 0 && !matches!(start_of(line, number), Start::Request(..))
            } else {
                let t = line.trim_start();
                t.starts_with('{') || t.starts_with('[')
            };
            if body_line {
                *opened = true;
                body.push(line.to_string());
                if !blank {
                    at.end = trimmed_end;
                }
                if json_depth(&body.join("\n")) <= 0 {
                    finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
                }
                continue;
            }
            finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
        }
        // A statement goes on, ends here, or ends at a `;` on this line.
        let mut from = 0usize;
        if let Cur::Stmt(lex) = &cur {
            let open = lex.open();
            if !open && blank {
                finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
                continue;
            }
            if !open && matches!(start_of(line, number), Start::Request(..)) {
                finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
            }
        }
        loop {
            if let Cur::Stmt(lex) = &mut cur {
                match lex.semicolon(line, from) {
                    Some(i) => {
                        // The statement's part on this line: from its start
                        // here (`from`), or the whole line up to the `;`.
                        let part = &line[from..i];
                        if !part.trim().is_empty() {
                            at.end = line_start + from + part.trim_end().len();
                        } else if at.start >= line_start + from {
                            // Nothing between its start and the `;`.
                            at.end = at.start;
                        }
                        finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
                        from = i + 1;
                    }
                    None => {
                        if !line[from..].trim().is_empty() {
                            at.end = trimmed_end;
                        }
                        break;
                    }
                }
                continue;
            }
            // Nothing open: what starts here.
            let rest = &line[from..];
            if rest.trim().is_empty() || (from == 0 && is_comment(rest)) {
                break;
            }
            if from > 0 && is_comment(rest) {
                break;
            }
            let offset = line_start + from + (rest.len() - rest.trim_start().len());
            let here = Span {
                start: offset,
                line: number as u32,
                end: trimmed_end,
            };
            if matches!(cur, Cur::Bad(_)) {
                finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
            }
            if from == 0 {
                match start_of(line, number) {
                    Start::Request(m, p) => {
                        at = here;
                        cur = Cur::Req(m, p, Vec::new(), false);
                        break;
                    }
                    Start::NoPath(message) => {
                        at = here;
                        cur = Cur::Bad(message);
                        break;
                    }
                    Start::Statement => {}
                }
                if rest.trim_start().starts_with('{') {
                    at = here;
                    let mut body = vec![line.to_string()];
                    if json_depth(&body.join("\n")) <= 0 {
                        cur = Cur::Req(
                            "POST".into(),
                            "/v2/query".into(),
                            std::mem::take(&mut body),
                            true,
                        );
                        finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
                    } else {
                        cur = Cur::Req("POST".into(), "/v2/query".into(), body, true);
                    }
                    break;
                }
            }
            at = here;
            let start_in_line = offset - line_start;
            cur = Cur::Stmt(Lex {
                sql: is_sql_start(rest),
                ..Lex::default()
            });
            from = start_in_line;
        }
    }
    finish(text, cur, at, &mut out);
    out
}

/// The script's units, or the first request line without its path.
pub fn parse_located(text: &str) -> Result<Vec<Located>, ParseError> {
    scan(text).into_iter().collect()
}

/// The script cut into the units `execute` runs and numbers, at the same
/// places as [`parse_located`]: a request (its line and body), a native
/// query or a statement (without its `;`). A request line without its path
/// is still a unit, without an `error`: running it reports the parse error
/// at its place.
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

    /// A `;` with nothing before it is no statement: after another `;`
    /// and a blank on the same line, on a line of its own, or doubled.
    /// The first case used to panic (the end came before the start).
    #[test]
    fn empty_statements_are_no_units() {
        for text in [
            "MATCH (n) RETURN n; ;",
            "MATCH (n) RETURN n;\n;",
            "MATCH (n) RETURN n;;",
            "MATCH (n) RETURN n; ;  ;",
        ] {
            assert_eq!(
                units(text),
                vec![Unit::Cypher("MATCH (n) RETURN n".into())],
                "{text:?}"
            );
            let parts: Vec<String> = split(text).into_iter().map(|s| s.text).collect();
            assert_eq!(parts, vec!["MATCH (n) RETURN n".to_string()], "{text:?}");
        }
        assert_eq!(
            units("; RETURN 1; ;\n  ;  RETURN 2"),
            vec![
                Unit::Cypher("RETURN 1".into()),
                Unit::Cypher("RETURN 2".into())
            ]
        );
    }

    fn rest(method: &str, path: &str, body: Option<&str>) -> Unit {
        Unit::Rest(Request {
            method: method.into(),
            path: path.into(),
            body: body.map(str::to_string),
        })
    }

    #[test]
    fn cypher_statements_end_at_semicolons_and_blank_lines() {
        let text = "MATCH (n:Doc)\nRETURN n LIMIT 5;\nMATCH (m) RETURN m; MATCH (k) RETURN k\n\nCREATE (:Doc {t: 'a;b'})";
        assert_eq!(
            units(text),
            vec![
                Unit::Cypher("MATCH (n:Doc)\nRETURN n LIMIT 5".into()),
                Unit::Cypher("MATCH (m) RETURN m".into()),
                Unit::Cypher("MATCH (k) RETURN k".into()),
                Unit::Cypher("CREATE (:Doc {t: 'a;b'})".into()),
            ]
        );
    }

    #[test]
    fn semicolons_in_strings_and_comments_do_not_split() {
        let text = "MATCH (n) // a; comment\nWHERE n.a = \"x;y\" /* ; */ AND n.b = `w;`\nRETURN n;";
        assert_eq!(
            units(text),
            vec![Unit::Cypher(
                "MATCH (n) // a; comment\nWHERE n.a = \"x;y\" /* ; */ AND n.b = `w;`\nRETURN n"
                    .into()
            )]
        );
    }

    #[test]
    fn a_blank_line_inside_a_string_does_not_end_the_statement() {
        let text = "CREATE (:Doc {t: 'one\n\ntwo'})\n\nMATCH (n) RETURN n";
        assert_eq!(
            units(text),
            vec![
                Unit::Cypher("CREATE (:Doc {t: 'one\n\ntwo'})".into()),
                Unit::Cypher("MATCH (n) RETURN n".into()),
            ]
        );
    }

    #[test]
    fn sql_statements_by_their_first_word() {
        let text = "SELECT name FROM Person WHERE born > 1950;\nDELETE FROM Person WHERE name = 'x';\ninsert into people (name) values ('Ada')\nWITH 1 AS x RETURN x";
        assert_eq!(
            units(text),
            vec![
                Unit::Sql("SELECT name FROM Person WHERE born > 1950".into()),
                Unit::Sql("DELETE FROM Person WHERE name = 'x'".into()),
                Unit::Sql("insert into people (name) values ('Ada')\nWITH 1 AS x RETURN x".into()),
            ]
        );
        assert_eq!(
            units("SELECTED_THING\nRETURN 1"),
            vec![Unit::Cypher("SELECTED_THING\nRETURN 1".into())]
        );
    }

    #[test]
    fn requests_with_and_without_bodies() {
        let text = "GET /v2/diagnostics\n\nPOST /v2/query\n{\n  \"request_type\": \"read\",\n  \"query\": {\"read\": {\"entries\": []}}\n}\nGET /healthz\nMATCH (n) RETURN n";
        assert_eq!(
            units(text),
            vec![
                rest("GET", "/v2/diagnostics", None),
                rest(
                    "POST",
                    "/v2/query",
                    Some("{\n  \"request_type\": \"read\",\n  \"query\": {\"read\": {\"entries\": []}}\n}")
                ),
                rest("GET", "/healthz", None),
                Unit::Cypher("MATCH (n) RETURN n".into()),
            ]
        );
    }

    #[test]
    fn a_request_line_ends_a_statement() {
        assert_eq!(
            units("MATCH (n) RETURN n\nGET /readyz"),
            vec![
                Unit::Cypher("MATCH (n) RETURN n".into()),
                rest("GET", "/readyz", None)
            ]
        );
    }

    #[test]
    fn a_json_object_alone_is_a_native_query() {
        let text = "{\"request_type\": \"read\",\n \"query\": {\"read\": {\"entries\": [{\"a\": \"}\"}]}}}\n{\"request_type\": \"write\"}";
        assert_eq!(
            units(text),
            vec![
                rest(
                    "POST",
                    "/v2/query",
                    Some("{\"request_type\": \"read\",\n \"query\": {\"read\": {\"entries\": [{\"a\": \"}\"}]}}}")
                ),
                rest("POST", "/v2/query", Some("{\"request_type\": \"write\"}")),
            ]
        );
    }

    #[test]
    fn comments_between_units_are_skipped() {
        let text = "# one\n// two\n-- three\nMATCH (n) RETURN n";
        let located = parse_located(text).unwrap();
        assert_eq!(located.len(), 1);
        assert_eq!(located[0].line, 4);
        assert_eq!(located[0].offset, text.find("MATCH").unwrap());
    }

    #[test]
    fn a_method_without_a_path_is_an_error_at_its_line() {
        let e = parse_located("MATCH (n) RETURN n;\nPOST\n").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(e.message.contains("POST"), "{}", e.message);
    }

    #[test]
    fn split_matches_parse_offsets_without_semicolons() {
        let text = "MATCH (n) RETURN n;\n\nPOST /v2/query\n{\"a\": 1}\n\nSELECT 1;";
        let parts = split(text);
        let texts: Vec<&str> = parts.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "MATCH (n) RETURN n",
                "POST /v2/query\n{\"a\": 1}",
                "SELECT 1"
            ]
        );
        assert_eq!(parts[1].line, 3);
        let located = parse_located(text).unwrap();
        for (p, l) in parts.iter().zip(&located) {
            assert_eq!((p.start, p.end, p.line), (l.offset, l.end, l.line));
        }
    }

    #[test]
    fn a_statement_being_typed_after_a_path_error_still_splits() {
        let parts = split("GET\nMATCH (n) RETURN n");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].text, "MATCH (n) RETURN n");
    }
}
