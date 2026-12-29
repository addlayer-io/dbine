//! "Consultas costosas" for the engines of the family that keep their own
//! record of finished statements instead of pg_stat_statements:
//!
//! | Engine | Source | Figures | Plan |
//! |---|---|---|---|
//! | CockroachDB | `crdb_internal.statement_statistics` | by hour | the one it used, from its gist |
//! | Redshift | `sys_query_history` | each run, 7 days | the last run's, from `sys_query_explain` |
//! | Yellowbrick | `sys.log_query` | each run, 7 days | the ones it used, from `sys.log_query_explain` |
//! | CrateDB | `sys.jobs_log` | each run, the last ones | estimated now |
//! | Materialize | `mz_internal.mz_recent_activity_log_redacted` | a sample of the runs, 24 h | no |
//! | openGauss | `dbe_perf.statement` | totals | no |
//! | H2 | `INFORMATION_SCHEMA.QUERY_STATISTICS` | totals | estimated now |
//!
//! CrateDB, Yellowbrick and H2 keep the text with its values and no hash of
//! its shape: the values are taken out on the server, and what is left is
//! what the runs are grouped by.
//!
//! Denodo and RisingWave keep no history that SQL can read.

use crate::catalog::{cell, lit};
use crate::plan::{self, StmtKind};
use crate::session::PgSession;
use crate::top_statements::{gone, has_params, num, own_text, MAX_TEXT};
use crate::Variant;
use dbine_driver::sql::{without_values, ScriptDialect};
use dbine_driver::{
    Error, Plan, PlanNode, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement,
    TopStatements, TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan,
    WaitCategory,
};
use std::collections::HashMap;
use tokio_postgres::SimpleQueryRow;

pub(crate) fn support(v: Variant) -> Option<TopStatementsSupport> {
    let of = |window, waits, plans| {
        Some(TopStatementsSupport {
            window,
            waits,
            plans,
            force_plan: false,
        })
    };
    match v {
        Variant::Cockroach | Variant::Redshift | Variant::Yellowbrick => of(true, true, true),
        Variant::CrateDb => of(true, false, true),
        Variant::Materialize => of(true, false, false),
        Variant::OpenGauss => of(false, true, false),
        Variant::H2 => of(false, false, true),
        _ => None,
    }
}

fn source(v: Variant) -> &'static str {
    match v {
        Variant::Cockroach => "crdb_internal.statement_statistics",
        Variant::Redshift => "SYS_QUERY_HISTORY",
        Variant::Yellowbrick => "sys.log_query",
        Variant::CrateDb => "sys.jobs_log",
        Variant::Materialize => "mz_internal.mz_recent_activity_log",
        Variant::OpenGauss => "dbe_perf.statement",
        _ => "INFORMATION_SCHEMA.QUERY_STATISTICS",
    }
}

/// The columns of [`grouped`] that are waits.
fn waits(v: Variant) -> &'static [(&'static str, WaitCategory, &'static str)] {
    match v {
        Variant::Cockroach => &[
            ("w_lock", WaitCategory::Lock, "contentionTime"),
            ("w_other", WaitCategory::Other, "admissionWaitTime"),
        ],
        Variant::Redshift => &[
            ("w_lock", WaitCategory::Lock, "lock_wait_time"),
            ("w_other", WaitCategory::Other, "queue_time"),
        ],
        Variant::Yellowbrick => &[
            ("w_lock", WaitCategory::Lock, "wait_lock_ms"),
            ("w_cpu", WaitCategory::Cpu, "wait_run_cpu_ms"),
            ("w_disk", WaitCategory::Disk, "wait_run_io_ms"),
        ],
        Variant::OpenGauss => &[("w_disk", WaitCategory::Disk, "data_io_time")],
        _ => &[],
    }
}

/// `column` with its strings and numbers replaced by `?`, to group the runs on
/// the server. Never to show: an apostrophe in a comment is enough to leave a
/// value in, so the text shown goes through [`shown`].
fn grouping_text(v: Variant, column: &str) -> String {
    let number = match v {
        // PostgreSQL's expressions have no `\b`.
        Variant::Yellowbrick => r"\m[0-9]+(\.[0-9]+)?\M",
        _ => r"\b[0-9]+(\.[0-9]+)?\b",
    };
    // H2 replaces every match, and takes no `g`.
    let all = if v == Variant::H2 { "" } else { ", 'g'" };
    format!(
        "regexp_replace(regexp_replace({column}, '''([^'']|'''')*''', '?'{all}), '{number}', '?'{all})"
    )
}

/// The id of a text without values.
fn text_id(v: Variant, text: &str) -> String {
    match v {
        Variant::H2 => format!("rawtohex(hash('MD5', {text}))"),
        _ => format!("md5({text})"),
    }
}

/// The runs that overlap the period, as conditions that start with `AND`.
fn period(v: Variant, opts: &TopStatementsOptions) -> String {
    let at = |ms: i64| match v {
        Variant::CrateDb => format!("{ms}::bigint"),
        Variant::Redshift => format!(
            "(TIMESTAMP 'epoch' + {} * INTERVAL '1 second')",
            ms.div_euclid(1000)
        ),
        _ => format!("to_timestamp({})", ms.div_euclid(1000)),
    };
    let (start, end) = match v {
        Variant::Cockroach => ("aggregated_ts", "aggregated_ts + aggregation_interval"),
        Variant::Redshift => ("start_time", "end_time"),
        Variant::Yellowbrick => ("submit_time", "done_time"),
        Variant::CrateDb => ("started", "ended"),
        Variant::Materialize => ("began_at", "finished_at"),
        _ => return String::new(),
    };
    let mut out = String::new();
    if let Some(from) = opts.from {
        out.push_str(&format!(" AND {end} > {}", at(from)));
        if v == Variant::Cockroach {
            // The table is stored by this column, and a day is the longest
            // interval it takes.
            out.push_str(&format!(" AND {start} > {} - INTERVAL '1 day'", at(from)));
        }
    }
    if let Some(to) = opts.to {
        out.push_str(&format!(" AND {start} < {}", at(to)));
    }
    out
}

/// A row per statement: `id`, `query`, `db`, `runs` and `total_ms`, and what
/// the engine has of `max_ms`, `p95_ms`, `cpu_ms`, `row_count`, `reads`,
/// `disk_reads`, `examined`, `last_run` and the waits.
fn grouped(v: Variant, opts: &TopStatementsOptions) -> String {
    let period = period(v, opts);
    let db = |column: &str| {
        opts.database
            .as_deref()
            .filter(|d| !d.is_empty())
            .map(|d| format!(" AND {column} = {}", lit(v, d)))
            .unwrap_or_default()
    };
    match v {
        Variant::Cockroach => {
            // These are measured on a sample of the runs.
            let sampled = |name: &str, per_ms: &str| {
                format!(
                    "sum(sampled * (x->'{name}'->>'mean')::float) / nullif(sum(sampled), 0) * sum(n) {per_ms}"
                )
            };
            format!(
                "SELECT encode(fingerprint_id, 'hex') AS id, max(metadata->>'query') AS query, max(metadata->>'db') AS db,
                        sum(n) AS runs, sum(n * (s->'svcLat'->>'mean')::float) * 1000 AS total_ms,
                        max((s->'latencyInfo'->>'max')::float) * 1000 AS max_ms, {cpu} AS cpu_ms,
                        sum(n * (s->'numRows'->>'mean')::float) AS row_count,
                        sum(n * (s->'rowsRead'->>'mean')::float) AS examined,
                        floor(extract(epoch FROM max((s->>'lastExecAt')::timestamptz)) * 1000) AS last_run,
                        {lock} AS w_lock, {admission} AS w_other
                   FROM (SELECT *, statistics->'statistics' AS s, statistics->'execution_statistics' AS x,
                                (statistics->'statistics'->>'cnt')::float AS n,
                                (statistics->'execution_statistics'->>'cnt')::float AS sampled
                           FROM crdb_internal.statement_statistics
                          WHERE app_name NOT LIKE '$ internal%'{period}{db}) t
                  GROUP BY fingerprint_id",
                cpu = sampled("cpuSQLNanos", "/ 1000000"),
                lock = sampled("contentionTime", "* 1000"),
                admission = sampled("admissionWaitTime", "* 1000"),
                db = db("metadata->>'db'"),
            )
        }
        Variant::Redshift => format!(
            "SELECT trim(generic_query_hash) AS id, max(trim(query_text)) AS query, trim(database_name) AS db,
                    count(*) AS runs, sum(elapsed_time) / 1000.0 AS total_ms, max(elapsed_time) / 1000.0 AS max_ms,
                    sum(returned_rows) AS row_count, max(extract(epoch FROM end_time)::bigint) * 1000 AS last_run,
                    sum(lock_wait_time) / 1000.0 AS w_lock, sum(queue_time) / 1000.0 AS w_other
               FROM sys_query_history
              WHERE status IN ('success', 'failed', 'canceled') AND user_id > 1
                AND trim(generic_query_hash) <> ''{period}{db}
              GROUP BY 1, 3",
            db = db("trim(database_name)"),
        ),
        Variant::Yellowbrick => format!(
            "SELECT {id} AS id, min(query_text) AS query, database_name AS db, count(*) AS runs, sum(total_ms) AS total_ms,
                    max(total_ms) AS max_ms, sum(rows_returned) AS row_count,
                    max(floor(extract(epoch FROM done_time) * 1000)) AS last_run, sum(wait_lock_ms) AS w_lock,
                    sum(wait_run_cpu_ms) AS w_cpu, sum(wait_run_io_ms) AS w_disk
               FROM (SELECT {text} AS x, q.* FROM sys.log_query q
                      WHERE query_text IS NOT NULL{period}{db}) t
              GROUP BY x, database_name",
            id = text_id(v, "x"),
            text = grouping_text(v, "query_text"),
            db = db("database_name"),
        ),
        Variant::CrateDb => format!(
            "SELECT {id} AS id, min(stmt) AS query, count(*) AS runs, sum(ms)::double AS total_ms, max(ms) AS max_ms,
                    percentile(ms, 0.95) AS p95_ms, max(ended_ms) AS last_run
               FROM (SELECT {text} AS x, stmt, ended::bigint - started::bigint AS ms, ended::bigint AS ended_ms
                       FROM sys.jobs_log WHERE stmt <> ''{period}) t
              GROUP BY x",
            id = text_id(v, "x"),
            text = grouping_text(v, "stmt"),
        ),
        // A SUBSCRIBE lasts as long as its client wants.
        Variant::Materialize => format!(
            "SELECT {id} AS id, redacted_sql AS query, database_name AS db, count(*) AS runs, sum(ms) AS total_ms,
                    max(ms) AS max_ms, sum(rows_returned) AS row_count, max(ended_ms) AS last_run
               FROM (SELECT redacted_sql, database_name, rows_returned,
                            extract(epoch FROM finished_at - began_at)::float8 * 1000 AS ms,
                            floor(extract(epoch FROM finished_at)::float8 * 1000) AS ended_ms
                       FROM mz_internal.mz_recent_activity_log_redacted
                      WHERE finished_at IS NOT NULL AND redacted_sql <> ''
                        AND statement_type IS DISTINCT FROM 'subscribe'{period}{db}) t
              GROUP BY redacted_sql, database_name",
            id = text_id(v, "redacted_sql"),
            db = db("database_name"),
        ),
        Variant::OpenGauss => "SELECT unique_sql_id AS id, min(query) AS query, sum(n_calls) AS runs,
                    sum(total_elapse_time) / 1000.0 AS total_ms, max(max_elapse_time) / 1000.0 AS max_ms,
                    sum(cpu_time) / 1000.0 AS cpu_ms, sum(n_returned_rows) AS row_count,
                    sum(n_blocks_fetched) AS reads, sum(n_blocks_fetched - n_blocks_hit) AS disk_reads,
                    sum(n_tuples_returned) AS examined,
                    floor(extract(epoch FROM max(last_updated)) * 1000) AS last_run,
                    sum(data_io_time) / 1000.0 AS w_disk
               FROM dbe_perf.statement
              WHERE n_calls > 0
              GROUP BY unique_sql_id"
            .into(),
        _ => format!(
            "SELECT {id} AS id, min(sql_statement) AS query, sum(execution_count) AS runs, sum(cumulative_execution_time) AS total_ms,
                    max(max_execution_time) AS max_ms, sum(cumulative_row_count) AS row_count
               FROM (SELECT {text} AS x, s.* FROM information_schema.query_statistics s) t
              GROUP BY x",
            id = text_id(v, "x"),
            text = grouping_text(v, "sql_statement"),
        ),
    }
}

fn top_sql(v: Variant, opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Mean => "g.total_ms / nullif(g.runs, 0)",
        TopStatementsOrder::Runs => "g.runs",
        TopStatementsOrder::Cpu if matches!(v, Variant::Cockroach | Variant::OpenGauss) => {
            "g.cpu_ms"
        }
        TopStatementsOrder::Reads if v == Variant::OpenGauss => "g.reads",
        TopStatementsOrder::Reads if v == Variant::Cockroach => "g.examined",
        // Where it doesn't keep them, the total is the closest.
        _ => "g.total_ms",
    };
    format!(
        "SELECT g.* FROM ({}) g ORDER BY {order} DESC NULLS LAST LIMIT {}",
        grouped(v, opts),
        opts.limit()
    )
}

/// The server's clock, and the oldest moment its record covers.
fn clock_sql(v: Variant) -> (&'static str, Option<&'static str>) {
    let now = match v {
        Variant::CrateDb => "SELECT current_timestamp::bigint AS at",
        Variant::Redshift => "SELECT extract(epoch FROM getdate())::bigint * 1000 AS at",
        Variant::H2 => "SELECT floor(extract(epoch FROM current_timestamp) * 1000) AS at",
        _ => "SELECT floor(extract(epoch FROM now()) * 1000) AS at",
    };
    let since = match v {
        Variant::Cockroach => {
            "SELECT floor(extract(epoch FROM min(aggregated_ts)) * 1000) AS at FROM crdb_internal.statement_statistics_persisted"
        }
        Variant::Redshift => {
            "SELECT extract(epoch FROM min(start_time))::bigint * 1000 AS at FROM sys_query_history"
        }
        Variant::Yellowbrick => {
            "SELECT floor(extract(epoch FROM min(submit_time)) * 1000) AS at FROM sys.log_query"
        }
        Variant::CrateDb => "SELECT min(ended)::bigint AS at FROM sys.jobs_log",
        Variant::Materialize => {
            "SELECT floor(extract(epoch FROM min(began_at)) * 1000) AS at FROM mz_internal.mz_recent_activity_log_redacted"
        }
        Variant::OpenGauss => {
            "SELECT floor(extract(epoch FROM pg_catalog.pg_postmaster_start_time()) * 1000) AS at"
        }
        _ => return (now, None),
    };
    (now, Some(since))
}

/// The one row and value of a side read; `None` when the server refuses it.
async fn value(s: &PgSession, sql: &str, column: &str) -> Result<Option<String>> {
    match s.catalog_text(sql).await {
        Ok(rows) => Ok(rows.first().and_then(|r| cell(r, column))),
        Err(Error::Query(e)) => {
            tracing::debug!("{:?}: {column} not read: {e}", s.variant);
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// CockroachDB closes part of `crdb_internal` unless the session opts in.
async fn internals(s: &PgSession, open: bool) {
    if s.variant == Variant::Cockroach {
        let _ = s
            .text(if open {
                "SET allow_unsafe_internals = true"
            } else {
                "RESET allow_unsafe_internals"
            })
            .await;
    }
}

pub(crate) async fn read(
    s: &PgSession,
    support: TopStatementsSupport,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    internals(s, true).await;
    let read = read_open(s, support, opts).await;
    internals(s, false).await;
    read
}

async fn read_open(
    s: &PgSession,
    support: TopStatementsSupport,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let v = s.variant;
    let mut out = TopStatements {
        source: source(v).into(),
        support,
        ..Default::default()
    };
    let rows = match s.catalog_text(&top_sql(v, opts)).await {
        Ok(rows) => rows,
        Err(Error::Query(e)) => {
            out.notes.push(refused(v, &e.to_string()));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    out.statements = rows.iter().filter_map(|r| statement(v, r)).collect();
    let (now, since) = clock_sql(v);
    let instant = |t: Option<String>| {
        t.and_then(|t| t.trim().parse::<f64>().ok())
            .map(|n| n as i64)
    };
    out.read_at = instant(value(s, now, "at").await?);
    if let Some(since) = since {
        out.since = instant(value(s, since, "at").await?);
    }
    if v == Variant::OpenGauss {
        out.counters_since = out.since;
    }
    if matches!(v, Variant::Cockroach | Variant::Yellowbrick) && !out.statements.is_empty() {
        used_plans(s, opts, &mut out).await?;
    }
    notes(s, opts, &mut out).await?;
    Ok(out)
}

/// What it takes to read the source.
fn refused(v: Variant, e: &str) -> String {
    match v {
        Variant::Cockroach => format!(
            "No se pudieron leer las estadísticas de consultas ({e}); hace falta el privilegio VIEWACTIVITY o VIEWACTIVITYREDACTED."
        ),
        Variant::OpenGauss => format!(
            "No se pudo leer dbe_perf.statement ({e}); hace falta el rol monadmin o sysadmin."
        ),
        Variant::Materialize => format!(
            "No se pudo leer el historial de consultas ({e}); hace falta el rol mz_monitor o mz_monitor_redacted."
        ),
        Variant::CrateDb => format!(
            "No se pudo leer sys.jobs_log ({e}); hace falta un superusuario o el privilegio AL."
        ),
        _ => format!("No se pudo leer {} ({e}).", source(v)),
    }
}

fn statement(v: Variant, r: &SimpleQueryRow) -> Option<TopStatement> {
    // `None` too for a column this engine's query doesn't have.
    let get = |name: &str| num(r, name);
    let mut query = cell(r, "query").unwrap_or_default();
    if matches!(
        v,
        Variant::Redshift | Variant::Yellowbrick | Variant::CrateDb | Variant::H2
    ) {
        query = shown(v, &query);
    } else {
        query = crate::top_statements::shown(&query);
    }
    let mut waits: Vec<StatementWait> = waits(v)
        .iter()
        .filter_map(|&(column, category, name)| {
            let ms = get(column).filter(|ms| *ms > 0.0)?;
            Some(StatementWait {
                category,
                name: name.into(),
                ms,
            })
        })
        .collect();
    waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    Some(TopStatement {
        id: cell(r, "id")?,
        text: own_text(&query).chars().take(MAX_TEXT).collect(),
        database: cell(r, "db").filter(|d| !d.is_empty()),
        runs: get("runs").unwrap_or(0.0).max(0.0).round() as u64,
        total_ms: get("total_ms").unwrap_or(0.0),
        max_ms: get("max_ms"),
        p95_ms: get("p95_ms"),
        cpu_ms: get("cpu_ms"),
        rows: get("row_count"),
        logical_reads: get("reads"),
        physical_reads: get("disk_reads"),
        rows_examined: get("examined"),
        last_run: get("last_run").map(|n| n as i64),
        waits,
        plans: vec![],
    })
}

/// The text of a run without its values, where the engine keeps no other.
fn shown(v: Variant, query: &str) -> String {
    if v != Variant::Redshift {
        return without_values(query, &ScriptDialect::postgres());
    }
    // It writes the line breaks as `\n`, and its strings take backslashes.
    let dialect = ScriptDialect {
        backslash_escapes: true,
        dquote_idents: true,
        ..ScriptDialect::postgres()
    };
    without_values(&query.replace("\\r", "").replace("\\n", "\n"), &dialect)
}

/// The plans of the statements read, most used first.
async fn used_plans(
    s: &PgSession,
    opts: &TopStatementsOptions,
    out: &mut TopStatements,
) -> Result<()> {
    let v = s.variant;
    let ids: Vec<String> = out.statements.iter().map(|t| lit(v, &t.id)).collect();
    let (ids, period) = (ids.join(", "), period(v, opts));
    let sql = if v == Variant::Cockroach {
        format!(
            "SELECT encode(fingerprint_id, 'hex') AS id, NULL AS db, encode(plan_hash, 'hex') AS plan,
                    sum((s->>'cnt')::float) AS runs,
                    sum((s->>'cnt')::float * (s->'svcLat'->>'mean')::float) * 1000 AS total_ms,
                    floor(extract(epoch FROM max((s->>'lastExecAt')::timestamptz)) * 1000) AS last_run
               FROM (SELECT *, statistics->'statistics' AS s FROM crdb_internal.statement_statistics
                      WHERE app_name NOT LIKE '$ internal%'{period}) t
              WHERE encode(fingerprint_id, 'hex') IN ({ids}) AND s->'planGists'->>0 <> ''
              GROUP BY fingerprint_id, plan_hash
              ORDER BY runs DESC"
        )
    } else {
        format!(
            "SELECT {id} AS id, database_name AS db, plan_id AS plan, count(*) AS runs, sum(total_ms) AS total_ms,
                    max(floor(extract(epoch FROM done_time) * 1000)) AS last_run
               FROM (SELECT {text} AS x, q.* FROM sys.log_query q
                      WHERE plan_id IS NOT NULL{period}) t
              WHERE {id} IN ({ids})
              GROUP BY x, database_name, plan_id
              ORDER BY count(*) DESC",
            id = text_id(v, "x"),
            text = grouping_text(v, "query_text"),
        )
    };
    let rows = match s.catalog_text(&sql).await {
        Ok(rows) => rows,
        Err(Error::Query(e)) => {
            tracing::debug!("{v:?}: used plans not read: {e}");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let mut plans: HashMap<(String, Option<String>), Vec<UsedPlan>> = HashMap::new();
    for r in &rows {
        let (Some(id), Some(plan)) = (cell(r, "id"), cell(r, "plan")) else {
            continue;
        };
        plans
            .entry((id, cell(r, "db")))
            .or_default()
            .push(UsedPlan {
                id: plan,
                runs: num(r, "runs").unwrap_or(0.0).max(0.0).round() as u64,
                total_ms: num(r, "total_ms").unwrap_or(0.0),
                last_used: num(r, "last_run").map(|n| n as i64),
                ..Default::default()
            });
    }
    for t in &mut out.statements {
        // CockroachDB's id already tells the database.
        let db = t.database.clone().filter(|_| v != Variant::Cockroach);
        t.plans = plans.remove(&(t.id.clone(), db)).unwrap_or_default();
    }
    Ok(())
}

/// What the figures leave out.
async fn notes(s: &PgSession, opts: &TopStatementsOptions, out: &mut TopStatements) -> Result<()> {
    let is_true = |t: Option<String>| t.is_some_and(|t| t.starts_with('t'));
    match s.variant {
        Variant::Cockroach => {
            let on = value(
                s,
                "SHOW CLUSTER SETTING sql.metrics.statement_details.enabled",
                "sql.metrics.statement_details.enabled",
            )
            .await?;
            if on.is_some_and(|t| t.starts_with('f')) {
                out.notes.push("CockroachDB no está guardando estadísticas de consultas: se activan con SET CLUSTER SETTING sql.metrics.statement_details.enabled = true.".into());
            } else if !out.statements.is_empty() {
                out.notes.push("El CPU y las esperas son una estimación: CockroachDB los mide en una muestra de las ejecuciones.".into());
            }
        }
        Variant::Redshift | Variant::Yellowbrick => {
            let me = "SELECT usesuper AS su FROM pg_catalog.pg_user WHERE usename = current_user";
            if !is_true(value(s, me, "su").await?) {
                out.notes.push("Sin ser superusuario, el servidor puede mostrar solo tus propias consultas.".into());
            }
        }
        Variant::CrateDb => {
            let on = value(
                s,
                "SELECT settings['stats']['enabled'] AS x FROM sys.cluster",
                "x",
            )
            .await?;
            if on.is_some_and(|t| t.starts_with('f')) {
                out.notes.push("CrateDB no está guardando las consultas terminadas: se activa con SET GLOBAL PERSISTENT stats.enabled = true.".into());
            }
            let me = "SELECT superuser AS su FROM sys.users WHERE name = current_user";
            if !is_true(value(s, me, "su").await?) {
                out.notes.push("Sin un superusuario o el privilegio AL, CrateDB muestra solo tus propias consultas.".into());
            }
        }
        Variant::Materialize => {
            let setting = "statement_logging_max_sample_rate";
            let rate = value(s, &format!("SHOW {setting}"), setting)
                .await?
                .and_then(|t| t.trim().parse::<f64>().ok());
            if rate == Some(0.0) {
                out.notes.push("Materialize no está guardando el historial de consultas: se activa con statement_logging_max_sample_rate y statement_logging_default_sample_rate.".into());
            } else {
                out.notes.push("Materialize guarda una muestra de las ejecuciones de las últimas 24 horas: las veces y el total pueden ser mayores.".into());
            }
        }
        Variant::OpenGauss => {
            if opts.database.as_deref().is_some_and(|d| !d.is_empty()) {
                out.notes.push("openGauss no dice de qué base es cada consulta: se muestran las de todas.".into());
            }
            let full = "SELECT count(*) AS n, current_setting('instr_unique_sql_count') AS most FROM dbe_perf.statement";
            if let Ok(rows) = s.catalog_text(full).await {
                let r = rows.first();
                let most = r.and_then(|r| num(r, "most")).unwrap_or(0.0);
                if r.and_then(|r| num(r, "n")).is_some_and(|n| n >= most) {
                    out.notes.push(format!(
                        "openGauss llegó a las {most} consultas distintas que guarda y puede no contar las nuevas: el límite es instr_unique_sql_count."
                    ));
                }
            }
        }
        _ if out.statements.is_empty() => out.notes.push(
            "H2 cuenta las consultas solo con SET QUERY_STATISTICS TRUE, y las muestra a un usuario administrador.".into(),
        ),
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// One plan

pub(crate) async fn plan(s: &PgSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    let kept = |plan| StatementPlan {
        plan,
        compiled_params: vec![],
        estimated_now: false,
    };
    match s.variant {
        Variant::Cockroach => {
            internals(s, true).await;
            let plan = cockroach_plan(s, which).await;
            internals(s, false).await;
            plan.map(kept)
        }
        Variant::Redshift => redshift_plan(s, which).await.map(kept),
        Variant::Yellowbrick => yellowbrick_plan(s, which).await.map(kept),
        _ => estimate(s, which).await,
    }
}

async fn cockroach_plan(s: &PgSession, which: &StatementPlanRef) -> Result<Plan> {
    let v = s.variant;
    let one = which
        .plan
        .as_deref()
        .map(|p| format!(" AND encode(plan_hash, 'hex') = {}", lit(v, p)))
        .unwrap_or_default();
    let rows = s
        .catalog_text(&format!(
            "SELECT metadata->>'query' AS query, statistics->'statistics'->'planGists'->>0 AS gist
               FROM crdb_internal.statement_statistics
              WHERE encode(fingerprint_id, 'hex') = {}{one}
                AND statistics->'statistics'->'planGists'->>0 <> ''
              ORDER BY aggregated_ts DESC LIMIT 1",
            lit(v, &which.statement)
        ))
        .await?;
    let row = rows.first().ok_or_else(gone)?;
    let (query, gist) = (cell(row, "query"), cell(row, "gist").ok_or_else(gone)?);
    let raw = s
        .lines(&format!(
            "SELECT crdb_internal.decode_plan_gist({})",
            lit(v, &gist)
        ))
        .await?;
    Ok(plan::cockroach_text(
        &query.unwrap_or_default(),
        &raw,
        false,
    ))
}

/// The plan of the statement's last run that has one: a run answered from
/// the result cache has none.
async fn redshift_plan(s: &PgSession, which: &StatementPlanRef) -> Result<Plan> {
    let v = s.variant;
    let db = which
        .database
        .as_deref()
        .map(|d| format!(" AND trim(h.database_name) = {}", lit(v, d)))
        .unwrap_or_default();
    let rows = s
        .catalog_text(&format!(
            "SELECT trim(h.query_text) AS query, e.child_query_sequence AS part, e.plan_node_id AS id,
                    e.plan_parent_id AS parent, trim(e.plan_node) AS node, trim(e.plan_info) AS info
               FROM sys_query_explain e
               JOIN sys_query_history h ON h.query_id = e.query_id
              WHERE e.query_id = (SELECT max(h.query_id) FROM sys_query_history h
                                    JOIN sys_query_explain x ON x.query_id = h.query_id
                                   WHERE trim(h.generic_query_hash) = {}{db})
              ORDER BY e.child_query_sequence, e.plan_node_id",
            lit(v, &which.statement)
        ))
        .await?;
    // Redshift may split a statement: the last part is the one that answers.
    let last = rows.last().and_then(|r| cell(r, "part"));
    let nodes = rows
        .iter()
        .filter(|r| cell(r, "part") == last)
        .filter_map(|r| {
            let header = cell(r, "node")?;
            let mut node = plan::pg_text_node(header.trim().trim_start_matches("->").trim());
            if let Some(info) = cell(r, "info").filter(|i| !i.is_empty()) {
                node.props.push(plan::split_prop(&info));
            }
            Some((num(r, "id")? as i64, num(r, "parent")? as i64, header, node))
        })
        .collect();
    let query = rows.first().and_then(|r| cell(r, "query"));
    tree(&shown(v, &query.unwrap_or_default()), nodes).ok_or_else(gone)
}

async fn yellowbrick_plan(s: &PgSession, which: &StatementPlanRef) -> Result<Plan> {
    let id = which.plan.as_deref().ok_or_else(gone)?;
    let rows = s
        .catalog_text(&format!(
            "SELECT node_id AS id, parent_id AS parent, type AS op, query_plan AS node
               FROM sys.log_query_explain WHERE plan_id = {} ORDER BY index",
            lit(s.variant, id)
        ))
        .await?;
    let nodes = rows
        .iter()
        .filter_map(|r| {
            let text = cell(r, "node").unwrap_or_default();
            let mut lines = text.lines().map(str::trim);
            let detail = lines.next().unwrap_or_default().to_string();
            let node = PlanNode {
                op: cell(r, "op")?,
                detail,
                props: lines
                    .filter(|l| !l.is_empty())
                    .map(plan::split_prop)
                    .collect(),
                ..Default::default()
            };
            let id = num(r, "id")? as i64;
            Some((id, num(r, "parent").map_or(-1, |p| p as i64), text, node))
        })
        .collect();
    tree("", nodes).ok_or_else(gone)
}

/// The nodes under their parents (id, parent, text, node); one whose parent
/// isn't there is a root.
fn tree(statement: &str, nodes: Vec<(i64, i64, String, PlanNode)>) -> Option<Plan> {
    fn hang(id: i64, children: &mut HashMap<i64, Vec<(i64, PlanNode)>>) -> Vec<PlanNode> {
        let own = children.remove(&id).unwrap_or_default();
        own.into_iter()
            .map(|(id, mut n)| {
                n.children = hang(id, children);
                n
            })
            .collect()
    }
    let raw: Vec<String> = nodes.iter().map(|n| n.2.clone()).collect();
    let ids: std::collections::HashSet<i64> = nodes.iter().map(|n| n.0).collect();
    let mut roots = Vec::new();
    let mut children: HashMap<i64, Vec<(i64, PlanNode)>> = HashMap::new();
    for (id, parent, _, node) in nodes {
        if parent == id || !ids.contains(&parent) {
            roots.push((id, node));
        } else {
            children.entry(parent).or_default().push((id, node));
        }
    }
    let mut roots: Vec<PlanNode> = roots
        .into_iter()
        .map(|(id, mut n)| {
            n.children = hang(id, &mut children);
            n
        })
        .collect();
    let root = match roots.len() {
        0 => return None,
        1 => roots.remove(0),
        _ => PlanNode {
            op: "Plan".into(),
            children: roots,
            ..Default::default()
        },
    };
    Some(Plan {
        statement: statement.into(),
        root,
        actual: false,
        raw_format: "text".into(),
        raw: raw.join("\n"),
    })
}

/// CrateDB and H2 keep no plans, but they do keep the text with its values:
/// the last one with this shape is explained, which doesn't run it.
async fn estimate(s: &PgSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    let v = s.variant;
    let (column, from) = match v {
        Variant::CrateDb => ("stmt", "sys.jobs_log"),
        Variant::H2 => ("sql_statement", "information_schema.query_statistics"),
        _ => {
            return Err(Error::Unsupported(
                "este motor no guarda los planes de las consultas".into(),
            ))
        }
    };
    let latest = if v == Variant::CrateDb {
        " ORDER BY ended DESC"
    } else {
        ""
    };
    let rows = s
        .catalog_text(&format!(
            "SELECT {column} AS query FROM {from} WHERE {} = {}{latest} LIMIT 1",
            text_id(v, &grouping_text(v, column)),
            lit(v, &which.statement)
        ))
        .await?;
    let text = rows
        .first()
        .and_then(|r| cell(r, "query"))
        .ok_or_else(gone)?;
    let mut parts = dbine_driver::sql::split_script(&text, &s.dialect()).into_iter();
    let (Some(stmt), None) = (parts.next().map(|p| p.text), parts.next()) else {
        return Err(gone());
    };
    // Neither has a read-only transaction, and H2 runs a list of statements.
    if !crate::top_statements::surely_one(&stmt) {
        return Err(Error::Unsupported(
            "la consulta tiene un punto y coma adentro y no es seguro que sea una sola: abrila en el editor para ver su plan"
                .into(),
        ));
    }
    let kind = plan::classify(&stmt);
    if kind == StmtKind::Other || (kind == StmtKind::Write && !v.explains_writes()) {
        return Err(Error::Unsupported(format!(
            "{} no da un plan de este tipo de sentencia",
            v.info().name
        )));
    }
    if has_params(&stmt) {
        return Err(Error::Unsupported(
            "el servidor guardó la consulta sin los valores de sus parámetros, y así no puede estimar un plan: abrila en el editor y ponele valores"
                .into(),
        ));
    }
    Ok(StatementPlan {
        plan: s.plan_of(&stmt, false).await?,
        compiled_params: vec![],
        estimated_now: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const COVERED: [Variant; 7] = [
        Variant::Cockroach,
        Variant::Redshift,
        Variant::Yellowbrick,
        Variant::CrateDb,
        Variant::Materialize,
        Variant::OpenGauss,
        Variant::H2,
    ];

    #[test]
    fn each_engine_reads_its_own_record() {
        for v in Variant::ALL {
            assert_eq!(support(v).is_some(), COVERED.contains(&v), "{v:?}");
        }
        for v in COVERED {
            let sql = top_sql(v, &Default::default()).to_lowercase();
            // Materialize is read through its view without values.
            assert!(sql.contains(&source(v).to_lowercase()), "{v:?}: {sql}");
            assert!(sql.ends_with("limit 100"));
            for (column, _, _) in waits(v) {
                assert!(sql.contains(&format!(" as {column}")), "{v:?} {column}");
            }
            assert_eq!(support(v).unwrap().waits, !waits(v).is_empty(), "{v:?}");
        }
    }

    #[test]
    fn the_period_and_the_database_filter_where_there_is_one() {
        let opts = TopStatementsOptions {
            from: Some(1_767_000_000_000),
            to: Some(1_767_003_600_000),
            database: Some("o'b".into()),
            ..Default::default()
        };
        for v in COVERED {
            let (sql, all) = (top_sql(v, &opts), top_sql(v, &Default::default()));
            assert_eq!(
                sql.contains("1767000000") && sql.contains("1767003600"),
                support(v).unwrap().window,
                "{v:?}"
            );
            assert!(!all.contains("1767"));
            assert!(!sql.contains("'o'b'"), "{v:?}");
        }
        let redshift = top_sql(Variant::Redshift, &opts);
        assert!(redshift.contains("end_time > (TIMESTAMP 'epoch' + 1767000000 * INTERVAL"));
        assert!(
            redshift.contains("trim(database_name) = 'o''b'"),
            "{redshift}"
        );
    }

    #[test]
    fn texts_lose_their_values() {
        assert_eq!(
            shown(
                Variant::Redshift,
                r#"SELECT t1.a, "c 2"\nFROM t1 -- ana's\nWHERE n = 'O''Hara\'s 5' AND x IN (1.5, 2e3) AND y=$1"#
            ),
            r#"SELECT t1.a, "c 2" FROM t1 WHERE n = ? AND x IN (?) AND y=$1"#
        );
        // Cut in the middle of a value.
        assert_eq!(shown(Variant::H2, "SELECT 'secr"), "SELECT ?");
        // The server's own replacement only groups: what's read to show is the
        // text of a run.
        for (v, raw) in [
            (Variant::Yellowbrick, "min(query_text) AS query"),
            (Variant::CrateDb, "min(stmt) AS query"),
            (Variant::H2, "min(sql_statement) AS query"),
        ] {
            assert!(top_sql(v, &Default::default()).contains(raw), "{v:?}");
        }
    }

    #[test]
    fn a_plan_is_built_from_ids_and_parents() {
        let node = |op: &str| PlanNode {
            op: op.into(),
            ..Default::default()
        };
        let row = |id, parent, op: &str| (id, parent, op.to_string(), node(op));
        let p = tree(
            "s",
            vec![
                row(1, 0, "Limit"),
                row(2, 1, "Join"),
                row(3, 2, "a"),
                row(4, 2, "b"),
            ],
        )
        .unwrap();
        assert_eq!(p.root.op, "Limit");
        let join = &p.root.children[0];
        assert_eq!(
            (join.children[0].op.as_str(), join.children[1].op.as_str()),
            ("a", "b")
        );
        assert_eq!(
            tree("s", vec![row(1, 0, "x"), row(2, 0, "y")])
                .unwrap()
                .root
                .children
                .len(),
            2
        );
        assert!(tree("s", vec![]).is_none());
        // Two nodes that name each other are no plan, and no endless loop.
        assert!(tree("s", vec![row(1, 2, "x"), row(2, 1, "y")]).is_none());
    }
}
