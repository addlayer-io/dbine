//! Ahnlich's command language, the one its CLI (`ahnlich-cli`) parses
//! (`ahnlich/dsl/src/syntax/syntax.pest`), read into the DB service's
//! requests, and the helpers that write it back.
//!
//! ```text
//! CREATESTORE IF NOT EXISTS docs DIMENSION 3 PREDICATES (author, lang) NONLINEARALGORITHMINDEX (kdtree)
//! SET (([0.1, 0.2, 0.3], {author: ana, lang: es}), ([0.4, 0.5, 0.6], {author: luis})) IN docs
//! GETSIMN 2 WITH [0.1, 0.2, 0.3] USING cosinesimilarity IN docs WHERE (lang = es)
//! GETKEY ([0.1, 0.2, 0.3]) IN docs
//! GETPRED ((author = ana) OR (author = luis)) IN docs
//! LISTSTOREENTRIES docs LIMIT 100 WHERE (lang IN (es, en))
//! ```
//!
//! - **Statements** end at `;` or at the end of the line; one that opens a
//!   parenthesis or a bracket goes on until it closes them, so a long `SET`
//!   can span lines. Keywords ignore case. A line starting with `#` is a
//!   comment (DBine's: the CLI has none).
//! - **Vectors** are `[0.1, 0.2]`; they are the keys of a store. **Values**
//!   are `{key: value, …}`, a value written as it is up to the next `,`,
//!   `)`, `]` or `}` (the CLI's raw strings), an image as `/x` + hex and an
//!   audio clip as `/a` + hex. **Conditions** are `(key = v)`, `(key != v)`,
//!   `(key IN (a, b))`, `(key NOT IN (a, b))`, joined as
//!   `((a = x) AND (b = y))` or `OR`.
//! - **What DBine reads beyond the CLI** (marked where it's parsed): negative
//!   numbers and exponents in vectors, a value or a name between double
//!   quotes (JSON escapes) for text with commas, brackets or spaces at its
//!   ends, `{}` (an entry without values), `hnsw` in `GETSIMN … USING`,
//!   an HNSW index's settings (`hnsw {distance: cosine, ef_construction:
//!   200}`), and `DELPRED cond IN store`, the service's `DelPred`. What DBine
//!   writes stays in the CLI's syntax whenever the values allow it.
//! - **Schemas:** every command on a store takes `SCHEMA <name>`; without
//!   it the store is in `public`.

use crate::proto::algorithm::algorithms::{Algorithm, DistanceMetric};
use crate::proto::algorithm::nonlinear::{
    non_linear_index::Index, HnswConfig, KdTreeConfig, NonLinearAlgorithm, NonLinearIndex,
};
use crate::proto::db::query as q;
use crate::proto::keyval::{DbStoreEntry, StoreKey, StoreValue};
use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};
use crate::proto::predicates::{
    predicate::Kind as Pk, predicate_condition::Kind as Ck, AndCondition, Equals, In, NotEquals,
    NotIn, OrCondition, Predicate, PredicateCondition,
};
use std::collections::BTreeMap;

pub mod ai;

/// The schema a store is in when a command names none.
pub const PUBLIC: &str = "public";

/// HNSW's settings when a request gives none (`ahnlich-similarity`).
pub const HNSW_EF_CONSTRUCTION: u32 = 100;
pub const HNSW_M: u32 = 16;
pub const HNSW_M0: u32 = 32;

/// A statement, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Ping,
    InfoServer,
    ListClients,
    ListStores(q::ListStores),
    ListStoreEntries(q::ListStoreEntries),
    GetStore(q::GetStore),
    GetKey(q::GetKey),
    GetPred(q::GetPred),
    GetSimN(q::GetSimN),
    CreateStore(q::CreateStore),
    Set(q::Set),
    Upsert(q::Upsert),
    DelKey(q::DelKey),
    DelPred(q::DelPred),
    DropStore(q::DropStore),
    ClearStore(q::ClearStore),
    DropSchema(q::DropSchema),
    CreatePredIndex(q::CreatePredIndex),
    DropPredIndex(q::DropPredIndex),
    CreateNonLinearAlgorithmIndex(q::CreateNonLinearAlgorithmIndex),
    DropNonLinearAlgorithmIndex(q::DropNonLinearAlgorithmIndex),
}

impl Command {
    /// The command's keyword, as the CLI spells it.
    pub fn keyword(&self) -> &'static str {
        match self {
            Command::Ping => "PING",
            Command::InfoServer => "INFOSERVER",
            Command::ListClients => "LISTCLIENTS",
            Command::ListStores(_) => "LISTSTORES",
            Command::ListStoreEntries(_) => "LISTSTOREENTRIES",
            Command::GetStore(_) => "GETSTORE",
            Command::GetKey(_) => "GETKEY",
            Command::GetPred(_) => "GETPRED",
            Command::GetSimN(_) => "GETSIMN",
            Command::CreateStore(_) => "CREATESTORE",
            Command::Set(_) => "SET",
            Command::Upsert(_) => "UPSERT",
            Command::DelKey(_) => "DELKEY",
            Command::DelPred(_) => "DELPRED",
            Command::DropStore(_) => "DROPSTORE",
            Command::ClearStore(_) => "CLEARSTORE",
            Command::DropSchema(_) => "DROPSCHEMA",
            Command::CreatePredIndex(_) => "CREATEPREDINDEX",
            Command::DropPredIndex(_) => "DROPPREDINDEX",
            Command::CreateNonLinearAlgorithmIndex(_) => "CREATENONLINEARALGORITHMINDEX",
            Command::DropNonLinearAlgorithmIndex(_) => "DROPNONLINEARALGORITHMINDEX",
        }
    }

    /// The store the command reads or changes, and its schema (`None`:
    /// `public`).
    pub fn store(&self) -> Option<(&str, Option<&str>)> {
        Some(match self {
            Command::ListStoreEntries(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::GetStore(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::GetKey(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::GetPred(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::GetSimN(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::CreateStore(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::Set(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::Upsert(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::DelKey(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::DelPred(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::DropStore(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::ClearStore(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::CreatePredIndex(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::DropPredIndex(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::CreateNonLinearAlgorithmIndex(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::DropNonLinearAlgorithmIndex(r) => (r.store.as_str(), r.schema.as_deref()),
            Command::Ping
            | Command::InfoServer
            | Command::ListClients
            | Command::ListStores(_)
            | Command::DropSchema(_) => return None,
        })
    }
}

/// A statement that doesn't parse: why, and where (a byte offset in the
/// statement's text).
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub at: usize,
}

/// A statement's place in a script: its byte range (blanks and a trailing
/// `;` left out) and its 1-based line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub start: usize,
    pub end: usize,
    pub line: u32,
}

/// The statements of `text`, in order: each ends at a `;` or a line end
/// outside parentheses, brackets and quotes. Comment lines (`#` first on
/// the line) and blank ones give nothing.
///
/// Quotes and raw values are read where the parser reads them: a `"` opens
/// a quoted text only at the start of a name or a value, and a value that
/// doesn't start with one runs as it is up to its delimiter ([`ends_raw`]),
/// a `"` or a `;` in it included. So the statements are the ones the
/// parser would read, and a value can't end one early.
pub fn statements(text: &str) -> Vec<Placed> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let (mut depth, mut i, mut line) = (0usize, 0usize, 1u32);
    // The statement being read: its start, its line and its last
    // non-blank byte.
    let mut cur: Option<(usize, u32, usize)> = None;
    let close = |cur: &mut Option<(usize, u32, usize)>, out: &mut Vec<Placed>| {
        if let Some((start, line, last)) = cur.take() {
            out.push(Placed {
                start,
                end: last + 1,
                line,
            });
        }
    };
    let mut line_blank = true;
    // A value comes next (after `:`, `=`, `[`, or `(` and `,` in an
    // `IN (…)` list); the depths of the open `IN` lists; and whether the
    // last word was `IN`.
    let mut value_next = false;
    let mut lists: Vec<usize> = Vec::new();
    let mut after_in = false;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            line_blank = true;
            if depth == 0 {
                close(&mut cur, &mut out);
                (value_next, after_in) = (false, false);
                lists.clear();
            }
            i += 1;
            continue;
        }
        if c == b'#' && line_blank {
            // A comment line: to its end.
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        line_blank = false;
        if std::mem::take(&mut value_next) && c != b'"' && !ends_raw(c) {
            // A raw value: to its delimiter, as the parser reads it.
            let start = i;
            while i < b.len() && !ends_raw(b[i]) {
                i += 1;
            }
            let mut last = i - 1;
            while last > start && b[last].is_ascii_whitespace() {
                last -= 1;
            }
            cur.get_or_insert((start, line, last)).2 = last;
            after_in = false;
            continue;
        }
        if c == b';' && depth == 0 {
            close(&mut cur, &mut out);
            (value_next, after_in) = (false, false);
            lists.clear();
            i += 1;
            continue;
        }
        if cur.is_none() {
            cur = Some((i, line, i));
        }
        if c == b'"' {
            // To the closing quote (a backslash escapes the next byte).
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' {
                    i += 1;
                } else if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            let end = i.min(b.len() - 1);
            if let Some(c) = cur.as_mut() {
                c.2 = end;
            }
            after_in = false;
            i += 1;
            continue;
        }
        if word_byte(c) {
            let start = i;
            while i < b.len() && word_byte(b[i]) {
                i += 1;
            }
            after_in = text[start..i].eq_ignore_ascii_case("in");
            if let Some(c) = cur.as_mut() {
                c.2 = i - 1;
            }
            continue;
        }
        match c {
            b'(' | b'[' => {
                depth += 1;
                if c == b'[' || after_in {
                    value_next = true;
                }
                if c == b'(' && after_in {
                    lists.push(depth);
                }
            }
            b')' | b']' => {
                if lists.last() == Some(&depth) {
                    lists.pop();
                }
                depth = depth.saturating_sub(1);
            }
            b',' => value_next = lists.last() == Some(&depth),
            b':' | b'=' => value_next = true,
            _ => {}
        }
        after_in = false;
        // The last byte of a UTF-8 character.
        let mut last = i;
        while last + 1 < b.len() && (b[last + 1] & 0xC0) == 0x80 {
            last += 1;
        }
        if let Some(c) = cur.as_mut() {
            c.2 = last;
        }
        i = last + 1;
    }
    close(&mut cur, &mut out);
    out
}

/// The editor's units: one per statement, numbered as `execute` runs them.
pub fn split(text: &str) -> Vec<dbine_driver::ScriptStatement> {
    statements(text)
        .into_iter()
        .map(|p| dbine_driver::ScriptStatement {
            text: text[p.start..p.end].to_string(),
            start: p.start,
            end: p.end,
            line: p.line,
            kind: dbine_driver::StatementKind::Sql,
            repeat: 1,
            error: None,
        })
        .collect()
}

/// Reads one statement.
pub fn parse(text: &str) -> Result<Command, ParseError> {
    let mut p = P {
        s: text,
        b: text.as_bytes(),
        i: 0,
    };
    let cmd = p.command()?;
    p.ws();
    if !p.eof() {
        return Err(p.err(format!(
            "sobra texto después del comando: «{}»",
            clip(&text[p.i..], 40)
        )));
    }
    Ok(cmd)
}

/// Reads a condition alone, as `WHERE` takes it: `(lang = es)`.
pub fn parse_condition(text: &str) -> Result<PredicateCondition, ParseError> {
    let mut p = P {
        s: text,
        b: text.as_bytes(),
        i: 0,
    };
    let c = p.condition()?;
    p.ws();
    if !p.eof() {
        return Err(p.err(format!(
            "sobra texto después de la condición: «{}»",
            clip(&text[p.i..], 40)
        )));
    }
    Ok(c)
}

fn clip(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        t.to_string()
    } else {
        let mut out: String = t.chars().take(n).collect();
        out.push('…');
        out
    }
}

type R<T> = Result<T, ParseError>;

struct P<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

fn word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

// What the parser says, each a whole sentence: the UI translates whole
// messages, and a noun put into a frame can't agree with it in another
// language.

/// A name's errors: missing, or empty between quotes.
struct Named {
    missing: &'static str,
    empty: &'static str,
}

const STORE_NAME: Named = Named {
    missing: "falta el nombre del almacén",
    empty: "el nombre del almacén no puede ser vacío",
};
const SCHEMA_NAME: Named = Named {
    missing: "falta el nombre del esquema",
    empty: "el nombre del esquema no puede ser vacío",
};
const VALUE_KEY: Named = Named {
    missing: "falta la clave del valor",
    empty: "la clave del valor no puede ser vacía",
};
const CONDITION_KEY: Named = Named {
    missing: "falta la clave de la condición",
    empty: "la clave de la condición no puede ser vacía",
};
const HNSW_SETTING: Named = Named {
    missing: "falta el ajuste de HNSW",
    empty: "el ajuste de HNSW no puede ser vacío",
};
const LISTED_KEY: Named = Named {
    missing: "falta una clave de la lista",
    empty: "una clave de la lista no puede ser vacía",
};

/// A count's errors: not a number, or zero.
struct Counted {
    missing: &'static str,
    zero: &'static str,
}

const LIMIT: Counted = Counted {
    missing: "se esperaba el límite, un número entero",
    zero: "el límite tiene que ser mayor que cero",
};
const DIMENSION: Counted = Counted {
    missing: "se esperaba la dimensión, un número entero",
    zero: "la dimensión tiene que ser mayor que cero",
};
const CLOSEST_VECTORS: Counted = Counted {
    missing: "se esperaba cuántos vectores devolver, un número entero",
    zero: "la cantidad de vectores a devolver tiene que ser mayor que cero",
};

/// A raw value ends at one of these (the CLI's `raw_string`), or at a line
/// end.
fn ends_raw(c: u8) -> bool {
    matches!(c, b',' | b'[' | b'(' | b')' | b']' | b'}' | b'\n' | b'\r')
}

impl P<'_> {
    fn err(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            at: self.i.min(self.s.len()),
        }
    }

    fn eof(&self) -> bool {
        self.i >= self.b.len()
    }

    /// Blanks, line ends and comment lines.
    fn ws(&mut self) {
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_whitespace() {
                self.i += 1;
            } else if c == b'#' && self.line_blank_before() {
                while self.i < self.b.len() && self.b[self.i] != b'\n' {
                    self.i += 1;
                }
            } else {
                break;
            }
        }
    }

    /// Only blanks before `i` on its line (and it isn't the first line,
    /// whose start is the statement's).
    fn line_blank_before(&self) -> bool {
        let mut j = self.i;
        while j > 0 {
            match self.b[j - 1] {
                b'\n' => return true,
                b' ' | b'\t' | b'\r' => j -= 1,
                _ => return false,
            }
        }
        false
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// `c`, or the error `message` (a whole sentence).
    fn expect(&mut self, c: u8, message: &'static str) -> R<()> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(self.err(message))
        }
    }

    /// Keyword `kw` (any case), whole.
    fn kw(&mut self, kw: &str) -> bool {
        self.ws();
        let end = self.i + kw.len();
        if end <= self.b.len()
            && self.s.is_char_boundary(end)
            && self.s[self.i..end].eq_ignore_ascii_case(kw)
            && !self.b.get(end).copied().is_some_and(word_byte)
        {
            self.i = end;
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> R<()> {
        if self.kw(kw) {
            Ok(())
        } else {
            Err(self.err(format!("se esperaba {}", kw.to_ascii_uppercase())))
        }
    }

    /// Letters, digits, `_` and `-`.
    fn word(&mut self) -> Option<&str> {
        self.ws();
        let start = self.i;
        while self.i < self.b.len() && word_byte(self.b[self.i]) {
            self.i += 1;
        }
        (self.i > start).then(|| &self.s[start..self.i])
    }

    /// A JSON string, when one starts here (DBine's addition).
    fn quoted(&mut self) -> R<Option<String>> {
        if self.peek() != Some(b'"') {
            return Ok(None);
        }
        let start = self.i;
        let mut j = self.i + 1;
        while j < self.b.len() && self.b[j] != b'"' {
            if self.b[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        if j >= self.b.len() {
            return Err(self.err("falta la comilla que cierra el texto"));
        }
        let text = &self.s[start..=j];
        let v: String = serde_json::from_str(text)
            .map_err(|e| self.err(format!("el texto entre comillas no es válido: {e}")))?;
        self.i = j + 1;
        Ok(Some(v))
    }

    /// A store, schema or value key: a word, or text between quotes.
    fn name(&mut self, what: &Named) -> R<String> {
        if let Some(q) = self.quoted()? {
            if q.is_empty() {
                return Err(self.err(what.empty));
            }
            return Ok(q);
        }
        match self.word() {
            Some(w) => Ok(w.to_string()),
            None => Err(self.err(what.missing)),
        }
    }

    fn uint(&mut self, what: &Counted) -> R<u64> {
        self.ws();
        let start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        let digits = &self.s[start..self.i];
        let n: u64 = digits.parse().map_err(|_| {
            self.i = start;
            self.err(what.missing)
        })?;
        if n == 0 {
            self.i = start;
            return Err(self.err(what.zero));
        }
        Ok(n)
    }

    /// A number of a vector: digits with an optional fraction, plus a sign
    /// and an exponent (DBine's addition).
    fn number(&mut self) -> R<f32> {
        self.ws();
        let start = self.i;
        let mut j = self.i;
        if j < self.b.len() && self.b[j] == b'-' {
            j += 1;
        }
        let digits = |j: &mut usize| {
            let s = *j;
            while *j < self.b.len() && self.b[*j].is_ascii_digit() {
                *j += 1;
            }
            *j > s
        };
        let int = digits(&mut j);
        let mut frac = false;
        if j < self.b.len() && self.b[j] == b'.' {
            j += 1;
            frac = digits(&mut j);
        }
        if !int && !frac {
            return Err(self.err("se esperaba un número"));
        }
        if j < self.b.len() && (self.b[j] == b'e' || self.b[j] == b'E') {
            let mut k = j + 1;
            if k < self.b.len() && (self.b[k] == b'+' || self.b[k] == b'-') {
                k += 1;
            }
            if digits(&mut k) {
                j = k;
            }
        }
        let text = &self.s[start..j];
        let v: f32 = text
            .parse()
            .map_err(|_| self.err(format!("«{text}» no es un número")))?;
        if !v.is_finite() {
            return Err(self.err(format!("«{text}» no entra en un número de 32 bits")));
        }
        self.i = j;
        Ok(v)
    }

    /// `[0.1, 0.2, …]`.
    fn vector(&mut self) -> R<StoreKey> {
        self.expect(b'[', "se esperaba un vector, por ejemplo [0.1, 0.2]")?;
        let mut key = Vec::new();
        if self.eat(b']') {
            return Err(self.err("un vector no puede estar vacío"));
        }
        loop {
            key.push(self.number()?);
            if self.eat(b']') {
                break;
            }
            self.expect(b',', "se esperaba «,» o «]»")?;
        }
        Ok(StoreKey { key })
    }

    /// Vectors separated by commas, up to the closing `)`.
    fn vectors(&mut self) -> R<Vec<StoreKey>> {
        let mut out = vec![self.vector()?];
        while self.eat(b',') {
            out.push(self.vector()?);
        }
        Ok(out)
    }

    /// A value: between quotes, an image (`/x…`), an audio clip (`/a…`), or
    /// the raw text up to the next delimiter (its blanks at the end left
    /// out).
    fn value(&mut self) -> R<MetadataValue> {
        if let Some(q) = self.quoted()? {
            return Ok(text_value(q));
        }
        self.ws();
        let start = self.i;
        let mut j = self.i;
        while j < self.b.len() && !ends_raw(self.b[j]) {
            j += 1;
        }
        let raw = self.s[start..j].trim_end();
        if raw.is_empty() {
            return Err(self.err("falta un valor"));
        }
        self.i = start + raw.len();
        for (prefix, image) in [("/x", true), ("/a", false)] {
            if let Some(hex) = raw.strip_prefix(prefix) {
                let bytes = from_hex(hex).ok_or_else(|| {
                    ParseError {
                        message: format!(
                            "«{}» no es hexadecimal: una imagen se escribe /x seguido de sus bytes y un audio /a",
                            clip(raw, 40)
                        ),
                        at: start,
                    }
                })?;
                return Ok(MetadataValue {
                    value: Some(if image {
                        Mv::Image(bytes)
                    } else {
                        Mv::Audio(bytes)
                    }),
                });
            }
        }
        Ok(text_value(raw.to_string()))
    }

    /// `{key: value, …}`; `{}` (DBine's addition) has none.
    fn store_value(&mut self) -> R<StoreValue> {
        self.expect(
            b'{',
            "se esperaban los valores entre llaves, por ejemplo {autor: ana}",
        )?;
        let mut value = BTreeMap::new();
        if self.eat(b'}') {
            return Ok(StoreValue { value });
        }
        loop {
            let key = self.name(&VALUE_KEY)?;
            self.expect(b':', "se esperaba «:» después de la clave")?;
            let v = self.value()?;
            value.insert(key, v);
            if self.eat(b'}') {
                break;
            }
            self.expect(b',', "se esperaba «,» o «}»")?;
        }
        Ok(StoreValue { value })
    }

    /// `(a, b)` of values.
    fn values(&mut self) -> R<Vec<MetadataValue>> {
        self.expect(b'(', "se esperaba una lista de valores entre paréntesis")?;
        let mut out = vec![self.value()?];
        while self.eat(b',') {
            out.push(self.value()?);
        }
        self.expect(b')', "se esperaba «)»")?;
        Ok(out)
    }

    /// `( expression )`.
    fn condition(&mut self) -> R<PredicateCondition> {
        self.expect(
            b'(',
            "se esperaba una condición entre paréntesis, por ejemplo (autor = ana)",
        )?;
        let c = self.expression()?;
        self.expect(b')', "se esperaba «)» al final de la condición")?;
        Ok(c)
    }

    /// One comparison, or `(expression)` followed by `AND`/`OR` and more,
    /// as the CLI reads them (each `AND`/`OR` takes the whole rest).
    fn expression(&mut self) -> R<PredicateCondition> {
        if self.peek() != Some(b'(') {
            return self.comparison();
        }
        self.i += 1;
        let mut out = self.expression()?;
        self.expect(b')', "se esperaba «)»")?;
        loop {
            if self.kw("and") {
                let right = self.expression()?;
                out = PredicateCondition {
                    kind: Some(Ck::And(Box::new(AndCondition {
                        left: Some(Box::new(out)),
                        right: Some(Box::new(right)),
                    }))),
                };
            } else if self.kw("or") {
                let right = self.expression()?;
                out = PredicateCondition {
                    kind: Some(Ck::Or(Box::new(OrCondition {
                        left: Some(Box::new(out)),
                        right: Some(Box::new(right)),
                    }))),
                };
            } else {
                return Ok(out);
            }
        }
    }

    fn comparison(&mut self) -> R<PredicateCondition> {
        let key = self.name(&CONDITION_KEY)?;
        let kind = if self.kw("not") {
            self.expect_kw("in")?;
            Pk::NotIn(NotIn {
                key,
                values: self.values()?,
            })
        } else if self.kw("in") {
            Pk::In(In {
                key,
                values: self.values()?,
            })
        } else if self.peek() == Some(b'!') {
            self.i += 1;
            if !self.b.get(self.i).is_some_and(|c| *c == b'=') {
                return Err(self.err("se esperaba !="));
            }
            self.i += 1;
            Pk::NotEquals(NotEquals {
                key,
                value: Some(self.value()?),
            })
        } else if self.eat(b'=') {
            Pk::Equals(Equals {
                key,
                value: Some(self.value()?),
            })
        } else {
            return Err(self.err("se esperaba =, !=, IN o NOT IN"));
        };
        Ok(PredicateCondition {
            kind: Some(Ck::Value(Predicate { kind: Some(kind) })),
        })
    }

    /// `IN store`, and `SCHEMA name` when it follows.
    fn in_store(&mut self) -> R<(String, Option<String>)> {
        self.expect_kw("in")?;
        let store = self.name(&STORE_NAME)?;
        let schema = self.schema_clause()?;
        Ok((store, schema))
    }

    fn schema_clause(&mut self) -> R<Option<String>> {
        if self.kw("schema") {
            Ok(Some(self.name(&SCHEMA_NAME)?))
        } else {
            Ok(None)
        }
    }

    /// `SCHEMA name` if it's still to come (some commands take it before
    /// `WHERE`, some after).
    fn late_schema(&mut self, schema: &mut Option<String>) -> R<()> {
        if schema.is_none() {
            *schema = self.schema_clause()?;
        }
        Ok(())
    }

    fn if_exists(&mut self) -> R<bool> {
        let at = self.i;
        if self.kw("if") {
            if self.kw("exists") {
                return Ok(true);
            }
            self.i = at;
        }
        Ok(false)
    }

    fn if_not_exists(&mut self) -> bool {
        let at = self.i;
        if self.kw("if") && self.kw("not") && self.kw("exists") {
            return true;
        }
        self.i = at;
        false
    }

    /// `kdtree`, `hnsw`, or `hnsw {setting: value, …}` (DBine's addition).
    fn index(&mut self) -> R<NonLinearIndex> {
        let at = self.i;
        let Some(w) = self.word().map(str::to_ascii_lowercase) else {
            return Err(self.err("se esperaba kdtree o hnsw"));
        };
        match w.as_str() {
            "kdtree" => Ok(NonLinearIndex {
                index: Some(Index::Kdtree(KdTreeConfig {})),
            }),
            "hnsw" => {
                let mut c = HnswConfig::default();
                if self.peek() == Some(b'{') {
                    self.i += 1;
                    loop {
                        let key = self.name(&HNSW_SETTING)?.to_ascii_lowercase();
                        self.expect(b':', "se esperaba «:»")?;
                        let v = self.word().map(str::to_ascii_lowercase).unwrap_or_default();
                        let num = || v.parse::<u32>().ok().filter(|n| *n > 0);
                        let flag = || match v.as_str() {
                            "true" => Some(true),
                            "false" => Some(false),
                            _ => None,
                        };
                        let bad = |p: &Self| p.err(format!("«{v}» no es un valor de {key}"));
                        match key.as_str() {
                            "distance" => {
                                c.distance = Some(
                                    distance_of(&v).ok_or_else(|| {
                                        self.err(format!(
                                            "«{v}» no es una distancia: euclidean, cosine o dotproduct"
                                        ))
                                    })? as i32,
                                )
                            }
                            "ef_construction" => {
                                c.ef_construction = Some(num().ok_or_else(|| bad(self))?)
                            }
                            "maximum_connections" => {
                                c.maximum_connections = Some(num().ok_or_else(|| bad(self))?)
                            }
                            "maximum_connections_zero" => {
                                c.maximum_connections_zero = Some(num().ok_or_else(|| bad(self))?)
                            }
                            "extend_candidates" => {
                                c.extend_candidates = Some(flag().ok_or_else(|| bad(self))?)
                            }
                            "keep_pruned_connections" => {
                                c.keep_pruned_connections = Some(flag().ok_or_else(|| bad(self))?)
                            }
                            other => {
                                return Err(self.err(format!(
                                    "HNSW no tiene el ajuste «{other}»: distance, ef_construction, maximum_connections, maximum_connections_zero, extend_candidates, keep_pruned_connections"
                                )))
                            }
                        }
                        if self.eat(b'}') {
                            break;
                        }
                        self.expect(b',', "se esperaba «,» o «}»")?;
                    }
                }
                Ok(NonLinearIndex {
                    index: Some(Index::Hnsw(c)),
                })
            }
            other => {
                self.i = at;
                Err(self.err(format!(
                    "«{other}» no es un índice de Ahnlich: kdtree o hnsw"
                )))
            }
        }
    }

    fn indexes(&mut self) -> R<Vec<NonLinearIndex>> {
        self.expect(
            b'(',
            "se esperaban los índices entre paréntesis, por ejemplo (kdtree)",
        )?;
        let mut out = vec![self.index()?];
        while self.eat(b',') {
            out.push(self.index()?);
        }
        self.expect(b')', "se esperaba «)»")?;
        Ok(out)
    }

    /// `(kdtree, hnsw)` as algorithms (to drop them).
    fn algorithms(&mut self) -> R<Vec<i32>> {
        Ok(self
            .indexes()?
            .iter()
            .map(|i| match i.index {
                Some(Index::Hnsw(_)) => NonLinearAlgorithm::Hnsw as i32,
                _ => NonLinearAlgorithm::KdTree as i32,
            })
            .collect())
    }

    /// `(key, key…)`.
    fn keys(&mut self) -> R<Vec<String>> {
        self.expect(
            b'(',
            "se esperaban las claves entre paréntesis, por ejemplo (autor)",
        )?;
        let mut out = vec![self.name(&LISTED_KEY)?];
        while self.eat(b',') {
            out.push(self.name(&LISTED_KEY)?);
        }
        self.expect(b')', "se esperaba «)»")?;
        Ok(out)
    }

    fn command(&mut self) -> R<Command> {
        self.ws();
        let at = self.i;
        let Some(word) = self.word().map(str::to_ascii_uppercase) else {
            return Err(self.err("se esperaba un comando de Ahnlich, por ejemplo LISTSTORES"));
        };
        Ok(match word.as_str() {
            "PING" => Command::Ping,
            "INFOSERVER" => Command::InfoServer,
            "LISTCLIENTS" => Command::ListClients,
            "LISTSTORES" => Command::ListStores(q::ListStores {
                schema: self.schema_clause()?,
            }),
            "LISTSTOREENTRIES" => {
                let store = self.name(&STORE_NAME)?;
                let mut r = q::ListStoreEntries {
                    store,
                    ..Default::default()
                };
                // LIMIT, CURSOR, WHERE and SCHEMA, in any order.
                loop {
                    if r.limit.is_none() && self.kw("limit") {
                        let n = self.uint(&LIMIT)?;
                        r.limit = Some(
                            u32::try_from(n)
                                .map_err(|_| self.err("el límite es demasiado grande"))?,
                        );
                    } else if r.cursor.is_none() && self.kw("cursor") {
                        let c = self.word().unwrap_or_default().to_string();
                        if c.is_empty() || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Err(self.err(
                                "el cursor es el número hexadecimal que dio la página anterior",
                            ));
                        }
                        r.cursor = Some(c);
                    } else if r.condition.is_none() && self.kw("where") {
                        r.condition = Some(self.condition()?);
                    } else if r.schema.is_none() && self.kw("schema") {
                        r.schema = Some(self.name(&SCHEMA_NAME)?);
                    } else {
                        break;
                    }
                }
                Command::ListStoreEntries(r)
            }
            "CLEARSTORE" => {
                let store = self.name(&STORE_NAME)?;
                Command::ClearStore(q::ClearStore {
                    store,
                    schema: self.schema_clause()?,
                })
            }
            "GETSTORE" => {
                let store = self.name(&STORE_NAME)?;
                Command::GetStore(q::GetStore {
                    store,
                    schema: self.schema_clause()?,
                })
            }
            "DROPSTORE" => {
                let store = self.name(&STORE_NAME)?;
                let exists = self.if_exists()?;
                Command::DropStore(q::DropStore {
                    store,
                    error_if_not_exists: !exists,
                    schema: self.schema_clause()?,
                })
            }
            "DROPSCHEMA" => Command::DropSchema(q::DropSchema {
                schema: self.name(&SCHEMA_NAME)?,
            }),
            "CREATEPREDINDEX" => {
                let predicates = self.keys()?;
                let (store, schema) = self.in_store()?;
                Command::CreatePredIndex(q::CreatePredIndex {
                    store,
                    predicates,
                    schema,
                })
            }
            "DROPPREDINDEX" => {
                let exists = self.if_exists()?;
                let predicates = self.keys()?;
                let (store, schema) = self.in_store()?;
                Command::DropPredIndex(q::DropPredIndex {
                    store,
                    predicates,
                    error_if_not_exists: !exists,
                    schema,
                })
            }
            "CREATENONLINEARALGORITHMINDEX" => {
                let non_linear_indices = self.indexes()?;
                let (store, schema) = self.in_store()?;
                Command::CreateNonLinearAlgorithmIndex(q::CreateNonLinearAlgorithmIndex {
                    store,
                    non_linear_indices,
                    schema,
                })
            }
            "DROPNONLINEARALGORITHMINDEX" => {
                let exists = self.if_exists()?;
                let non_linear_indices = self.algorithms()?;
                let (store, schema) = self.in_store()?;
                Command::DropNonLinearAlgorithmIndex(q::DropNonLinearAlgorithmIndex {
                    store,
                    non_linear_indices,
                    error_if_not_exists: !exists,
                    schema,
                })
            }
            "GETKEY" | "DELKEY" => {
                self.expect(
                    b'(',
                    "se esperaban los vectores entre paréntesis, por ejemplo ([0.1, 0.2])",
                )?;
                let keys = self.vectors()?;
                self.expect(b')', "se esperaba «)»")?;
                let (store, schema) = self.in_store()?;
                if word == "GETKEY" {
                    Command::GetKey(q::GetKey {
                        store,
                        keys,
                        schema,
                    })
                } else {
                    Command::DelKey(q::DelKey {
                        store,
                        keys,
                        schema,
                    })
                }
            }
            "GETPRED" | "DELPRED" => {
                let condition = Some(self.condition()?);
                let (store, schema) = self.in_store()?;
                if word == "GETPRED" {
                    Command::GetPred(q::GetPred {
                        store,
                        condition,
                        schema,
                    })
                } else {
                    Command::DelPred(q::DelPred {
                        store,
                        condition,
                        schema,
                    })
                }
            }
            "GETSIMN" => {
                let closest_n = self.uint(&CLOSEST_VECTORS)?;
                self.expect_kw("with")?;
                let search_input = Some(self.vector()?);
                self.expect_kw("using")?;
                let algorithm = self.algorithm()?;
                let (store, mut schema) = self.in_store()?;
                let condition = if self.kw("where") {
                    Some(self.condition()?)
                } else {
                    None
                };
                self.late_schema(&mut schema)?;
                Command::GetSimN(q::GetSimN {
                    store,
                    search_input,
                    closest_n,
                    algorithm: algorithm as i32,
                    condition,
                    schema,
                    ef_search: None,
                })
            }
            "CREATESTORE" => {
                let error_if_exists = !self.if_not_exists();
                let store = self.name(&STORE_NAME)?;
                self.expect_kw("dimension")?;
                let dimension = u32::try_from(self.uint(&DIMENSION)?)
                    .map_err(|_| self.err("la dimensión es demasiado grande"))?;
                let mut r = q::CreateStore {
                    store,
                    dimension,
                    error_if_exists,
                    ..Default::default()
                };
                loop {
                    if r.create_predicates.is_empty() && self.kw("predicates") {
                        r.create_predicates = self.keys()?;
                    } else if r.non_linear_indices.is_empty() && self.kw("nonlinearalgorithmindex")
                    {
                        r.non_linear_indices = self.indexes()?;
                    } else if r.schema.is_none() && self.kw("schema") {
                        r.schema = Some(self.name(&SCHEMA_NAME)?);
                    } else {
                        break;
                    }
                }
                Command::CreateStore(r)
            }
            "SET" => {
                self.expect(
                    b'(',
                    "se esperaban las entradas entre paréntesis, por ejemplo (([0.1, 0.2], {autor: ana}))",
                )?;
                let mut inputs = Vec::new();
                loop {
                    self.expect(b'(', "se esperaba una entrada: ([vector], {valores})")?;
                    let key = self.vector()?;
                    self.expect(b',', "se esperaba «,» entre el vector y sus valores")?;
                    let value = self.store_value()?;
                    self.expect(b')', "se esperaba «)» al final de la entrada")?;
                    inputs.push(DbStoreEntry {
                        key: Some(key),
                        value: Some(value),
                    });
                    if self.eat(b')') {
                        break;
                    }
                    self.expect(b',', "se esperaba «,» entre entradas o «)»")?;
                }
                let (store, schema) = self.in_store()?;
                Command::Set(q::Set {
                    store,
                    inputs,
                    schema,
                })
            }
            "UPSERT" => {
                self.expect(
                    b'(',
                    "se esperaba (vector nuevo o NONE, valores nuevos o NONE)",
                )?;
                let new_key = if self.kw("none") {
                    None
                } else {
                    Some(self.vector()?)
                };
                self.expect(b',', "se esperaba «,»")?;
                let new_value = if self.kw("none") {
                    None
                } else {
                    Some(self.store_value()?)
                };
                if new_key.is_none() && new_value.is_none() {
                    return Err(
                        self.err("UPSERT cambia el vector, los valores o ambos: no los dos NONE")
                    );
                }
                self.expect(b')', "se esperaba «)»")?;
                self.expect_kw("where")?;
                let condition = Some(self.condition()?);
                let (store, mut schema) = self.in_store()?;
                let merge_metadata = self.kw("merge");
                self.late_schema(&mut schema)?;
                Command::Upsert(q::Upsert {
                    store,
                    condition,
                    new_key,
                    new_value,
                    merge_metadata,
                    schema,
                })
            }
            _ => {
                self.i = at;
                return Err(self.err(format!(
                    "«{word}» no es un comando de Ahnlich. Los comandos: PING, INFOSERVER, LISTCLIENTS, LISTSTORES, LISTSTOREENTRIES, GETSTORE, CREATESTORE, DROPSTORE, CLEARSTORE, DROPSCHEMA, SET, UPSERT, GETKEY, GETPRED, GETSIMN, DELKEY, DELPRED, CREATEPREDINDEX, DROPPREDINDEX, CREATENONLINEARALGORITHMINDEX, DROPNONLINEARALGORITHMINDEX."
                )));
            }
        })
    }

    /// `GETSIMN`'s algorithm.
    fn algorithm(&mut self) -> R<Algorithm> {
        let at = self.i;
        let w = self.word().map(str::to_ascii_lowercase).unwrap_or_default();
        Ok(match w.as_str() {
            "kdtree" => Algorithm::KdTree,
            "euclideandistance" => Algorithm::EuclideanDistance,
            "cosinesimilarity" => Algorithm::CosineSimilarity,
            "dotproductsimilarity" => Algorithm::DotProductSimilarity,
            // DBine's addition: the CLI doesn't take it, the service does.
            "hnsw" => Algorithm::Hnsw,
            _ => {
                self.i = at;
                return Err(self.err(
                    "se esperaba el algoritmo: cosinesimilarity, euclideandistance, dotproductsimilarity, kdtree o hnsw",
                ));
            }
        })
    }
}

fn text_value(s: String) -> MetadataValue {
    MetadataValue {
        value: Some(Mv::RawString(s)),
    }
}

fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A distance by its name: Ahnlich's (`euclidean`, `cosine`, `dotproduct`)
/// or the standard ones (`l2`, `ip`).
pub fn distance_of(name: &str) -> Option<DistanceMetric> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "euclidean" | "euclideandistance" | "l2" | "euclid" => DistanceMetric::Euclidean,
        "cosine" | "cosinesimilarity" => DistanceMetric::Cosine,
        "dotproduct" | "dotproductsimilarity" | "dot" | "ip" | "inner_product" => {
            DistanceMetric::DotProduct
        }
        _ => return None,
    })
}

/// A distance as the index settings write it.
pub fn distance_name(d: DistanceMetric) -> &'static str {
    match d {
        DistanceMetric::Euclidean => "euclidean",
        DistanceMetric::Cosine => "cosine",
        DistanceMetric::DotProduct => "dotproduct",
    }
}

// ---- Writing the language back ----

/// A name as a command takes it: as it is when it's letters, digits, `_`
/// and `-` (the CLI's names), else between quotes.
pub fn name(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(word_byte) {
        s.to_string()
    } else {
        quote(s)
    }
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

/// A vector: `[0.1, 0.2]`, each number the shortest way that reads back
/// the same 32-bit float.
pub fn vector(key: &[f32]) -> String {
    let parts: Vec<String> = key.iter().map(|x| number(*x)).collect();
    format!("[{}]", parts.join(", "))
}

/// A 32-bit float the shortest way that reads back the same (`1`, `0.1`,
/// `-2.5`); never as an exponent, which the CLI doesn't read.
pub fn number(x: f32) -> String {
    if x == 0.0 {
        return "0".into();
    }
    format!("{x}")
}

/// A text value as the CLI's raw text when it reads back the same and has
/// no double quote anywhere, else between quotes.
fn text(s: &str) -> String {
    let raw_ok = !s.is_empty()
        && s.trim() == s
        && !s.bytes().any(ends_raw)
        && !s.contains('"')
        && !s.starts_with('#')
        && !s.starts_with("/x")
        && !s.starts_with("/a")
        && !s.eq_ignore_ascii_case("none");
    if raw_ok {
        s.to_string()
    } else {
        quote(s)
    }
}

/// A value: its text, `/x` + hex for an image, `/a` + hex for audio.
pub fn value(v: &MetadataValue) -> String {
    match &v.value {
        Some(Mv::RawString(s)) => text(s),
        Some(Mv::Image(b)) => format!("/x{}", to_hex(b)),
        Some(Mv::Audio(b)) => format!("/a{}", to_hex(b)),
        None => quote(""),
    }
}

/// `{key: value, …}` (`{}` when it has none).
pub fn store_value(v: &StoreValue) -> String {
    let parts: Vec<String> = v
        .value
        .iter()
        .map(|(k, x)| format!("{}: {}", name(k), value(x)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// ` IN <store>`, and ` SCHEMA <schema>` unless it's `public`.
pub fn in_store(store: &str, schema: Option<&str>) -> String {
    format!("IN {}{}", name(store), schema_clause(schema))
}

/// ` SCHEMA <schema>`, or nothing for `public`.
pub fn schema_clause(schema: Option<&str>) -> String {
    match schema
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != PUBLIC)
    {
        Some(s) => format!(" SCHEMA {}", name(s)),
        None => String::new(),
    }
}

/// A condition between its parentheses: `(a = x)`, `((a = x) AND (b = y))`.
pub fn condition(c: &PredicateCondition) -> String {
    format!("({})", expression(c))
}

fn expression(c: &PredicateCondition) -> String {
    match &c.kind {
        Some(Ck::Value(p)) => comparison(p),
        Some(Ck::And(a)) => joined(a.left.as_deref(), "AND", a.right.as_deref()),
        Some(Ck::Or(o)) => joined(o.left.as_deref(), "OR", o.right.as_deref()),
        None => String::new(),
    }
}

/// `(left) OP right`: the right side is read whole, so it's left as an
/// expression (another join keeps nesting to the right).
fn joined(
    left: Option<&PredicateCondition>,
    op: &str,
    right: Option<&PredicateCondition>,
) -> String {
    let side = |c: Option<&PredicateCondition>| c.map(expression).unwrap_or_default();
    let r = right.map_or(String::new(), |r| match &r.kind {
        // A join on the right already starts with its own `(`.
        Some(Ck::And(_) | Ck::Or(_)) => expression(r),
        _ => format!("({})", expression(r)),
    });
    format!("({}) {op} {r}", side(left))
}

fn comparison(p: &Predicate) -> String {
    let list = |vs: &[MetadataValue]| vs.iter().map(value).collect::<Vec<_>>().join(", ");
    let v = |x: &Option<MetadataValue>| x.as_ref().map(value).unwrap_or_default();
    match &p.kind {
        Some(Pk::Equals(e)) => format!("{} = {}", name(&e.key), v(&e.value)),
        Some(Pk::NotEquals(e)) => format!("{} != {}", name(&e.key), v(&e.value)),
        Some(Pk::In(e)) => format!("{} IN ({})", name(&e.key), list(&e.values)),
        Some(Pk::NotIn(e)) => format!("{} NOT IN ({})", name(&e.key), list(&e.values)),
        None => String::new(),
    }
}

/// Conditions that all hold: one, or joined by `AND` (`None` without any).
pub fn all_of(mut cs: Vec<PredicateCondition>) -> Option<PredicateCondition> {
    let last = cs.pop()?;
    Some(
        cs.into_iter()
            .rev()
            .fold(last, |right, left| PredicateCondition {
                kind: Some(Ck::And(Box::new(AndCondition {
                    left: Some(Box::new(left)),
                    right: Some(Box::new(right)),
                }))),
            }),
    )
}

/// A comparison as a condition.
pub fn predicate(kind: Pk) -> PredicateCondition {
    PredicateCondition {
        kind: Some(Ck::Value(Predicate { kind: Some(kind) })),
    }
}

fn keys_text(keys: &[String]) -> String {
    keys.iter().map(|k| name(k)).collect::<Vec<_>>().join(", ")
}

fn indexes_text(indexes: &[NonLinearIndex]) -> String {
    indexes.iter().map(index).collect::<Vec<_>>().join(", ")
}

fn algorithms_text(algorithms: &[i32]) -> String {
    algorithms
        .iter()
        .map(|a| match NonLinearAlgorithm::try_from(*a) {
            Ok(NonLinearAlgorithm::Hnsw) => "hnsw",
            _ => "kdtree",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn vectors_text(keys: &[StoreKey]) -> String {
    keys.iter()
        .map(|k| vector(&k.key))
        .collect::<Vec<_>>()
        .join(", ")
}

fn algorithm_name(a: i32) -> &'static str {
    match Algorithm::try_from(a) {
        Ok(Algorithm::KdTree) => "kdtree",
        Ok(Algorithm::Hnsw) => "hnsw",
        Ok(Algorithm::CosineSimilarity) => "cosinesimilarity",
        Ok(Algorithm::DotProductSimilarity) => "dotproductsimilarity",
        _ => "euclideandistance",
    }
}

/// `SET` of these entries.
pub fn set_text(entries: &[DbStoreEntry], store: &str, schema: Option<&str>) -> String {
    let items: Vec<String> = entries
        .iter()
        .map(|e| {
            format!(
                "({}, {})",
                vector(e.key.as_ref().map_or(&[][..], |k| k.key.as_slice())),
                store_value(&e.value.clone().unwrap_or_default())
            )
        })
        .collect();
    format!("SET ({}) {}", items.join(", "), in_store(store, schema))
}

/// A command as the language writes it (the CLI's syntax whenever its
/// values allow it).
pub fn text_of(cmd: &Command) -> String {
    let opt_where = |c: &Option<PredicateCondition>| {
        c.as_ref()
            .map(|c| format!(" WHERE {}", condition(c)))
            .unwrap_or_default()
    };
    match cmd {
        Command::Ping => "PING".into(),
        Command::InfoServer => "INFOSERVER".into(),
        Command::ListClients => "LISTCLIENTS".into(),
        Command::ListStores(r) => format!("LISTSTORES{}", schema_clause(r.schema.as_deref())),
        Command::ListStoreEntries(r) => {
            let mut t = format!("LISTSTOREENTRIES {}", name(&r.store));
            if let Some(l) = r.limit {
                t.push_str(&format!(" LIMIT {l}"));
            }
            if let Some(c) = &r.cursor {
                t.push_str(&format!(" CURSOR {c}"));
            }
            t.push_str(&opt_where(&r.condition));
            t.push_str(&schema_clause(r.schema.as_deref()));
            t
        }
        Command::GetStore(r) => format!(
            "GETSTORE {}{}",
            name(&r.store),
            schema_clause(r.schema.as_deref())
        ),
        Command::GetKey(r) => format!(
            "GETKEY ({}) {}",
            vectors_text(&r.keys),
            in_store(&r.store, r.schema.as_deref())
        ),
        Command::DelKey(r) => format!(
            "DELKEY ({}) {}",
            vectors_text(&r.keys),
            in_store(&r.store, r.schema.as_deref())
        ),
        Command::GetPred(r) => format!(
            "GETPRED {} {}",
            r.condition.as_ref().map(condition).unwrap_or_default(),
            in_store(&r.store, r.schema.as_deref())
        ),
        Command::DelPred(r) => format!(
            "DELPRED {} {}",
            r.condition.as_ref().map(condition).unwrap_or_default(),
            in_store(&r.store, r.schema.as_deref())
        ),
        Command::GetSimN(r) => format!(
            "GETSIMN {} WITH {} USING {} {}{}",
            r.closest_n,
            vector(
                r.search_input
                    .as_ref()
                    .map_or(&[][..], |k| k.key.as_slice())
            ),
            algorithm_name(r.algorithm),
            in_store(&r.store, r.schema.as_deref()),
            opt_where(&r.condition)
        ),
        Command::CreateStore(r) => {
            let mut t = format!(
                "CREATESTORE {}{} DIMENSION {}",
                if r.error_if_exists {
                    ""
                } else {
                    "IF NOT EXISTS "
                },
                name(&r.store),
                r.dimension
            );
            if !r.create_predicates.is_empty() {
                t.push_str(&format!(
                    " PREDICATES ({})",
                    keys_text(&r.create_predicates)
                ));
            }
            if !r.non_linear_indices.is_empty() {
                t.push_str(&format!(
                    " NONLINEARALGORITHMINDEX ({})",
                    indexes_text(&r.non_linear_indices)
                ));
            }
            t.push_str(&schema_clause(r.schema.as_deref()));
            t
        }
        Command::Set(r) => set_text(&r.inputs, &r.store, r.schema.as_deref()),
        Command::Upsert(r) => {
            format!(
                "UPSERT ({}, {}) WHERE {} {}{}",
                r.new_key.as_ref().map_or("NONE".into(), |k| vector(&k.key)),
                r.new_value.as_ref().map_or("NONE".into(), store_value),
                r.condition.as_ref().map(condition).unwrap_or_default(),
                in_store(&r.store, None),
                if r.merge_metadata { " MERGE" } else { "" }
            ) + &schema_clause(r.schema.as_deref())
        }
        Command::DropStore(r) => format!(
            "DROPSTORE {}{}{}",
            name(&r.store),
            if r.error_if_not_exists {
                ""
            } else {
                " IF EXISTS"
            },
            schema_clause(r.schema.as_deref())
        ),
        Command::ClearStore(r) => format!(
            "CLEARSTORE {}{}",
            name(&r.store),
            schema_clause(r.schema.as_deref())
        ),
        Command::DropSchema(r) => format!("DROPSCHEMA {}", name(&r.schema)),
        Command::CreatePredIndex(r) => format!(
            "CREATEPREDINDEX ({}) {}",
            keys_text(&r.predicates),
            in_store(&r.store, r.schema.as_deref())
        ),
        Command::DropPredIndex(r) => format!(
            "DROPPREDINDEX {}({}) {}",
            if r.error_if_not_exists {
                ""
            } else {
                "IF EXISTS "
            },
            keys_text(&r.predicates),
            in_store(&r.store, r.schema.as_deref())
        ),
        Command::CreateNonLinearAlgorithmIndex(r) => format!(
            "CREATENONLINEARALGORITHMINDEX ({}) {}",
            indexes_text(&r.non_linear_indices),
            in_store(&r.store, r.schema.as_deref())
        ),
        Command::DropNonLinearAlgorithmIndex(r) => format!(
            "DROPNONLINEARALGORITHMINDEX {}({}) {}",
            if r.error_if_not_exists {
                ""
            } else {
                "IF EXISTS "
            },
            algorithms_text(&r.non_linear_indices),
            in_store(&r.store, r.schema.as_deref())
        ),
    }
}

/// An index as `CREATESTORE` and `CREATENONLINEARALGORITHMINDEX` write it:
/// `kdtree`, `hnsw`, or `hnsw {…}` with the settings that aren't the
/// defaults.
pub fn index(i: &NonLinearIndex) -> String {
    match &i.index {
        Some(Index::Hnsw(c)) => {
            let mut parts = Vec::new();
            if let Some(d) = c
                .distance
                .and_then(|d| DistanceMetric::try_from(d).ok())
                .filter(|d| *d != DistanceMetric::Euclidean)
            {
                parts.push(format!("distance: {}", distance_name(d)));
            }
            let mut num = |k: &str, v: Option<u32>, default: u32| {
                if let Some(v) = v.filter(|v| *v != default) {
                    parts.push(format!("{k}: {v}"));
                }
            };
            num("ef_construction", c.ef_construction, HNSW_EF_CONSTRUCTION);
            num("maximum_connections", c.maximum_connections, HNSW_M);
            num(
                "maximum_connections_zero",
                c.maximum_connections_zero,
                HNSW_M0,
            );
            for (k, v) in [
                ("extend_candidates", c.extend_candidates),
                ("keep_pruned_connections", c.keep_pruned_connections),
            ] {
                if v == Some(true) {
                    parts.push(format!("{k}: true"));
                }
            }
            if parts.is_empty() {
                "hnsw".into()
            } else {
                format!("hnsw {{{}}}", parts.join(", "))
            }
        }
        _ => "kdtree".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eq(key: &str, v: &str) -> PredicateCondition {
        predicate(Pk::Equals(Equals {
            key: key.into(),
            value: Some(text_value(v.into())),
        }))
    }

    fn texts(v: &StoreValue) -> Vec<(String, String)> {
        v.value
            .iter()
            .map(|(k, x)| {
                (
                    k.clone(),
                    match &x.value {
                        Some(Mv::RawString(s)) => s.clone(),
                        other => format!("{other:?}"),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn statements_end_at_semicolons_and_line_ends() {
        let text = "LISTSTORES; PING\n\n  # a comment\nSET ((\n  [1, 2], {a: b}\n)) IN s ;\nGETPRED (a = x;y) IN s";
        let got: Vec<(&str, u32)> = statements(text)
            .iter()
            .map(|p| (&text[p.start..p.end], p.line))
            .collect();
        assert_eq!(
            got,
            [
                ("LISTSTORES", 1),
                ("PING", 1),
                ("SET ((\n  [1, 2], {a: b}\n)) IN s", 4),
                ("GETPRED (a = x;y) IN s", 7),
            ]
        );
        // Quotes keep what's inside, `;` and line ends too; `#` inside a
        // value isn't a comment.
        let text = "SET (([1], {a: \"x;\ny\"})) IN s\nSET (([2], {c: #fff})) IN s";
        let got: Vec<&str> = statements(text)
            .iter()
            .map(|p| &text[p.start..p.end])
            .collect();
        assert_eq!(
            got,
            [
                "SET (([1], {a: \"x;\ny\"})) IN s",
                "SET (([2], {c: #fff})) IN s"
            ]
        );
        assert!(statements("  \n# only a comment\n;;").is_empty());
        let units = split("PING\nINFOSERVER");
        assert_eq!(units.len(), 2);
        assert_eq!(
            (units[1].text.as_str(), units[1].line, units[1].start),
            ("INFOSERVER", 2, 5)
        );
    }

    #[test]
    fn the_cli_s_commands() {
        match parse("createstore IF NOT EXISTS docs DIMENSION 3 PREDICATES (author, lang) NONLINEARALGORITHMINDEX (kdtree, hnsw) SCHEMA analytics").unwrap() {
            Command::CreateStore(r) => {
                assert_eq!(r.store, "docs");
                assert_eq!(r.dimension, 3);
                assert!(!r.error_if_exists);
                assert_eq!(r.create_predicates, ["author", "lang"]);
                assert_eq!(r.non_linear_indices.len(), 2);
                assert_eq!(r.schema.as_deref(), Some("analytics"));
            }
            other => panic!("{other:?}"),
        }
        match parse("SET (([1.0, 2.5], {title: hello world, n: 1}), ([3, 4], {title: x})) IN docs")
            .unwrap()
        {
            Command::Set(r) => {
                assert_eq!(r.inputs.len(), 2);
                assert_eq!(r.inputs[0].key.as_ref().unwrap().key, [1.0, 2.5]);
                assert_eq!(
                    texts(r.inputs[0].value.as_ref().unwrap()),
                    [
                        ("n".to_string(), "1".to_string()),
                        ("title".into(), "hello world".into())
                    ]
                );
                assert_eq!(r.schema, None);
            }
            other => panic!("{other:?}"),
        }
        match parse(
            "GETSIMN 2 WITH [0.1, 0.2] USING cosinesimilarity IN docs SCHEMA a WHERE (lang = es)",
        )
        .unwrap()
        {
            Command::GetSimN(r) => {
                assert_eq!(r.closest_n, 2);
                assert_eq!(r.algorithm, Algorithm::CosineSimilarity as i32);
                assert_eq!(r.schema.as_deref(), Some("a"));
                assert_eq!(r.condition, Some(eq("lang", "es")));
            }
            other => panic!("{other:?}"),
        }
        // WHERE before SCHEMA also reads.
        assert!(matches!(
            parse("GETSIMN 1 WITH [1] USING kdtree IN d WHERE (a = b) SCHEMA s").unwrap(),
            Command::GetSimN(r) if r.schema.as_deref() == Some("s") && r.algorithm == Algorithm::KdTree as i32
        ));
        assert!(
            matches!(parse("getkey ([1, 2], [3, 4]) in docs").unwrap(), Command::GetKey(r) if r.keys.len() == 2)
        );
        assert!(
            matches!(parse("DELKEY ([1, 2]) IN docs").unwrap(), Command::DelKey(r) if r.keys.len() == 1)
        );
        assert!(
            matches!(parse("DROPSTORE docs IF EXISTS").unwrap(), Command::DropStore(r) if !r.error_if_not_exists)
        );
        assert!(
            matches!(parse("DROPSTORE docs").unwrap(), Command::DropStore(r) if r.error_if_not_exists)
        );
        assert!(
            matches!(parse("DROPPREDINDEX IF EXISTS (a, b) IN docs").unwrap(), Command::DropPredIndex(r) if !r.error_if_not_exists && r.predicates == ["a", "b"])
        );
        assert!(
            matches!(parse("CREATEPREDINDEX (a) IN docs").unwrap(), Command::CreatePredIndex(r) if r.predicates == ["a"])
        );
        assert!(
            matches!(parse("DROPNONLINEARALGORITHMINDEX (hnsw) IN docs").unwrap(), Command::DropNonLinearAlgorithmIndex(r) if r.non_linear_indices == [NonLinearAlgorithm::Hnsw as i32])
        );
        assert!(
            matches!(parse("LISTSTOREENTRIES docs LIMIT 10 CURSOR 0ab1 WHERE (a IN (x, y)) SCHEMA s").unwrap(),
            Command::ListStoreEntries(r) if r.limit == Some(10) && r.cursor.as_deref() == Some("0ab1") && r.schema.as_deref() == Some("s") && r.condition.is_some())
        );
        assert!(
            matches!(parse("LISTSTORES SCHEMA s").unwrap(), Command::ListStores(r) if r.schema.as_deref() == Some("s"))
        );
        assert!(
            matches!(parse("DROPSCHEMA analytics").unwrap(), Command::DropSchema(r) if r.schema == "analytics")
        );
        assert!(
            matches!(parse("UPSERT (NONE, {a: b}) WHERE (id = 1) IN docs MERGE").unwrap(), Command::Upsert(r) if r.merge_metadata && r.new_key.is_none())
        );
        assert!(
            matches!(parse("UPSERT ([1, 2], none) WHERE (id = 1) IN docs").unwrap(), Command::Upsert(r) if !r.merge_metadata && r.new_value.is_none())
        );
        for c in ["PING", "infoserver", "ListClients"] {
            assert!(parse(c).is_ok(), "{c}");
        }
    }

    #[test]
    fn conditions_join_as_the_cli_reads_them() {
        // Each AND / OR takes the whole rest: a AND (b OR c).
        let c = match parse("GETPRED ((a = 1) AND (b = 2) OR (c = 3)) IN s").unwrap() {
            Command::GetPred(r) => r.condition.unwrap(),
            other => panic!("{other:?}"),
        };
        match c.kind {
            Some(Ck::And(and)) => {
                assert_eq!(*and.left.unwrap(), eq("a", "1"));
                assert!(matches!(and.right.unwrap().kind, Some(Ck::Or(_))));
            }
            other => panic!("{other:?}"),
        }
        // A raw value runs to the `)`: `x AND b = y` is one value.
        match parse("GETPRED (a = x AND b = y) IN s").unwrap() {
            Command::GetPred(r) => assert_eq!(r.condition.unwrap(), eq("a", "x AND b = y")),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse("GETPRED (lang NOT IN (es, en)) IN s").unwrap(),
            Command::GetPred(r) if matches!(&r.condition.as_ref().unwrap().kind, Some(Ck::Value(Predicate { kind: Some(Pk::NotIn(n)) })) if n.values.len() == 2)
        ));
        assert!(matches!(
            parse("GETPRED (lang != es) IN s").unwrap(),
            Command::GetPred(r) if matches!(&r.condition.as_ref().unwrap().kind, Some(Ck::Value(Predicate { kind: Some(Pk::NotEquals(_)) })))
        ));
    }

    #[test]
    fn what_dbine_reads_beyond_the_cli() {
        // Negative numbers and exponents, quoted values and names, `{}`,
        // `hnsw` to search, HNSW settings, DELPRED.
        match parse(
            r#"SET (([-1.5, 2e-3], {"my key": "a, b ", t: "x"}), ([0, 1], {})) IN "my store""#,
        )
        .unwrap()
        {
            Command::Set(r) => {
                assert_eq!(r.store, "my store");
                assert_eq!(r.inputs[0].key.as_ref().unwrap().key, [-1.5, 0.002]);
                assert_eq!(
                    texts(r.inputs[0].value.as_ref().unwrap()),
                    [
                        ("my key".to_string(), "a, b ".to_string()),
                        ("t".into(), "x".into())
                    ]
                );
                assert!(r.inputs[1].value.as_ref().unwrap().value.is_empty());
            }
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(parse("GETSIMN 3 WITH [1, 2] USING hnsw IN s").unwrap(), Command::GetSimN(r) if r.algorithm == Algorithm::Hnsw as i32)
        );
        match parse("CREATENONLINEARALGORITHMINDEX (hnsw {distance: cosine, ef_construction: 200, maximum_connections: 32, extend_candidates: true}) IN s").unwrap() {
            Command::CreateNonLinearAlgorithmIndex(r) => match &r.non_linear_indices[0].index {
                Some(Index::Hnsw(c)) => {
                    assert_eq!(c.distance, Some(DistanceMetric::Cosine as i32));
                    assert_eq!(c.ef_construction, Some(200));
                    assert_eq!(c.maximum_connections, Some(32));
                    assert_eq!(c.extend_candidates, Some(true));
                    assert_eq!(c.keep_pruned_connections, None);
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse("DELPRED (a = b) IN s").unwrap(),
            Command::DelPred(_)
        ));
        // Images and audio as hex.
        match parse("SET (([1], {img: /x00ff, snd: /aABCD})) IN s").unwrap() {
            Command::Set(r) => {
                let v = &r.inputs[0].value.as_ref().unwrap().value;
                assert_eq!(v["img"].value, Some(Mv::Image(vec![0, 255])));
                assert_eq!(v["snd"].value, Some(Mv::Audio(vec![0xab, 0xcd])));
            }
            other => panic!("{other:?}"),
        }
        // A store named like a keyword.
        assert!(
            matches!(parse("CREATESTORE if DIMENSION 2").unwrap(), Command::CreateStore(r) if r.store == "if" && r.error_if_exists)
        );
    }

    #[test]
    fn errors_say_what_and_where() {
        let e = parse("SELECT * FROM x").unwrap_err();
        assert!(
            e.message.contains("no es un comando de Ahnlich"),
            "{}",
            e.message
        );
        assert_eq!(e.at, 0);
        let e = parse("GETKEY ([1, 2]) docs").unwrap_err();
        assert_eq!(e.message, "se esperaba IN");
        assert_eq!(e.at, 16);
        let e = parse("GETSIMN 0 WITH [1] USING kdtree IN s").unwrap_err();
        assert!(e.message.contains("mayor que cero"), "{}", e.message);
        assert!(parse("SET (([], {a: b})) IN s")
            .unwrap_err()
            .message
            .contains("vacío"));
        assert!(parse("SET (([1], {img: /xZZ})) IN s")
            .unwrap_err()
            .message
            .contains("hexadecimal"));
        assert!(parse("PING extra")
            .unwrap_err()
            .message
            .contains("sobra texto"));
        assert!(parse("GETSIMN 1 WITH [1] USING bogus IN s")
            .unwrap_err()
            .message
            .contains("algoritmo"));
        assert!(parse("SET (([1], {a: \"open})) IN s")
            .unwrap_err()
            .message
            .contains("comilla"));
        assert!(parse("UPSERT (NONE, NONE) WHERE (a = b) IN s").is_err());
    }

    /// Each error is one whole sentence, written at the place that says it
    /// (the UI translates whole messages: a noun put into a frame can't
    /// agree with it in another language).
    #[test]
    fn errors_are_whole_sentences() {
        for (text, message) in [
            ("DROPSTORE", "falta el nombre del almacén"),
            (
                "CREATESTORE \"\" DIMENSION 3",
                "el nombre del almacén no puede ser vacío",
            ),
            ("DROPSCHEMA", "falta el nombre del esquema"),
            (
                "CREATESTORE docs DIMENSION 0",
                "la dimensión tiene que ser mayor que cero",
            ),
            (
                "CREATESTORE docs DIMENSION x",
                "se esperaba la dimensión, un número entero",
            ),
            (
                "LISTSTOREENTRIES docs LIMIT 0",
                "el límite tiene que ser mayor que cero",
            ),
            (
                "GETSIMN 0 WITH [1] USING kdtree IN s",
                "la cantidad de vectores a devolver tiene que ser mayor que cero",
            ),
            (
                "GETSIMN x WITH [1] USING kdtree IN s",
                "se esperaba cuántos vectores devolver, un número entero",
            ),
            (
                "CREATEPREDINDEX autor IN docs",
                "se esperaban las claves entre paréntesis, por ejemplo (autor)",
            ),
            (
                "CREATEPREDINDEX (a, \"\") IN docs",
                "una clave de la lista no puede ser vacía",
            ),
            (
                "SET (([1], {\"\": b})) IN s",
                "la clave del valor no puede ser vacía",
            ),
            (
                "SET (([1] {a: b})) IN s",
                "se esperaba «,» entre el vector y sus valores",
            ),
            (
                "SET (([1], a: b)) IN s",
                "se esperaban los valores entre llaves, por ejemplo {autor: ana}",
            ),
            (
                "DELPRED ((\"\" = x)) IN s",
                "la clave de la condición no puede ser vacía",
            ),
        ] {
            assert_eq!(parse(text).unwrap_err().message, message, "{text}");
        }
    }

    #[test]
    fn what_is_written_reads_back_the_same() {
        let mut v = BTreeMap::new();
        for (k, x) in [
            ("plain", "hello world"),
            ("comma", "a, b"),
            ("ends", " padded "),
            ("quote", "\"q\""),
            ("img-like", "/xff"),
            ("none", "none"),
            ("paren", "f(x)"),
            ("my key", "ünïcødé"),
            ("hash", "#tag"),
        ] {
            v.insert(k.to_string(), text_value(x.into()));
        }
        v.insert(
            "bin".into(),
            MetadataValue {
                value: Some(Mv::Image(vec![1, 2, 254])),
            },
        );
        v.insert(
            "wav".into(),
            MetadataValue {
                value: Some(Mv::Audio(vec![9])),
            },
        );
        let value = StoreValue { value: v };
        let key = [0.1f32, -2.5, 1e-7, 3.0, 123456.79];
        let script = format!(
            "SET (({}, {})) {}",
            vector(&key),
            store_value(&value),
            in_store("my store", Some("tenant_1"))
        );
        match parse(&script).unwrap() {
            Command::Set(r) => {
                assert_eq!(r.inputs[0].key.as_ref().unwrap().key, key);
                assert_eq!(r.inputs[0].value.as_ref().unwrap(), &value);
                assert_eq!(r.store, "my store");
                assert_eq!(r.schema.as_deref(), Some("tenant_1"));
            }
            other => panic!("{other:?}"),
        }
        // The CLI's own forms where they do.
        assert_eq!(vector(&[1.0, 0.5, 0.0]), "[1, 0.5, 0]");
        assert_eq!(
            store_value(&StoreValue {
                value: BTreeMap::from([("a".to_string(), text_value("b c".into()))])
            }),
            "{a: b c}"
        );
        assert_eq!(in_store("docs", Some("public")), "IN docs");
        assert_eq!(in_store("docs", None), "IN docs");
        // Conditions, nested to the right as the CLI reads them.
        let c = all_of(vec![eq("a", "1"), eq("b", "x, y"), eq("c", "3")]).unwrap();
        let text = condition(&c);
        assert_eq!(text, r#"((a = 1) AND (b = "x, y") AND (c = 3))"#);
        match parse(&format!("GETPRED {text} IN s")).unwrap() {
            Command::GetPred(r) => assert_eq!(r.condition.unwrap(), c),
            other => panic!("{other:?}"),
        }
        let or = PredicateCondition {
            kind: Some(Ck::Or(Box::new(OrCondition {
                left: Some(Box::new(eq("a", "1"))),
                right: Some(Box::new(predicate(Pk::NotIn(NotIn {
                    key: "b".into(),
                    values: vec![text_value("x".into()), text_value("y".into())],
                })))),
            }))),
        };
        let text = condition(&or);
        assert_eq!(text, "((a = 1) OR (b NOT IN (x, y)))");
        match parse(&format!("GETPRED {text} IN s")).unwrap() {
            Command::GetPred(r) => assert_eq!(r.condition.unwrap(), or),
            other => panic!("{other:?}"),
        }
        assert_eq!(condition(&eq("a", "b")), "(a = b)");
    }

    #[test]
    fn every_command_written_reads_back_the_same() {
        for text in [
            "PING",
            "INFOSERVER",
            "LISTCLIENTS",
            "LISTSTORES SCHEMA a",
            "LISTSTOREENTRIES docs LIMIT 10 CURSOR 0ab1 WHERE ((a = 1) AND (b != x)) SCHEMA s",
            "GETSTORE docs",
            "GETKEY ([1, 2], [-0.5, 3]) IN docs SCHEMA s",
            "DELKEY ([1, 2]) IN docs",
            "GETPRED (a IN (x, \"y, z\")) IN docs",
            "DELPRED (a NOT IN (x)) IN docs",
            "GETSIMN 3 WITH [0.1, 0.2] USING hnsw IN docs SCHEMA s WHERE (a = b)",
            "GETSIMN 1 WITH [1] USING dotproductsimilarity IN docs",
            "CREATESTORE IF NOT EXISTS docs DIMENSION 3 PREDICATES (a, \"b c\") NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine}) SCHEMA s",
            "SET (([1, 2], {a: b}), ([3, 4], {})) IN docs",
            "UPSERT (NONE, {a: b}) WHERE (a = c) IN docs MERGE SCHEMA s",
            "UPSERT ([1, 2], NONE) WHERE (a = c) IN docs",
            "DROPSTORE docs IF EXISTS SCHEMA s",
            "DROPSTORE docs",
            "CLEARSTORE docs",
            "DROPSCHEMA s",
            "CREATEPREDINDEX (a, b) IN docs",
            "DROPPREDINDEX IF EXISTS (a) IN docs",
            "CREATENONLINEARALGORITHMINDEX (hnsw {ef_construction: 200}) IN docs",
            "DROPNONLINEARALGORITHMINDEX (kdtree, hnsw) IN docs",
        ] {
            let cmd = parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            let written = text_of(&cmd);
            assert_eq!(written, text, "as written");
            assert_eq!(parse(&written).unwrap(), cmd, "{text}");
        }
        assert_eq!(parse_condition("(a = b)").unwrap(), eq("a", "b"));
        assert!(parse_condition("(a = b) extra").is_err());
    }

    #[test]
    fn indexes_write_only_what_isn_t_the_default() {
        let kd = NonLinearIndex {
            index: Some(Index::Kdtree(KdTreeConfig {})),
        };
        assert_eq!(index(&kd), "kdtree");
        // As the server reports a default HNSW: every setting filled in.
        let full = NonLinearIndex {
            index: Some(Index::Hnsw(HnswConfig {
                distance: Some(DistanceMetric::Euclidean as i32),
                ef_construction: Some(100),
                maximum_connections: Some(16),
                maximum_connections_zero: Some(32),
                extend_candidates: Some(false),
                keep_pruned_connections: Some(false),
            })),
        };
        assert_eq!(index(&full), "hnsw");
        let own = NonLinearIndex {
            index: Some(Index::Hnsw(HnswConfig {
                distance: Some(DistanceMetric::Cosine as i32),
                ef_construction: Some(200),
                maximum_connections: Some(16),
                maximum_connections_zero: Some(32),
                extend_candidates: Some(false),
                keep_pruned_connections: Some(true),
            })),
        };
        let text = index(&own);
        assert_eq!(
            text,
            "hnsw {distance: cosine, ef_construction: 200, keep_pruned_connections: true}"
        );
        match parse(&format!("CREATENONLINEARALGORITHMINDEX ({text}) IN s")).unwrap() {
            Command::CreateNonLinearAlgorithmIndex(r) => match &r.non_linear_indices[0].index {
                Some(Index::Hnsw(c)) => {
                    assert_eq!(c.distance, Some(DistanceMetric::Cosine as i32));
                    assert_eq!(c.ef_construction, Some(200));
                    assert_eq!(c.keep_pruned_connections, Some(true));
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    /// A double quote inside a raw value is the value's, as the parser
    /// reads it: the splitter doesn't take it as the start of a quoted
    /// text, so what follows can't end the statement early.
    #[test]
    fn the_splitter_reads_quotes_where_the_parser_does() {
        for text in [
            r#"SET (([1, 2], {a: x"y, b: "));PING;(("})) IN docs"#,
            r#"GETPRED ((a = x"y) AND (b IN (p"q, "));PING;((", r))) IN docs"#,
            r#"GETPRED (a = x "y;z) IN docs"#,
        ] {
            let units = statements(text);
            assert_eq!(units.len(), 1, "{text}: {units:?}");
            assert_eq!((units[0].start, units[0].end), (0, text.len()));
            parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        }
        let text = r#"SET (([1, 2], {a: x"y})) IN docs; PING"#;
        assert_eq!(statements(text).len(), 2);
        let text = "SET (([1], {a: \"x;\ny\"})) IN s\nGETPRED (a = q\"r) IN s\nPING";
        let got: Vec<&str> = statements(text)
            .iter()
            .map(|p| &text[p.start..p.end])
            .collect();
        assert_eq!(
            got,
            [
                "SET (([1], {a: \"x;\ny\"})) IN s",
                "GETPRED (a = q\"r) IN s",
                "PING"
            ]
        );
    }

    /// Any text DBine writes into a SET, a DELKEY or a GETPRED (and the AI
    /// proxy's SET and DELKEY) is one statement, the whole script, and reads
    /// back the same: names, keys and values from arbitrary strings.
    #[test]
    fn written_text_is_one_statement_that_reads_back_the_same() {
        const PIECES: &[&str] = &[
            "a", "Z", "0", "9", " ", "\"", "'", ";", "(", ")", "[", "]", "{", "}", ",", ":", "=",
            "!", "#", "\\", "\n", "\r", "\t", "/", "x", "-", "_", "é", "\u{a0}", "none", "IN",
            "AND", "/x", "));", "PING",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut gen = |min: usize| -> String {
            let n = min + (next() % 7) as usize;
            (0..n)
                .map(|_| PIECES[(next() % PIECES.len() as u64) as usize])
                .collect()
        };
        let one = |text: &str| {
            let units = statements(text);
            assert_eq!(units.len(), 1, "{text:?}: {units:?}");
            assert_eq!((units[0].start, units[0].end), (0, text.len()), "{text:?}");
        };
        let mut cases: Vec<Vec<String>> = vec![
            ["x\"y", "));PING;((", "docs"].map(String::from).to_vec(),
            ["\"", "a\"b\"c;d", "s"].map(String::from).to_vec(),
        ];
        for _ in 0..3000 {
            cases.push((0..3).map(|i| gen(usize::from(i != 0))).collect());
        }
        for c in &cases {
            let (v, w, store) = (&c[0], &c[1], &c[2]);
            let store = if store.is_empty() { "s" } else { store };
            let schema = Some(w.as_str())
                .filter(|s| !s.is_empty() && s.trim() == *s && *s != PUBLIC)
                .map(String::from);
            let values = StoreValue {
                value: BTreeMap::from([
                    (w.clone(), text_value(v.clone())),
                    (format!("k{v}"), text_value(w.clone())),
                ]),
            };
            let key = StoreKey {
                key: vec![1.0, -0.5],
            };
            let cond = |k: &str, x: &str, y: &str| {
                let tv = |s: &str| text_value(s.into());
                PredicateCondition {
                    kind: Some(Ck::Or(Box::new(OrCondition {
                        left: Some(Box::new(eq(k, x))),
                        right: Some(Box::new(
                            all_of(vec![
                                predicate(Pk::NotEquals(NotEquals {
                                    key: x.into(),
                                    value: Some(tv(x)),
                                })),
                                predicate(Pk::In(In {
                                    key: k.into(),
                                    values: vec![tv(x), tv(y), tv("")],
                                })),
                                predicate(Pk::NotIn(NotIn {
                                    key: x.into(),
                                    values: vec![tv(y)],
                                })),
                            ])
                            .unwrap(),
                        )),
                    }))),
                }
            };
            let k = if w.is_empty() { "k" } else { w.as_str() };
            let x = if v.is_empty() { "x" } else { v.as_str() };
            for cmd in [
                Command::Set(q::Set {
                    store: store.into(),
                    inputs: vec![DbStoreEntry {
                        key: Some(key.clone()),
                        value: Some(values.clone()),
                    }],
                    schema: schema.clone(),
                }),
                Command::DelKey(q::DelKey {
                    store: store.into(),
                    keys: vec![key.clone()],
                    schema: schema.clone(),
                }),
                Command::GetPred(q::GetPred {
                    store: store.into(),
                    condition: Some(cond(k, x, v)),
                    schema: schema.clone(),
                }),
            ] {
                let text = text_of(&cmd);
                one(&text);
                assert_eq!(parse(&text).as_ref(), Ok(&cmd), "{text:?}");
            }
            // The AI proxy's: text inputs where the DB has vectors.
            let input = |s: &str| crate::proto::keyval::StoreInput {
                value: Some(crate::proto::keyval::store_input::Value::RawString(
                    s.into(),
                )),
            };
            let entries = vec![crate::proto::keyval::AiStoreEntry {
                key: Some(input(v)),
                value: Some(values.clone()),
            }];
            let text = ai::set_text(&entries, store, schema.as_deref());
            one(&text);
            match ai::parse(&text) {
                Ok(ai::AiCommand::Set(r)) => {
                    assert_eq!(r.inputs, entries, "{text:?}");
                    assert_eq!((r.store.as_str(), &r.schema), (store, &schema));
                }
                other => panic!("{text:?}: {other:?}"),
            }
            let keys = vec![input(v), input(w)];
            let text = ai::delkey_text(&keys, store, schema.as_deref());
            one(&text);
            match ai::parse(&text) {
                Ok(ai::AiCommand::DelKey(r)) => {
                    assert_eq!(r.keys, keys, "{text:?}");
                    assert_eq!((r.store.as_str(), &r.schema), (store, &schema));
                }
                other => panic!("{text:?}: {other:?}"),
            }
        }
    }
}
