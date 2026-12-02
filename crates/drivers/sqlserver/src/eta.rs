//! What SQL Server reports about how long a statement takes (#231):
//!
//! - [`dbine_driver::Session::own_process_id`]: `@@SPID`, the session id
//!   `processes` lists (kept since the session logged in).
//! - [`dbine_driver::Session::statement_progress`]: `percent_complete` and
//!   `estimated_completion_time` (ms) of that session's request in
//!   `sys.dm_exec_requests`, with its `command` as the phase. Only what
//!   reports a percent (BACKUP, RESTORE, DBCC CHECKDB and its kin, SHRINK,
//!   ALTER INDEX REORGANIZE, a rollback…); the rest reports nothing.
//! - [`dbine_driver::Session::statement_stats`]: `total_elapsed_time /
//!   execution_count` (µs) of `sys.dm_exec_query_stats`, by the
//!   statement's text in `sys.dm_exec_sql_text`: as written, else by its
//!   tokens, since the server rewrites what it parameterizes on its own
//!   (`[name] [alias] … [id]=@1`).
//!
//! SQL Server and Azure SQL; Fabric's warehouse and Babelfish report
//! nothing. Both reads need VIEW SERVER STATE (VIEW DATABASE STATE on Azure
//! SQL): without it, or when the server refuses them for any other reason,
//! nothing is reported. Only a lost connection is an error.

use crate::monitor::f;
use crate::variant::Variant;
use crate::SqlServerSession;
use dbine_driver::{Error, Result, StatementProgress, StatementStats};
use tiberius::Row;

/// Statement records read at most per lookup.
const MAX_CANDIDATES: usize = 500;
/// Words a lookup narrows the records by.
const MAX_WORDS: usize = 3;

pub(crate) fn supported(v: Variant) -> bool {
    matches!(v, Variant::SqlServer | Variant::AzureSql)
}

/// A read the server refused reports nothing; a lost connection stays an
/// error.
fn quiet<T>(what: &str, r: Result<Option<T>>) -> Result<Option<T>> {
    match r {
        Err(Error::Query(e)) => {
            tracing::debug!("sqlserver: {what} not read: {e}");
            Ok(None)
        }
        other => other,
    }
}

fn text(r: &Row, i: usize) -> Option<String> {
    r.try_get::<&str, _>(i)
        .ok()
        .flatten()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) async fn own_id(s: &mut SqlServerSession) -> Result<Option<String>> {
    if !supported(s.variant) {
        return Ok(None);
    }
    if s.spid > 0 {
        return Ok(Some(s.spid.to_string()));
    }
    let read = async {
        let rows = s.rows("SELECT CAST(@@SPID AS int)", &[]).await?;
        Ok(rows
            .first()
            .and_then(|r| r.try_get::<i32, _>(0).ok().flatten())
            .map(|n| n.to_string()))
    };
    quiet("@@SPID", read.await)
}

// ---------------------------------------------------------------------------
// Progress

fn progress_sql(session: i32) -> String {
    format!(
        "SELECT TOP (1) CAST(r.percent_complete AS float), CAST(r.estimated_completion_time AS bigint), r.command
           FROM sys.dm_exec_requests r
          WHERE r.session_id = {session} AND r.percent_complete > 0
          ORDER BY r.request_id"
    )
}

/// A request's progress: `None` unless it reports a percent.
fn progress_of(
    percent: Option<f64>,
    remaining_ms: Option<f64>,
    command: Option<String>,
) -> Option<StatementProgress> {
    let percent = percent.filter(|p| *p > 0.0)?;
    Some(StatementProgress {
        percent: Some(percent.min(100.0)),
        // 0 while the server has no estimate yet.
        remaining_ms: remaining_ms.filter(|ms| *ms > 0.0).map(|ms| ms as u64),
        phase: command,
        source: "sys.dm_exec_requests".into(),
    })
}

pub(crate) async fn progress(
    s: &mut SqlServerSession,
    id: &str,
) -> Result<Option<StatementProgress>> {
    if !supported(s.variant) {
        return Ok(None);
    }
    let session = id
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::Query(format!("«{id}» no es un id de sesión de SQL Server")))?;
    let read = async {
        let rows = s.rows(&progress_sql(session), &[]).await?;
        Ok(rows
            .first()
            .and_then(|r| progress_of(f(r, 0), f(r, 1), text(r, 2))))
    };
    quiet("progress", read.await)
}

// ---------------------------------------------------------------------------
// Statistics

/// One token of a statement, as far as matching it goes.
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    /// A constant; `true` for a number (a `-` before it may be its own).
    Const(bool),
    /// A parameter or variable, `@name`.
    Param,
    /// A name or keyword, lower-cased and unquoted (`@@SPID` too).
    Word(String),
    /// Anything else, one character at a time.
    Sym(char),
}

/// `sql`'s tokens, without blanks and comments.
fn lex(sql: &str) -> Vec<Tok> {
    let cs: Vec<char> = sql.chars().collect();
    let at = |i: usize| cs.get(i).copied();
    let ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '@' | '$' | '#');
    // Past the closing `close` of a quoted run that starts at `i`, a
    // doubled `close` being one inside it.
    let quoted = |mut i: usize, close: char| {
        let mut inner = String::new();
        i += 1;
        while let Some(c) = at(i) {
            if c == close {
                if at(i + 1) == Some(close) {
                    inner.push(c);
                    i += 2;
                    continue;
                }
                return (i + 1, inner);
            }
            inner.push(c);
            i += 1;
        }
        (i, inner)
    };
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(c) = at(i) {
        if c.is_whitespace() {
            i += 1;
        } else if c == '-' && at(i + 1) == Some('-') {
            while at(i).is_some_and(|c| c != '\n') {
                i += 1;
            }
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
        } else if c == '\'' || (matches!(c, 'n' | 'N') && at(i + 1) == Some('\'')) {
            i = quoted(if c == '\'' { i } else { i + 1 }, '\'').0;
            out.push(Tok::Const(false));
        } else if c == '[' || c == '"' {
            let (next, name) = quoted(i, if c == '[' { ']' } else { '"' });
            i = next;
            out.push(Tok::Word(name.to_lowercase()));
        } else if c == '@' && at(i + 1) == Some('@') {
            let from = i;
            i += 2;
            while at(i).is_some_and(ident) {
                i += 1;
            }
            out.push(Tok::Word(
                cs[from..i].iter().collect::<String>().to_lowercase(),
            ));
        } else if c == '@' {
            i += 1;
            while at(i).is_some_and(ident) {
                i += 1;
            }
            out.push(Tok::Param);
        } else if c.is_ascii_digit() || (c == '.' && at(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            if c == '0' && matches!(at(i + 1), Some('x' | 'X')) {
                i += 2;
                while at(i).is_some_and(|c| c.is_ascii_hexdigit()) {
                    i += 1;
                }
            } else {
                while at(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
                if at(i) == Some('.') {
                    i += 1;
                    while at(i).is_some_and(|c| c.is_ascii_digit()) {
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
            out.push(Tok::Const(true));
        } else if ident(c) {
            let from = i;
            while at(i).is_some_and(ident) {
                i += 1;
            }
            out.push(Tok::Word(
                cs[from..i].iter().collect::<String>().to_lowercase(),
            ));
        } else {
            i += 1;
            out.push(Tok::Sym(c));
        }
    }
    out
}

/// Whether a `-` right after `prev` is a number's sign rather than a
/// subtraction.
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
                | "top"
                | "between"
                | "having"
                | "on"
                | "return"
                | "by"
                | "like"
                | "in"
                | "values"
                | "set"
        ),
        Some(_) => false,
    }
}

/// The statement's tokens, lower-cased, without `AS`, constants and
/// parameters as `?`, and without a leading parameter list (`(@1
/// tinyint)…`): the same for the text as written and as the server
/// parameterized it.
fn shape(sql: &str) -> String {
    let toks = lex(sql);
    let mut start = 0;
    if toks.first() == Some(&Tok::Sym('(')) && toks.get(1) == Some(&Tok::Param) {
        let mut depth = 0;
        for (k, t) in toks.iter().enumerate() {
            match t {
                Tok::Sym('(') => depth += 1,
                Tok::Sym(')') => {
                    depth -= 1;
                    if depth == 0 {
                        start = k + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    let toks = &toks[start..];
    let mut parts: Vec<String> = Vec::new();
    for (k, t) in toks.iter().enumerate() {
        let next_number = matches!(toks.get(k + 1), Some(Tok::Const(true)));
        match t {
            Tok::Sym('-') if next_number && sign_after(k.checked_sub(1).map(|p| &toks[p])) => {}
            Tok::Const(_) | Tok::Param => parts.push("?".into()),
            Tok::Word(w) if w == "as" => {}
            Tok::Word(w) => parts.push(w.clone()),
            Tok::Sym(c) => parts.push(c.to_string()),
        }
    }
    while parts.last().is_some_and(|p| p == ";") {
        parts.pop();
    }
    parts.join(" ")
}

/// `sql` without the blanks around it and its final `;`s.
fn trimmed(sql: &str) -> &str {
    let mut s = sql.trim();
    while let Some(rest) = s.strip_suffix(';') {
        s = rest.trim_end();
    }
    s
}

/// Words too common to narrow anything by.
const KEYWORDS: &[&str] = &[
    "select", "from", "where", "and", "not", "null", "insert", "into", "update", "delete",
    "values", "set", "join", "left", "right", "inner", "outer", "group", "order", "having", "top",
    "case", "when", "then", "else", "end", "distinct", "union", "all", "exists", "like", "between",
    "with", "create", "table", "index", "alter", "drop", "count", "exec", "execute", "nolock",
];

/// The statement's longest words, lower-cased, to narrow the records by.
fn words(sql: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in lex(sql) {
        if let Tok::Word(w) = t {
            if w.len() >= 3
                && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !KEYWORDS.contains(&w.as_str())
                && !out.contains(&w)
            {
                out.push(w);
            }
        }
    }
    out.sort_by_key(|w| std::cmp::Reverse(w.len()));
    out.truncate(MAX_WORDS);
    out
}

/// The records whose batch holds each of `words` (`@P1`…), or the
/// statement itself (`@P1`) when it has none.
fn stats_sql(words: usize) -> String {
    let filter = if words == 0 {
        "CHARINDEX(@P1, st.text) > 0".to_string()
    } else {
        (1..=words)
            .map(|n| format!("CHARINDEX(@P{n}, LOWER(st.text)) > 0"))
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    format!(
        "SELECT TOP ({MAX_CANDIDATES}) CAST(qs.execution_count AS bigint), CAST(qs.total_elapsed_time AS bigint),
                SUBSTRING(st.text, qs.statement_start_offset / 2 + 1,
                          (CASE WHEN qs.statement_end_offset <= 0 THEN DATALENGTH(st.text) ELSE qs.statement_end_offset END
                           - qs.statement_start_offset) / 2 + 1)
           FROM sys.dm_exec_query_stats qs
          CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st
          WHERE qs.execution_count > 0 AND {filter}
          ORDER BY qs.last_execution_time DESC"
    )
}

/// The record of `sql` among (statement, executions, total µs): the
/// statements written as it, else shaped as it; their executions and the
/// mean over all of them, in ms.
fn pick(sql: &str, rows: &[(String, u64, f64)]) -> Option<StatementStats> {
    let exact = trimmed(sql);
    let shaped = shape(exact);
    let tests: [&dyn Fn(&str) -> bool; 2] = [&|q| trimmed(q) == exact, &|q| shape(q) == shaped];
    for test in tests {
        let hits: Vec<&(String, u64, f64)> = rows.iter().filter(|r| test(&r.0)).collect();
        let runs: u64 = hits.iter().map(|r| r.1).sum();
        if runs > 0 {
            let total_us: f64 = hits.iter().map(|r| r.2).sum();
            return Some(StatementStats {
                mean_ms: (total_us / runs as f64 / 1000.0).max(0.0).round() as u64,
                executions: runs,
                source: "sys.dm_exec_query_stats".into(),
            });
        }
    }
    None
}

pub(crate) async fn stats(s: &mut SqlServerSession, sql: &str) -> Result<Option<StatementStats>> {
    let exact = trimmed(sql);
    if !supported(s.variant) || exact.is_empty() {
        return Ok(None);
    }
    let words = words(exact);
    let params: Vec<&str> = if words.is_empty() {
        vec![exact]
    } else {
        words.iter().map(String::as_str).collect()
    };
    let read = async {
        let rows = s.rows(&stats_sql(words.len()), &params).await?;
        let rows: Vec<(String, u64, f64)> = rows
            .iter()
            .filter_map(|r| Some((text(r, 2)?, f(r, 0)?.max(0.0) as u64, f(r, 1)?)))
            .collect();
        Ok(pick(exact, &rows))
    };
    quiet("sys.dm_exec_query_stats", read.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sql_server_and_azure_sql_report() {
        for v in Variant::ALL {
            assert_eq!(
                supported(v),
                matches!(v, Variant::SqlServer | Variant::AzureSql),
                "{v:?}"
            );
        }
    }

    #[test]
    fn progress_reads_the_sessions_request() {
        let sql = progress_sql(57);
        assert!(sql.contains("WHERE r.session_id = 57 AND r.percent_complete > 0"));
        assert!(sql.contains("estimated_completion_time"));
        let p = progress_of(Some(42.5), Some(90_500.0), Some("BACKUP DATABASE".into())).unwrap();
        assert_eq!(
            p,
            StatementProgress {
                percent: Some(42.5),
                remaining_ms: Some(90_500),
                phase: Some("BACKUP DATABASE".into()),
                source: "sys.dm_exec_requests".into(),
            }
        );
        // No estimate yet.
        let p = progress_of(Some(0.4), Some(0.0), Some("DBCC TABLE CHECK".into())).unwrap();
        assert_eq!(p.remaining_ms, None);
        // No percent (a WAITFOR, a SELECT): nothing.
        assert_eq!(
            progress_of(Some(0.0), Some(0.0), Some("WAITFOR".into())),
            None
        );
        assert_eq!(progress_of(None, None, None), None);
        assert_eq!(
            progress_of(Some(100.2), None, None).unwrap().percent,
            Some(100.0)
        );
    }

    #[test]
    fn shapes_match_what_the_server_parameterizes() {
        // What SQL Server 2022 kept for the statement as written.
        let kept = "SELECT [name] [dbine_probe_a] FROM [sys].[objects] WHERE [object_id]=@1";
        let written = "SELECT name AS dbine_probe_a FROM sys.objects WHERE object_id = 3;";
        assert_eq!(shape(kept), shape(written));
        assert_eq!(
            shape(written),
            "select name dbine_probe_a from sys . objects where object_id = ?"
        );
        assert_eq!(
            shape("(@1 tinyint,@2 varchar(8000))SELECT a FROM t WHERE b = @1 AND c = @2"),
            "select a from t where b = ? and c = ?"
        );
        assert_eq!(
            shape("select a -- x\n from T /* y /* z */ */ where b = N'it''s' and c = -1.5e3 and d = e - 2"),
            "select a from t where b = ? and c = ? and d = e - ?"
        );
        assert_eq!(shape("SELECT @@SPID, 0x1F"), "select @@spid , ?");
        assert_ne!(shape("SELECT a FROM t"), shape("SELECT b FROM t"));
    }

    #[test]
    fn lookups_narrow_by_words() {
        assert_eq!(
            words("SELECT name AS customer_name FROM [Sales].[Customers] WHERE id = @id"),
            ["customer_name", "customers", "sales"]
        );
        assert!(words("SELECT 1").is_empty());
        let sql = stats_sql(2);
        assert!(sql
            .contains("CHARINDEX(@P1, LOWER(st.text)) > 0 AND CHARINDEX(@P2, LOWER(st.text)) > 0"));
        assert!(sql.contains("TOP (500)") && sql.contains("dm_exec_query_stats"));
        assert!(stats_sql(0).contains("CHARINDEX(@P1, st.text) > 0"));
    }

    #[test]
    fn the_record_prefers_the_exact_text() {
        let rows = vec![
            ("SELECT name FROM t WHERE id = 3".to_string(), 2, 3000.0),
            (
                "SELECT [name] FROM [t] WHERE [id]=@1".to_string(),
                4,
                40_000.0,
            ),
        ];
        let s = pick("SELECT name FROM t WHERE id = 3;", &rows).unwrap();
        assert_eq!((s.mean_ms, s.executions), (2, 2));
        assert_eq!(s.source, "sys.dm_exec_query_stats");
        let s = pick("select name from t where id = 9", &rows).unwrap();
        assert_eq!((s.mean_ms, s.executions), (7, 6));
        assert_eq!(pick("SELECT other FROM t", &rows), None);
        assert_eq!(
            pick(
                "SELECT name FROM t WHERE id = 3",
                &[("SELECT name FROM t WHERE id = 3".into(), 0, 0.0)]
            ),
            None
        );
    }
}
