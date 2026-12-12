//! Cypher text helpers: splitting a script into statements, spotting
//! writes (read-only connections), quoting identifiers and writing literals.

use serde_json::Value;

/// A character that ends a `//` comment, exactly as Neo4j's grammar has it
/// (`'//' ~[\r\n]*`): LF or CR. Reading a comment as longer or shorter than
/// the server does could hide a write from `write_reason`.
fn line_break(c: char) -> bool {
    matches!(c, '\n' | '\r')
}

/// Walks the tokens of a statement, skipping comments and whitespace:
/// `on(start, end, kind)` in char offsets, kind `w` (word), `s` (string),
/// `q` (quoted name) or `p` (punctuation). Returning `false` stops.
fn scan(text: &str, mut on: impl FnMut(usize, usize, char) -> bool) {
    let b: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && !line_break(b[i]) {
                i += 1;
            }
            continue;
        }
        if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i < b.len() && !(b[i] == '*' && b.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        let kind = if c == '\'' || c == '"' {
            i += 1;
            while i < b.len() && b[i] != c {
                if b[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
            's'
        } else if c == '`' {
            i += 1;
            while i < b.len() {
                if b[i] == '`' {
                    if b.get(i + 1) == Some(&'`') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
            'q'
        } else if c.is_alphanumeric() || c == '_' || c == '$' {
            while i < b.len()
                && (b[i].is_alphanumeric() || b[i] == '_' || b[i] == '$' || b[i] == '.')
            {
                i += 1;
            }
            'w'
        } else {
            i += 1;
            if c.is_whitespace() {
                continue;
            }
            'p'
        };
        if !on(start, i, kind) {
            return;
        }
    }
}

/// Statements of a script, split on `;` outside strings and comments.
/// Blank statements (only comments) are dropped.
pub fn split(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut from = 0;
    let mut has_code = false;
    scan(text, |s, e, kind| {
        if kind == 'p' && chars[s] == ';' {
            if has_code {
                out.push(chars[from..s].iter().collect::<String>().trim().to_string());
            }
            from = e;
            has_code = false;
        } else {
            has_code = true;
        }
        true
    });
    if has_code {
        out.push(chars[from..].iter().collect::<String>().trim().to_string());
    }
    out
}

/// A unit of an editor script, as cypher-shell reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The statement (without its `;`), or the whole command line:
    /// `script[start..end]`.
    pub text: String,
    /// Byte offsets and 1-based line of `start` in the script.
    pub start: usize,
    pub end: usize,
    pub line: u32,
    /// A client command (`:use`, `:begin`, `:param`…): a line starting
    /// with `:` where a statement would start. It takes its line and needs
    /// no `;`.
    pub command: bool,
}

/// Bytes of whitespace and comments at the start of `s`.
fn trivia(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = 0;
    loop {
        if i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        } else if b[i..].starts_with(b"//") {
            i = s[i..].find(line_break).map_or(b.len(), |n| {
                i + n + s[i + n..].chars().next().map_or(0, char::len_utf8)
            });
        } else if b[i..].starts_with(b"/*") {
            i = s[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
        } else {
            return i;
        }
    }
}

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each statement read-only mode refuses
/// ([`write_reason`]). Client commands (`:use`, `:begin`…) never change
/// anything. The splitter never fails, so it always answers.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    Some(
        script(text)
            .into_iter()
            .filter(|u| !u.command)
            .filter_map(|u| {
                write_reason(&u.text).map(|w| dbine_driver::Change {
                    keyword: w,
                    start: u.start,
                    end: u.end,
                    line: u.line,
                })
            })
            .collect(),
    )
}

/// The script's statements and client commands, in order.
pub fn script(text: &str) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        at += trivia(&text[at..]);
        if at >= text.len() {
            return out;
        }
        let line = text.as_bytes()[..at]
            .iter()
            .filter(|&&c| c == b'\n')
            .count() as u32
            + 1;
        let rest = &text[at..];
        if rest.starts_with(':') {
            let end = rest.find('\n').unwrap_or(rest.len());
            let cmd = rest[..end].trim_end().trim_end_matches(';').trim_end();
            out.push(Unit {
                text: cmd.to_string(),
                start: at,
                end: at + cmd.len(),
                line,
                command: true,
            });
            at += end;
            continue;
        }
        let bytes: Vec<usize> = rest.char_indices().map(|(i, _)| i).collect();
        let mut semi = None;
        scan(rest, |s, _, kind| {
            if kind == 'p' && rest[bytes[s]..].starts_with(';') {
                semi = Some(bytes[s]);
                return false;
            }
            true
        });
        let end = semi.unwrap_or(rest.len());
        let stmt = rest[..end].trim_end();
        if !stmt.is_empty() {
            out.push(Unit {
                text: stmt.to_string(),
                start: at,
                end: at + stmt.len(),
                line,
                command: false,
            });
        }
        at += semi.map_or(rest.len(), |s| s + 1);
    }
}

/// [`script`] as the app's units: what `execute` numbers, at the same
/// places, so "run the statement at the cursor", the run lens and named
/// results see the statements cypher-shell runs. A `:command` is a unit the
/// driver runs (not a client command the app would skip).
pub fn statements(text: &str) -> Vec<dbine_driver::ScriptStatement> {
    script(text)
        .into_iter()
        .map(|u| dbine_driver::ScriptStatement {
            text: u.text,
            start: u.start,
            end: u.end,
            line: u.line,
            kind: dbine_driver::StatementKind::Sql,
            repeat: 1,
            error: None,
        })
        .collect()
}

/// A statement Neo4j only runs in an implicit (auto-commit) transaction:
/// `CALL { … } IN TRANSACTIONS`, `LOAD CSV … PERIODIC COMMIT`, and the
/// administration commands (databases, users, roles, privileges, `SHOW`).
pub fn implicit_only(stmt: &str) -> bool {
    let w = words(stmt);
    let has = |a: &str, b: &str| w.windows(2).any(|p| p[0] == a && p[1] == b);
    if has("IN", "TRANSACTIONS") || has("PERIODIC", "COMMIT") {
        return true;
    }
    let at = |i: usize| w.get(i).map(String::as_str).unwrap_or("");
    // `CREATE OR REPLACE DATABASE x`: the object is the fourth word.
    let object = if at(1) == "OR" { at(3) } else { at(1) };
    matches!(
        at(0),
        "SHOW"
            | "GRANT"
            | "DENY"
            | "REVOKE"
            | "TERMINATE"
            | "ENABLE"
            | "DEALLOCATE"
            | "REALLOCATE"
            | "DRYRUN"
    ) || (matches!(
        at(0),
        "CREATE" | "DROP" | "ALTER" | "START" | "STOP" | "RENAME"
    ) && matches!(
        object,
        "DATABASE" | "COMPOSITE" | "ALIAS" | "USER" | "ROLE" | "SERVER"
    ))
}

/// Upper-cased words of a statement (outside strings/comments/quoted names).
pub fn words(stmt: &str) -> Vec<String> {
    let chars: Vec<char> = stmt.chars().collect();
    let mut w = Vec::new();
    scan(stmt, |s, e, kind| {
        if kind == 'w' {
            w.push(chars[s..e].iter().collect::<String>().to_ascii_uppercase());
        }
        true
    });
    w
}

/// Clauses and commands that change data, schema or the server.
const WRITE_WORDS: &[&str] = &[
    "CREATE",
    "MERGE",
    "DELETE",
    "DETACH",
    "SET",
    "REMOVE",
    "DROP",
    "FOREACH",
    "LOAD",
    "GRANT",
    "REVOKE",
    "DENY",
    "ALTER",
    "RENAME",
    "START",
    "STOP",
    "TERMINATE",
    "ENABLE",
    "DEALLOCATE",
    "REALLOCATE",
    "IMPORT",
    "INSERT",
    "FREE",
    "ANALYZE",
    "CLEAR",
    "RECOVER",
    "REGISTER",
    "UNREGISTER",
    "DEMOTE",
    "PROMOTE",
];

/// Procedures a read-only connection may call (prefixes).
const READ_PROCEDURES: &[&str] = &[
    "DB.LABELS",
    "DB.RELATIONSHIPTYPES",
    "DB.PROPERTYKEYS",
    "DB.SCHEMA.",
    "DB.INDEXES",
    "DB.CONSTRAINTS",
    "DB.INFO",
    "DB.PING",
    "DB.STATS.RETRIEVE",
    "DB.STATS.STATUS",
    "DBMS.COMPONENTS",
    "DBMS.INFO",
    "DBMS.LISTCONFIG",
    "DBMS.LISTCONNECTIONS",
    "DBMS.QUERYJMX",
    "DBMS.SHOWCURRENTUSER",
    "DBMS.LISTCAPABILITIES",
    "DBMS.PROCEDURES",
    "DBMS.FUNCTIONS",
    "DBMS.ROUTING.GETROUTINGTABLE",
    "DBMS.CLUSTER.ROUTING.GETROUTINGTABLE",
    "MG.PROCEDURES",
    "MG.FUNCTIONS",
    "MG.TRANSFORMATIONS",
    "SCHEMA.NODE_TYPE_PROPERTIES",
    "SCHEMA.REL_TYPE_PROPERTIES",
    "APOC.META.",
    "GDS.LIST",
    "GDS.VERSION",
    "NEPTUNE.READ",
    // Vector and full-text searches (Neo4j's; Memgraph's `vector_search`).
    "DB.INDEX.VECTOR.QUERYNODES",
    "DB.INDEX.VECTOR.QUERYRELATIONSHIPS",
    "DB.INDEX.FULLTEXT.QUERYNODES",
    "DB.INDEX.FULLTEXT.QUERYRELATIONSHIPS",
    "VECTOR_SEARCH.SEARCH",
    "VECTOR_SEARCH.SHOW_INDEX_INFO",
];

/// Why a statement isn't a read, or `None` when it only reads. It is
/// checked as written (Memgraph, Neptune) and as Neo4j parses it, with the
/// unicode escapes decoded: a clause written with them is still that clause.
pub fn write_reason(stmt: &str) -> Option<String> {
    words_write_reason(words(stmt), stmt).or_else(|| {
        let decoded = decode_escapes(stmt);
        words_write_reason(words(&decoded), &decoded)
    })
}

/// `stmt` after Neo4j's pre-parse pass: `\uXXXX` becomes its character
/// anywhere in the text, unless its backslash is itself escaped (an even
/// run of backslashes). One pass: what it produces isn't read again.
/// Several `u`s are read too (Java's rule), which can only refuse more.
fn decode_escapes(stmt: &str) -> String {
    let b: Vec<char> = stmt.chars().collect();
    let mut o = String::with_capacity(stmt.len());
    let (mut i, mut run) = (0, 0usize);
    while i < b.len() {
        if b[i] == '\\' {
            if run % 2 == 0 && b.get(i + 1) == Some(&'u') {
                let mut at = i + 1;
                while b.get(at) == Some(&'u') {
                    at += 1;
                }
                let hex: String = b.iter().skip(at).take(4).collect();
                let c = (hex.len() == 4 && hex.chars().all(|c| c.is_ascii_hexdigit()))
                    .then(|| u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32))
                    .flatten();
                if let Some(c) = c {
                    o.push(c);
                    i = at + 4;
                    run = 0;
                    continue;
                }
            }
            run += 1;
        } else {
            run = 0;
        }
        o.push(b[i]);
        i += 1;
    }
    o
}

/// Commands that only a few engines have (Memgraph's `STORAGE MODE`,
/// `LOCK DATA DIRECTORY`, coordinator commands): a statement that starts
/// with one is not a read. Only at the start, so a variable of that name
/// elsewhere doesn't count.
const WRITE_FIRST_WORDS: &[&str] = &["STORAGE", "LOCK", "UNLOCK", "FORCE", "ADD"];

/// The names of the procedures a statement calls (upper-cased, `None` for a
/// subquery `CALL {` / `CALL (x) {`). A name is read from every token, so a
/// backticked part, spaces or comments around a dot don't hide it.
fn called_procedures(stmt: &str) -> Vec<Option<String>> {
    let chars: Vec<char> = stmt.chars().collect();
    let mut toks: Vec<(char, String)> = Vec::new();
    scan(stmt, |s, e, kind| {
        toks.push((kind, chars[s..e].iter().collect()));
        true
    });
    let mut out = Vec::new();
    for (i, (kind, text)) in toks.iter().enumerate() {
        if *kind != 'w' || !text.eq_ignore_ascii_case("CALL") {
            continue;
        }
        let next = toks.get(i + 1);
        if next.is_some_and(|t| t.0 == 'p' && (t.1 == "{" || t.1 == "(")) {
            out.push(None);
            continue;
        }
        let mut name = String::new();
        let mut j = i + 1;
        // Alternate name part, `.`; a word part may carry dots itself.
        let mut want_part = true;
        while let Some((k, t)) = toks.get(j) {
            if want_part {
                match k {
                    'w' => {
                        name.push_str(&t.to_ascii_uppercase());
                        want_part = t.ends_with('.');
                    }
                    'q' => {
                        let inner = t.trim_start_matches('`').trim_end_matches('`');
                        name.push_str(&inner.replace("``", "`").to_uppercase());
                        want_part = false;
                    }
                    'p' if t == "." => name.push('.'),
                    _ => break,
                }
            } else if *k == 'p' && t == "." {
                name.push('.');
                want_part = true;
            } else {
                break;
            }
            j += 1;
        }
        out.push(Some(name));
    }
    out
}

fn words_write_reason(w: Vec<String>, stmt: &str) -> Option<String> {
    if let Some(first) = w
        .first()
        .filter(|f| WRITE_FIRST_WORDS.contains(&f.as_str()))
    {
        return Some(first.clone());
    }
    // `SHOW …` and `EXPLAIN` are reads; `CALL {…} IN TRANSACTIONS` only
    // matters when its body writes (caught by the words inside).
    if let Some(word) = w.iter().find(|word| WRITE_WORDS.contains(&word.as_str())) {
        // `ON CREATE SET` is still a MERGE; any match is a write anyway.
        return Some(word.clone());
    }
    // Any procedure not on the read list is a change, whatever way its
    // name is written; so is a `CALL` whose name can't be read.
    for name in called_procedures(stmt).into_iter().flatten() {
        if !name.contains('.') || !READ_PROCEDURES.iter().any(|r| name.starts_with(r)) {
            return Some(format!("CALL {}", name.to_ascii_lowercase()));
        }
    }
    None
}

/// Text for a `//` comment line: a server-controlled name can't end the
/// comment and turn the rest of the line into a statement. Line breaks
/// (CR, LF, NEL, U+2028/U+2029), other control characters and the
/// backslash of a `\u` (Neo4j decodes unicode escapes in comments too, a
/// line break among them) become `?`.
pub fn comment_text(s: &str) -> String {
    let mut chars = s.chars().peekable();
    std::iter::from_fn(|| {
        chars.next().map(|c| {
            let escape = c == '\\' && chars.peek() == Some(&'u');
            if escape || c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                '?'
            } else {
                c
            }
        })
    })
    .collect()
}

/// Text that Neo4j parses exactly as written. Before parsing, it decodes
/// `\uXXXX` over the whole statement (backticked names included), so a name
/// holding those characters would stand for other ones, a closing backtick
/// among them. When there is a `\u`, every backslash goes as `\u005C`: that
/// pass turns each back into one backslash and doesn't read it again.
fn verbatim_escapes(s: String) -> String {
    if s.contains("\\u") {
        s.replace('\\', "\\u005C")
    } else {
        s
    }
}

/// A statement the server generated from catalog names (`createStatement`
/// doubles their backticks), to be parsed as written. Older servers leave
/// the names' backslashes as they are; newer ones (5.26.35 does) write each
/// as `\u005c`, which already parses as written and must not be escaped
/// again. Either way no escape but those `\u005c` stays live.
pub fn server_statement(s: String) -> String {
    let escaped = s.split('\\').skip(1).all(|rest| {
        rest.strip_prefix('u')
            .and_then(|hex| hex.get(..4))
            .is_some_and(|hex| hex.eq_ignore_ascii_case("005c"))
    });
    if escaped {
        s
    } else {
        verbatim_escapes(s)
    }
}

/// A name between backticks, whatever it holds.
pub fn quoted(name: &str) -> String {
    verbatim_escapes(format!("`{}`", name.replace('`', "``")))
}

/// A name between backticks when it isn't a plain identifier.
pub fn ident(name: &str) -> String {
    let plain = !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        name.to_string()
    } else {
        quoted(name)
    }
}

/// A string literal.
pub fn string(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('\'');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\'' => o.push_str("\\'"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o.push('\'');
    o
}

/// A JSON value as a Cypher literal. Maps become map literals (valid as
/// parameters of CREATE only when nested in lists they're not: properties
/// can't hold maps, so [`property`] writes those as JSON text).
pub fn literal(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => string(s),
        Value::Array(a) => format!("[{}]", a.iter().map(literal).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => {
            format!(
                "{{{}}}",
                o.iter()
                    .map(|(k, v)| format!("{}: {}", ident(k), literal(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}

/// A property value: maps (and lists holding maps) aren't valid property
/// values, so they go as JSON text. A Neo4j 2025 VECTOR as read
/// (`{"~vector": […], "~coordinateType"}`) is written back as one
/// ([`vector_literal`]), not as a list or text.
pub fn property(v: &Value) -> String {
    native_literal(v).unwrap_or_else(|| plain(v))
}

fn plain(v: &Value) -> String {
    match v {
        Value::Object(_) => string(&v.to_string()),
        Value::Array(a) if a.iter().any(|x| x.is_object() || x.is_array()) => {
            string(&v.to_string())
        }
        other => literal(other),
    }
}

/// `vector([…], n, FLOAT32)`, Neo4j 2025's VECTOR constructor. Only
/// Cypher 25 has it (a database's default language is Cypher 5): a
/// statement that writes one starts with [`CYPHER_25`].
fn vector_literal(numbers: &[Value], coordinate: &str) -> String {
    let items: Vec<String> = numbers.iter().map(literal).collect();
    format!(
        "vector([{}], {}, {coordinate})",
        items.join(", "),
        numbers.len()
    )
}

/// The prefix of a statement that writes a VECTOR value.
pub const CYPHER_25: &str = "CYPHER 25 ";

/// A VECTOR's JSON form as its `vector(…)`.
fn native_literal(v: &Value) -> Option<String> {
    let (coordinate, numbers) = crate::value::native_vector_json(v)?;
    let coordinate = vector_coordinate(&format!("VECTOR<{coordinate}>"))?;
    (!numbers.is_empty() && numbers.iter().all(Value::is_number))
        .then(|| vector_literal(numbers, coordinate))
}

/// A JSON array of numbers into a `VECTOR<…>` column as its `vector(…)`.
fn typed_literal(v: &Value, column: Option<&dbine_driver::ResultColumn>) -> Option<String> {
    let coordinate = vector_coordinate(&column?.type_name)?;
    match v {
        Value::Array(a) if !a.is_empty() && a.iter().all(Value::is_number) => {
            Some(vector_literal(a, coordinate))
        }
        _ => None,
    }
}

/// A property value for a column whose type is known: a JSON array of
/// numbers into a Neo4j 2025 `VECTOR<FLOAT32>(n)` column is written as a
/// `vector(…)` (a list would turn the property into a LIST<FLOAT>);
/// anything else as [`property`] writes it.
pub fn property_typed(v: &Value, column: Option<&dbine_driver::ResultColumn>) -> String {
    typed_literal(v, column).unwrap_or_else(|| property(v))
}

/// Whether [`property_typed`] writes `v` as a `vector(…)`, so its
/// statement needs [`CYPHER_25`].
pub fn writes_vector(v: &Value, column: Option<&dbine_driver::ResultColumn>) -> bool {
    typed_literal(v, column).is_some() || native_literal(v).is_some()
}

/// `stmt` in Cypher 25 when it writes a VECTOR value.
pub fn versioned(stmt: String, vectors: bool) -> String {
    if vectors {
        format!("{CYPHER_25}{stmt}")
    } else {
        stmt
    }
}

/// The coordinate type of a `VECTOR<FLOAT32>(3)` column (a result's type,
/// or a describe's in any case, Cypher's aliases too, with or without
/// `NOT NULL`: `VECTOR<FLOAT32 NOT NULL>(3)`) as `vector()` takes it;
/// `None` for any other type.
pub fn vector_coordinate(type_name: &str) -> Option<&'static str> {
    let t = type_name.trim().to_ascii_uppercase();
    let inner = t.strip_prefix("VECTOR")?.trim_start().strip_prefix('<')?;
    let (c, _) = inner.split_once('>')?;
    let c = c.split_whitespace().collect::<Vec<_>>().join(" ");
    let c = c.strip_suffix(" NOT NULL").unwrap_or(&c);
    Some(match c {
        "FLOAT32" => "FLOAT32",
        "FLOAT64" | "FLOAT" => "FLOAT64",
        "INTEGER8" | "INT8" => "INTEGER8",
        "INTEGER16" | "INT16" => "INTEGER16",
        "INTEGER32" | "INT32" => "INTEGER32",
        "INTEGER64" | "INT64" | "INTEGER" | "INT" | "SIGNED INTEGER" => "INTEGER64",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        // The writes tests' statements, one per line.
        let s = "MATCH (n) RETURN n.set, 'CREATE';\nSHOW INDEXES;\nCALL db.labels() YIELD label RETURN label;\nmatch (n) detach delete n;\nMERGE (a:A);\nCALL apoc.create.node(['A'], {})";
        assert_eq!(change_lines(changes(s)), [4, 5, 6]);
        assert_eq!(changes(s).unwrap()[0].keyword, "DETACH");
        assert_eq!(
            change_lines(changes(":use neo4j\nMATCH (n) RETURN n;\nCREATE (n:X)")),
            [3]
        );
        assert_eq!(
            change_lines(changes(":begin\nMATCH (n) RETURN n;\n:commit")),
            Vec::<u32>::new()
        );
    }

    /// What Neo4j reads between a quoted name's backticks: the unicode
    /// escapes decoded first, then the name up to a backtick that isn't
    /// doubled. `None` when the name ends before the text does.
    fn neo4j_reads(quoted: &str) -> Option<String> {
        let text = decode_escapes(quoted);
        let inner = text.strip_prefix('`')?.strip_suffix('`')?;
        let parts: Vec<&str> = inner.split("``").collect();
        parts
            .iter()
            .all(|p| !p.contains('`'))
            .then(|| parts.join("`"))
    }

    #[test]
    fn a_name_never_decodes_into_a_backtick() {
        for name in [
            r"a\u0060) RETURN 1 //",
            r"a\uuuu0060) RETURN 1 //",
            r"a\\u0060",
            r"a\\\u0060",
            r"a\u005C\u0060",
            r"a\u005Cu0060",
            r"\u0060\u0060",
            r"a\`u0060",
            r"a`\u0060`b",
            r"a\u",
            r"a\u00",
            r"trailing\",
        ] {
            let q = ident(name);
            assert_eq!(neo4j_reads(&q).as_deref(), Some(name), "{name} -> {q}");
            assert_eq!(quoted(name), q);
            // With a `\u`, no backslash starts anything but our own escape.
            if name.contains(r"\u") {
                assert_eq!(q.matches('\\').count(), q.matches(r"\u005C").count(), "{q}");
            }
        }
        // Names without a `\u` are written as before (Memgraph reads no escapes).
        assert_eq!(ident("a b"), "`a b`");
        assert_eq!(ident(r"a\n"), r"`a\n`");
        assert_eq!(ident(r"a\U0060"), r"`a\U0060`");
        assert_eq!(ident("a`b"), "`a``b`");
    }

    #[test]
    fn a_literal_never_decodes_into_a_quote() {
        for text in [
            r"a\u0027 + 1 //",
            r"a\uuuu0027",
            r"a\\u0027",
            r"a\u000A",
            r"a\'\u0027",
        ] {
            let q = string(text);
            // Every backslash of the value is doubled, so each `\u` keeps an
            // even run of backslashes before its `u`: no escape.
            assert_eq!(decode_escapes(&q), q, "{q}");
        }
    }

    #[test]
    fn comments_and_server_statements_hold_no_live_escape() {
        let c = comment_text(r"x\u000A MATCH (n) RETURN n \uuuu000d \n");
        assert!(!c.contains(r"\u"), "{c}");
        assert!(c.ends_with(r"\n"), "{c}");
        assert!(!decode_escapes(&c).contains('\n'));
        let server = r"CREATE INDEX `i` FOR (n:`a\u0060b`) ON (n.`a\u0060b`)";
        let safe = server_statement(server.into());
        assert_ne!(safe, server);
        assert_eq!(decode_escapes(&safe), server);
    }

    #[test]
    fn server_statements_escaped_by_the_server_stay_as_written() {
        // 5.26.35 writes every backslash of a name as `\u005c` itself.
        let server =
            r"CREATE RANGE INDEX `i` FOR (n:`a\u005cu0060b`) ON (n.`p\u005cq\u005C\u005cr`)";
        assert_eq!(server_statement(server.into()), server);
        assert_eq!(
            decode_escapes(server),
            r"CREATE RANGE INDEX `i` FOR (n:`a\u0060b`) ON (n.`p\q\\r`)"
        );
        // What it escapes once, a second pass keeps.
        let once = server_statement(r"CREATE INDEX `i` FOR (n:`a\u0060b`) ON (n.`c`)".into());
        assert_eq!(server_statement(once.clone()), once);
        // One raw backslash is an older server's: every backslash goes escaped.
        for old in [
            r"CREATE INDEX `i` FOR (n:`a\u005cb\u0060`) ON (n.`x`)",
            r"CREATE INDEX `i` FOR (n:`a\u005c`) ON (n.`\uu0060`)",
            r"CREATE INDEX `i` FOR (n:`a\U005c\u0060`) ON (n.`x`)",
        ] {
            assert_eq!(decode_escapes(&server_statement(old.into())), old);
        }
    }

    #[test]
    fn the_read_only_check_sees_clauses_written_as_escapes() {
        assert!(write_reason(r"MATCH (n) \u0044ELETE n").is_some());
        assert!(write_reason(r"\u004COAD CSV FROM 'x' AS l RETURN l").is_some());
        assert!(write_reason(r"RETURN 1 // x\u000A CREATE (:A)").is_some());
        assert!(write_reason(r"RETURN '\\u0044ELETE'").is_none());
        assert!(write_reason("MATCH (n) RETURN n").is_none());
    }

    #[test]
    fn typed_vector_columns_take_vectors() {
        use dbine_driver::ResultColumn;
        let v = serde_json::json!([0.5, -2, 3]);
        let col = |t: &str| ResultColumn::new("e", t);
        assert_eq!(
            property_typed(&v, Some(&col("VECTOR<FLOAT32>(3)"))),
            "vector([0.5, -2, 3], 3, FLOAT32)"
        );
        assert_eq!(
            property_typed(&v, Some(&col("vector<float>(3)"))),
            "vector([0.5, -2, 3], 3, FLOAT64)"
        );
        assert_eq!(
            property_typed(&serde_json::json!([1, 2]), Some(&col("VECTOR<INT8>(2)"))),
            "vector([1, 2], 2, INTEGER8)"
        );
        // A float list column, an untyped one, a type that isn't one and a
        // value that isn't numbers stay as before.
        assert_eq!(
            property_typed(&v, Some(&col("LIST<FLOAT>"))),
            "[0.5, -2, 3]"
        );
        assert_eq!(property_typed(&v, None), "[0.5, -2, 3]");
        assert_eq!(
            property_typed(&v, Some(&col("VECTOR<STRING>(3)"))),
            "[0.5, -2, 3]"
        );
        assert_eq!(
            property_typed(&serde_json::json!(["a"]), Some(&col("VECTOR<FLOAT32>(1)"))),
            "['a']"
        );
        assert_eq!(
            property_typed(&serde_json::Value::Null, Some(&col("VECTOR<FLOAT32>(1)"))),
            "null"
        );
        // valueType()'s spelling.
        assert_eq!(
            vector_coordinate("VECTOR<FLOAT32 NOT NULL>(3) NOT NULL"),
            Some("FLOAT32")
        );
        // Only Cypher 25 has vector(): such statements say so.
        assert!(writes_vector(&v, Some(&col("VECTOR<FLOAT32>(3)"))));
        assert!(!writes_vector(&v, Some(&col("LIST<FLOAT>"))));
        assert!(writes_vector(
            &serde_json::json!({"~vector": [1], "~coordinateType": "FLOAT32"}),
            None
        ));
        assert_eq!(versioned("RETURN 1".into(), true), "CYPHER 25 RETURN 1");
        assert_eq!(versioned("RETURN 1".into(), false), "RETURN 1");
    }

    #[test]
    fn a_name_cannot_end_a_line_comment() {
        let c = format!(
            "// {}",
            comment_text("a\nMATCH (n) DETACH DELETE n\r\u{85}\u{2028}\u{2029}`x")
        );
        assert_eq!(c, "// a?MATCH (n) DETACH DELETE n????`x");
        assert_eq!(c.lines().count(), 1);
    }
    use serde_json::json;

    #[test]
    fn native_vectors_are_written_as_vectors() {
        assert_eq!(
            property(&json!({"~vector": [0.5, 2, -1.25], "~coordinateType": "FLOAT32"})),
            "vector([0.5, 2, -1.25], 3, FLOAT32)"
        );
        assert_eq!(
            property(&json!({"~vector": [1, -2], "~coordinateType": "INTEGER8"})),
            "vector([1, -2], 2, INTEGER8)"
        );
        // Anything else that looks like it stays JSON text.
        assert!(
            property(&json!({"~vector": ["x"], "~coordinateType": "FLOAT32"})).starts_with('\'')
        );
        assert!(
            property(&json!({"~vector": [1], "~coordinateType": "FLOAT32) RETURN 1 //"}))
                .starts_with('\'')
        );
    }

    #[test]
    fn splits_outside_strings_and_comments() {
        let s = split("MATCH (n) RETURN n; // a; comment\nRETURN 'a;b', \"c\\\";\" /* ; */ ;\n;  \n// only a comment\nRETURN `x;y`");
        assert_eq!(
            s,
            [
                "MATCH (n) RETURN n",
                "// a; comment\nRETURN 'a;b', \"c\\\";\" /* ; */",
                "// only a comment\nRETURN `x;y`"
            ]
        );
        assert!(split("  ; // nothing\n").is_empty());
    }

    #[test]
    fn script_units_and_commands() {
        let s = ":use movies\nMATCH (n)\nRETURN n;\n  :begin\nCREATE (:A {t: 'x;y'}); // c; d\n:param n => 1 + 2;\n:commit\nRETURN 'é' AS a; RETURN 2";
        let u = script(s);
        let t: Vec<(&str, u32, bool)> = u
            .iter()
            .map(|u| (u.text.as_str(), u.line, u.command))
            .collect();
        assert_eq!(
            t,
            [
                (":use movies", 1, true),
                ("MATCH (n)\nRETURN n", 2, false),
                (":begin", 4, true),
                ("CREATE (:A {t: 'x;y'})", 5, false),
                (":param n => 1 + 2", 6, true),
                (":commit", 7, true),
                ("RETURN 'é' AS a", 8, false),
                ("RETURN 2", 8, false),
            ]
        );
        for x in &u {
            assert_eq!(s[x.start..x.end], x.text, "{x:?}");
        }
        // A colon inside a statement is Cypher.
        assert_eq!(script("MATCH (n\n:Person) RETURN n").len(), 1);
        assert!(script("  // only\n/* comments */ ;").is_empty());
        assert!(script("// x\n").is_empty());
    }

    /// (text, start, end, line) of each unit the app gets.
    fn placed(s: &str) -> Vec<(String, usize, usize, u32)> {
        let units = statements(s);
        for u in &units {
            assert_eq!(s[u.start..u.end], u.text, "{u:?}");
            assert_eq!(u.kind, dbine_driver::StatementKind::Sql);
        }
        units
            .into_iter()
            .map(|u| (u.text, u.start, u.end, u.line))
            .collect()
    }

    #[test]
    fn app_units_match_what_execute_numbers() {
        // The audit's scripts.
        assert_eq!(placed("MATCH (n) RETURN n;\nMATCH (m) RETURN m;").len(), 2);
        assert_eq!(
            placed(":use neo4j\nMATCH (n) RETURN n;"),
            [
                (":use neo4j".into(), 0, 10, 1),
                ("MATCH (n) RETURN n".into(), 11, 29, 2)
            ]
        );
        assert_eq!(
            placed(":param x => 1\nMATCH (n) WHERE n.v = $x RETURN n;"),
            [
                (":param x => 1".into(), 0, 13, 1),
                ("MATCH (n) WHERE n.v = $x RETURN n".into(), 14, 47, 2)
            ]
        );
        // Three statements, a multi-line one, separators in strings and
        // quoted names, comments and blank lines before a statement (not
        // part of it).
        let s = "// head\n\nMATCH (n)\nWHERE n.t = 'a;b' AND n.u = \"c\\\";d\"\nRETURN n;\n\n/* x; */ MATCH (`we;ird`) RETURN 1;\n// y;\n  RETURN 3";
        let u = placed(s);
        assert_eq!(
            u.iter().map(|x| x.3).collect::<Vec<_>>(),
            [3, 7, 9],
            "{u:?}"
        );
        assert_eq!(
            u[0].0,
            "MATCH (n)\nWHERE n.t = 'a;b' AND n.u = \"c\\\";d\"\nRETURN n"
        );
        assert_eq!(u[1].0, "MATCH (`we;ird`) RETURN 1");
        assert_eq!(u[2].0, "RETURN 3");
        // CRLF: a command line ends before its `\r`.
        assert_eq!(
            placed(":begin\r\nCREATE (:A);\r\n:commit\r\n"),
            [
                (":begin".into(), 0, 6, 1),
                ("CREATE (:A)".into(), 8, 19, 2),
                (":commit".into(), 22, 29, 3)
            ]
        );
        // Without `;`, two statements are one, as in cypher-shell.
        assert_eq!(placed("RETURN 1\nRETURN 2").len(), 1);
    }

    #[test]
    fn implicit_only_statements() {
        assert!(implicit_only(
            "CALL { MATCH (n) DETACH DELETE n } IN TRANSACTIONS OF 100 ROWS"
        ));
        assert!(implicit_only("CREATE DATABASE x IF NOT EXISTS"));
        assert!(implicit_only("create or replace database x"));
        assert!(implicit_only("show databases"));
        assert!(implicit_only("GRANT ROLE r TO u"));
        assert!(!implicit_only("CREATE (n:User {name: 'x'})"));
        assert!(!implicit_only("MATCH (n) RETURN n"));
    }

    /// Comments end where Neo4j ends them (CR or LF): a write after `//…\r`
    /// is a write, and the statement after a CR-ended comment is found.
    /// After a Unicode line break the server is still in the comment.
    #[test]
    fn a_comment_ends_where_neo4j_ends_it() {
        assert!(write_reason("MATCH (n) //\rDELETE n").is_some());
        assert_eq!(write_reason("MATCH (n) //\u{2028}SET n.a = 1"), None);
        assert_eq!(write_reason("MATCH (n) // DELETE n\r\nRETURN n"), None);
        let units = script("// note\rCREATE (n)");
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].text, "CREATE (n)");
    }

    #[test]
    fn writes() {
        assert_eq!(write_reason("MATCH (n) RETURN n.set, 'CREATE'"), None);
        assert_eq!(
            write_reason("MATCH (n) WHERE n.name = 'DELETE' RETURN `CREATE`"),
            None
        );
        assert_eq!(write_reason("SHOW INDEXES"), None);
        // A procedure name written with quotes, spaces or comments around
        // the dots is still that procedure; unlisted commands are changes.
        for w in [
            "CALL `apoc`.`cypher`.`doIt`('MATCH (n) DETACH DELETE n', {})",
            "CALL `dbms`.setConfigValue('k','v')",
            "CALL apoc . create . node(['A'], {})",
            "CALL apoc. /* x */ create.node(['A'], {})",
            "CALL apoc /* x */ . create.node(['A'], {})",
            "CALL `apoc.create.node`(['A'], {})",
            "CALL doIt()",
            "STORAGE MODE IN_MEMORY_ANALYTICAL",
            "LOCK DATA DIRECTORY",
            "UNLOCK DATA DIRECTORY",
        ] {
            assert!(write_reason(w).is_some(), "{w}");
        }
        assert_eq!(write_reason("CALL `db`.`labels`() YIELD label"), None);
        assert_eq!(
            write_reason("CALL (n) { MATCH (m) RETURN m } RETURN 1"),
            None
        );
        assert_eq!(
            write_reason("CALL db.labels() YIELD label RETURN label"),
            None
        );
        assert_eq!(write_reason("CALL dbms.queryJmx('*:*')"), None);
        assert_eq!(write_reason("CALL { MATCH (n) RETURN n } RETURN n"), None);
        assert_eq!(
            write_reason("match (n) detach delete n").as_deref(),
            Some("DETACH")
        );
        assert_eq!(write_reason("MERGE (a:A)").as_deref(), Some("MERGE"));
        assert_eq!(
            write_reason("CALL apoc.create.node(['A'], {})").as_deref(),
            Some("CALL apoc.create.node")
        );
        assert_eq!(
            write_reason("CALL db.createLabel('X')").as_deref(),
            Some("CALL db.createlabel")
        );
        assert_eq!(
            write_reason("CALL { CREATE (n) } IN TRANSACTIONS").as_deref(),
            Some("CREATE")
        );
        // Similarity searches read: Neo4j 2025's Cypher 25 functions and
        // the vector index procedures (Memgraph's too); building an index
        // or setting a vector writes.
        for read in [
            "CYPHER 25 MATCH (n:Doc) RETURN vector_distance(n.e, vector([1, 0], 2, FLOAT32), COSINE) AS d, vector_norm(n.e, EUCLIDEAN), vector_dimension_count(n.e)",
            "MATCH (n:Doc) RETURN vector.similarity.cosine(n.e, $q) AS s ORDER BY s DESC LIMIT 5",
            "CYPHER 25 CALL db.index.vector.queryNodes('ix', 5, vector([1, 0], 2, FLOAT32)) YIELD node, score RETURN node, score",
            "CALL db.index.vector.queryRelationships('ix', 5, $q) YIELD relationship, score RETURN score",
            "CALL db.index.fulltext.queryNodes('ft', 'hola') YIELD node RETURN node",
            "CALL vector_search.search('ix', 5, [1.0, 0.0]) YIELD node, similarity RETURN node",
        ] {
            assert_eq!(write_reason(read), None, "{read}");
        }
        assert_eq!(
            write_reason("CALL db.index.vector.createNodeIndex('ix', 'Doc', 'e', 2, 'cosine')")
                .as_deref(),
            Some("CALL db.index.vector.createnodeindex")
        );
        assert_eq!(
            write_reason("MATCH (n) CALL db.create.setNodeVectorProperty(n, 'e', [1.0])")
                .as_deref(),
            Some("CALL db.create.setnodevectorproperty")
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(ident("Person"), "Person");
        assert_eq!(ident("Mi Etiqueta"), "`Mi Etiqueta`");
        assert_eq!(ident("a`b"), "`a``b`");
        assert_eq!(string("it's \\ ok\n"), "'it\\'s \\\\ ok\\n'");
        assert_eq!(literal(&json!({ "a b": [1, "x"] })), "{`a b`: [1, 'x']}");
        assert_eq!(property(&json!({ "a": 1 })), "'{\"a\":1}'");
        assert_eq!(property(&json!([1, 2])), "[1, 2]");
    }
}
