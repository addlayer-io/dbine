//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]) of
//! ScyllaDB, from `system_traces.node_slow_log`: a row per request over the
//! slow query threshold, on every node, kept a day by default. The log is
//! off until an administrator turns it on in each node. It has no hash of
//! the statement: it is grouped by its text without values.
//!
//! Cassandra keeps no figures by statement (its slow, audit and full query
//! logs go to files), and Amazon Keyspaces only sends metrics by table to
//! CloudWatch.

use crate::monitor::{f, query, s, Rec};
use crate::{CassandraSession, Flavor};
use dbine_driver::sql::ScriptDialect;
use dbine_driver::statement_runs::{top_of_runs, StatementRun};
use dbine_driver::{Error, Result, TopStatements, TopStatementsOptions, TopStatementsSupport};
use futures::StreamExt;
use scylla::statement::{Consistency, Statement};
use scylla::value::{CqlValue, Row};

/// In this module's own statement, to leave it out.
const OWN: &str = "/* dbine top statements */";
const MAX_RUNS: usize = 20_000;
/// Characters kept of a statement at most. CQL can't cut a text, so the log
/// is read by pages of a few and cut as they arrive.
const MAX_TEXT: usize = 4_000;
const PAGE: i32 = 200;

pub(crate) fn support(f: Flavor) -> Option<TopStatementsSupport> {
    (f == Flavor::Scylla).then_some(TopStatementsSupport {
        window: true,
        ..Default::default()
    })
}

fn log_sql(opts: &TopStatementsOptions) -> String {
    let mut only = Vec::new();
    if let Some(from) = opts.from {
        only.push(format!("date >= {from}"));
    }
    if let Some(to) = opts.to {
        only.push(format!("date <= {to}"));
    }
    let (only, filtering) = match only.is_empty() {
        true => (String::new(), ""),
        false => (format!(" WHERE {}", only.join(" AND ")), " ALLOW FILTERING"),
    };
    format!(
        "SELECT date, duration, command, parameters, table_names FROM system_traces.node_slow_log{only} LIMIT {MAX_RUNS}{filtering} {OWN}"
    )
}

/// A UUID is a value the lexer would take for names and numbers.
fn without_uuids(cql: &str) -> String {
    const SHAPE: [usize; 5] = [8, 4, 4, 4, 12];
    let b = cql.as_bytes();
    let uuid_at = |mut i: usize| {
        for (n, len) in SHAPE.iter().enumerate() {
            if n > 0 {
                if b.get(i) != Some(&b'-') {
                    return None;
                }
                i += 1;
            }
            if !b.get(i..i + len)?.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            i += len;
        }
        Some(i)
    };
    let mut out = String::with_capacity(cql.len());
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        match uuid_at(i) {
            Some(end) => {
                out.push_str(&cql[from..i]);
                out.push('0');
                (i, from) = (end, end);
            }
            None => i += 1,
        }
    }
    out.push_str(&cql[from..]);
    out
}

fn run_of(r: &Rec) -> Option<StatementRun> {
    // A prepared statement's text is among the parameters.
    let text = match r.get("parameters") {
        Some(Some(CqlValue::Map(m))) => m.iter().find_map(|(k, v)| match (k, v) {
            (CqlValue::Text(k), CqlValue::Text(v)) if k == "query" => Some(v.clone()),
            _ => None,
        }),
        _ => None,
    }
    .unwrap_or_else(|| s(r, "command"));
    if text.contains(OWN) {
        return None;
    }
    let table = match r.get("table_names") {
        Some(Some(CqlValue::Set(t) | CqlValue::List(t))) => match t.first() {
            Some(CqlValue::Text(t)) => Some(t.clone()),
            _ => None,
        },
        _ => None,
    };
    Some(StatementRun {
        // Before the cut, which could leave half of one.
        text: without_uuids(&text).chars().take(MAX_TEXT).collect(),
        database: table
            .and_then(|t| Some(t.split_once('.')?.0.to_string()))
            .filter(|k| !k.is_empty()),
        started: match r.get("date") {
            Some(Some(CqlValue::Timestamp(t))) => Some(t.0),
            _ => None,
        },
        ms: f(r, "duration")? / 1e3,
        ..Default::default()
    })
}

/// The log's runs, and how many rows it had.
async fn runs(
    s: &scylla::client::session::Session,
    log: Statement,
) -> std::result::Result<(Vec<StatementRun>, usize), String> {
    let pager = s.query_iter(log, ()).await.map_err(|e| e.to_string())?;
    let names: Vec<String> = pager
        .column_specs()
        .iter()
        .map(|c| c.name().to_string())
        .collect();
    let mut rows = pager.rows_stream::<Row>().map_err(|e| e.to_string())?;
    let (mut out, mut read) = (Vec::new(), 0);
    while let Some(r) = rows.next().await {
        let r = r.map_err(|e| e.to_string())?;
        read += 1;
        out.extend(run_of(&names.iter().cloned().zip(r.columns).collect()));
    }
    Ok((out, read))
}

pub(crate) async fn read(
    s: &CassandraSession,
    dialect: &ScriptDialect,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let Some(support) = support(s.flavor) else {
        return Err(Error::Unsupported(
            "este servidor no guarda un historial de consultas".into(),
        ));
    };
    let mut out = TopStatements {
        source: "system_traces.node_slow_log".into(),
        support,
        read_at: Some(chrono::Utc::now().timestamp_millis()),
        ..Default::default()
    };
    // `system_traces` has two copies: on one node the default level fails.
    let mut log = Statement::new(log_sql(opts));
    log.set_consistency(Consistency::One);
    log.set_page_size(PAGE);
    let (mut runs, read) = match runs(&s.session, log).await {
        Ok(r) => r,
        Err(e) => {
            // The error is only text: another read tells a lost connection.
            if query(&s.session, "SELECT key FROM system.local")
                .await
                .is_err()
            {
                return Err(Error::Connect(e));
            }
            out.notes.push(format!(
                "No se pudo leer system_traces.node_slow_log (hace falta SELECT sobre system_traces): {e}"
            ));
            return Ok(out);
        }
    };
    let cut = read >= MAX_RUNS;
    out.since = runs.iter().filter_map(|r| r.started).min();
    if let Some(db) = opts.database.as_deref().filter(|d| !d.is_empty()) {
        runs.retain(|r| r.database.as_deref() == Some(db));
    }
    out.statements = top_of_runs(runs, dialect, opts);
    if cut {
        out.notes.push(format!(
            "El registro tiene muchas consultas en el período: se leyeron {MAX_RUNS}."
        ));
    }
    out.notes.push(
        "ScyllaDB solo registra las consultas que superan un umbral, y solo si el registro de consultas lentas está activado en cada nodo (API REST: storage_service/slow_query?enable=true&threshold=<µs>)."
            .into(),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scylla::value::CqlTimestamp;

    fn rec(query: &str) -> Rec {
        let t = |s: &str| CqlValue::Text(s.into());
        [
            ("date", CqlValue::Timestamp(CqlTimestamp(5))),
            ("duration", CqlValue::Int(2500)),
            ("command", t("Execute")),
            (
                "parameters",
                CqlValue::Map(vec![(t("query"), t(query)), (t("param[0]"), t("ana"))]),
            ),
            ("table_names", CqlValue::Set(vec![t("ks.t")])),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), Some(v)))
        .collect()
    }

    fn top(queries: &[&str]) -> Vec<dbine_driver::TopStatement> {
        let runs = queries.iter().filter_map(|q| run_of(&rec(q)));
        let d = crate::drivers()[0].script_dialect();
        top_of_runs(runs, &d, &Default::default())
    }

    #[test]
    fn requests_add_up_without_their_values() {
        let l = top(&[
            "SELECT a FROM ks.t WHERE id = e50e8400-e29b-41d4-a716-446655440000 AND k = 'ana'",
            "SELECT a FROM ks.t WHERE id = 150e8400-e29b-41d4-a716-446655440001 AND k = $$e'va$$",
            &log_sql(&Default::default()),
        ]);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].text, "SELECT a FROM ks.t WHERE id = ? AND k = ?");
        assert_eq!((l[0].runs, l[0].total_ms, l[0].last_run), (2, 5.0, Some(5)));
        assert_eq!(l[0].database.as_deref(), Some("ks"));
        assert_eq!(
            top(&["SELECT ñ FROM t // it's\n WHERE k = 'ana'"])[0].text,
            "SELECT ñ FROM t WHERE k = ?"
        );
    }

    #[test]
    fn a_long_text_is_cut_and_shows_no_value() {
        let id = "e50e8400-e29b-41d4-a716-446655440000";
        let sql = |start: &str, tail: &str| {
            format!("{start}{}{tail}", " ".repeat(MAX_TEXT - 4 - start.len()))
        };
        for tail in [id.to_string(), format!("'secreto{}'", "x".repeat(MAX_TEXT))] {
            let l = top(&[&sql("SELECT a FROM ks.t WHERE id =", &tail)]);
            assert_eq!(l[0].text, "SELECT a FROM ks.t WHERE id = ?");
        }
        let run = run_of(&rec(&"x".repeat(3 * MAX_TEXT))).unwrap();
        assert_eq!(run.text.len(), MAX_TEXT);
    }

    #[test]
    fn the_period_is_the_servers_to_filter() {
        let sql = log_sql(&TopStatementsOptions {
            from: Some(1),
            to: Some(2),
            ..Default::default()
        });
        assert!(
            sql.contains("WHERE date >= 1 AND date <= 2 LIMIT 20000 ALLOW FILTERING"),
            "{sql}"
        );
    }

    #[test]
    fn only_scylladb_has_a_source() {
        assert!(support(Flavor::Scylla).is_some());
        assert!(support(Flavor::Cassandra).is_none() && support(Flavor::Keyspaces).is_none());
    }
}
