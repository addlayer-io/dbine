//! "Buscar en la base" › Datos: a value in the data of every table
//! ([`crate::Session::search_values`], docs/search.md).
//!
//! The app searches one table per call. A driver with a search of its own
//! answers [`crate::Session::search_values`]; for the others the app runs
//! the generic SQL statement or, on engines without plain SQL, one filtered
//! browse per column. The rules here say which columns a value can be in
//! ([`candidates`]) and check a cell in DBine ([`value_matches`]), so every
//! path finds the same hits.

use crate::model::{ObjectRef, ResultColumn, StatementResult};
use crate::params::ParamValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

pub mod by_filter;
pub mod sql;

/// What a column holds, as far as a searched value goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    #[default]
    Text,
    Number,
    Date,
    Uuid,
    Json,
    /// A kind a newer app or host knows; searched as text.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueMatch {
    Exact,
    #[default]
    Contains,
    StartsWith,
    /// A mode a newer app knows.
    #[serde(other)]
    Other,
}

impl ValueMatch {
    /// `Other` (a newer app's mode) reads as `Contains`.
    pub fn effective(self) -> ValueMatch {
        match self {
            ValueMatch::Other => ValueMatch::Contains,
            m => m,
        }
    }
}

/// A column the value is searched in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ValueColumn {
    /// The column; a dotted name (`doc.city`) is a field inside a column's
    /// JSON on engines that list nested fields.
    pub name: String,
    #[serde(default)]
    pub data_type: String,
    #[serde(default)]
    pub kind: ValueKind,
}

/// One table's search (or, with `table == None`, a key-value engine's keys).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ValueSearch {
    /// The table, collection or index; `None`: the whole database at once
    /// (engines with key search: their keys' values).
    #[serde(default)]
    pub table: Option<ObjectRef>,
    /// The candidate columns, chosen by [`candidates`].
    #[serde(default)]
    pub columns: Vec<ValueColumn>,
    /// The table's primary key, returned with each hit.
    #[serde(default)]
    pub key_columns: Vec<String>,
    pub value: String,
    #[serde(default)]
    pub mode: ValueMatch,
    #[serde(default)]
    pub case_sensitive: bool,
    /// Rows (hits for a keyspace) at most; 0: [`DEFAULT_LIMIT`]. Read it
    /// through [`ValueSearch::row_limit`], which bounds it.
    #[serde(default)]
    pub limit: u32,
    /// Key-value engines: the keys to look at, as their key search takes it; empty: all.
    #[serde(default)]
    pub key_pattern: String,
    /// Engines that scan by themselves stop at it and answer what they
    /// found (`timed_out`); 0: [`DEFAULT_TIME_LIMIT`]. Read it through
    /// [`ValueSearch::time_limit`], which bounds it.
    #[serde(default)]
    pub time_limit_ms: u64,
}

impl ValueSearch {
    /// [`ValueSearch::limit`] within `1..=`[`MAX_LIMIT`], [`DEFAULT_LIMIT`]
    /// when it is 0. A remote client calls `search_values` directly, so the
    /// bound is here and not only in the app's command.
    pub fn row_limit(&self) -> u32 {
        match self.limit {
            0 => DEFAULT_LIMIT,
            n => n.min(MAX_LIMIT),
        }
    }

    /// [`ValueSearch::time_limit_ms`] up to [`MAX_TIME_LIMIT`],
    /// [`DEFAULT_TIME_LIMIT`] when it is 0.
    pub fn time_limit(&self) -> std::time::Duration {
        match self.time_limit_ms {
            0 => DEFAULT_TIME_LIMIT,
            n => std::time::Duration::from_millis(n).min(MAX_TIME_LIMIT),
        }
    }
}

/// One column of a hit's row key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyPart {
    pub column: String,
    pub value: Value,
}

/// One cell where the value is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ValueHit {
    /// Set by whole-database answers (the key); the app sets it for the others.
    #[serde(default)]
    pub table: Option<ObjectRef>,
    /// The column, field or hash field; "" for a key's whole value.
    pub column: String,
    #[serde(default)]
    pub kind: ValueKind,
    /// As shown: cut to [`SNIPPET`] characters around the match.
    pub value: String,
    /// `value` is the whole cell.
    #[serde(default)]
    pub whole: bool,
    #[serde(default)]
    pub key: Vec<KeyPart>,
}

/// One table's answer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ValueSearchReport {
    pub hits: Vec<ValueHit>,
    /// The row limit was reached.
    #[serde(default)]
    pub truncated: bool,
    /// A scanning engine stopped at `time_limit_ms`.
    #[serde(default)]
    pub timed_out: bool,
    /// Rows or keys read.
    #[serde(default)]
    pub scanned: u64,
}

/// Rows (hits) per table when the search sets none.
pub const DEFAULT_LIMIT: u32 = 100;
/// Rows (hits) per table at most, whatever the search asks.
pub const MAX_LIMIT: u32 = 1000;
/// A scanning engine's time when the search sets none.
pub const DEFAULT_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
/// A scanning engine's time at most, whatever the search asks.
pub const MAX_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);
/// Characters of a cell shown with a hit.
pub const SNIPPET: usize = 200;
/// Keys a key-value engine reads at most in one search.
pub const SCAN_KEYS: u64 = 100_000;

/// The kind of a column of type `data_type`; `None`: the value is never
/// searched there (binary, arrays, vectors, booleans, times, geometry…).
pub fn kind_of(data_type: &str) -> Option<ValueKind> {
    let lower = data_type.trim().to_lowercase();
    let mut t = lower.as_str();
    // MongoDB's mixed types (`string|null`).
    if t.contains('|') {
        t = t
            .split('|')
            .map(str::trim)
            .find(|p| !matches!(*p, "null" | "undefined"))
            .unwrap_or("");
    }
    // ClickHouse's wrappers.
    while let Some(inner) = ["nullable(", "lowcardinality("]
        .iter()
        .find_map(|w| t.strip_prefix(w).and_then(|r| r.strip_suffix(')')))
    {
        t = inner.trim();
    }
    // Firebird's text blobs.
    if let Some(rest) = t.strip_prefix("blob sub_type") {
        return matches!(rest.split_whitespace().next(), Some("text" | "1"))
            .then_some(ValueKind::Text);
    }
    // Arrow's dictionary-encoded columns (InfluxDB 3's tags): their values' type.
    if let Some(inner) = t.strip_prefix("dictionary(") {
        return inner.contains("utf8").then_some(ValueKind::Text);
    }
    if t.contains("[]")
        || t.starts_with('_')
        || t.starts_with("array")
        || t.ends_with("for bit data")
        // kdb+'s list columns (`long list`).
        || t == "list"
        || t.ends_with(" list")
    {
        return None;
    }
    let base = t.split('(').next().unwrap_or("").trim();
    if let Some(kind) = named_kind(base) {
        return Some(kind);
    }
    // Solr's analyzed text types (`text_general`, `text_en`…).
    if base.starts_with("text_") {
        return Some(ValueKind::Text);
    }
    if base.split_whitespace().any(|w| BINARY.contains(&w)) {
        return None;
    }
    base.split_whitespace().next().and_then(named_kind)
}

/// Words that make a type binary (`long raw`, `long varbinary`).
const BINARY: &[&str] = &[
    "bytea",
    "blob",
    "tinyblob",
    "mediumblob",
    "longblob",
    "binary",
    "varbinary",
    "image",
    "raw",
    "bfile",
    "bytes",
    "bindata",
    "varbyte",
];

const TEXT: &[&str] = &[
    "",
    "char",
    "varchar",
    "nchar",
    "nvarchar",
    "varchar2",
    "nvarchar2",
    "text",
    "ntext",
    "tinytext",
    "mediumtext",
    "longtext",
    "clob",
    "nclob",
    "dbclob",
    "string",
    "fixedstring",
    "citext",
    "bpchar",
    "name",
    "sysname",
    "character",
    "character varying",
    "char varying",
    "national character",
    "national character varying",
    "national char",
    "national char varying",
    "nchar varying",
    "lvarchar",
    "long varchar",
    "univarchar",
    "unichar",
    "unitext",
    "graphic",
    "vargraphic",
    "enum",
    "set",
    "keyword",
    "constant_keyword",
    "wildcard",
    "match_only_text",
    "search_as_you_type",
    "ascii",
    "symbol",
    // DynamoDB's string, Solr's multi-valued string, InfluxDB's tags.
    "s",
    "strings",
    "tag",
    // Arrow (InfluxDB 3, Flight SQL).
    "utf8",
    "largeutf8",
    "utf8view",
    // Access and dBase.
    "longchar",
    "memo",
];
const NUMBER: &[&str] = &[
    "int",
    "integer",
    "smallint",
    "tinyint",
    "mediumint",
    "bigint",
    "int2",
    "int4",
    "int8",
    "int16",
    "int32",
    "int64",
    "int128",
    "int256",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uint128",
    "uint256",
    "hugeint",
    "uhugeint",
    "ubigint",
    "uinteger",
    "usmallint",
    "utinyint",
    "decimal",
    "decimal32",
    "decimal64",
    "decimal128",
    "decimal256",
    "numeric",
    "number",
    "dec",
    "decfloat",
    "bignumeric",
    "float",
    "float4",
    "float8",
    "float32",
    "float64",
    "real",
    "double",
    "double precision",
    "binary_float",
    "binary_double",
    "half_float",
    "scaled_float",
    "money",
    "smallmoney",
    "serial",
    "smallserial",
    "bigserial",
    "long",
    "short",
    "byte",
    "unsigned_long",
    "varint",
    "counter",
    // DynamoDB's number.
    "n",
    // Solr's point and trie types.
    "pint",
    "plong",
    "pfloat",
    "pdouble",
    "pints",
    "plongs",
    "pfloats",
    "pdoubles",
    "tint",
    "tlong",
    "tfloat",
    "tdouble",
    // InfluxDB's unsigned fields, Manticore's uint.
    "unsigned",
    "uint",
    // Access.
    "currency",
];
const DATE: &[&str] = &[
    "date",
    "date32",
    "datetime",
    "datetime2",
    "datetime64",
    "datetimeoffset",
    "smalldatetime",
    "timestamp",
    "timestamptz",
    "timestamp_ntz",
    "timestamp_ltz",
    "timestamp_tz",
    "date_nanos",
    "seconddate",
    // Solr.
    "pdate",
    "pdates",
    "tdate",
    // HelixDB.
    "date_time",
];
/// `guid`: kdb+ and Access.
const UUID: &[&str] = &["uuid", "uniqueidentifier", "timeuuid", "guid"];
const JSON: &[&str] = &["json", "jsonb", "variant", "object", "super", "flattened"];

fn named_kind(name: &str) -> Option<ValueKind> {
    [
        (TEXT, ValueKind::Text),
        (NUMBER, ValueKind::Number),
        (DATE, ValueKind::Date),
        (UUID, ValueKind::Uuid),
        (JSON, ValueKind::Json),
    ]
    .into_iter()
    .find(|(names, _)| names.contains(&name))
    .map(|(_, kind)| kind)
}

/// [`kind_of`] on an engine of `dialect`, for the type names an engine
/// uses its own way: TDengine's `BINARY(n)` is an older name of `VARCHAR(n)`.
pub fn kind_on(dialect: &str, data_type: &str) -> Option<ValueKind> {
    let binary_text = dialect == "tdengine"
        && data_type
            .trim()
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("binary("));
    if binary_text {
        return Some(ValueKind::Text);
    }
    kind_of(data_type)
}

/// The columns (`(name, data_type)`, in order) where `value` can be: text
/// and JSON always; numbers when it is a number; dates when it is a date
/// or date-time; UUIDs when it is one (exact) or can be part of one.
/// `kinds` limits them; empty: all five. Binary columns never are.
pub fn candidates<'a>(
    columns: impl IntoIterator<Item = (&'a str, &'a str)>,
    value: &str,
    mode: ValueMatch,
    kinds: &[ValueKind],
) -> Vec<ValueColumn> {
    candidates_for("", columns, value, mode, kinds)
}

/// [`candidates`] on an engine of `dialect` (see [`kind_on`]).
pub fn candidates_for<'a>(
    dialect: &str,
    columns: impl IntoIterator<Item = (&'a str, &'a str)>,
    value: &str,
    mode: ValueMatch,
    kinds: &[ValueKind],
) -> Vec<ValueColumn> {
    let number = ParamValue::number(value).is_some();
    let date = date_range(value).is_some();
    let uuid = uuid_fits(value, mode.effective());
    columns
        .into_iter()
        .filter_map(|(name, data_type)| {
            let kind = kind_on(dialect, data_type)?;
            let fits = match kind {
                ValueKind::Text | ValueKind::Json => true,
                ValueKind::Number => number,
                ValueKind::Date => date,
                ValueKind::Uuid => uuid,
                ValueKind::Other => false,
            };
            (fits && (kinds.is_empty() || kinds.contains(&kind))).then(|| ValueColumn {
                name: name.to_string(),
                data_type: data_type.to_string(),
                kind,
            })
        })
        .collect()
}

/// Where a UUID's text has its dashes (`8-4-4-4-12`).
const UUID_DASHES: [usize; 4] = [8, 13, 18, 23];
const UUID_LEN: usize = 36;

/// A UUID written without dashes (32 hex digits) as engines show it, with
/// them; any other value as it is.
pub(crate) fn uuid_text(value: &str) -> Cow<'_, str> {
    let v = value.trim();
    if v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut s = String::with_capacity(UUID_LEN);
        for (i, c) in v.chars().enumerate() {
            if matches!(i, 8 | 12 | 16 | 20) {
                s.push('-');
            }
            s.push(c);
        }
        return Cow::Owned(s);
    }
    Cow::Borrowed(value)
}

/// Whether `value` can be (exact) or be part of (other modes, at least 4
/// characters) a UUID's text.
fn uuid_fits(value: &str, mode: ValueMatch) -> bool {
    let v = uuid_text(value);
    let b = v.trim().as_bytes();
    if b.len() < 4 || b.len() > UUID_LEN || !b.iter().all(|c| c.is_ascii_hexdigit() || *c == b'-') {
        return false;
    }
    let fits_at = |off: usize| {
        b.iter()
            .enumerate()
            .all(|(i, c)| (*c == b'-') == UUID_DASHES.contains(&(off + i)))
    };
    match mode {
        ValueMatch::Exact => b.len() == UUID_LEN && fits_at(0),
        ValueMatch::StartsWith => fits_at(0),
        _ => (0..=UUID_LEN - b.len()).any(fits_at),
    }
}

/// The range a date (`YYYY-MM-DD`: that day, as `Date`) or date-time
/// (`HH:MM`: that minute; `HH:MM:SS[.fff]`: that second; as `DateTime`)
/// covers, the upper bound exclusive.
pub fn date_range(value: &str) -> Option<(ParamValue, ParamValue)> {
    let v = value.trim();
    if let Some(ParamValue::Date(d)) = ParamValue::date(v) {
        let (y, m, day) = civil_date(&d)?;
        let (y, m, day) = next_day(y, m, day)?;
        return Some((
            ParamValue::Date(d),
            ParamValue::Date(format!("{y:04}-{m:02}-{day:02}")),
        ));
    }
    let Some(ParamValue::DateTime(dt)) = ParamValue::datetime(v) else {
        return None;
    };
    let (y, mo, d) = civil_date(&dt[..10])?;
    let part = |r: std::ops::Range<usize>| dt.get(r).and_then(|p| p.parse::<u32>().ok());
    let (h, mi, s) = (part(11..13)?, part(14..16)?, part(17..19)?);
    // Only `HH:MM` typed: the whole minute.
    let minute = v.len() == 16;
    let (mut hh, mut mm, mut ss) = (h, mi, s);
    if minute {
        mm += 1;
    } else {
        ss += 1;
    }
    if ss == 60 {
        ss = 0;
        mm += 1;
    }
    if mm == 60 {
        mm = 0;
        hh += 1;
    }
    let (mut y2, mut mo2, mut d2) = (y, mo, d);
    if hh == 24 {
        hh = 0;
        (y2, mo2, d2) = next_day(y, mo, d)?;
    }
    Some((
        ParamValue::DateTime(format!("{}T{h:02}:{mi:02}:{s:02}", &dt[..10])),
        ParamValue::DateTime(format!("{y2:04}-{mo2:02}-{d2:02}T{hh:02}:{mm:02}:{ss:02}")),
    ))
}

/// `YYYY-MM-DD` as numbers, when that day exists.
fn civil_date(d: &str) -> Option<(u32, u32, u32)> {
    let p = |r: std::ops::Range<usize>| d.get(r).and_then(|x| x.parse::<u32>().ok());
    let (y, m, day) = (p(0..4)?, p(5..7)?, p(8..10)?);
    ((1..=12).contains(&m) && (1..=days_in_month(y, m)).contains(&day)).then_some((y, m, day))
}

fn days_in_month(y: u32, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400) => 29,
        2 => 28,
        _ => 31,
    }
}

/// The day after; `None` past year 9999.
fn next_day(y: u32, m: u32, d: u32) -> Option<(u32, u32, u32)> {
    let next = if d < days_in_month(y, m) {
        (y, m, d + 1)
    } else if m < 12 {
        (y, m + 1, 1)
    } else {
        (y + 1, 1, 1)
    };
    (next.0 <= 9999).then_some(next)
}

/// A cell as text: a string as it is, anything else as JSON.
pub(crate) fn cell_text(cell: &Value) -> Cow<'_, str> {
    match cell {
        Value::String(s) => Cow::Borrowed(s),
        Value::Null => Cow::Borrowed(""),
        other => Cow::Owned(other.to_string()),
    }
}

/// Lowercased character by character, as a server's `LOWER` does (Rust's
/// `to_lowercase` would end a word's `Σ` as `ς`).
pub(crate) fn lower_chars(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// `s` folded for comparing without case: [`lower_chars`], with `ς` as `σ`,
/// so DBine's check is never stricter than the server's comparison.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'ς' { 'σ' } else { c })
        .collect()
}

fn text_matches(text: &str, value: &str, mode: ValueMatch, case_sensitive: bool) -> bool {
    let (t, v) = if case_sensitive {
        (Cow::Borrowed(text), Cow::Borrowed(value))
    } else {
        (Cow::Owned(fold(text)), Cow::Owned(fold(value)))
    };
    match mode {
        // A blank-padded type's padding isn't part of the value.
        ValueMatch::Exact => t == v || t.trim_end_matches(' ') == v,
        ValueMatch::StartsWith => t.starts_with(&*v),
        _ => t.contains(&*v),
    }
}

/// A decimal number's digits without what doesn't change its value (a `+`,
/// leading zeros, trailing decimal zeros), so `42`, `042` and `42.0` read
/// the same and big integers compare exactly; `None` with an exponent.
fn plain_number(s: &str) -> Option<String> {
    let s = s.trim();
    if s.contains(['e', 'E']) || ParamValue::number(s).is_none() {
        return None;
    }
    let (neg, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.trim_start_matches('+')),
    };
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let int = if int.is_empty() { "0" } else { int };
    let body = if frac.is_empty() {
        int.to_string()
    } else {
        format!("{int}.{frac}")
    };
    Some(if neg && body != "0" {
        format!("-{body}")
    } else {
        body
    })
}

fn same_number(cell: &str, value: &str) -> bool {
    if let (Some(a), Some(b)) = (plain_number(cell), plain_number(value)) {
        return a == b;
    }
    match (cell.trim().parse::<f64>(), value.trim().parse::<f64>()) {
        (Ok(a), Ok(b)) => ParamValue::number(value).is_some() && a == b,
        _ => false,
    }
}

/// A date cell's text as `YYYY-MM-DD HH:MM:SS` (or its date alone).
fn date_text(text: &str) -> String {
    let mut s: String = text.trim().chars().take(19).collect();
    if s.get(10..11) == Some("T") {
        s.replace_range(10..11, " ");
    }
    if s.len() == 16 {
        s.push_str(":00");
    }
    s
}

fn bound_text(v: &ParamValue) -> String {
    match v {
        ParamValue::Date(d) => d.clone(),
        ParamValue::DateTime(dt) => dt.replacen('T', " ", 1),
        _ => String::new(),
    }
}

/// Whether a cell of `kind` holds the search's value, as the search's mode
/// says (the check native and grid-filter paths make in DBine). Text and
/// UUIDs by their text (UUIDs ignore case and dashes' absence), JSON as
/// "contains" in its text, numbers by value when exact, dates within
/// [`date_range`]. A null never does.
pub fn value_matches(cell: &Value, kind: ValueKind, search: &ValueSearch) -> bool {
    if cell.is_null() {
        return false;
    }
    let mode = search.mode.effective();
    let value = search.value.as_str();
    let text = cell_text(cell);
    match kind {
        ValueKind::Json => text_matches(&text, value, ValueMatch::Contains, search.case_sensitive),
        ValueKind::Number => match mode {
            ValueMatch::Exact => same_number(&text, value),
            m => text_matches(&text, value.trim(), m, true),
        },
        ValueKind::Date => {
            let Some((lo, hi)) = date_range(value) else {
                return false;
            };
            let c = date_text(&text);
            c >= bound_text(&lo) && c < bound_text(&hi)
        }
        ValueKind::Uuid => text_matches(&uuid_text(&text), &uuid_text(value), mode, false),
        ValueKind::Text | ValueKind::Other => {
            text_matches(&text, value, mode, search.case_sensitive)
        }
    }
}

/// The character index of `value`'s first case-insensitive match in `text`.
fn find_ignoring_case(text: &str, value: &str) -> Option<usize> {
    let needle = fold(value);
    if needle.is_empty() {
        return None;
    }
    let mut lower = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(text.len());
    let mut buf = [0u8; 4];
    for c in text.chars() {
        starts.push(lower.len());
        lower.push_str(&fold(c.encode_utf8(&mut buf)));
    }
    let at = lower.find(&needle)?;
    Some(starts.partition_point(|&s| s <= at) - 1)
}

/// `text` as shown with a hit: whole when it has at most [`SNIPPET`]
/// characters, else [`SNIPPET`] of them around the first match (ignoring
/// case; the start when there's none), with `…` at a cut end. The bool:
/// the text is whole.
pub fn snippet(text: &str, value: &str) -> (String, bool) {
    let n = text.chars().count();
    if n <= SNIPPET {
        return (text.to_string(), true);
    }
    let start = match find_ignoring_case(text, value) {
        Some(at) => {
            let len = value.chars().count().min(SNIPPET);
            at.saturating_sub((SNIPPET - len) / 2).min(n - SNIPPET)
        }
        None => 0,
    };
    let mut out = String::with_capacity(SNIPPET * 4 + 6);
    if start > 0 {
        out.push('…');
    }
    out.extend(text.chars().skip(start).take(SNIPPET));
    if start + SNIPPET < n {
        out.push('…');
    }
    (out, false)
}

/// Where a column's cell is in a result's rows: its index, and for a dotted
/// name, the path inside that cell's JSON.
pub(crate) struct CellAt {
    index: usize,
    path: Vec<String>,
}

impl CellAt {
    /// `name` among `columns`: exact, then ignoring case; `a.b` is also `b`
    /// inside column `a`.
    pub(crate) fn locate(columns: &[ResultColumn], name: &str) -> Option<CellAt> {
        let find = |n: &str| {
            columns
                .iter()
                .position(|c| c.name == n)
                .or_else(|| columns.iter().position(|c| c.name.eq_ignore_ascii_case(n)))
        };
        if let Some(index) = find(name) {
            return Some(CellAt {
                index,
                path: Vec::new(),
            });
        }
        name.rmatch_indices('.').find_map(|(dot, _)| {
            Some(CellAt {
                index: find(&name[..dot])?,
                path: name[dot + 1..].split('.').map(String::from).collect(),
            })
        })
    }

    /// The cell in `row` (inside an object, or a JSON string that parses as one).
    pub(crate) fn get<'r>(&self, row: &'r [Value]) -> Option<Cow<'r, Value>> {
        let mut cell = Cow::Borrowed(row.get(self.index)?);
        for field in &self.path {
            let parsed = match cell.as_ref() {
                Value::String(s) if s.trim_start().starts_with('{') => {
                    Some(serde_json::from_str::<Value>(s).ok()?)
                }
                _ => None,
            };
            cell = match (parsed, cell) {
                (Some(Value::Object(mut m)), _) => Cow::Owned(m.remove(field)?),
                (Some(_), _) => return None,
                (None, Cow::Borrowed(v)) => Cow::Borrowed(v.get(field)?),
                (None, Cow::Owned(Value::Object(mut m))) => Cow::Owned(m.remove(field)?),
                (None, Cow::Owned(_)) => return None,
            };
        }
        Some(cell)
    }
}

/// A hit on `cell` of `column`.
pub(crate) fn hit(column: &ValueColumn, cell: &Value, value: &str, key: Vec<KeyPart>) -> ValueHit {
    let (shown, whole) = snippet(&cell_text(cell), value);
    ValueHit {
        table: None,
        column: column.name.clone(),
        kind: column.kind,
        value: shown,
        whole,
        key,
    }
}

/// The key cells of `row`.
pub(crate) fn key_of(row: &[Value], keys: &[(String, Option<CellAt>)]) -> Vec<KeyPart> {
    keys.iter()
        .filter_map(|(column, at)| {
            Some(KeyPart {
                column: column.clone(),
                value: at.as_ref()?.get(row)?.into_owned(),
            })
        })
        .collect()
}

/// The key columns of `search` located in `columns`.
pub(crate) fn locate_keys(
    columns: &[ResultColumn],
    search: &ValueSearch,
) -> Vec<(String, Option<CellAt>)> {
    search
        .key_columns
        .iter()
        .map(|k| (k.clone(), CellAt::locate(columns, k)))
        .collect()
}

/// The hits in a result whose rows hold the search's columns (native
/// searches answer this way): one per row and matching column, checked
/// with [`value_matches`], at most [`ValueSearch::row_limit`].
pub fn hits_from_rows(search: &ValueSearch, result: &StatementResult) -> ValueSearchReport {
    hits_from_rows_by(search, result, &|column, cell| {
        value_matches(cell, column.kind, search)
    })
}

/// [`hits_from_rows`] with the engine's own check of a cell (`matches`),
/// for values the engine writes its own way (Elasticsearch's dates).
pub fn hits_from_rows_by(
    search: &ValueSearch,
    result: &StatementResult,
    matches: &dyn Fn(&ValueColumn, &Value) -> bool,
) -> ValueSearchReport {
    let limit = search.row_limit() as usize;
    let cells: Vec<Option<CellAt>> = search
        .columns
        .iter()
        .map(|c| CellAt::locate(&result.columns, &c.name))
        .collect();
    let keys = locate_keys(&result.columns, search);
    let mut report = ValueSearchReport {
        scanned: result.rows.len() as u64,
        truncated: result.truncated,
        ..Default::default()
    };
    'rows: for row in &result.rows {
        for (column, at) in search.columns.iter().zip(&cells) {
            let Some(cell) = at.as_ref().and_then(|at| at.get(row)) else {
                continue;
            };
            if !matches(column, &cell) {
                continue;
            }
            if report.hits.len() >= limit {
                report.truncated = true;
                break 'rows;
            }
            report
                .hits
                .push(hit(column, &cell, &search.value, key_of(row, &keys)));
        }
    }
    report
}

/// The first character of `value` the read-only guard would refuse in a
/// statement's text (a control character other than tab, or an ambiguous
/// space): such a value can't be searched where the value is written into
/// the SQL.
pub fn unsearchable_char(value: &str) -> Option<char> {
    value
        .chars()
        .find(|&c| (c.is_control() && c != '\t') || crate::read_only::is_ambiguous_space(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ResultColumn, StatementResult};
    use serde_json::{json, Value};

    #[test]
    fn kinds_follow_the_type_names() {
        for t in [
            "varchar(50)",
            "nvarchar(max)",
            "character varying(20)",
            "CLOB",
            "LowCardinality(Nullable(String))",
            "string|null",
            "",
            "keyword",
            "BLOB SUB_TYPE TEXT",
            "enum('a','b')",
        ] {
            assert_eq!(kind_of(t), Some(ValueKind::Text), "{t}");
        }
        for t in [
            "int4",
            "numeric(10,2)",
            "UInt64",
            "Decimal(10, 2)",
            "double precision",
            "long",
        ] {
            assert_eq!(kind_of(t), Some(ValueKind::Number), "{t}");
        }
        for t in [
            "timestamp(6) with time zone",
            "datetime2(7)",
            "DateTime64(3)",
            "date",
        ] {
            assert_eq!(kind_of(t), Some(ValueKind::Date), "{t}");
        }
        for t in ["uuid", "uniqueidentifier", "UUID"] {
            assert_eq!(kind_of(t), Some(ValueKind::Uuid), "{t}");
        }
        for t in ["jsonb", "JSON", "variant"] {
            assert_eq!(kind_of(t), Some(ValueKind::Json), "{t}");
        }
        for t in [
            "bytea",
            "blob",
            "longblob",
            "varbinary(max)",
            "binary(16)",
            "image",
            "raw(16)",
            "long raw",
            "BYTES",
            "binData",
            "BLOB SUB_TYPE 0",
            "vector(3)",
            "halfvec(3)",
            "VECTOR(3, FLOAT32)",
            "Array(Float32)",
            "text[]",
            "boolean",
            "time",
            "interval",
            "geometry",
            "xml",
        ] {
            assert_eq!(kind_of(t), None, "{t}");
        }
    }

    /// The type names each engine off the generic SQL path reports (its
    /// `columns` / `database_schema`), as the driver writes them: each one
    /// that holds a searchable value has a kind, so the engine's tables have
    /// candidates; lists, maps, booleans, binary and geometry have none.
    #[test]
    fn every_engines_type_names_have_their_kind() {
        use ValueKind::*;
        /// An engine and the kinds of its type names.
        type Case<'a> = (&'a str, &'a [(&'a str, Option<ValueKind>)]);
        let cases: &[Case] = &[
            // dynamodb/src/lib.rs `type_code`, joined with " | ".
            (
                "DynamoDB",
                &[
                    ("S", Some(Text)),
                    ("N", Some(Number)),
                    ("S | N", Some(Text)),
                    ("NULL | N", Some(Number)),
                    ("B", None),
                    ("BOOL", None),
                    ("L", None),
                    ("M", None),
                    ("SS", None),
                ],
            ),
            // solr/src/lib.rs: the default schema's field type names.
            (
                "Solr",
                &[
                    ("string", Some(Text)),
                    ("strings", Some(Text)),
                    ("text_general", Some(Text)),
                    ("text_en", Some(Text)),
                    ("pint", Some(Number)),
                    ("plong", Some(Number)),
                    ("pfloat", Some(Number)),
                    ("pdouble", Some(Number)),
                    ("pdate", Some(Date)),
                    ("pint[]", None),
                    ("boolean", None),
                    ("location", None),
                ],
            ),
            // influxdb/src/v1.rs and v3.rs.
            (
                "InfluxDB",
                &[
                    ("tag", Some(Text)),
                    ("string", Some(Text)),
                    ("float", Some(Number)),
                    ("integer", Some(Number)),
                    ("unsigned", Some(Number)),
                    ("Utf8", Some(Text)),
                    ("Dictionary(Int32, Utf8)", Some(Text)),
                    ("Timestamp(Nanosecond, None)", Some(Date)),
                    ("boolean", None),
                ],
            ),
            (
                "Cassandra",
                &[
                    ("text", Some(Text)),
                    ("ascii", Some(Text)),
                    ("varint", Some(Number)),
                    ("counter", Some(Number)),
                    ("timeuuid", Some(Uuid)),
                    ("list<text>", None),
                    ("set<text>", None),
                    ("map<text, int>", None),
                    ("frozen<list<int>>", None),
                    ("inet", None),
                ],
            ),
            (
                "CouchDB, Cosmos DB, Couchbase",
                &[
                    ("string|integer", Some(Text)),
                    ("null | string", Some(Text)),
                    ("number", Some(Number)),
                    ("object", Some(Json)),
                    ("array", None),
                ],
            ),
            (
                "Neo4j, Memgraph, Neptune",
                &[
                    ("STRING", Some(Text)),
                    ("INTEGER|FLOAT", Some(Number)),
                    ("LIST<FLOAT>", None),
                    ("MAP", None),
                    ("POINT", None),
                ],
            ),
            (
                "OrientDB",
                &[
                    ("STRING", Some(Text)),
                    ("LONG|DOUBLE", Some(Number)),
                    ("DATETIME", Some(Date)),
                    ("EMBEDDEDLIST", None),
                    ("LINK", None),
                ],
            ),
            (
                "IoTDB, TimechoDB",
                &[
                    ("TEXT", Some(Text)),
                    ("INT32", Some(Number)),
                    ("TIMESTAMP", Some(Date)),
                    ("BLOB", None),
                ],
            ),
            (
                "TDengine",
                &[
                    ("NCHAR(20)", Some(Text)),
                    ("NCHAR(20) TAG", Some(Text)),
                    ("INT UNSIGNED", Some(Number)),
                    ("TIMESTAMP", Some(Date)),
                    ("VARBINARY(16)", None),
                ],
            ),
            (
                "KDB+",
                &[
                    ("symbol", Some(Text)),
                    ("char", Some(Text)),
                    ("long", Some(Number)),
                    ("real", Some(Number)),
                    ("guid", Some(Uuid)),
                    ("timestamp", Some(Date)),
                    ("long list", None),
                    ("symbol list", None),
                    ("list", None),
                ],
            ),
            (
                "Power BI",
                &[
                    ("String", Some(Text)),
                    ("Int64", Some(Number)),
                    ("Double (calculada)", Some(Number)),
                    ("DateTime", Some(Date)),
                    ("Boolean", None),
                    ("Binary", None),
                ],
            ),
            (
                "HelixDB",
                &[
                    ("string", Some(Text)),
                    ("integer", Some(Number)),
                    ("date_time", Some(Date)),
                    ("object", Some(Json)),
                ],
            ),
            (
                "Manticore",
                &[
                    ("text", Some(Text)),
                    ("uint", Some(Number)),
                    ("bigint", Some(Number)),
                    ("timestamp", Some(Date)),
                    ("json", Some(Json)),
                    ("mva", None),
                    ("bool", None),
                ],
            ),
            (
                "Access, dBase",
                &[
                    ("VARCHAR(50)", Some(Text)),
                    ("LONGCHAR", Some(Text)),
                    ("MEMO", Some(Text)),
                    ("COUNTER", Some(Number)),
                    ("CURRENCY", Some(Number)),
                    ("DATETIME", Some(Date)),
                    ("GUID", Some(Uuid)),
                    ("LONGBINARY", None),
                    ("LOGICAL", None),
                ],
            ),
            (
                "Ahnlich",
                &[("string", Some(Text)), ("image", None), ("vector(3)", None)],
            ),
            (
                "Elasticsearch, OpenSearch",
                &[
                    ("text", Some(Text)),
                    ("keyword", Some(Text)),
                    ("date_nanos", Some(Date)),
                    ("unsigned_long", Some(Number)),
                    ("nested", None),
                    ("ip", None),
                ],
            ),
            (
                "MongoDB",
                &[
                    ("string|int", Some(Text)),
                    ("int|string", Some(Number)),
                    ("decimal", Some(Number)),
                    ("objectId", None),
                ],
            ),
            (
                "Qdrant, Milvus, Weaviate, Chroma, Pinecone",
                &[
                    ("VarChar(200)", Some(Text)),
                    ("Int64", Some(Number)),
                    ("datetime", Some(Date)),
                    ("number", Some(Number)),
                    ("text[]", None),
                    ("geoCoordinates", None),
                ],
            ),
        ];
        let mut wrong = Vec::new();
        for (engine, types) in cases {
            for (t, want) in *types {
                if kind_of(t) != *want {
                    wrong.push(format!("{engine} {t}: {:?}, want {want:?}", kind_of(t)));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn tdengine_binary_is_text() {
        // TDengine's BINARY(n) is an older name of VARCHAR(n).
        let cols = [("b", "BINARY(16)"), ("v", "VARBINARY(16)")];
        let on = |dialect: &str| {
            names(&candidates_for(
                dialect,
                cols.iter().copied(),
                "ana",
                ValueMatch::Contains,
                &[],
            ))
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
        };
        assert_eq!(on("tdengine"), ["b"]);
        assert!(on("mysql").is_empty());
    }

    fn sample_columns() -> Vec<(&'static str, &'static str)> {
        vec![
            ("name", "text"),
            ("qty", "int"),
            ("born", "date"),
            ("id", "uuid"),
            ("doc", "jsonb"),
            ("pic", "bytea"),
        ]
    }

    fn names(v: &[ValueColumn]) -> Vec<&str> {
        v.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn candidates_follow_the_value() {
        let cols = sample_columns();
        let c = |value: &str, mode: ValueMatch, kinds: &[ValueKind]| {
            candidates(cols.iter().copied(), value, mode, kinds)
        };
        let contains = ValueMatch::Contains;
        assert_eq!(names(&c("42", contains, &[])), ["name", "qty", "doc"]);
        assert_eq!(
            names(&c("2024-01-05", contains, &[])),
            ["name", "born", "doc"]
        );
        assert_eq!(names(&c("abc", contains, &[])), ["name", "doc"]);
        assert_eq!(names(&c("3f2a", contains, &[])), ["name", "id", "doc"]);
        assert_eq!(names(&c("3f2a", ValueMatch::Exact, &[])), ["name", "doc"]);
        assert_eq!(
            names(&c(
                "550e8400-e29b-41d4-a716-446655440000",
                ValueMatch::Exact,
                &[]
            )),
            ["name", "id", "doc"]
        );
        assert_eq!(names(&c("42", contains, &[ValueKind::Number])), ["qty"]);
        // Kinds and types come along.
        let all = c("42", contains, &[]);
        assert_eq!(all[1].kind, ValueKind::Number);
        assert_eq!(all[1].data_type, "int");
        for v in ["42", "2024-01-05", "abc", "3f2a", "\\x00"] {
            for m in [ValueMatch::Exact, contains, ValueMatch::StartsWith] {
                assert!(!names(&c(v, m, &[])).contains(&"pic"), "{v}");
            }
        }
        // A dashless UUID searches UUID columns exactly; a part of one only
        // where it can sit in a UUID's text.
        assert_eq!(
            names(&c(
                "550E8400E29B41D4A716446655440000",
                ValueMatch::Exact,
                &[ValueKind::Uuid]
            )),
            ["id"]
        );
        assert!(c("e29b-41d4", contains, &[ValueKind::Uuid]).len() == 1);
        assert!(c("e29b-41d4", ValueMatch::StartsWith, &[ValueKind::Uuid]).is_empty());
        assert!(c("550e8400-e2", ValueMatch::StartsWith, &[ValueKind::Uuid]).len() == 1);
    }

    #[test]
    fn date_ranges_end_at_the_next_unit() {
        let d = |s: &str| ParamValue::Date(s.into());
        let dt = |s: &str| ParamValue::DateTime(s.into());
        assert_eq!(
            date_range("2024-02-28"),
            Some((d("2024-02-28"), d("2024-02-29")))
        );
        assert_eq!(date_range("2023-02-28").unwrap().1, d("2023-03-01"));
        assert_eq!(date_range("2023-12-31").unwrap().1, d("2024-01-01"));
        assert_eq!(
            date_range("2024-03-01 23:59"),
            Some((dt("2024-03-01T23:59:00"), dt("2024-03-02T00:00:00")))
        );
        assert_eq!(
            date_range("2024-03-01T10:15:59").unwrap().1,
            dt("2024-03-01T10:16:00")
        );
        assert_eq!(
            date_range("2024-12-31 23:59:59.250"),
            Some((dt("2024-12-31T23:59:59"), dt("2025-01-01T00:00:00")))
        );
        assert_eq!(date_range("2024-13-01"), None);
        assert_eq!(date_range("2023-02-29"), None);
        assert_eq!(date_range("hello"), None);
    }

    fn search(value: &str, mode: ValueMatch, case_sensitive: bool) -> ValueSearch {
        ValueSearch {
            value: value.into(),
            mode,
            case_sensitive,
            ..Default::default()
        }
    }

    #[test]
    fn values_match_as_the_mode_says() {
        let text = |cell: Value, s: &ValueSearch| value_matches(&cell, ValueKind::Text, s);
        let contains = ValueMatch::Contains;
        assert!(text(json!("ACME Corp"), &search("acme", contains, false)));
        assert!(!text(json!("ACME Corp"), &search("acme", contains, true)));
        assert!(text(
            json!("ACME Corp"),
            &search("acme corp", ValueMatch::Exact, false)
        ));
        assert!(!text(
            json!("ACME Corp"),
            &search("corp", ValueMatch::StartsWith, false)
        ));
        // Blank-padded types: the padding isn't part of the value.
        assert!(text(
            json!("Acme    "),
            &search("acme", ValueMatch::Exact, false)
        ));
        let num = |cell: Value, s: &ValueSearch| value_matches(&cell, ValueKind::Number, s);
        assert!(num(json!(42), &search("42.0", ValueMatch::Exact, false)));
        assert!(num(json!("42.00"), &search("42", ValueMatch::Exact, false)));
        assert!(num(json!(1420), &search("42", contains, false)));
        assert!(!num(
            json!(1420),
            &search("42", ValueMatch::StartsWith, false)
        ));
        let date = |cell: Value, s: &ValueSearch| value_matches(&cell, ValueKind::Date, s);
        assert!(date(
            json!("2024-01-05T10:00:00Z"),
            &search("2024-01-05", contains, false)
        ));
        assert!(!date(
            json!("2024-01-06 00:00:00"),
            &search("2024-01-05", contains, false)
        ));
        assert!(date(
            json!("2024-01-05 10:15:30.5"),
            &search("2024-01-05 10:15", contains, false)
        ));
        assert!(value_matches(
            &json!({"a": "Acme"}),
            ValueKind::Json,
            &search("acme", ValueMatch::Exact, false)
        ));
        let uuid = |cell: Value, s: &ValueSearch| value_matches(&cell, ValueKind::Uuid, s);
        assert!(uuid(
            json!("550E8400-E29B-41D4-A716-446655440000"),
            &search("550e8400e29b41d4a716446655440000", ValueMatch::Exact, true)
        ));
        for kind in [
            ValueKind::Text,
            ValueKind::Number,
            ValueKind::Date,
            ValueKind::Uuid,
            ValueKind::Json,
        ] {
            assert!(!value_matches(
                &Value::Null,
                kind,
                &search("null", contains, false)
            ));
        }
    }

    #[test]
    fn greek_final_sigma_folds_as_sigma() {
        // Rust's `to_lowercase` ends a word's `Σ` as `ς`; servers fold it
        // to `σ` character by character. DBine's check folds both to `σ`.
        let text = |cell: &str, s: &ValueSearch| value_matches(&json!(cell), ValueKind::Text, s);
        assert!(text("ΟΔΟΣΑ", &search("ΟΔΟΣ", ValueMatch::Contains, false)));
        assert!(text("οδος", &search("ΟΔΟΣ", ValueMatch::Exact, false)));
        assert!(text(
            "ΟΔΟΣ 12",
            &search("οδοσ", ValueMatch::StartsWith, false)
        ));
        assert!(!text("ΟΔΟΣ", &search("οδος", ValueMatch::Exact, true)));
        assert_eq!(find_ignoring_case("x ΟΔΟΣΑ", "ΟΔΟΣ"), Some(2));
    }

    #[test]
    fn snippets_keep_the_match_in_view() {
        assert_eq!(snippet("0123456789", "45"), ("0123456789".into(), true));
        let long = format!("{}needle{}", "a".repeat(600), "b".repeat(394));
        let (s, whole) = snippet(&long, "NEEDLE");
        assert!(s.contains("needle"), "{s}");
        assert!(s.starts_with('…'));
        assert!(s.ends_with('…'));
        assert!(s.chars().count() <= SNIPPET + 2);
        assert!(!whole);
        // No match in the text (a number's or a date's): its start.
        let (s, whole) = snippet(&"é".repeat(500), "x");
        assert_eq!(s.chars().count(), SNIPPET + 1);
        assert!(s.ends_with('…') && !whole);
    }

    fn rows_result(columns: &[&str], rows: Vec<Vec<Value>>) -> StatementResult {
        StatementResult {
            columns: columns.iter().map(|c| ResultColumn::new(*c, "")).collect(),
            total_rows: rows.len() as u64,
            rows,
            ..Default::default()
        }
    }

    #[test]
    fn hits_come_from_the_matching_columns() {
        let col = |name: &str| ValueColumn {
            name: name.into(),
            data_type: "text".into(),
            kind: ValueKind::Text,
        };
        let mut s = ValueSearch {
            columns: vec![col("name"), col("doc.city")],
            key_columns: vec!["NAME".into()],
            ..search("rosario", ValueMatch::Contains, false)
        };
        let result = rows_result(
            &["name", "doc"],
            vec![
                vec![json!("Ana"), json!({"city": "Rosario"})],
                vec![json!("Rosario"), Value::Null],
                vec![json!("x"), json!("{\"city\": \"Rosario\"}")],
            ],
        );
        let r = hits_from_rows(&s, &result);
        let cols: Vec<&str> = r.hits.iter().map(|h| h.column.as_str()).collect();
        assert_eq!(cols, ["doc.city", "name", "doc.city"]);
        assert_eq!(r.scanned, 3);
        assert!(!r.truncated);
        assert_eq!(r.hits[0].value, "Rosario");
        assert!(r.hits[0].whole);
        assert_eq!(r.hits[0].kind, ValueKind::Text);
        // The key, found ignoring case.
        assert_eq!(
            r.hits[1].key,
            [KeyPart {
                column: "NAME".into(),
                value: json!("Rosario")
            }]
        );
        s.limit = 2;
        let r = hits_from_rows(&s, &result);
        assert_eq!(r.hits.len(), 2);
        assert!(r.truncated);
    }

    #[test]
    fn limits_hold_whatever_the_caller_sends() {
        // A remote client (Bastion) calls `search_values` directly: the
        // contract bounds what it asks for, not only the app's command.
        let with = |limit: u32, time_limit_ms: u64| ValueSearch {
            limit,
            time_limit_ms,
            ..Default::default()
        };
        assert_eq!(with(0, 0).row_limit(), DEFAULT_LIMIT);
        assert_eq!(with(7, 0).row_limit(), 7);
        assert_eq!(with(u32::MAX, 0).row_limit(), MAX_LIMIT);
        assert_eq!(with(0, 0).time_limit(), DEFAULT_TIME_LIMIT);
        assert_eq!(
            with(0, 1500).time_limit(),
            std::time::Duration::from_millis(1500)
        );
        assert_eq!(with(0, u64::MAX).time_limit(), MAX_TIME_LIMIT);
        assert_eq!(MAX_LIMIT, 1000);
        assert_eq!(DEFAULT_TIME_LIMIT.as_secs(), 30);
        assert_eq!(MAX_TIME_LIMIT.as_secs(), 600);
    }

    #[test]
    fn a_newer_app_or_host_still_reads() {
        let s: ValueSearch = serde_json::from_str(
            r#"{"value":"x","mode":"regex","columns":[{"name":"g","kind":"geo"}],"future":1}"#,
        )
        .unwrap();
        assert_eq!(s.mode, ValueMatch::Other);
        assert_eq!(s.mode.effective(), ValueMatch::Contains);
        assert_eq!(s.columns[0].kind, ValueKind::Other);
        assert_eq!(s.row_limit(), DEFAULT_LIMIT);
        let r: ValueSearchReport = serde_json::from_str(
            r#"{"hits":[{"column":"g","kind":"geo","value":"v","origin":"x"}],"took_ms":5}"#,
        )
        .unwrap();
        assert_eq!(r.hits[0].kind, ValueKind::Other);
        assert!(!r.truncated && !r.timed_out);
        // An older app's search: only the value.
        let s: ValueSearch = serde_json::from_str(r#"{"value":"x"}"#).unwrap();
        assert_eq!(s.mode, ValueMatch::Contains);
        assert_eq!(s.columns, []);
    }

    #[test]
    fn unsearchable_values_are_named() {
        assert_eq!(unsearchable_char("a\u{a0}b"), Some('\u{a0}'));
        assert_eq!(unsearchable_char("a\rb"), Some('\r'));
        assert_eq!(unsearchable_char("a\u{2028}b"), Some('\u{2028}'));
        assert_eq!(unsearchable_char("a\tb"), None);
        assert_eq!(unsearchable_char("ok"), None);
    }
}
