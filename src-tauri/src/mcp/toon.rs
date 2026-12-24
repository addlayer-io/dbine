//! A TOON encoder (Token-Oriented Object Notation, spec 4.4,
//! github.com/toon-format/spec): the compact form MCP results can take
//! (`format: "toon"`, Settings › MCP › Result format).
//!
//! It covers the whole JSON data model: objects (`key: value`, nested by
//! indentation), inline primitive arrays (`key[N]: a,b`), tabular arrays of
//! uniform objects (`key[N]{a,b}:` then one row per line, nested field
//! groups included), keyed tabular objects (`key[N:]{a,b}:`), and the list
//! form (`- item`) for everything else. Encoding only: DBine never reads
//! TOON back.
//!
//! Host types: values come as `serde_json::Value`, so the mapping is
//! serde_json's own; numbers print in canonical decimal (no exponent, no
//! trailing zeros, `-0` as `0`).

use serde_json::{Number, Value};

/// A value to encode, with its object keys in the order they must come
/// out (a `serde_json::Map` may sort them; a result's columns may not).
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// null, a boolean, a number or a string.
    Prim(Value),
    Arr(Vec<Node>),
    Obj(Vec<(String, Node)>),
}

impl From<&Value> for Node {
    fn from(v: &Value) -> Self {
        match v {
            Value::Array(a) => Node::Arr(a.iter().map(Node::from).collect()),
            Value::Object(o) => Node::Obj(o.iter().map(|(k, v)| (k.clone(), v.into())).collect()),
            p => Node::Prim(p.clone()),
        }
    }
}

impl Node {
    fn is_prim(&self) -> bool {
        matches!(self, Node::Prim(_))
    }
}

/// How the document is laid out.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Spaces per level.
    pub indent: usize,
    /// `,` (the default), `|` or a tab.
    pub delimiter: char,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            indent: 2,
            delimiter: ',',
        }
    }
}

/// `v` as a TOON document, with the default options.
pub fn encode(v: &Node) -> String {
    encode_with(v, Options::default())
}

pub fn encode_with(v: &Node, opts: Options) -> String {
    let mut e = Encoder {
        opts,
        lines: Vec::new(),
    };
    match v {
        Node::Prim(Value::String(s)) if s.starts_with('\u{feff}') => {
            e.lines.push(quote(s));
        }
        Node::Prim(p) => {
            let s = e.prim(p);
            e.lines.push(s);
        }
        Node::Arr(a) => e.array(None, a, 0),
        Node::Obj(o) => match keyed_fields(o) {
            Some(fields) => e.keyed(None, o, &fields, 0),
            None => e.fields(o, 0),
        },
    }
    e.lines.join("\n")
}

/// A tabular header's field: a column, or a column of objects with its own fields.
#[derive(Debug)]
enum Field {
    Leaf(String),
    Group(String, Vec<Field>),
}

struct Encoder {
    opts: Options,
    lines: Vec<String>,
}

impl Encoder {
    fn ind(&self, depth: usize) -> String {
        " ".repeat(depth * self.opts.indent)
    }

    fn push(&mut self, depth: usize, s: String) {
        let line = format!("{}{s}", self.ind(depth));
        self.lines.push(line);
    }

    fn prim(&self, v: &Value) -> String {
        match v {
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => number(n),
            Value::String(s) => string(s, self.opts.delimiter),
            // Not a primitive: callers never pass one.
            other => string(&other.to_string(), self.opts.delimiter),
        }
    }

    /// `[N]`, with the delimiter's symbol when it isn't a comma.
    fn bracket(&self, n: usize, keyed: bool) -> String {
        let colon = if keyed { ":" } else { "" };
        match self.opts.delimiter {
            ',' => format!("[{n}{colon}]"),
            d => format!("[{n}{colon}{d}]"),
        }
    }

    fn field_list(&self, fields: &[Field]) -> String {
        let d = self.opts.delimiter.to_string();
        let parts: Vec<String> = fields
            .iter()
            .map(|f| match f {
                Field::Leaf(k) => key(k),
                Field::Group(k, sub) => format!("{}{}", key(k), self.field_list(sub)),
            })
            .collect();
        format!("{{{}}}", parts.join(&d))
    }

    /// One object's leaf values, in the header's order.
    fn cells(&self, o: &[(String, Node)], fields: &[Field], out: &mut Vec<String>) {
        for f in fields {
            let (name, sub) = match f {
                Field::Leaf(k) => (k, None),
                Field::Group(k, sub) => (k, Some(sub)),
            };
            match (lookup(o, name), sub) {
                (Some(Node::Prim(p)), None) => out.push(self.prim(p)),
                (Some(Node::Obj(inner)), Some(sub)) => self.cells(inner, sub, out),
                // Detection guarantees the shape.
                _ => out.push("null".into()),
            }
        }
    }

    fn row(&self, o: &[(String, Node)], fields: &[Field]) -> String {
        let mut cells = Vec::new();
        self.cells(o, fields, &mut cells);
        cells.join(&self.opts.delimiter.to_string())
    }

    /// An object's fields at `depth`.
    fn fields(&mut self, o: &[(String, Node)], depth: usize) {
        for (k, v) in o {
            self.field(k, v, depth);
        }
    }

    fn field(&mut self, k: &str, v: &Node, depth: usize) {
        match v {
            Node::Prim(p) => {
                let s = format!("{}: {}", key(k), self.prim(p));
                self.push(depth, s);
            }
            Node::Arr(a) => self.array(Some(k), a, depth),
            Node::Obj(o) if o.is_empty() => self.push(depth, format!("{}:", key(k))),
            Node::Obj(o) => match keyed_fields(o) {
                Some(fields) => self.keyed(Some(k), o, &fields, depth),
                None => {
                    self.push(depth, format!("{}:", key(k)));
                    self.fields(o, depth + 1);
                }
            },
        }
    }

    /// An object of uniform objects: `key[N:]{a,b}:` and `entry: a,b` rows.
    fn keyed(&mut self, k: Option<&str>, o: &[(String, Node)], fields: &[Field], depth: usize) {
        let head = format!(
            "{}{}{}:",
            k.map(key).unwrap_or_default(),
            self.bracket(o.len(), true),
            self.field_list(fields)
        );
        self.push(depth, head);
        for (entry, v) in o {
            if let Node::Obj(inner) = v {
                let s = format!("{}: {}", key(entry), self.row(inner, fields));
                self.push(depth + 1, s);
            }
        }
    }

    /// An array in an object field (`k`) or at the root (`None`).
    fn array(&mut self, k: Option<&str>, a: &[Node], depth: usize) {
        let prefix = k.map(key).unwrap_or_default();
        if a.is_empty() {
            let s = match k {
                Some(_) => format!("{prefix}: []"),
                None => "[]".into(),
            };
            self.push(depth, s);
            return;
        }
        if a.iter().all(Node::is_prim) {
            let s = format!(
                "{prefix}{}: {}",
                self.bracket(a.len(), false),
                self.inline(a)
            );
            self.push(depth, s);
            return;
        }
        if let Some(fields) = tabular_fields(a) {
            let head = format!(
                "{prefix}{}{}:",
                self.bracket(a.len(), false),
                self.field_list(&fields)
            );
            self.push(depth, head);
            for item in a {
                if let Node::Obj(o) = item {
                    let s = self.row(o, &fields);
                    self.push(depth + 1, s);
                }
            }
            return;
        }
        let head = format!("{prefix}{}:", self.bracket(a.len(), false));
        self.push(depth, head);
        self.items(a, depth + 1);
    }

    fn inline(&self, a: &[Node]) -> String {
        a.iter()
            .map(|n| match n {
                Node::Prim(p) => self.prim(p),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join(&self.opts.delimiter.to_string())
    }

    /// List items (`- …`) at `depth`.
    fn items(&mut self, a: &[Node], depth: usize) {
        for item in a {
            match item {
                Node::Prim(p) => {
                    let s = format!("- {}", self.prim(p));
                    self.push(depth, s);
                }
                Node::Arr(inner) if inner.iter().all(Node::is_prim) => {
                    let s = format!("- {}:", self.bracket(inner.len(), false));
                    let s = if inner.is_empty() {
                        s
                    } else {
                        format!("{s} {}", self.inline(inner))
                    };
                    self.push(depth, s);
                }
                Node::Arr(inner) => {
                    let s = format!("- {}:", self.bracket(inner.len(), false));
                    self.push(depth, s);
                    self.items(inner, depth + 1);
                }
                Node::Obj(o) if o.is_empty() => self.push(depth, "-".into()),
                Node::Obj(o) => {
                    // The first field stands on the hyphen line, as if one
                    // level deeper; the rest follow at that level.
                    let at = self.lines.len();
                    let (k, v) = &o[0];
                    self.field(k, v, depth + 1);
                    let deeper = self.ind(depth + 1);
                    let first = &self.lines[at];
                    let rest = first.strip_prefix(&deeper).unwrap_or(first).to_string();
                    self.lines[at] = format!("{}- {rest}", self.ind(depth));
                    self.fields(&o[1..], depth + 1);
                }
            }
        }
    }
}

fn lookup<'a>(o: &'a [(String, Node)], k: &str) -> Option<&'a Node> {
    o.iter().find(|(name, _)| name == k).map(|(_, v)| v)
}

/// The header fields when every object has the same keys and every column
/// is all primitives, or all objects that are themselves uniform (§9.3).
fn uniform_fields(objs: &[&[(String, Node)]]) -> Option<Vec<Field>> {
    let first = objs.first()?;
    if first.is_empty() {
        return None;
    }
    for o in objs {
        if o.len() != first.len() || !first.iter().all(|(k, _)| lookup(o, k).is_some()) {
            return None;
        }
    }
    let mut fields = Vec::with_capacity(first.len());
    for (k, _) in first.iter() {
        let column: Vec<&Node> = objs.iter().filter_map(|o| lookup(o, k)).collect();
        if column.iter().all(|n| n.is_prim()) {
            fields.push(Field::Leaf(k.clone()));
            continue;
        }
        let inner: Option<Vec<&[(String, Node)]>> = column
            .iter()
            .map(|n| match n {
                Node::Obj(o) if !o.is_empty() => Some(o.as_slice()),
                _ => None,
            })
            .collect();
        fields.push(Field::Group(k.clone(), uniform_fields(&inner?)?));
    }
    Some(fields)
}

fn tabular_fields(a: &[Node]) -> Option<Vec<Field>> {
    let objs: Option<Vec<&[(String, Node)]>> = a
        .iter()
        .map(|n| match n {
            Node::Obj(o) => Some(o.as_slice()),
            _ => None,
        })
        .collect();
    uniform_fields(&objs?)
}

/// An object takes the keyed tabular form with two entries or more, all
/// uniform objects (§9.5).
fn keyed_fields(o: &[(String, Node)]) -> Option<Vec<Field>> {
    if o.len() < 2 {
        return None;
    }
    let objs: Option<Vec<&[(String, Node)]>> = o
        .iter()
        .map(|(_, n)| match n {
            Node::Obj(inner) if !inner.is_empty() => Some(inner.as_slice()),
            _ => None,
        })
        .collect();
    uniform_fields(&objs?)
}

/// A number in canonical decimal: no exponent, no trailing zeros, `-0` as `0`.
fn number(n: &Number) -> String {
    if n.is_i64() || n.is_u64() {
        return n.to_string();
    }
    match n.as_f64() {
        Some(f) if !f.is_finite() => "null".into(),
        // -0 too.
        Some(0.0) => "0".into(),
        // Rust prints the shortest digits that read back the same, never
        // with an exponent.
        Some(f) => format!("{f}"),
        None => n.to_string(),
    }
}

/// A key or field name: bare when it is an identifier, else quoted.
fn key(k: &str) -> String {
    let mut chars = k.chars();
    let bare = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if bare {
        k.to_string()
    } else {
        quote(k)
    }
}

/// A string value: bare unless it could read as something else (§7.2).
fn string(s: &str, delimiter: char) -> String {
    if needs_quotes(s, delimiter) {
        quote(s)
    } else {
        s.to_string()
    }
}

fn needs_quotes(s: &str, delimiter: char) -> bool {
    s.is_empty()
        || s.starts_with([' ', '\t'])
        || s.ends_with([' ', '\t'])
        || matches!(s, "true" | "false" | "null")
        || numeric_like(s)
        || s.starts_with(['-', '#'])
        || s.chars().any(|c| {
            matches!(c, ':' | '"' | '\\' | '[' | ']' | '{' | '}')
                || (c as u32) < 0x20
                || c == delimiter
        })
}

/// `^[+-]?[0-9]+(\.[0-9]+)?(e[+-]?[0-9]+)?$`, case-insensitive.
fn numeric_like(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > start
    };
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    if !digits(&mut i) {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        if !digits(&mut i) {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        if !digits(&mut i) {
            return false;
        }
    }
    i == b.len()
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
#[path = "toon_tests.rs"]
mod tests;
