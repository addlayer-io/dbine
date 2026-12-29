//! "Consultas costosas" for the engines that speak TDS and have neither
//! Query Store nor SQL Server's plan cache:
//!
//! - **Fabric** (warehouse and SQL analytics endpoint):
//!   `queryinsights.exec_requests_history`, each run of the last 30 days, up
//!   to 15 minutes late.
//! - **Synapse's serverless pool**: `sys.dm_exec_requests_history`.
//! - **Babelfish**: pg_stat_statements, PostgreSQL's extension underneath,
//!   which adds up every T-SQL database.
//!
//! The first two group by the engine's query hash and only have the text of
//! each run, so its values are taken out here. None of them keeps a plan.

use crate::monitor::f;
use crate::top_statements::{bracket, count, epoch, int, refused, text, MAX_TEXT};
use crate::SqlServerSession;
use dbine_driver::{
    Result, TopStatement, TopStatements, TopStatementsOptions, TopStatementsOrder,
    TopStatementsSupport,
};

pub(crate) const RUNS: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: false,
    force_plan: false,
};

pub(crate) const TOTALS: TopStatementsSupport = TopStatementsSupport {
    window: false,
    ..RUNS
};

/// Epoch milliseconds as a `datetime2` in UTC.
fn instant(ms: i64) -> String {
    format!(
        "DATEADD(second, {}, CAST('19700101' AS datetime2(6)))",
        ms.div_euclid(1000)
    )
}

fn period(opts: &TopStatementsOptions) -> String {
    let mut out = String::new();
    if let Some(from) = opts.from {
        out.push_str(&format!(" AND end_time > {}", instant(from)));
    }
    if let Some(to) = opts.to {
        out.push_str(&format!(" AND start_time < {}", instant(to)));
    }
    out
}

/// One row per query hash of a history that has a row per run. `cpu` and
/// `rows` are its columns for them, when it has them.
fn runs_sql(
    from: &str,
    query: &str,
    cpu: Option<&str>,
    rows: Option<&str>,
    opts: &TopStatementsOptions,
) -> String {
    let sum = |c: Option<&str>| {
        c.map_or("CAST(NULL AS float)".into(), |c| {
            format!("SUM(CAST({c} AS float))")
        })
    };
    let total = "SUM(CAST(total_elapsed_time_ms AS float))";
    let order = match opts.order_by {
        TopStatementsOrder::Mean => format!("{total} / COUNT_BIG(*)"),
        TopStatementsOrder::Runs => "COUNT_BIG(*)".into(),
        TopStatementsOrder::Cpu if cpu.is_some() => sum(cpu),
        // It counts megabytes, not pages: the total is the closest.
        _ => total.into(),
    };
    // Style 1: hexadecimal if the hash is binary, and nothing changes if it's
    // text (the serverless view's types aren't documented).
    format!(
        "SELECT TOP ({limit}) CONVERT(varchar(200), query_hash, 1), CAST(COUNT_BIG(*) AS float), {total},
                CAST(MAX(total_elapsed_time_ms) AS float), {cpu}, {rows}, {last}, MAX(LEFT({query}, 8000))
           FROM {from}
          WHERE query_hash IS NOT NULL AND end_time IS NOT NULL{period}
          GROUP BY query_hash
          ORDER BY {order} DESC",
        limit = opts.limit(),
        cpu = sum(cpu),
        rows = sum(rows),
        last = epoch("MAX(end_time)"),
        period = period(opts),
    )
}

/// `db`: the database whose views to read, as a prefix (`[db].`), or
/// nothing for the session's.
fn insights_sql(db: &str, opts: &TopStatementsOptions) -> String {
    runs_sql(
        &format!("{db}queryinsights.exec_requests_history"),
        "command",
        Some("allocated_cpu_time_ms"),
        Some("row_count"),
        opts,
    )
}

fn serverless_sql(opts: &TopStatementsOptions) -> String {
    runs_sql(
        "sys.dm_exec_requests_history",
        "query_text",
        None,
        None,
        opts,
    )
}

async fn read_runs(
    s: &mut SqlServerSession,
    sql: &str,
    from: &str,
    source: &str,
    database: Option<&str>,
) -> Result<std::result::Result<TopStatements, String>> {
    let rows = match refused(s.rows(sql, &[]).await)? {
        Ok(rows) => rows,
        Err(e) => return Ok(Err(e)),
    };
    let mut out = TopStatements {
        source: source.into(),
        support: RUNS,
        ..Default::default()
    };
    for r in rows.iter() {
        let Some(id) = text(r, 0) else { continue };
        out.statements.push(TopStatement {
            id,
            text: masked(text(r, 7).unwrap_or_default().trim()),
            database: database.map(str::to_string),
            runs: count(r, 1),
            total_ms: f(r, 2).unwrap_or(0.0),
            max_ms: f(r, 3),
            cpu_ms: f(r, 4),
            rows: f(r, 5),
            last_run: int(r, 6),
            ..Default::default()
        });
    }
    let clock = format!(
        "SELECT {}, {} FROM {from}",
        epoch("MIN(start_time)"),
        epoch("GETUTCDATE()")
    );
    if let Ok(rows) = refused(s.rows(&clock, &[]).await)? {
        if let Some(r) = rows.first() {
            out.since = int(r, 0);
            out.read_at = int(r, 1);
        }
    }
    Ok(Ok(out))
}

/// `None` when the server has no query insights, which Synapse's serverless
/// pool doesn't: both give the same `EngineEdition`.
async fn insights(
    s: &mut SqlServerSession,
    opts: &TopStatementsOptions,
) -> Result<std::result::Result<TopStatements, String>> {
    let current = s.rows("SELECT DB_NAME()", &[]).await?;
    let current = current.first().and_then(|r| text(r, 0));
    let wanted = opts.database.as_deref().filter(|d| !d.is_empty());
    let prefix = match wanted {
        Some(db) if current.as_deref() != Some(db) => format!("{}.", bracket(db)),
        _ => String::new(),
    };
    let database = wanted.map(str::to_string).or(current);
    let read = read_runs(
        s,
        &insights_sql(&prefix, opts),
        &format!("{prefix}queryinsights.exec_requests_history"),
        "Query insights",
        database.as_deref(),
    )
    .await?;
    Ok(read.map(|mut top| {
        top.notes.push(
            "Fabric tarda hasta 15 minutos en sumar una consulta terminada, y guarda 30 días."
                .into(),
        );
        top
    }))
}

pub(crate) async fn fabric(
    s: &mut SqlServerSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    Ok(insights(s, opts).await?.unwrap_or_else(|e| TopStatements {
        source: "Query insights".into(),
        support: RUNS,
        notes: vec![format!(
            "No se pudo leer queryinsights.exec_requests_history ({e}); hace falta el rol Colaborador o superior en el área de trabajo."
        )],
        ..Default::default()
    }))
}

/// `EngineEdition` 11: Synapse's serverless pool, or Fabric through a SQL
/// Server connection.
pub(crate) async fn serverless(
    s: &mut SqlServerSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    if let Ok(top) = insights(s, opts).await? {
        return Ok(top);
    }
    const SOURCE: &str = "sys.dm_exec_requests_history";
    Ok(read_runs(s, &serverless_sql(opts), SOURCE, SOURCE, None)
        .await?
        .unwrap_or_else(|e| TopStatements {
            source: SOURCE.into(),
            support: RUNS,
            notes: vec![format!(
                "No se pudo leer {SOURCE} ({e}); hace falta el permiso VIEW SERVER STATE."
            )],
            ..Default::default()
        }))
}

/// `schema`: the extension's, quoted.
fn babelfish_sql(schema: &str, opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        // It keeps no CPU time: the total is the closest.
        TopStatementsOrder::Total | TopStatementsOrder::Cpu => "SUM(total_exec_time)",
        TopStatementsOrder::Mean => "SUM(total_exec_time) / NULLIF(SUM(calls), 0)",
        TopStatementsOrder::Reads => "SUM(shared_blks_hit + shared_blks_read)",
        TopStatementsOrder::Runs => "SUM(calls)",
    };
    format!(
        "SELECT TOP ({limit}) CAST(queryid AS varchar(20)), CAST(SUM(calls) AS float), SUM(total_exec_time),
                MAX(max_exec_time), CAST(SUM(rows) AS float), CAST(SUM(shared_blks_hit + shared_blks_read) AS float),
                CAST(SUM(shared_blks_read) AS float), CAST(MIN(LEFT(query, {MAX_TEXT})) AS nvarchar(max))
           FROM {schema}.pg_stat_statements
          WHERE queryid IS NOT NULL AND calls > 0
          GROUP BY queryid
          ORDER BY {order} DESC",
        limit = opts.limit(),
    )
}

pub(crate) async fn babelfish(
    s: &mut SqlServerSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "pg_stat_statements".into(),
        support: TOTALS,
        ..Default::default()
    };
    let schema = "SELECT CAST(n.nspname AS varchar(128)) FROM pg_catalog.pg_extension e
                    JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
                   WHERE e.extname = 'pg_stat_statements'";
    let rows = s.rows(schema, &[]).await?;
    let Some(schema) = rows.first().and_then(|r| text(r, 0)) else {
        out.notes.push("Falta la extensión pg_stat_statements. Se activa con shared_preload_libraries (pide reiniciar el servidor) y EXEC sp_execute_postgresql 'CREATE EXTENSION pg_stat_statements WITH SCHEMA sys'.".into());
        return Ok(out);
    };
    let schema = bracket(&schema);
    let rows = match refused(s.rows(&babelfish_sql(&schema, opts), &[]).await)? {
        Ok(rows) => rows,
        Err(e) => {
            out.notes
                .push(format!("No se pudo leer pg_stat_statements ({e})."));
            return Ok(out);
        }
    };
    for r in rows.iter() {
        let Some(id) = text(r, 0) else { continue };
        out.statements.push(TopStatement {
            id,
            text: text(r, 7).unwrap_or_default().trim().to_string(),
            runs: count(r, 1),
            total_ms: f(r, 2).unwrap_or(0.0),
            max_ms: f(r, 3),
            rows: f(r, 4),
            logical_reads: f(r, 5),
            physical_reads: f(r, 6),
            ..Default::default()
        });
    }
    if opts.database.as_deref().is_some_and(|d| !d.is_empty()) {
        out.notes.push(
            "Babelfish no dice de qué base es cada consulta: se muestran las de todas.".into(),
        );
    }
    let clock = format!(
        "SELECT {}, {} FROM {schema}.pg_stat_statements_info",
        epoch("CAST(stats_reset AS datetime2)"),
        epoch("GETUTCDATE()")
    );
    if let Ok(rows) = refused(s.rows(&clock, &[]).await)? {
        if let Some(r) = rows.first() {
            out.counters_since = int(r, 0);
            out.since = out.counters_since;
            out.read_at = int(r, 1);
        }
    }
    let hidden = format!(
        "SELECT CAST(COUNT(*) AS float) FROM {schema}.pg_stat_statements WHERE query = '<insufficient privilege>'"
    );
    if let Ok(rows) = refused(s.rows(&hidden, &[]).await)? {
        if rows.first().is_some_and(|r| count(r, 0) > 0) {
            out.notes.push(
                "Hay consultas de otros usuarios que no se muestran: hace falta el rol pg_read_all_stats."
                    .into(),
            );
        }
    }
    Ok(out)
}

/// The text of one run without its values.
fn masked(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut word = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                while let Some(q) = chars.next() {
                    if q == '\'' && chars.next_if_eq(&'\'').is_none() {
                        break;
                    }
                }
                out.push('?');
            }
            '"' | '[' => {
                let close = if c == '[' { ']' } else { '"' };
                out.push(c);
                for q in chars.by_ref() {
                    out.push(q);
                    if q == close {
                        break;
                    }
                }
            }
            '0'..='9' if !word => {
                while chars
                    .next_if(|n| n.is_ascii_alphanumeric() || *n == '.')
                    .is_some()
                {}
                out.push('?');
            }
            _ => out.push(c),
        }
        word = c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_is_filtered_by_the_period() {
        let opts = TopStatementsOptions {
            from: Some(1_767_000_000_000),
            to: Some(1_767_003_600_000),
            limit: 7,
            ..Default::default()
        };
        let sql = insights_sql("[v]]1].", &opts);
        assert!(sql.starts_with("SELECT TOP (7) "));
        assert!(sql.contains("FROM [v]]1].queryinsights.exec_requests_history"));
        assert!(sql.contains("end_time > DATEADD(second, 1767000000,"));
        assert!(sql.contains("start_time < DATEADD(second, 1767003600,"));
        assert!(!insights_sql("", &Default::default()).contains("end_time >"));
    }

    #[test]
    fn what_the_engine_doesnt_keep_is_null_and_never_ranks() {
        let opts = TopStatementsOptions {
            order_by: TopStatementsOrder::Cpu,
            ..Default::default()
        };
        assert!(insights_sql("", &opts)
            .ends_with("ORDER BY SUM(CAST(allocated_cpu_time_ms AS float)) DESC"));
        let sql = serverless_sql(&opts);
        assert!(sql.ends_with("ORDER BY SUM(CAST(total_elapsed_time_ms AS float)) DESC"));
        assert!(sql.contains("CAST(NULL AS float), CAST(NULL AS float)"));
        assert!(sql.contains("MAX(LEFT(query_text, 8000))"));
    }

    #[test]
    fn texts_lose_their_values() {
        assert_eq!(
            masked("SELECT [c 1], t2.a FROM t2 WHERE n = N'O''Hara 5' AND x > 1.5e3 AND y = @p1"),
            "SELECT [c 1], t2.a FROM t2 WHERE n = N? AND x > ? AND y = @p1"
        );
        assert_eq!(masked("SELECT 'secr"), "SELECT ?");
    }
}
