//! HelixDB 2's console: Cypher and SQL statements, native queries (the
//! operation tree `POST /v2/query` takes) and HTTP requests, one after the
//! other. The script is cut into units where the driver cuts it
//! (`crates/drivers/helixdb/src/console.rs`, mirrored here: the release
//! build doesn't link the driver, and a test holds both to the same cuts).
//! A Cypher unit gets the Cypher rules, an SQL unit the common SQL ones and
//! a native query HelixDB's own; GETs, explains and the other requests get
//! none.
//!
//! The native rules read the operation tree the driver sends, checked
//! against HelixDB's server (image v0.0.19). What the server refuses isn't
//! flagged: an empty `and` or `or` ("requires at least 1 child
//! predicate"), `drop_edge_by_id` of every edge ("EdgeRef::All cannot be
//! used as an edge mutation target") and a vector or text search without
//! its `k`, which is required.

use super::lex::{closing, tokens, Options, Tok, C};
use super::vector::member;
use super::{cypher, sql, Finding, Flavor};
use dbine_driver::sql::ScriptDialect;

/// What a unit is, as the driver reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Cypher,
    Sql,
    /// A native query: the byte range of its JSON (empty without a body).
    Native(usize, usize),
    /// Any other request, or a method without its path.
    Http,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unit {
    pub kind: Kind,
    /// Its first non-blank byte, and the end of its last one without a `;`.
    pub start: usize,
    pub end: usize,
}

const METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"];
const SQL_WORDS: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"];

/// The line's first word (letters only) and what follows it.
fn first_word(line: &str) -> (&str, &str) {
    let t = line.trim_start();
    let n = t
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(t.len());
    (&t[..n], &t[n..])
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') || t.starts_with("//") || t.starts_with("--")
}

/// What a line that starts a unit is.
enum Start<'a> {
    /// `METHOD /path`: the method and the path.
    Request(&'a str, &'a str),
    /// A method alone.
    NoPath,
    Statement,
}

fn start_of(line: &str) -> Start<'_> {
    let (w, rest) = first_word(line);
    if !METHODS.iter().any(|m| m.eq_ignore_ascii_case(w)) {
        return Start::Statement;
    }
    let path = rest.trim();
    if path.is_empty() {
        return Start::NoPath;
    }
    // `DELETE FROM t…` is SQL: a request's path has no blanks.
    if !rest.starts_with(char::is_whitespace) || path.contains(char::is_whitespace) {
        return Start::Statement;
    }
    Start::Request(w, path)
}

fn is_sql_start(text: &str) -> bool {
    let (w, rest) = first_word(text);
    SQL_WORDS.iter().any(|s| s.eq_ignore_ascii_case(w))
        && rest
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
}

/// `POST /v2/query` (the driver adds a missing leading `/`).
fn is_native(method: &str, path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or("");
    method.eq_ignore_ascii_case("POST") && path.trim_matches('/') == "v2/query"
}

/// The `{`/`[` depth of a JSON body as its lines come, ignoring those
/// inside its strings.
#[derive(Default)]
struct Depth {
    d: i64,
    in_str: bool,
    esc: bool,
}

impl Depth {
    fn feed(&mut self, text: &str) {
        for c in text.bytes() {
            if self.in_str {
                match (self.esc, c) {
                    (true, _) => self.esc = false,
                    (false, b'\\') => self.esc = true,
                    (false, b'"') => self.in_str = false,
                    _ => {}
                }
                continue;
            }
            match c {
                b'"' => self.in_str = true,
                b'{' | b'[' => self.d += 1,
                b'}' | b']' => self.d -= 1,
                _ => {}
            }
        }
    }
}

/// Where a Cypher or SQL statement's scan is.
#[derive(Default, Clone, Copy)]
struct Lex {
    quote: Option<u8>,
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
                } else if c == b'\\' && q != b'`' {
                    self.escaped = true;
                } else if c == q {
                    self.quote = None;
                }
                i += 1;
                continue;
            }
            match c {
                b'\'' | b'"' | b'`' => self.quote = Some(c),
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
    /// A request: whether it's a native query, where its body starts
    /// (once it opened) and the body's depth so far.
    Req {
        native: bool,
        body: Option<usize>,
        depth: Depth,
    },
    Stmt(Lex),
    /// A method without its path.
    Bad,
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

fn finish(text: &str, cur: Cur, at: Span, out: &mut Vec<Unit>) {
    let kind = match cur {
        Cur::None => return,
        Cur::Bad => Kind::Http,
        Cur::Req { native: false, .. } => Kind::Http,
        Cur::Req { body, .. } => {
            let from = body.unwrap_or(at.end).min(at.end);
            Kind::Native(from, at.end)
        }
        Cur::Stmt(lex) => {
            // An empty statement (a `;` with nothing before it): no unit.
            if text
                .get(at.start..at.end)
                .is_none_or(|s| s.trim().is_empty())
            {
                return;
            }
            if lex.sql {
                Kind::Sql
            } else {
                Kind::Cypher
            }
        }
    };
    out.push(Unit {
        kind,
        start: at.start,
        end: at.end,
    });
}

/// The script's units, in order, where the driver's `split_script` cuts
/// them (a method without its path is a unit too).
pub(super) fn units(text: &str) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut cur = Cur::None;
    let mut at = Span { start: 0, end: 0 };
    let mut pos = 0usize;
    for raw in text.split_inclusive('\n') {
        let line_start = pos;
        pos += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let blank = line.trim().is_empty();
        let trimmed_end = line_start + line.trim_end().len();
        // A request's body, or the end of the request.
        if let Cur::Req { body, depth, .. } = &mut cur {
            let body_line = if body.is_some() {
                depth.d > 0 && !matches!(start_of(line), Start::Request(..))
            } else {
                let t = line.trim_start();
                t.starts_with('{') || t.starts_with('[')
            };
            if body_line {
                if body.is_some() {
                    depth.feed("\n");
                } else {
                    *body = Some(line_start);
                }
                depth.feed(line);
                if !blank {
                    at.end = trimmed_end;
                }
                if depth.d <= 0 {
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
            if !open && matches!(start_of(line), Start::Request(..)) {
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
            if rest.trim().is_empty() || is_comment(rest) {
                break;
            }
            let offset = line_start + from + (rest.len() - rest.trim_start().len());
            let here = Span {
                start: offset,
                end: trimmed_end,
            };
            if matches!(cur, Cur::Bad) {
                finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
            }
            if from == 0 {
                match start_of(line) {
                    Start::Request(m, p) => {
                        at = here;
                        cur = Cur::Req {
                            native: is_native(m, p),
                            body: None,
                            depth: Depth::default(),
                        };
                        break;
                    }
                    Start::NoPath => {
                        at = here;
                        cur = Cur::Bad;
                        break;
                    }
                    Start::Statement => {}
                }
                // A JSON object alone: a native query.
                if rest.trim_start().starts_with('{') {
                    at = here;
                    let mut depth = Depth::default();
                    depth.feed(line);
                    let done = depth.d <= 0;
                    cur = Cur::Req {
                        native: true,
                        body: Some(offset),
                        depth,
                    };
                    if done {
                        finish(text, std::mem::replace(&mut cur, Cur::None), at, &mut out);
                    }
                    break;
                }
            }
            at = here;
            cur = Cur::Stmt(Lex {
                sql: is_sql_start(rest),
                ..Lex::default()
            });
            from = offset - line_start;
        }
    }
    finish(text, cur, at, &mut out);
    out
}

pub(super) fn lint(script: &str, out: &mut Vec<Finding>) {
    let dialect = ScriptDialect::generic();
    for u in units(script) {
        let mut found = Vec::new();
        let text = &script[u.start..u.end];
        match u.kind {
            Kind::Cypher => cypher::lint(text, &mut found),
            Kind::Sql => sql::lint(text, &dialect, Flavor::Generic, &mut found),
            Kind::Native(a, b) => native(&script[a..b], a, out),
            Kind::Http => {}
        }
        out.extend(found.into_iter().map(|mut f| {
            f.start += u.start;
            f.end += u.start;
            f
        }));
    }
}

/// What a stream selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sel {
    /// Every node, or every edge.
    All,
    /// Every element of a label (or of each of a few).
    Label,
    /// Some elements, or what the text can't tell.
    Part,
}

/// Operations that keep every element of their input, or give one row for
/// each: naming, ordering and projecting it.
const KEEP: &[&str] = &[
    "dedup",
    "as",
    "store",
    "order_by",
    "order_by_multiple",
    "value_map",
    "values",
    "project",
    "edge_properties",
    "id",
    "label",
];

/// The index specs `drop_index` takes.
const INDEX_KINDS: &[&str] = &[
    "node_equality",
    "node_range",
    "node_vector",
    "node_text",
    "edge_equality",
    "edge_range",
    "edge_vector",
    "edge_text",
];

fn is_str(t: &Tok, s: &str) -> bool {
    t.k == C::Str && t.body() == s
}

/// An operation `{"name": {…}}`: its name and where its object opens.
fn operation<'a>(t: &'a [Tok], open: usize) -> Option<(&'a str, usize)> {
    let key = t.get(open + 1)?;
    let ok = t[open].p('{')
        && key.k == C::Str
        && t.get(open + 2).is_some_and(|x| x.p(':'))
        && t.get(open + 3).is_some_and(|x| x.p('{'));
    ok.then(|| (key.body(), open + 3))
}

/// The objects in the array at `open`.
fn objects(t: &[Tok], open: usize) -> Vec<usize> {
    let d = t[open].depth + 1;
    (open + 1..closing(t, open).min(t.len()))
        .filter(|&k| t[k].depth == d && t[k].p('{') && (t[k - 1].p('[') || t[k - 1].p(',')))
        .collect()
}

/// A predicate on `$label` alone: `$label = "Doc"`, or `and` / `or` of
/// those.
fn label_only(t: &[Tok], p: usize, nesting: u32) -> bool {
    if nesting > 32 {
        return false;
    }
    match operation(t, p) {
        Some(("eq", v)) => {
            let label = |side: Option<usize>| {
                side.and_then(|s| member(t, s, "property"))
                    .is_some_and(|x| is_str(&t[x], "$label"))
            };
            let constant =
                |side: Option<usize>| side.and_then(|s| member(t, s, "constant")).is_some();
            let (l, r) = (member(t, v, "left"), member(t, v, "right"));
            (label(l) && constant(r)) || (label(r) && constant(l))
        }
        Some(("and" | "or", v)) => member(t, v, "predicates")
            .filter(|&a| t[a].p('['))
            .is_some_and(|a| {
                let items = objects(t, a);
                !items.is_empty() && items.iter().all(|&i| label_only(t, i, nesting + 1))
            }),
        _ => false,
    }
}

/// What the stream at `open` selects, and the key of the operation that
/// makes the selection (`nodes`, `nodes_where`, `has_label`…), through the
/// operations that keep every element.
fn selection(t: &[Tok], open: Option<usize>) -> Option<(Sel, usize)> {
    let mut at = open?;
    // The `has_label` the stream went through, if any.
    let mut labeled = None;
    loop {
        let (op, v) = operation(t, at)?;
        match op {
            "nodes" | "edges" => {
                let all = member(t, v, "reference").is_some_and(|r| is_str(&t[r], "all"));
                return Some(match (all, labeled) {
                    (true, None) => (Sel::All, at + 1),
                    (true, Some(k)) => (Sel::Label, k),
                    (false, _) => (Sel::Part, at + 1),
                });
            }
            "nodes_where" | "edges_where" => {
                let label = member(t, v, "predicate").is_some_and(|p| label_only(t, p, 0));
                let sel = if label { Sel::Label } else { Sel::Part };
                return Some((sel, labeled.unwrap_or(at + 1)));
            }
            "has_label" | "edge_has_label" => {
                labeled.get_or_insert(at + 1);
                at = member(t, v, "input")?;
            }
            _ if KEEP.contains(&op) => at = member(t, v, "input")?,
            _ => return Some((Sel::Part, at + 1)),
        }
    }
}

/// A finding over the operation whose key is at `key` (its key and its
/// object), in the script's offsets.
fn over(t: &[Tok], base: usize, rule: &'static str, key: usize) -> Finding {
    let end = t
        .get(closing(t, key + 2))
        .map_or(t[t.len() - 1].end, |c| c.end);
    Finding::new(rule, base + t[key].start, base + end)
}

/// HelixDB's native rules over a query's JSON (`base`: its offset).
fn native(json: &str, base: usize, out: &mut Vec<Finding>) {
    let t = tokens(json, Options::default());
    for i in 0..t.len() {
        let key = &t[i];
        let is_op = key.k == C::Str
            && t.get(i + 1).is_some_and(|x| x.p(':'))
            && t.get(i + 2).is_some_and(|x| x.p('{'));
        if !is_op {
            continue;
        }
        let (op, v) = (key.body(), i + 2);
        let input = || selection(&t, member(&t, v, "input")).map(|s| s.0);
        let to_all = || member(&t, v, "to").is_some_and(|x| is_str(&t[x], "all"));
        let rule = match op {
            // Every node or edge goes; a whole label is the label's own
            // drop (what DBine writes to drop one), and a node takes its
            // edges with it.
            "drop" => match input() {
                Some(Sel::All) => Some("write-all"),
                Some(Sel::Label) => Some("drop-collection"),
                _ => None,
            },
            "set_property" | "remove_property" => {
                matches!(input(), Some(Sel::All | Sel::Label)).then_some("write-all")
            }
            // From every node to every node: every edge, or every edge of
            // the label.
            "drop_edge" if input() == Some(Sel::All) && to_all() => Some("write-all"),
            "drop_edge_labeled" if input() == Some(Sel::All) && to_all() => Some("drop-collection"),
            "drop_index" => {
                let spec = member(&t, v, "spec").and_then(|s| operation(&t, s));
                if let Some((kind, s)) = spec.filter(|(k, _)| INDEX_KINDS.contains(k)) {
                    let name = |k| {
                        member(&t, s, k)
                            .filter(|&x| t[x].k == C::Str)
                            .map(|x| t[x].body())
                    };
                    if let (Some(label), Some(property)) = (name("label"), name("property")) {
                        out.push(
                            over(&t, base, "drop-index", i)
                                .param("kind", kind)
                                .param("property", format!("{label}.{property}")),
                        );
                    }
                }
                None
            }
            // An entry that returns every node or edge, or a whole label,
            // with no limit.
            "root" => {
                if let Some((Sel::All | Sel::Label, k)) = selection(&t, Some(v)) {
                    out.push(over(&t, base, "read-all", k).param("call", t[k].body()));
                }
                None
            }
            _ => None,
        };
        if let Some(rule) = rule {
            out.push(over(&t, base, rule, i).param("call", op));
        }
    }
}
