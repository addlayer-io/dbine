//! What the engine reports about how long a statement takes (#231):
//!
//! - [`dbine_driver::Session::own_process_id`]: `pg_backend_pid()`, the id
//!   `processes` lists the session by.
//! - [`dbine_driver::Session::statement_progress`]: the progress views of a
//!   running command for that pid: `pg_stat_progress_vacuum` (9.6+),
//!   `_create_index` and `_cluster` (12+), `_analyze` and `_basebackup`
//!   (13+), `_copy` (14+). The percent is that of the current phase, from
//!   its blocks, tuples, lockers, bytes… done of the total.
//! - [`dbine_driver::Session::statement_stats`]: pg_stat_statements' mean
//!   time and calls (`mean_exec_time`, `mean_time` before the extension's
//!   1.8 of PostgreSQL 13), only where the extension is in the session's
//!   database. It keeps each statement with its constants as `$1`, `$2`…
//!   and its text as first written: the statement matches as written, then
//!   with its constants replaced the same way, then by its tokens alone
//!   (case, blanks, comments and constants aside).
//!
//! PostgreSQL and the distributions that keep its statistics views; the
//! other engines of this driver report nothing. Every read names its schema
//! and its operators (`pg_catalog.`, `OPERATOR(pg_catalog.=)`), so no
//! look-alike on the search_path can stand in for them, and they skip the
//! shield's search, which would double a poll made every 2 s. A read the
//! server refuses (no such view, no permission, an aborted transaction)
//! reports nothing; only a lost connection is an error.

use crate::catalog::{cell, lit};
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::{Error, Result, StatementProgress, StatementStats};
use std::time::Duration;
use tokio_postgres::SimpleQueryRow;

/// Longest a progress read may take: it's polled every 2 s.
const PROGRESS_LIMIT: Duration = Duration::from_secs(2);
/// Longest a stats read may take (the app waits 1.5 s at most).
const STATS_LIMIT: Duration = Duration::from_millis(1500);
/// pg_stat_statements rows read at most per lookup.
const MAX_CANDIDATES: usize = 500;
/// Words a lookup narrows pg_stat_statements' rows by.
const MAX_WORDS: usize = 3;

/// Variants with PostgreSQL's progress views and pg_stat_statements (where
/// the version has them, see [`VIEWS`]).
pub(crate) fn supported(v: Variant) -> bool {
    matches!(
        v,
        Variant::Postgres
            | Variant::Timescale
            | Variant::AlloyDb
            | Variant::CloudSql
            | Variant::Aurora
            | Variant::Edb
            | Variant::Fujitsu
            | Variant::Yugabyte
            | Variant::Greenplum
            | Variant::Cloudberry
            | Variant::Greengage
    )
}

/// A read the server refused reports nothing; a lost connection stays an
/// error.
fn quiet<T>(what: &str, v: Variant, r: Result<Option<T>>) -> Result<Option<T>> {
    match r {
        Err(Error::Query(e)) => {
            tracing::debug!("{v:?}: {what} not read: {e}");
            Ok(None)
        }
        other => other,
    }
}

pub(crate) async fn own_id(s: &PgSession) -> Result<Option<String>> {
    if !supported(s.variant) {
        return Ok(None);
    }
    let read = async {
        let rows = s
            .text("SELECT pg_catalog.pg_backend_pid()::pg_catalog.text AS pid")
            .await?;
        Ok(rows.first().and_then(|r| cell(r, "pid")))
    };
    quiet("own pid", s.variant, read.await)
}

// ---------------------------------------------------------------------------
// Progress

/// One progress view: the first version that has it, its command and phase
/// (SQL over its columns, or `NULL`), and the (done, total) pairs its
/// phases count, in the order they're tried.
struct View {
    name: &'static str,
    since: i32,
    command: &'static str,
    phase: &'static str,
    pairs: &'static [(&'static str, &'static str)],
}

/// Pairs per view at most (the query's columns).
const PAIRS: usize = 4;

const VIEWS: &[View] = &[
    View {
        name: "pg_stat_progress_create_index",
        since: 120000,
        command: "command",
        phase: "phase",
        pairs: &[
            ("blocks_done", "blocks_total"),
            ("tuples_done", "tuples_total"),
            ("lockers_done", "lockers_total"),
            ("partitions_done", "partitions_total"),
        ],
    },
    View {
        name: "pg_stat_progress_vacuum",
        since: 90600,
        command: "NULL",
        phase: "phase",
        pairs: &[
            ("heap_blks_scanned", "heap_blks_total"),
            ("heap_blks_vacuumed", "heap_blks_total"),
        ],
    },
    View {
        name: "pg_stat_progress_cluster",
        since: 120000,
        command: "command",
        phase: "phase",
        pairs: &[("heap_blks_scanned", "heap_blks_total")],
    },
    View {
        name: "pg_stat_progress_analyze",
        since: 130000,
        command: "NULL",
        phase: "phase",
        pairs: &[
            ("sample_blks_scanned", "sample_blks_total"),
            ("ext_stats_computed", "ext_stats_total"),
            ("child_tables_done", "child_tables_total"),
        ],
    },
    View {
        name: "pg_stat_progress_basebackup",
        since: 130000,
        command: "NULL",
        phase: "phase",
        pairs: &[
            ("backup_streamed", "backup_total"),
            ("tablespaces_streamed", "tablespaces_total"),
        ],
    },
    View {
        name: "pg_stat_progress_copy",
        since: 140000,
        command: "command",
        phase: "type",
        pairs: &[("bytes_processed", "bytes_total")],
    },
];

/// The progress views of server `version` for backend `pid`, in one
/// query; `None` before 9.6, which has none.
fn progress_sql(version: i32, pid: i32) -> Option<String> {
    let parts: Vec<String> = VIEWS
        .iter()
        .filter(|v| version >= v.since)
        .map(|v| {
            let mut cols = vec![
                format!("'{}'::pg_catalog.text AS src", v.name),
                format!("{}::pg_catalog.text AS cmd", v.command),
                format!("{}::pg_catalog.text AS phase", v.phase),
            ];
            for i in 0..PAIRS {
                let (done, total) = v.pairs.get(i).copied().unwrap_or(("NULL", "NULL"));
                cols.push(format!("{done}::pg_catalog.int8 AS d{i}"));
                cols.push(format!("{total}::pg_catalog.int8 AS t{i}"));
            }
            format!(
                "SELECT {} FROM pg_catalog.{} WHERE pid OPERATOR(pg_catalog.=) {pid}",
                cols.join(", "),
                v.name
            )
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("\nUNION ALL\n"))
}

/// The percent of the phase from its (done, total) pairs: the first one
/// under way, else the first one with a total (done: 100).
fn percent(pairs: &[(Option<i64>, Option<i64>)]) -> Option<f64> {
    let counted =
        |&&(d, t): &&(Option<i64>, Option<i64>)| matches!((d, t), (Some(_), Some(t)) if t > 0);
    let pick = pairs
        .iter()
        .filter(counted)
        .find(|(d, t)| d.unwrap_or(0) < t.unwrap_or(0))
        .or_else(|| pairs.iter().find(counted))?;
    let (done, total) = (pick.0? as f64, pick.1? as f64);
    Some((done / total * 100.0).clamp(0.0, 100.0))
}

/// One progress row: the view, its command and phase, and its pairs.
fn progress_of(
    src: &str,
    command: Option<&str>,
    phase: Option<&str>,
    pairs: &[(Option<i64>, Option<i64>)],
) -> StatementProgress {
    let phase = match (command, phase) {
        (Some(c), Some(p)) if src == "pg_stat_progress_copy" => format!("{c} ({p})"),
        (Some(c), Some(p)) => format!("{c}: {p}"),
        (c, p) => c.or(p).unwrap_or_default().to_string(),
    };
    StatementProgress {
        percent: percent(pairs),
        remaining_ms: None,
        phase: Some(phase).filter(|p| !p.is_empty()),
        source: src.to_string(),
    }
}

fn int(r: &SimpleQueryRow, name: &str) -> Option<i64> {
    cell(r, name).and_then(|v| v.trim().parse().ok())
}

fn progress_row(r: &SimpleQueryRow) -> Option<StatementProgress> {
    let src = cell(r, "src")?;
    let pairs: Vec<(Option<i64>, Option<i64>)> = (0..PAIRS)
        .map(|i| (int(r, &format!("d{i}")), int(r, &format!("t{i}"))))
        .collect();
    let (cmd, phase) = (cell(r, "cmd"), cell(r, "phase"));
    Some(progress_of(&src, cmd.as_deref(), phase.as_deref(), &pairs))
}

pub(crate) async fn progress(s: &PgSession, id: &str) -> Result<Option<StatementProgress>> {
    if !supported(s.variant) {
        return Ok(None);
    }
    let pid = id
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::Query(format!("«{id}» no es un id de sesión (PID)")))?;
    let Some(sql) = progress_sql(s.version, pid) else {
        return Ok(None);
    };
    let read = async {
        let rows = s.text_within(&sql, PROGRESS_LIMIT).await?;
        Ok(rows.iter().find_map(progress_row))
    };
    quiet("progress", s.variant, read.await)
}

// ---------------------------------------------------------------------------
// Statistics

/// One token of a statement, as far as matching it goes.
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    /// A constant; `true` for a number (a `-` before it may be its own).
    Const(bool),
    /// A parameter, `$n`.
    Param(u32),
    /// A name or keyword, lower-cased and unquoted.
    Word(String),
    /// Anything else, one character at a time.
    Sym(char),
}

/// `sql`'s tokens and their byte ranges, without blanks and comments.
fn lex(sql: &str) -> Vec<(Tok, usize, usize)> {
    let cs: Vec<(usize, char)> = sql.char_indices().collect();
    let at = |i: usize| cs.get(i).map(|c| c.1);
    let pos = |i: usize| cs.get(i).map_or(sql.len(), |c| c.0);
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    // The end of the string literal whose quote is at `i`.
    let string_end = |mut i: usize, backslash: bool| {
        i += 1;
        while let Some(c) = at(i) {
            if backslash && c == '\\' {
                i += 2;
            } else if c == '\'' {
                if at(i + 1) == Some('\'') {
                    i += 2;
                } else {
                    return i + 1;
                }
            } else {
                i += 1;
            }
        }
        i
    };
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(c) = at(i) {
        let start = i;
        let tok = if c.is_whitespace() {
            i += 1;
            continue;
        } else if c == '-' && at(i + 1) == Some('-') {
            while at(i).is_some_and(|c| c != '\n') {
                i += 1;
            }
            continue;
        } else if c == '/' && at(i + 1) == Some('*') {
            let mut depth = 0;
            while let Some(c) = at(i) {
                if c == '/' && at(i + 1) == Some('*') {
                    depth += 1;
                    i += 2;
                } else if c == '*' && at(i + 1) == Some('/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        } else if c == '\'' {
            i = string_end(i, false);
            Tok::Const(false)
        } else if c == '"' {
            let mut name = String::new();
            i += 1;
            while let Some(c) = at(i) {
                if c == '"' {
                    if at(i + 1) == Some('"') {
                        name.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                name.push(c);
                i += 1;
            }
            Tok::Word(name.to_lowercase())
        } else if c == '$' && at(i + 1).is_some_and(|d| d.is_ascii_digit()) {
            i += 1;
            let from = i;
            while at(i).is_some_and(|d| d.is_ascii_digit()) {
                i += 1;
            }
            Tok::Param(sql[pos(from)..pos(i)].parse().unwrap_or(0))
        } else if c == '$' {
            // A dollar-quoted string: `$$…$$` or `$tag$…$tag$`.
            let mut j = i + 1;
            while at(j).is_some_and(|c| c.is_alphanumeric() || c == '_') {
                j += 1;
            }
            if at(j) == Some('$') {
                let tag = &sql[pos(i)..pos(j + 1)];
                let body = pos(j + 1);
                i = match sql[body..].find(tag) {
                    Some(k) => cs.partition_point(|c| c.0 < body + k + tag.len()),
                    None => cs.len(),
                };
                Tok::Const(false)
            } else {
                i += 1;
                Tok::Sym('$')
            }
        } else if c.is_ascii_digit() || (c == '.' && at(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            if c == '0' && at(i + 1).is_some_and(|x| matches!(x, 'x' | 'X' | 'o' | 'O' | 'b' | 'B'))
            {
                i += 2;
                while at(i).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    i += 1;
                }
            } else {
                while at(i).is_some_and(|c| c.is_ascii_digit() || c == '_') {
                    i += 1;
                }
                if at(i) == Some('.') && at(i + 1) != Some('.') {
                    i += 1;
                    while at(i).is_some_and(|c| c.is_ascii_digit() || c == '_') {
                        i += 1;
                    }
                }
                let sign = matches!(at(i + 1), Some('+' | '-'));
                let digit = at(i + 1 + usize::from(sign)).is_some_and(|d| d.is_ascii_digit());
                if matches!(at(i), Some('e' | 'E')) && digit {
                    i += 1 + usize::from(sign);
                    while at(i).is_some_and(|d| d.is_ascii_digit()) {
                        i += 1;
                    }
                }
            }
            Tok::Const(true)
        } else if matches!(c, 'e' | 'E' | 'b' | 'B' | 'x' | 'X') && at(i + 1) == Some('\'') {
            // E'…' (backslash escapes), B'…', X'…'.
            i = string_end(i + 1, matches!(c, 'e' | 'E'));
            Tok::Const(false)
        } else if matches!(c, 'u' | 'U') && at(i + 1) == Some('&') && at(i + 2) == Some('\'') {
            i = string_end(i + 2, false);
            Tok::Const(false)
        } else if ident(c) {
            while at(i).is_some_and(ident) {
                i += 1;
            }
            let w = sql[pos(start)..pos(i)].to_lowercase();
            if matches!(w.as_str(), "true" | "false") {
                Tok::Const(false)
            } else {
                Tok::Word(w)
            }
        } else {
            i += 1;
            Tok::Sym(c)
        };
        out.push((tok, pos(start), pos(i)));
    }
    // NULL is a constant, but not in IS [NOT] NULL.
    for k in 0..out.len() {
        if out[k].0 == Tok::Word("null".into()) {
            let after_is =
                k > 0 && matches!(&out[k - 1].0, Tok::Word(w) if w == "is" || w == "not");
            if !after_is {
                out[k].0 = Tok::Const(false);
            }
        }
    }
    out
}

/// Whether a `-` right after `prev` is a sign (the parser folds it into
/// the number that follows) rather than a subtraction.
fn sign_after(prev: Option<&Tok>) -> bool {
    match prev {
        None => true,
        Some(Tok::Sym(c)) => !matches!(c, ')' | ']'),
        Some(Tok::Word(w)) => matches!(
            w.as_str(),
            "select"
                | "where"
                | "and"
                | "or"
                | "not"
                | "when"
                | "then"
                | "else"
                | "case"
                | "limit"
                | "offset"
                | "between"
                | "having"
                | "on"
                | "return"
                | "distinct"
                | "by"
                | "like"
                | "ilike"
                | "is"
                | "in"
                | "all"
                | "any"
                | "some"
        ),
        Some(_) => false,
    }
}

/// The constants of `toks`, as byte ranges, with the sign a number takes.
fn constants(toks: &[(Tok, usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (k, (t, from, to)) in toks.iter().enumerate() {
        let Tok::Const(number) = t else {
            continue;
        };
        let signed = *number
            && k > 0
            && toks[k - 1].0 == Tok::Sym('-')
            && sign_after(k.checked_sub(2).map(|p| &toks[p].0));
        out.push((if signed { toks[k - 1].1 } else { *from }, *to));
    }
    out
}

/// A statement's forms that pg_stat_statements may have kept.
#[derive(Debug, PartialEq)]
struct Forms {
    /// As written, without the blanks around it and a final `;`.
    exact: String,
    /// With its constants as `$1`, `$2`… after its own parameters, as the
    /// extension writes them.
    normalized: String,
    /// Its tokens, lower-cased, constants and parameters as `?`, lists of
    /// constants as one: the same for every writing of the statement.
    shape: String,
    /// Its longest words, lower-cased, to narrow the rows read by.
    words: Vec<String>,
}

/// `sql` without the blanks around it and its final `;`s.
fn trimmed(sql: &str) -> &str {
    let mut s = sql.trim();
    while let Some(rest) = s.strip_suffix(';') {
        s = rest.trim_end();
    }
    s
}

fn shape(sql: &str) -> String {
    let toks = lex(sql);
    let signs: std::collections::HashSet<usize> = constants(&toks).iter().map(|c| c.0).collect();
    let mut parts: Vec<String> = Vec::new();
    for (t, from, _) in &toks {
        match t {
            // A sign folded into its number.
            Tok::Sym('-') if signs.contains(from) => {}
            Tok::Const(_) | Tok::Param(_) => parts.push("?".into()),
            Tok::Word(w) => parts.push(w.clone()),
            Tok::Sym(c) => parts.push(c.to_string()),
        }
    }
    while parts.last().is_some_and(|p| p == ";") {
        parts.pop();
    }
    // `(?, ?, ?)` as `(?)`: PostgreSQL 18 keeps a list of constants as one.
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        let n = out.len();
        if p == ")" && n >= 4 && out[n - 1] == "?" && out[n - 2] == "," && out[n - 3] == "?" {
            let open = out.iter().rposition(|t| t != "?" && t != ",");
            if open.is_some_and(|o| out[o] == "(") {
                let o = open.unwrap_or_default();
                out.truncate(o + 2);
            }
        }
        out.push(p);
    }
    out.join(" ")
}

fn forms(sql: &str) -> Forms {
    let exact = trimmed(sql).to_string();
    let toks = lex(&exact);
    let mut n = toks
        .iter()
        .filter_map(|t| match t.0 {
            Tok::Param(n) => Some(n),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let mut normalized = String::new();
    let mut last = 0;
    for (from, to) in constants(&toks) {
        n += 1;
        normalized.push_str(&exact[last..from]);
        normalized.push_str(&format!("${n}"));
        last = to;
    }
    normalized.push_str(&exact[last..]);
    let mut words: Vec<String> = Vec::new();
    for (t, _, _) in &toks {
        if let Tok::Word(w) = t {
            if w.len() >= 3
                && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !KEYWORDS.contains(&w.as_str())
                && !words.contains(w)
            {
                words.push(w.clone());
            }
        }
    }
    words.sort_by_key(|w| std::cmp::Reverse(w.len()));
    words.truncate(MAX_WORDS);
    Forms {
        shape: shape(&exact),
        exact,
        normalized,
        words,
    }
}

/// Words too common to narrow anything by.
const KEYWORDS: &[&str] = &[
    "select",
    "from",
    "where",
    "and",
    "not",
    "null",
    "insert",
    "into",
    "update",
    "delete",
    "values",
    "set",
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "group",
    "order",
    "having",
    "limit",
    "offset",
    "case",
    "when",
    "then",
    "else",
    "end",
    "distinct",
    "union",
    "all",
    "exists",
    "like",
    "between",
    "with",
    "returning",
    "create",
    "table",
    "index",
    "alter",
    "drop",
    "count",
    "true",
    "false",
];

/// pg_stat_statements' time columns by the extension's version: `_exec_`
/// since 1.8 (PostgreSQL 13).
fn mean_column(ext_version: &str) -> &'static str {
    let mut parts = ext_version
        .split('.')
        .map(|p| p.trim().parse::<u32>().unwrap_or(0));
    let v = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    if v >= (1, 8) {
        "mean_exec_time"
    } else {
        "mean_time"
    }
}

/// The rows of `schema.pg_stat_statements` that may be `f`: as written, as
/// normalized, or holding its longest words.
fn stats_sql(v: Variant, schema: &str, mean: &str, f: &Forms) -> String {
    let texts = format!(
        "ARRAY[{}, {}]::pg_catalog.text[]",
        lit(v, &f.exact),
        lit(v, &f.normalized)
    );
    let named = format!("query OPERATOR(pg_catalog.=) ANY ({texts})");
    let mut filter = named.clone();
    if !f.words.is_empty() {
        let words: Vec<String> = f
            .words
            .iter()
            .map(|w| {
                format!(
                    "pg_catalog.strpos(pg_catalog.lower(query), {}) OPERATOR(pg_catalog.>) 0",
                    lit(v, w)
                )
            })
            .collect();
        filter = format!("{named} OR ({})", words.join(" AND "));
    }
    format!(
        "SELECT query, calls::pg_catalog.text AS calls, {mean}::pg_catalog.text AS mean
           FROM \"{}\".pg_stat_statements
          WHERE calls OPERATOR(pg_catalog.>) 0 AND ({filter})
          ORDER BY ({named}) DESC
          LIMIT {MAX_CANDIDATES}",
        schema.replace('"', "\"\"")
    )
}

/// The record of `f`: the rows written as it, else normalized as it, else
/// shaped as it; their calls and the mean over all of them.
fn pick(f: &Forms, rows: &[(String, u64, f64)]) -> Option<StatementStats> {
    let tests: [&dyn Fn(&str) -> bool; 3] = [&|q| q == f.exact, &|q| q == f.normalized, &|q| {
        shape(q) == f.shape
    }];
    for test in tests {
        let hits: Vec<&(String, u64, f64)> = rows.iter().filter(|r| test(&r.0)).collect();
        let calls: u64 = hits.iter().map(|r| r.1).sum();
        if calls > 0 {
            let total: f64 = hits.iter().map(|r| r.2 * r.1 as f64).sum();
            return Some(StatementStats {
                mean_ms: (total / calls as f64).max(0.0).round() as u64,
                executions: calls,
                source: "pg_stat_statements".into(),
            });
        }
    }
    None
}

pub(crate) async fn stats(s: &PgSession, sql: &str) -> Result<Option<StatementStats>> {
    if !supported(s.variant) || trimmed(sql).is_empty() {
        return Ok(None);
    }
    let read = async {
        let ext = s
            .text_within(
                "SELECT n.nspname::pg_catalog.text AS schema, e.extversion::pg_catalog.text AS version
                   FROM pg_catalog.pg_extension e
                   JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) e.extnamespace
                  WHERE e.extname OPERATOR(pg_catalog.=) 'pg_stat_statements'",
                STATS_LIMIT,
            )
            .await?;
        let Some((schema, version)) = ext
            .first()
            .and_then(|r| Some((cell(r, "schema")?, cell(r, "version")?)))
        else {
            return Ok(None);
        };
        let f = forms(sql);
        let rows = s
            .text_within(
                &stats_sql(s.variant, &schema, mean_column(&version), &f),
                STATS_LIMIT,
            )
            .await?;
        let rows: Vec<(String, u64, f64)> = rows
            .iter()
            .filter_map(|r| {
                Some((
                    cell(r, "query")?,
                    cell(r, "calls")?.trim().parse().ok()?,
                    cell(r, "mean")?.trim().parse().ok()?,
                ))
            })
            .collect();
        Ok(pick(&f, &rows))
    };
    quiet("pg_stat_statements", s.variant, read.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_family_with_the_views_reports() {
        for v in Variant::ALL {
            let pg_like = !matches!(
                v,
                Variant::Cockroach
                    | Variant::Redshift
                    | Variant::Denodo
                    | Variant::H2
                    | Variant::CrateDb
                    | Variant::RisingWave
                    | Variant::Materialize
                    | Variant::Yellowbrick
                    | Variant::OpenGauss
                    | Variant::Kingbase
            );
            assert_eq!(supported(v), pg_like, "{v:?}");
            let caps = crate::design::capabilities(v);
            assert_eq!(caps.statement_progress, pg_like, "{v:?}");
            assert_eq!(caps.statement_stats, pg_like, "{v:?}");
        }
    }

    #[test]
    fn progress_views_follow_the_version() {
        assert_eq!(progress_sql(90500, 7), None);
        let views = |ver: i32| -> Vec<&'static str> {
            let sql = progress_sql(ver, 4242).unwrap();
            assert_eq!(
                sql.matches("pid OPERATOR(pg_catalog.=) 4242").count(),
                sql.matches("SELECT").count()
            );
            VIEWS
                .iter()
                .map(|v| v.name)
                .filter(|n| sql.contains(&format!("FROM pg_catalog.{n} ")))
                .collect()
        };
        assert_eq!(views(90600), ["pg_stat_progress_vacuum"]);
        assert_eq!(
            views(120000),
            [
                "pg_stat_progress_create_index",
                "pg_stat_progress_vacuum",
                "pg_stat_progress_cluster"
            ]
        );
        assert_eq!(views(130000).len(), 5);
        assert_eq!(views(170000).len(), 6);
        let sql = progress_sql(160000, 1).unwrap();
        // Every branch has the same columns.
        assert_eq!(sql.matches(" AS t3").count(), 6);
        assert!(sql.contains("NULL::pg_catalog.int8 AS d3"));
        assert!(sql.contains("bytes_processed::pg_catalog.int8 AS d0"));
        assert!(sql.contains("type::pg_catalog.text AS phase"));
    }

    #[test]
    fn progress_rows_give_the_phase_and_its_percent() {
        let p = progress_of(
            "pg_stat_progress_create_index",
            Some("CREATE INDEX CONCURRENTLY"),
            Some("building index: scanning table"),
            &[
                (Some(250), Some(1000)),
                (Some(0), Some(0)),
                (None, None),
                (None, None),
            ],
        );
        assert_eq!(p.percent, Some(25.0));
        assert_eq!(p.remaining_ms, None);
        assert_eq!(
            p.phase.as_deref(),
            Some("CREATE INDEX CONCURRENTLY: building index: scanning table")
        );
        assert_eq!(p.source, "pg_stat_progress_create_index");
        // Blocks done, tuples under way: the tuples count.
        let p = progress_of(
            "pg_stat_progress_create_index",
            None,
            Some("loading tuples in tree"),
            &[(Some(1000), Some(1000)), (Some(30), Some(120))],
        );
        assert_eq!(p.percent, Some(25.0));
        assert_eq!(p.phase.as_deref(), Some("loading tuples in tree"));
        // Waiting for old snapshots: the lockers.
        let p = progress_of(
            "pg_stat_progress_create_index",
            Some("CREATE INDEX CONCURRENTLY"),
            Some("waiting for old snapshots"),
            &[(Some(0), Some(0)), (Some(0), Some(0)), (Some(1), Some(4))],
        );
        assert_eq!(p.percent, Some(25.0));
        // Nothing counted: no percent, the phase still.
        let p = progress_of(
            "pg_stat_progress_vacuum",
            None,
            Some("initializing"),
            &[(None, None), (Some(0), Some(0))],
        );
        assert_eq!(p.percent, None);
        assert_eq!(p.phase.as_deref(), Some("initializing"));
        // All of it done: 100.
        let p = progress_of(
            "pg_stat_progress_vacuum",
            None,
            Some("vacuuming indexes"),
            &[(Some(8), Some(8))],
        );
        assert_eq!(p.percent, Some(100.0));
        // Over the total (a table grown meanwhile): never past 100.
        assert_eq!(percent(&[(Some(12), Some(10))]), Some(100.0));
        let p = progress_of(
            "pg_stat_progress_copy",
            Some("COPY FROM"),
            Some("FILE"),
            &[(Some(1), Some(3))],
        );
        assert_eq!(p.phase.as_deref(), Some("COPY FROM (FILE)"));
        assert!((p.percent.unwrap() - 33.333).abs() < 0.01);
        let p = progress_of("pg_stat_progress_basebackup", None, None, &[]);
        assert_eq!((p.percent, p.phase), (None, None));
    }

    #[test]
    fn statements_normalize_as_pg_stat_statements_does() {
        let f = forms("  SELECT * FROM orders WHERE id = 42 AND status = 'open' ;\n");
        assert_eq!(
            f.exact,
            "SELECT * FROM orders WHERE id = 42 AND status = 'open'"
        );
        assert_eq!(
            f.normalized,
            "SELECT * FROM orders WHERE id = $1 AND status = $2"
        );
        assert_eq!(f.words, ["orders", "status"]);
        // Blanks and comments stay; signs fold into numbers, a subtraction
        // doesn't; prefixed, escaped and dollar-quoted strings are one each.
        let f = forms("select   -5 /* c */, 3 - 2, a -1, E'a\\'b', X'ff', $q$it's$q$, 1.5e-3, .5");
        assert_eq!(
            f.normalized,
            "select   $1 /* c */, $2 - $3, a -$4, $5, $6, $7, $8, $9"
        );
        // Its own parameters come first; IS NULL isn't a constant.
        let f = forms("SELECT $1, 'x', NULL, true FROM t WHERE c IS NOT NULL");
        assert_eq!(
            f.normalized,
            "SELECT $1, $2, $3, $4 FROM t WHERE c IS NOT NULL"
        );
        // What the extension kept on a PostgreSQL 16 for the same text.
        let sql = "SELECT 1 AS a, true, NULL, -5, 3 - 2, 'x'::varchar(20), interval '1 day', E'a\\\\b', $$dq$$ ORDER BY 1 LIMIT 10";
        let kept = "SELECT $1 AS a, $2, $3, $4, $5 - $6, $7::varchar(20), interval $8, $9, $10 ORDER BY 1 LIMIT $11";
        let f = forms(sql);
        // The typmod and the ORDER BY position aren't constants there:
        // only the shape matches.
        assert_ne!(f.normalized, kept);
        assert_eq!(f.shape, shape(kept));
        assert_eq!(forms("select   1 as c").normalized, "select   $1 as c");
    }

    #[test]
    fn shapes_ignore_case_blanks_comments_and_lists() {
        let a = shape("SELECT \"Name\" FROM t -- x\n WHERE id IN (1, 2, 3);");
        assert_eq!(a, "select name from t where id in ( ? )");
        assert_eq!(
            a,
            shape("select name\n/* y */from T where ID in ($1 /*, ... */)")
        );
        assert_eq!(a, shape("select name from t where id in ($1, $2)"));
        assert_ne!(a, shape("select name from t where id = $1"));
        // A function's arguments aren't a list of constants.
        assert_eq!(shape("SELECT f(a, 1, 2)"), "select f ( a , ? , ? )");
    }

    #[test]
    fn the_record_prefers_the_exact_text() {
        let f = forms("SELECT * FROM t WHERE id = 1");
        let rows = vec![
            ("SELECT * FROM t WHERE id = $1".to_string(), 3, 10.0),
            ("select * from t where id=$1".to_string(), 1, 50.0),
            ("SELECT * FROM t WHERE id = 1".to_string(), 0, 99.0),
        ];
        // The exact text has no calls: the normalized one counts.
        let s = pick(&f, &rows).unwrap();
        assert_eq!((s.mean_ms, s.executions), (10, 3));
        assert_eq!(s.source, "pg_stat_statements");
        // Only the shape: the mean over every row of it.
        let s = pick(&f, &rows[1..2]).unwrap();
        assert_eq!((s.mean_ms, s.executions), (50, 1));
        let s = pick(&forms("select * from t where id = 7"), &rows[..2]).unwrap();
        assert_eq!((s.mean_ms, s.executions), (20, 4));
        assert_eq!(pick(&forms("SELECT 2"), &rows), None);
    }

    #[test]
    fn the_lookup_names_its_schema_operators_and_columns() {
        assert_eq!(mean_column("1.10"), "mean_exec_time");
        assert_eq!(mean_column("1.8"), "mean_exec_time");
        assert_eq!(mean_column("1.7"), "mean_time");
        assert_eq!(mean_column("1.4"), "mean_time");
        let f = forms("SELECT * FROM orders WHERE note LIKE 'it''s'");
        let sql = stats_sql(Variant::Postgres, "pub\"lic", "mean_exec_time", &f);
        assert!(sql.contains("FROM \"pub\"\"lic\".pg_stat_statements"));
        assert!(sql.contains("mean_exec_time::pg_catalog.text AS mean"));
        assert!(sql.contains("E'SELECT * FROM orders WHERE note LIKE ''it''''s'''"));
        assert!(sql.contains("E'SELECT * FROM orders WHERE note LIKE $1'"));
        assert!(sql.contains(
            "pg_catalog.strpos(pg_catalog.lower(query), E'orders') OPERATOR(pg_catalog.>) 0"
        ));
        assert!(!sql.contains(" = ") && !sql.contains(" IN "));
        // No words: the texts alone.
        let sql = stats_sql(Variant::Postgres, "public", "mean_time", &forms("SELECT 1"));
        assert!(!sql.contains("strpos"));
    }
}
