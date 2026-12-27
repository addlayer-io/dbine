//! A connection's setup on connect (docs/connections.md#on-connect), read
//! and written without a session: its `${NAME}` placeholders, the
//! statements it splits into, each statement with its values written in,
//! the errors with the values taken back out, and the read-only
//! connections' check.
//!
//! The app runs a setup on the sessions it opens; DBine Enterprise's
//! Bastion runs a managed connection's setup on the sessions it opens for
//! its users. Both read it with this crate, so the rules are the same
//! everywhere. Nothing here needs a driver: the caller passes what the
//! engine is (its id, language and statement dialect) and how it writes a
//! string literal.
//!
//! The rule for a value: `${NAME}` becomes one string literal of the
//! engine's language, written by the driver's own quoting
//! (`Driver::param_literal`, the same one notebook parameters use), so no
//! value can end the literal and add a statement. `${raw:NAME}` writes the
//! value as it is, for the places a literal can't go (a number, a name), and
//! takes only letters, digits, `_` and `.`: anything else (a quote, a space,
//! a `;`, a comment) refuses the statement. A placeholder inside quotes is
//! refused too (the value would be written inside another literal); one in a
//! comment is left as it is.

use dbine_driver::sql::{name_tokens, split_script, ScriptDialect, StatementKind, TokenKind};
use dbine_driver::{Language, ScriptStatement};

/// The connection option that tells a driver its session runs a setup:
/// no reconnecting by itself, since a new connection wouldn't have it.
pub const SESSION_SETUP: &str = "session_setup";

/// Whether the engine keeps a session between statements, so a setup has
/// something to set. The others (each request on its own, or no session
/// statements at all) are listed with their reason in
/// docs/engine-support.md#on-connect.
pub fn supported(driver_id: &str) -> bool {
    !matches!(
        driver_id,
        // HTTP APIs without a session: each request stands alone.
        "athena"
            | "chroma"
            | "cosmosdb"
            | "couchbase"
            | "couchdb"
            | "dremio"
            | "dynamodb"
            | "elasticsearch"
            | "opendistro"
            | "opensearch"
            | "helixdb"
            | "influxdb"
            | "influxdb1"
            | "influxdb3"
            | "iotdb"
            | "timechodb"
            | "milvus"
            | "orientdb"
            | "pinecone"
            | "powerbi"
            | "qdrant"
            | "solr"
            | "tdengine"
            | "weaviate"
            // No session statements in the language.
            | "ahnlich"
            | "ahnlich-ai"
            | "etcd"
            | "faiss"
            | "lancedb"
            | "spanner"
            | "flightsql"
            // q's state is the server process's, shared by every client.
            | "kdb"
    )
}

/// The longest setup text a connection keeps.
pub const MAX_TEXT: usize = 64 * 1024;
/// The longest variable name.
const MAX_NAME: usize = 64;

/// How a placeholder writes its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// `${NAME}`: a string literal of the engine's language.
    Literal,
    /// `${raw:NAME}`: the value as it is, only `[A-Za-z0-9_.]`.
    Raw,
}

/// One `${…}` of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    /// Byte offsets of `${…}` in the text.
    pub start: usize,
    pub end: usize,
    pub name: String,
    pub form: Form,
}

/// A variable's name: a letter or `_`, then letters, digits and `_`.
pub fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
        && n.len() <= MAX_NAME
}

/// What a raw value may hold.
pub fn valid_raw(v: &str) -> bool {
    !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// Every `${…}` of `text` outside comments, in order, as `d` reads quotes
/// and comments. Err: one that isn't a valid variable, or one inside quotes.
pub fn placeholders(text: &str, d: &ScriptDialect) -> Result<Vec<Placeholder>, String> {
    if !text.contains("${") {
        return Ok(Vec::new());
    }
    let toks = name_tokens(text, d);
    let quoted = |t: &dbine_driver::sql::NameToken<'_>| {
        t.kind == TokenKind::String || matches!(text.as_bytes()[t.start], b'"' | b'`' | b'[')
    };
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("${").map(|i| i + from) {
        from = i + 2;
        let Some(tok) = toks.iter().find(|t| t.start <= i && i < t.end) else {
            // In a comment: left as it is.
            continue;
        };
        let rest = &text[i + 2..];
        let close = rest
            .char_indices()
            .take(MAX_NAME + 8)
            .find(|(_, c)| *c == '}' || *c == '\n')
            .filter(|(_, c)| *c == '}')
            .map(|(j, _)| j);
        let shown = |inner: &str| format!("${{{inner}}}");
        if quoted(tok) && i > tok.start {
            let inner = close.map(|j| &rest[..j]).unwrap_or("");
            return Err(format!(
                "{} está entre comillas: escribilo fuera de ellas, el valor se escribe como texto entre comillas",
                shown(inner)
            ));
        }
        let Some(j) = close else {
            return Err(
                "una variable no tiene su llave de cierre: se escriben con $, el nombre y llaves alrededor del nombre".into(),
            );
        };
        let inner = &rest[..j];
        let (form, name) = match inner.strip_prefix("raw:") {
            Some(n) => (Form::Raw, n),
            None => (Form::Literal, inner),
        };
        if !valid_name(name) {
            return Err(format!(
                "{} no es una variable válida: el nombre lleva letras, números y _, y empieza con una letra",
                shown(inner)
            ));
        }
        out.push(Placeholder {
            start: i,
            end: i + 2 + j + 1,
            name: name.to_string(),
            form,
        });
        from = i + 2 + j + 1;
    }
    Ok(out)
}

/// The variables `text` uses, each once, in order of first use.
pub fn used_names(text: &str, d: &ScriptDialect) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for p in placeholders(text, d)? {
        if !out.contains(&p.name) {
            out.push(p.name);
        }
    }
    Ok(out)
}

/// The variables written `${NAME}` / `${raw:NAME}` anywhere in `text`,
/// without reading quotes or comments: what the form lists while the text
/// doesn't read.
pub fn placeholders_lenient(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split("${").skip(1) {
        let Some(inner) = part.split('}').next().filter(|_| part.contains('}')) else {
            continue;
        };
        let name = inner.strip_prefix("raw:").unwrap_or(inner);
        if valid_name(name) && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// One statement of the setup, as written (placeholders and all).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub text: String,
    pub start: usize,
    pub end: usize,
    /// 1-based, for messages.
    pub number: usize,
}

/// Whether the setup splits as SQL, statement by statement in the engine's
/// dialect ([`split_sql`]): a T-SQL batch too, so each statement is
/// reported on its own. Other languages split as the driver splits its
/// scripts (`Driver::split_script`: one Redis command per line, a Mongo
/// shell command…).
pub fn splits_as_sql(language: Language) -> bool {
    language == Language::Sql
}

/// A SQL setup's statements, in the engine's dialect (`d`, statement by
/// statement: `ScriptDialect::statements`).
pub fn split_sql(text: &str, d: &ScriptDialect) -> Vec<ScriptStatement> {
    split_script(text, d)
}

/// The statements of the setup, from how its text split ([`split_sql`]
/// for SQL, the driver's split otherwise): empty ones and client commands
/// left out, numbered from 1. Err: the split's own error.
pub fn units(stmts: Vec<ScriptStatement>) -> Result<Vec<Unit>, String> {
    let mut out = Vec::new();
    for s in stmts {
        if let Some(e) = s.error {
            return Err(e);
        }
        if s.kind == StatementKind::ClientCommand || s.text.trim().is_empty() {
            continue;
        }
        out.push(Unit {
            number: out.len() + 1,
            text: s.text,
            start: s.start,
            end: s.end,
        });
    }
    Ok(out)
}

/// `stmt` cut to a length a message can show.
pub fn shown(stmt: &str) -> String {
    let one_line = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= 160 {
        one_line
    } else {
        format!("{}…", one_line.chars().take(160).collect::<String>())
    }
}

/// The statement's kind for a message: its first word in capitals, with
/// the second after CREATE / ALTER / FORCE (`CREATE SECRET`, `ALTER
/// SESSION`, `FORCE INSTALL`); `:use`, `use` and other commands as written.
pub fn verb(stmt: &str) -> String {
    let mut words = stmt
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("--") && !l.starts_with("//"))
        .flat_map(str::split_whitespace)
        .map(|w| {
            w.trim_end_matches(';')
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '$'))
                .collect::<String>()
        })
        .filter(|w| !w.is_empty());
    let Some(first) = words.next() else {
        return String::new();
    };
    let up = |w: &str| {
        if w.starts_with(':') {
            w.to_string()
        } else {
            w.to_uppercase()
        }
    };
    let first_up = up(&first);
    if !matches!(first_up.as_str(), "CREATE" | "ALTER" | "FORCE") {
        return first_up;
    }
    let second = words.find(|w| {
        !matches!(
            w.to_ascii_uppercase().as_str(),
            "OR" | "REPLACE" | "TEMP" | "TEMPORARY" | "PERSISTENT"
        )
    });
    match second {
        Some(w) => format!("{first_up} {}", up(&w)),
        None => first_up,
    }
}

/// Why a setup statement failed, in plain words, from the engine's message
/// (values already taken out). The causes DBine knows (a server that
/// doesn't answer or can't be found, credentials refused, an extension
/// that can't be downloaded) get a sentence of their own; any other is the
/// engine's first line, without DuckDB's `… Error: ` prefixes, cut short.
pub fn cause(engine: &str) -> String {
    let low = engine.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
    if has(&[
        "failed to download extension",
        "failed to install local extension",
    ]) || (low.contains("extension") && has(&["failed to install", "failed to download"]))
    {
        return match quoted_after(engine, "extension \"") {
            Some(name) => format!(
                "No se pudo descargar la extensión {name} de DuckDB: si esta red no llega a su repositorio, indicá otro en Repositorio de extensiones (pestaña Avanzado de la conexión)"
            ),
            None => "No se pudo descargar una extensión de DuckDB: si esta red no llega a su repositorio, indicá otro en Repositorio de extensiones (pestaña Avanzado de la conexión)".to_string(),
        };
    }
    if has(&[
        "authentication failed",
        "invalid token",
        "unauthorized",
        "access denied for user",
        "login failed",
    ]) {
        return "El servidor rechazó el token o la contraseña".to_string();
    }
    let target = target_of(engine);
    if has(&[
        "could not resolve",
        "name or service not known",
        "nodename nor servname",
        // Windows: "No such host is known."
        "such host",
    ]) {
        return match target {
            Some(t) => format!("No se encuentra el servidor {t}"),
            None => "No se encuentra el servidor".to_string(),
        };
    }
    if has(&[
        "could not connect",
        "connection refused",
        "could not establish connection",
        "failed to connect",
        "connection reset",
        "timed out",
        "connection timeout",
    ]) {
        return match target {
            Some(t) => format!("No responde el servidor {t}"),
            None => "No responde el servidor".to_string(),
        };
    }
    let mut line = engine
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    // DuckDB's class prefixes (`IO Error: `, `Invalid Input Error: `…).
    while let Some((head, rest)) = line.split_once(" Error: ") {
        if head.is_empty()
            || head.len() > 30
            || !head.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
        {
            break;
        }
        line = rest.trim().to_string();
    }
    if line.chars().count() > 140 {
        line = format!("{}…", line.chars().take(140).collect::<String>());
    }
    line
}

/// The text between `"` after `prefix` (`extension "tpcds"` → `tpcds`).
fn quoted_after<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let at = s.find(prefix)? + prefix.len();
    let rest = &s[at..];
    let name = &rest[..rest.find('"')?];
    (!name.is_empty() && name.len() <= 64).then_some(name)
}

/// The server a message's URL names (`'http://localhost:9494/quack'` →
/// `localhost:9494`).
fn target_of(s: &str) -> Option<&str> {
    let at = s.find("://")? + 3;
    let rest = &s[at..];
    let end = rest.find(['/', '\'', '"', ' ', '?']).unwrap_or(rest.len());
    let host = &rest[..end];
    (!host.is_empty()).then_some(host)
}

/// The message of a failed setup statement: the cause first (the one line
/// a bar has room for) with the statement's number and kind, then the
/// statement as written and the engine's whole message.
pub fn failure(number: usize, shown: &str, engine: &str) -> String {
    let cause = cause(engine);
    let verb = verb(shown);
    if verb.is_empty() {
        format!(
            "{cause} (sentencia {number})\nLa sentencia {number} de la configuración al conectar («{shown}») devolvió: {engine}"
        )
    } else {
        format!(
            "{cause} (sentencia {number}, {verb})\nLa sentencia {number} de la configuración al conectar («{shown}») devolvió: {engine}"
        )
    }
}

/// `unit` with its placeholders (offsets in the whole text, `all`) replaced
/// by their values. `value` gives a variable's value; `literal` writes a
/// value as one string literal of the engine's language
/// (`Driver::param_literal` of `ParamValue::Text`), Err with why it can't.
pub fn expand<'v>(
    unit: &Unit,
    all: &[Placeholder],
    value: impl Fn(&str) -> Option<&'v str>,
    literal: impl Fn(&str) -> Result<String, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(unit.text.len());
    let mut at = 0;
    for p in all
        .iter()
        .filter(|p| p.start >= unit.start && p.end <= unit.end)
    {
        let (s, e) = (p.start - unit.start, p.end - unit.start);
        out.push_str(&unit.text[at..s]);
        let v =
            value(&p.name).ok_or_else(|| format!("la variable ${{{}}} no tiene valor", p.name))?;
        match p.form {
            Form::Raw if !valid_raw(v) => {
                return Err(format!(
                    "el valor de ${{raw:{}}} solo puede tener letras, números, _ y . (un valor con otros caracteres va como ${{{}}}, entre comillas)",
                    p.name, p.name
                ))
            }
            Form::Raw => out.push_str(v),
            Form::Literal => {
                if v.contains('\0') {
                    return Err(format!(
                        "el valor de ${{{}}} tiene un carácter nulo, que no se puede escribir en una sentencia",
                        p.name
                    ));
                }
                let lit = literal(v).map_err(|e| format!("el valor de ${{{}}} no se pudo escribir: {e}", p.name))?;
                out.push_str(&lit);
            }
        }
        at = e;
    }
    out.push_str(&unit.text[at..]);
    Ok(out)
}

/// `msg` with every value taken back out, as `${NAME}`: what an error from
/// the server shows (it may quote the statement, the value with it). Each
/// value goes as written and as the literal the statement carried; values
/// shorter than four characters only where they're a whole word, so a
/// one-letter value doesn't garble the message. `literal` writes a value
/// as the statement did (see [`expand`]); `None` when it can't.
pub fn redact(
    msg: &str,
    values: &[(&str, &str)],
    literal: impl Fn(&str) -> Option<String>,
) -> String {
    let mut forms: Vec<(String, String)> = Vec::new();
    for (name, v) in values {
        if v.is_empty() {
            continue;
        }
        let tag = format!("${{{name}}}");
        if let Some(lit) = literal(v) {
            forms.push((lit.clone(), tag.clone()));
            // The literal without its quotes: the escaped text.
            let inner = lit
                .trim_start_matches(['N', 'E'])
                .trim_start_matches(['\'', '"'])
                .trim_end_matches(['\'', '"']);
            if !inner.is_empty() && inner != *v {
                forms.push((inner.to_string(), tag.clone()));
            }
        }
        forms.push((v.to_string(), tag));
    }
    forms.sort_by_key(|f| std::cmp::Reverse(f.0.len()));
    let mut out = msg.to_string();
    for (form, tag) in forms {
        out = if form.chars().count() >= 4 {
            out.replace(&form, &tag)
        } else {
            replace_words(&out, &form, &tag)
        };
    }
    out
}

/// `form` replaced only where no letter, digit or `_` touches it.
fn replace_words(s: &str, form: &str, tag: &str) -> String {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    while let Some(i) = s[at..].find(form).map(|i| i + at) {
        let before = s[..i].chars().next_back();
        let after = s[i + form.len()..].chars().next();
        out.push_str(&s[at..i]);
        if word(before) || word(after) {
            out.push_str(form);
        } else {
            out.push_str(tag);
        }
        at = i + form.len();
    }
    out.push_str(&s[at..]);
    out
}

/// The first word of a statement, lowercase (comments skipped; a quoted
/// name isn't one).
fn words(stmt: &str, d: &ScriptDialect) -> Vec<String> {
    name_tokens(stmt, d)
        .into_iter()
        .filter(|t| {
            t.kind == TokenKind::Name && !matches!(stmt.as_bytes()[t.start], b'"' | b'`' | b'[')
        })
        .map(|t| t.text.to_ascii_lowercase())
        .collect()
}

/// A statement that chooses where the session lands (`USE db`, Redis
/// `SELECT n`, Mongo `use db`, Cypher `:use db`): it runs only in sessions
/// opened without a database. A session DBine opens for one database (an
/// explorer node, a tab on it) stays there. `d`: the engine's statement
/// dialect.
pub fn is_landing(language: Language, d: &ScriptDialect, unit: &str) -> bool {
    let t = unit.trim_start();
    match language {
        Language::Redis => t
            .split_whitespace()
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("select")),
        Language::Cypher => t.get(..4).is_some_and(|w| w.eq_ignore_ascii_case(":use")),
        Language::Json => t
            .split_whitespace()
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("use")),
        _ => {
            let w = words(unit, d);
            w.first().is_some_and(|f| f == "use")
                && !w.get(1).is_some_and(|s| {
                    matches!(s.as_str(), "role" | "warehouse" | "secondary" | "schema")
                })
        }
    }
}

/// Words that write, change structure or run code, wherever they appear in
/// a session statement on a read-only connection.
const WRITES: &[&str] = &[
    "insert",
    "update",
    "delete",
    "merge",
    "upsert",
    "replace",
    "into",
    "drop",
    "create",
    "alter",
    "truncate",
    "rename",
    "grant",
    "revoke",
    "deny",
    "exec",
    "execute",
    "call",
    "dbcc",
    "reconfigure",
    "shutdown",
    "kill",
    "bulk",
    "openrowset",
    "opendatasource",
    "openquery",
    "backup",
    "restore",
    "commit",
    "rollback",
    "copy",
    "do",
    "declare",
    "begin",
    "select",
    "detach",
    "checkpoint",
    "vacuum",
    "import",
    "export",
    "load_extension",
    "set_config",
    "persistent",
];

/// Words that make a `SET` change more than the session, or undo its
/// read-only mode.
const SET_BLOCKED: &[&str] = &[
    "global",
    "persist",
    "persist_only",
    "password",
    "transaction",
    "characteristics",
    "read_only",
    "transaction_read_only",
    "tx_read_only",
    "default_transaction_read_only",
    "session_replication_role",
    "sql_log_bin",
];

/// SQLite settings of the connection only (`PRAGMA x = y`).
const SESSION_PRAGMAS: &[&str] = &[
    "foreign_keys",
    "busy_timeout",
    "cache_size",
    "temp_store",
    "case_sensitive_like",
    "recursive_triggers",
    "defer_foreign_keys",
    "cache_spill",
    "threads",
];

/// On a read-only connection, why a statement of the setup can't run
/// (`None`: it can). A SQL setup there holds reads and session statements
/// only: `SET` / `RESET` of the session (not `GLOBAL`, not the transaction
/// or read-only mode), `USE`, `ALTER SESSION`, `ATTACH … (READ_ONLY)`,
/// DuckDB's `INSTALL` / `LOAD` of an extension and its temporary
/// `CREATE SECRET`, SQLite's `ATTACH` (read-only like the main file).
/// Anything else, and any of those with a word that writes
/// in it (a T-SQL batch needs no `;`), is refused. Other languages' drivers
/// refuse writes themselves on read-only connections. `driver_id` and `d`:
/// the engine's id and statement dialect.
pub fn read_only_refusal(driver_id: &str, d: &ScriptDialect, unit: &str) -> Option<String> {
    // SQLite opens what it attaches with the main file's flags: read-only
    // on a read-only connection.
    let attach_inherits = driver_id == "sqlite";
    for s in split_script(unit, d) {
        let stmt = s.text.as_str();
        if dbine_driver::read_only::first_write_for(stmt, d).is_none() {
            continue;
        }
        if !is_session_statement(stmt, d, attach_inherits) {
            return Some(shown(stmt));
        }
    }
    None
}

fn is_session_statement(stmt: &str, d: &ScriptDialect, attach_inherits: bool) -> bool {
    let w = words(stmt, d);
    let Some(lead) = w.first().map(String::as_str) else {
        return false;
    };
    let writes_in = |from: usize| w.iter().skip(from).any(|x| WRITES.contains(&x.as_str()));
    match lead {
        "set" | "reset" => !writes_in(1) && !w.iter().any(|x| SET_BLOCKED.contains(&x.as_str())),
        "use" => !writes_in(1),
        "alter" => w.get(1).is_some_and(|x| x == "session") && !writes_in(2),
        // DuckDB: another database, only read-only (`(READ_ONLY)`, not
        // `READ_ONLY false`).
        "attach" if attach_inherits => !writes_in(1),
        "attach" => {
            let ro = w.iter().position(|x| x == "read_only");
            ro.is_some_and(|i| !matches!(w.get(i + 1).map(String::as_str), Some("false" | "0")))
                && !writes_in(1)
        }
        // SQLite: a connection setting from a fixed list (others write
        // the file: `journal_mode`, `user_version`…).
        "pragma" => {
            // `PRAGMA [schema.]name [= value]`.
            let name = if stmt.contains('.') {
                w.get(2)
            } else {
                w.get(1)
            };
            name.is_some_and(|n| SESSION_PRAGMAS.contains(&n.as_str())) && !writes_in(1)
        }
        // Exasol's `OPEN SCHEMA s`, Teradata's `DATABASE d`: the default
        // schema.
        "open" => w.len() == 3 && w[1] == "schema" && !writes_in(2),
        "database" => w.len() == 2 && !writes_in(1),
        // DuckDB: an extension, by name (MySQL's `LOAD DATA` writes).
        "load" => w.len() == 2 && !writes_in(1),
        "install" => is_install(&w[1..]),
        "force" => w.get(1).is_some_and(|x| x == "install") && is_install(&w[2..]),
        // DuckDB: a temporary secret (`CREATE [OR REPLACE] [TEMP] SECRET`).
        "create" => {
            let mut i = 1;
            while w
                .get(i)
                .is_some_and(|x| matches!(x.as_str(), "or" | "replace" | "temp" | "temporary"))
            {
                i += 1;
            }
            w.get(i).is_some_and(|x| x == "secret") && !writes_in(i + 1)
        }
        _ => false,
    }
}

/// `name [FROM repository]`.
fn is_install(rest: &[String]) -> bool {
    match rest {
        [_] => true,
        [_, from, _] => from == "from",
        _ => false,
    }
}

#[cfg(test)]
mod tests;
