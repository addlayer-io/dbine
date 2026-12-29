//! "Consultas costosas" for InfluxDB 3 from `system.queries`, the server's
//! log of its latest queries (`--query-log-size`, 1000 by default). It has no
//! normalized text, so runs are added up by their text without values, and
//! no database: the whole server is read.
//!
//! InfluxDB 1.x (`SHOW QUERIES`) only shows what runs now, and 2.x writes its
//! query log to the server's own log: neither keeps a history to read.

use crate::profiler::{iso_duration_ms, text, v3_sql};
use crate::v3::SqlSession;
use dbine_driver::sql::{without_values, ScriptDialect};
use dbine_driver::statement_runs::{epoch_ms, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementWait, TopStatements, TopStatementsOptions, TopStatementsSupport,
    WaitCategory,
};
use serde_json::Value as J;

/// Starts this module's own reads, to leave them out.
const OWN: &str = "/* dbine top statements */";
/// Queries read, the newest first.
const QUERIES: usize = 10_000;
/// Characters read of a statement at most: a load's values can take
/// megabytes.
const MAX_TEXT: usize = 4_000;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: false,
    force_plan: false,
};

/// InfluxQL without its values, which SQL's rules would misread: `\'`
/// escapes a quote, and a regular expression can have loose ones.
fn influxql_without_values(q: &str) -> String {
    let dialect = ScriptDialect {
        backslash_escapes: true,
        dquote_idents: true,
        dquote_backslash: true,
        ..ScriptDialect::generic()
    };
    without_values(&without_regexes(q), &dialect)
}

/// InfluxQL with each `/…/` as `''`.
fn without_regexes(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    let mut rest = q;
    // The end of what starts with `open` and ends at `close`.
    let quoted = |s: &str, close: char| {
        let mut escaped = false;
        s.char_indices()
            .skip(1)
            .find(|(_, c)| {
                let end = *c == close && !escaped;
                escaped = *c == '\\' && !escaped;
                end
            })
            .map_or(s.len(), |(i, c)| i + c.len_utf8())
    };
    while let Some(c) = rest.chars().next() {
        let end = match c {
            '\'' | '"' => quoted(rest, c),
            '-' if rest.starts_with("--") => rest.find('\n').unwrap_or(rest.len()),
            '/' if rest.starts_with("/*") => rest.find("*/").map_or(rest.len(), |i| i + 2),
            '/' if !after_operand(&out) => {
                rest = &rest[quoted(rest, '/')..];
                out.push_str("''");
                continue;
            }
            _ => c.len_utf8(),
        };
        out.push_str(&rest[..end]);
        rest = &rest[end..];
    }
    out
}

/// Whether a `/` after `before` divides.
fn after_operand(before: &str) -> bool {
    let before = before.trim_end();
    let word = before
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or("");
    const KEYWORDS: [&str; 7] = ["select", "from", "by", "where", "and", "or", "measurement"];
    if !word.is_empty() {
        return !KEYWORDS.iter().any(|k| word.eq_ignore_ascii_case(k));
    }
    before.ends_with([')', '"', '\''])
}

fn run(cols: &[String], r: &[J]) -> Option<StatementRun> {
    let get = |name: &str| {
        let i = cols.iter().position(|c| c == name)?;
        r.get(i).filter(|v| !v.is_null()).map(text)
    };
    let ms = |name: &str| get(name).as_deref().and_then(iso_duration_ms);
    Some(StatementRun {
        text: match get("query_type").as_deref() {
            Some("influxql") => influxql_without_values(&get("query_text")?),
            _ => get("query_text")?,
        },
        started: get("issue_time").as_deref().and_then(epoch_ms),
        ms: ms("duration")?,
        cpu_ms: ms("compute"),
        waits: ms("permit")
            .map(|ms| StatementWait {
                category: WaitCategory::Other,
                name: "permit_duration".into(),
                ms,
            })
            .into_iter()
            .collect(),
        ..Default::default()
    })
}

pub(crate) async fn read(s: &mut SqlSession, opts: &TopStatementsOptions) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "system.queries".into(),
        support: SUPPORT,
        ..Default::default()
    };
    // Any database sees the whole log.
    let db = opts
        .database
        .clone()
        .filter(|d| !d.is_empty())
        .or_else(|| s.db.clone())
        .unwrap_or_else(|| "_internal".into());
    let sql = format!(
        "{OWN} SELECT CAST(issue_time AS VARCHAR) AS issue_time, query_type, \
                substr(query_text, 1, {MAX_TEXT}) AS query_text, \
                CAST(end2end_duration AS VARCHAR) AS duration, CAST(compute_duration AS VARCHAR) AS compute, \
                CAST(permit_duration AS VARCHAR) AS permit \
         FROM system.queries WHERE running = false AND query_text NOT LIKE '{OWN}%' \
         ORDER BY issue_time DESC LIMIT {QUERIES}"
    );
    let (cols, rows) = match v3_sql(s, &db, &sql).await {
        Ok(r) => r,
        Err(e @ (Error::Query(_) | Error::AuthFailed(_))) => {
            out.notes.push(format!(
                "No se pudo leer system.queries ({e}): hace falta un token de administrador o con acceso a las tablas de sistema."
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    let runs: Vec<StatementRun> = rows.iter().filter_map(|r| run(&cols, r)).collect();
    out.since = runs.iter().filter_map(|r| r.started).min();
    out.notes.push(
        "InfluxDB 3 guarda solo las últimas consultas de todo el servidor (1000 por omisión, --query-log-size), sin indicar la base."
            .into(),
    );
    let inside = runs.into_iter().filter(|r| {
        let at = r.started.unwrap_or(0);
        opts.from.is_none_or(|f| at >= f) && opts.to.is_none_or(|t| at < t)
    });
    out.statements = top_of_runs(inside, &ScriptDialect::generic(), opts);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_row_of_the_log_is_a_run() {
        let cols = ["issue_time", "query_text", "duration", "compute", "permit"].map(String::from);
        let row = [
            json!("1970-01-01T00:00:05.855241632"),
            json!("SELECT 1"),
            json!("PT0.25S"),
            json!(null),
            json!("PT0.002S"),
        ];
        let r = run(&cols, &row).unwrap();
        assert_eq!((r.ms, r.started, r.cpu_ms), (250.0, Some(5855), None));
        assert_eq!(r.waits[0].ms, 2.0);
    }

    #[test]
    fn each_language_loses_its_values_by_its_own_rules() {
        let shown = |kind: &str, q: &str| {
            let cols = ["query_type", "query_text", "duration"].map(String::from);
            let r = run(&cols, &[json!(kind), json!(q), json!("PT1S")]).unwrap();
            let d = ScriptDialect::generic();
            top_of_runs([r], &d, &Default::default())[0].text.clone()
        };
        for (q, t) in [
            (
                r"SELECT a FROM cpu WHERE h = 'it\'s' AND b = 'secret'",
                "SELECT a FROM cpu WHERE h = ? AND b = ?",
            ),
            (
                r#"SELECT "a\"b" / 2 FROM /it's/ WHERE h =~ /o'x\/y/ AND b = 'secret'"#,
                r#"SELECT "a\"b" / ? FROM ? WHERE h =~ ? AND b = ?"#,
            ),
            (
                "SELECT (a) / b FROM c -- it's /\nWHERE h !~ /x'/ AND b = 'secret'",
                "SELECT (a) / b FROM c WHERE h !~ ? AND b = ?",
            ),
            // Cut inside a string and inside an expression.
            (
                r"SELECT a FROM c WHERE h = 'it\'s sec",
                "SELECT a FROM c WHERE h = ?",
            ),
            (
                "SELECT a FROM c WHERE h =~ /it's sec",
                "SELECT a FROM c WHERE h =~ ?",
            ),
        ] {
            assert_eq!(shown("influxql", q), t);
        }
        // In SQL a backslash is a character more.
        assert_eq!(
            shown(
                "sql",
                r"SELECT a / b FROM c WHERE h = 'x\' AND b = 'secret'"
            ),
            "SELECT a / b FROM c WHERE h = ? AND b = ?"
        );
    }
}
