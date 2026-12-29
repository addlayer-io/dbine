//! "Consultas costosas" for SQL Server and Azure SQL:
//!
//! - **Query Store** of one database (2016+), when it is on: figures by
//!   period, the plans each query used and, since 2017, what it waited for.
//!   It needs VIEW DATABASE STATE there.
//! - **The plan cache** (`sys.dm_exec_query_stats`) otherwise, or for the
//!   whole server: totals since each plan was compiled, so what the server
//!   evicted is missing. It needs VIEW SERVER STATE.
//!
//! Statements are Query Store's `query_id`, or the cache's `query_hash`
//! (`0x…`), and plans its `plan_id` or `query_plan_hash`: the shape of the id
//! says where it came from.
//!
//! Synapse's dedicated pool has Query Store too, without CPU, reads or rows
//! (it stores zeros), and can't force a plan. The engines without either are
//! in [`crate::top_history`].

use crate::monitor::f;
use crate::plan;
use crate::variant::Variant;
use crate::SqlServerSession;
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan, WaitCategory,
};
use std::collections::HashMap;
use tiberius::Row;

/// Characters of a statement's text read at most.
pub(crate) const MAX_TEXT: usize = 32_000;

pub(crate) fn support(v: Variant) -> Option<TopStatementsSupport> {
    Some(match v {
        Variant::SqlServer | Variant::AzureSql => QUERY_STORE,
        Variant::Fabric => crate::top_history::RUNS,
        Variant::Babelfish => crate::top_history::TOTALS,
    })
}

/// `EngineEdition` of Synapse's dedicated pool.
const SYNAPSE: i64 = 6;
/// Of its serverless pool, and of Fabric.
const SERVERLESS: i64 = 11;

const QUERY_STORE: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: true,
    force_plan: true,
};

const CACHE: TopStatementsSupport = TopStatementsSupport {
    window: false,
    waits: false,
    plans: true,
    force_plan: false,
};

pub(crate) fn text(r: &Row, i: usize) -> Option<String> {
    r.try_get::<&str, _>(i).ok().flatten().map(str::to_string)
}

pub(crate) fn int(r: &Row, i: usize) -> Option<i64> {
    f(r, i).map(|v| v as i64)
}

pub(crate) fn count(r: &Row, i: usize) -> u64 {
    f(r, i).unwrap_or(0.0).max(0.0) as u64
}

pub(crate) fn bracket(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// A `datetimeoffset` or UTC `datetime` expression as epoch milliseconds.
pub(crate) fn epoch(e: &str) -> String {
    format!("CAST(DATEDIFF(second, '19700101', {e}) AS bigint) * 1000")
}

/// Epoch milliseconds as a `datetimeoffset` in UTC.
fn instant(ms: i64) -> String {
    format!(
        "TODATETIMEOFFSET(DATEADD(second, {}, CAST('19700101' AS datetime2)), 0)",
        ms.div_euclid(1000)
    )
}

/// The error's text when the server refused the read; the rest (a lost
/// connection) goes on.
pub(crate) fn refused<T>(r: Result<T>) -> Result<std::result::Result<T, String>> {
    match r {
        Ok(v) => Ok(Ok(v)),
        Err(Error::Query(e)) => Ok(Err(e.to_string())),
        Err(e) => Err(e),
    }
}

pub(crate) async fn read(
    s: &mut SqlServerSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    match s.variant {
        Variant::Fabric => return crate::top_history::fabric(s, opts).await,
        Variant::Babelfish => return crate::top_history::babelfish(s, opts).await,
        Variant::SqlServer | Variant::AzureSql => {}
    }
    let edition = "SELECT CAST(SERVERPROPERTY('EngineEdition') AS int), DB_NAME()";
    let rows = s.rows(edition, &[]).await?;
    let edition = rows.first().and_then(|r| int(r, 0));
    if edition == Some(SERVERLESS) {
        return crate::top_history::serverless(s, opts).await;
    }
    let synapse = edition == Some(SYNAPSE);
    // Synapse has no plan cache to read for the whole server.
    let here = rows.first().and_then(|r| text(r, 1)).filter(|_| synapse);
    let asked = opts.database.clone().filter(|d| !d.is_empty()).or(here);
    let mut notes = Vec::new();
    if let Some(db) = asked.as_deref() {
        let views = views_of(s, db).await?;
        let state =
            format!("SELECT CAST(actual_state AS int) FROM {views}database_query_store_options");
        match refused(s.rows(&state, &[]).await)? {
            Ok(rows) if rows.first().and_then(|r| int(r, 0)).is_some_and(|n| n == 1 || n == 2) => {
                let mut opts = opts.clone();
                if synapse
                    && matches!(
                        opts.order_by,
                        TopStatementsOrder::Cpu | TopStatementsOrder::Reads
                    )
                {
                    opts.order_by = TopStatementsOrder::Total;
                }
                match refused(query_store(s, &views, db, &opts).await)? {
                    Ok(mut top) => {
                        if synapse {
                            without_zeros(&mut top);
                        }
                        return Ok(top);
                    }
                    Err(e) => notes.push(format!(
                        "No se pudo leer Query Store de «{db}» ({e}); hace falta el permiso VIEW DATABASE STATE."
                    )),
                }
            }
            Ok(_) if synapse => notes.push(format!(
                "Query Store está apagado en «{db}». Se activa con ALTER DATABASE {} SET QUERY_STORE = ON.",
                bracket(db)
            )),
            Err(e) if synapse => notes.push(format!(
                "No se pudo leer Query Store de «{db}» ({e}); hace falta el permiso VIEW DATABASE STATE."
            )),
            Ok(_) => notes.push(format!(
                "Query Store está apagado en «{db}»: se muestra lo que queda en la caché de planes. Se activa con ALTER DATABASE {} SET QUERY_STORE = ON.",
                bracket(db)
            )),
            // SQL Server 2014 and older have no Query Store.
            Err(e) => notes.push(format!(
                "No se pudo leer Query Store de «{db}» ({e}); se muestra lo que queda en la caché de planes."
            )),
        }
    }
    if synapse {
        return Ok(TopStatements {
            source: "Query Store".into(),
            support: SYNAPSE_STORE,
            notes,
            ..Default::default()
        });
    }
    cache(s, opts, notes).await
}

const SYNAPSE_STORE: TopStatementsSupport = TopStatementsSupport {
    force_plan: false,
    ..QUERY_STORE
};

/// Synapse's Query Store has zeros for what it doesn't measure.
fn without_zeros(top: &mut TopStatements) {
    top.support = TopStatementsSupport {
        waits: top.support.waits,
        ..SYNAPSE_STORE
    };
    for t in &mut top.statements {
        (t.cpu_ms, t.rows) = (None, None);
        (t.logical_reads, t.physical_reads) = (None, None);
        for p in &mut t.plans {
            p.logical_reads = None;
        }
    }
}

/// The `sys.` prefix of a database's views: its own name only when it is
/// another database, which Azure SQL doesn't take.
async fn views_of(s: &mut SqlServerSession, db: &str) -> Result<String> {
    let rows = s.rows("SELECT DB_NAME()", &[]).await?;
    let current = rows.first().and_then(|r| text(r, 0));
    Ok(match current {
        Some(c) if c.eq_ignore_ascii_case(db) => "sys.".into(),
        _ => format!("{}.sys.", bracket(db)),
    })
}

// ---------------------------------------------------------------------------
// Query Store

/// The intervals that overlap the period.
fn period(opts: &TopStatementsOptions) -> String {
    let mut out = String::new();
    if let Some(from) = opts.from {
        out.push_str(&format!(" AND i.end_time > {}", instant(from)));
    }
    if let Some(to) = opts.to {
        out.push_str(&format!(" AND i.start_time < {}", instant(to)));
    }
    out
}

fn top_sql(views: &str, opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "total_us",
        TopStatementsOrder::Mean => "total_us / NULLIF(runs, 0)",
        TopStatementsOrder::Cpu => "cpu_us",
        TopStatementsOrder::Reads => "reads",
        TopStatementsOrder::Runs => "runs",
    };
    format!(
        "WITH t AS (
           SELECT p.query_id, CAST(SUM(r.count_executions) AS float) AS runs,
                  SUM(r.avg_duration * r.count_executions) AS total_us,
                  CAST(MAX(r.max_duration) AS float) AS max_us,
                  SUM(r.avg_cpu_time * r.count_executions) AS cpu_us,
                  SUM(r.avg_rowcount * r.count_executions) AS row_count,
                  SUM(r.avg_logical_io_reads * r.count_executions) AS reads,
                  SUM(r.avg_physical_io_reads * r.count_executions) AS disk_reads,
                  MAX(r.last_execution_time) AS last_run
             FROM {views}query_store_runtime_stats r
             JOIN {views}query_store_runtime_stats_interval i
               ON i.runtime_stats_interval_id = r.runtime_stats_interval_id
             JOIN {views}query_store_plan p ON p.plan_id = r.plan_id
            WHERE 1 = 1{period}
            GROUP BY p.query_id)
         SELECT TOP ({limit}) t.query_id, t.runs, t.total_us, t.max_us, t.cpu_us, t.row_count, t.reads, t.disk_reads,
                {last_run}, LEFT(x.query_sql_text, {MAX_TEXT})
           FROM t
           JOIN {views}query_store_query q ON q.query_id = t.query_id
           JOIN {views}query_store_query_text x ON x.query_text_id = q.query_text_id
          WHERE q.is_internal_query = 0
          ORDER BY {order} DESC",
        period = period(opts),
        limit = opts.limit(),
        last_run = epoch("SWITCHOFFSET(t.last_run, 0)"),
    )
}

fn plans_sql(views: &str, opts: &TopStatementsOptions, ids: &str) -> String {
    format!(
        "SELECT p.query_id, p.plan_id, CAST(SUM(r.count_executions) AS float), SUM(r.avg_duration * r.count_executions),
                SUM(r.avg_logical_io_reads * r.count_executions), {last},
                CAST(MAX(CAST(p.is_forced_plan AS int)) AS int)
           FROM {views}query_store_plan p
           JOIN {views}query_store_runtime_stats r ON r.plan_id = p.plan_id
           JOIN {views}query_store_runtime_stats_interval i
             ON i.runtime_stats_interval_id = r.runtime_stats_interval_id
          WHERE p.query_id IN ({ids}){period}
          GROUP BY p.query_id, p.plan_id
          ORDER BY SUM(r.count_executions) DESC",
        last = epoch("SWITCHOFFSET(MAX(r.last_execution_time), 0)"),
        period = period(opts),
    )
}

fn waits_sql(views: &str, opts: &TopStatementsOptions, ids: &str) -> String {
    format!(
        "SELECT p.query_id, w.wait_category_desc, CAST(SUM(w.total_query_wait_time_ms) AS float)
           FROM {views}query_store_wait_stats w
           JOIN {views}query_store_plan p ON p.plan_id = w.plan_id
           JOIN {views}query_store_runtime_stats_interval i
             ON i.runtime_stats_interval_id = w.runtime_stats_interval_id
          WHERE p.query_id IN ({ids}){period}
          GROUP BY p.query_id, w.wait_category_desc
         HAVING SUM(w.total_query_wait_time_ms) > 0
          ORDER BY SUM(w.total_query_wait_time_ms) DESC",
        period = period(opts),
    )
}

/// `sys.query_store_wait_stats.wait_category_desc` in DBine's categories.
fn category(desc: &str) -> WaitCategory {
    match desc.to_ascii_lowercase().as_str() {
        "cpu" | "worker thread" => WaitCategory::Cpu,
        "lock" => WaitCategory::Lock,
        "buffer io" | "other disk io" => WaitCategory::Disk,
        "tran log io" | "log rate governor" => WaitCategory::Log,
        "network io" => WaitCategory::Network,
        "parallelism" => WaitCategory::Parallelism,
        "memory" | "buffer latch" => WaitCategory::Memory,
        _ => WaitCategory::Other,
    }
}

async fn query_store(
    s: &mut SqlServerSession,
    views: &str,
    db: &str,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "Query Store".into(),
        support: QUERY_STORE,
        ..Default::default()
    };
    let bounds = format!(
        "SELECT {}, {} FROM {views}query_store_runtime_stats_interval",
        epoch("SWITCHOFFSET(MIN(start_time), 0)"),
        epoch("GETUTCDATE()"),
    );
    if let Some(r) = s.rows(&bounds, &[]).await?.first() {
        out.since = int(r, 0);
        out.read_at = int(r, 1);
    }
    for r in s.rows(&top_sql(views, opts), &[]).await?.iter() {
        let Some(id) = int(r, 0) else { continue };
        out.statements.push(TopStatement {
            id: id.to_string(),
            text: text(r, 9).unwrap_or_default(),
            database: Some(db.into()),
            runs: count(r, 1),
            total_ms: f(r, 2).unwrap_or(0.0) / 1000.0,
            max_ms: f(r, 3).map(|v| v / 1000.0),
            cpu_ms: f(r, 4).map(|v| v / 1000.0),
            rows: f(r, 5),
            logical_reads: f(r, 6),
            physical_reads: f(r, 7),
            last_run: int(r, 8),
            ..Default::default()
        });
    }
    if out.statements.is_empty() {
        return Ok(out);
    }
    let ids = out
        .statements
        .iter()
        .map(|t| t.id.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let mut plans: HashMap<String, Vec<UsedPlan>> = HashMap::new();
    for r in s.rows(&plans_sql(views, opts, &ids), &[]).await?.iter() {
        let (Some(q), Some(p)) = (int(r, 0), int(r, 1)) else {
            continue;
        };
        plans.entry(q.to_string()).or_default().push(UsedPlan {
            id: p.to_string(),
            runs: count(r, 2),
            total_ms: f(r, 3).unwrap_or(0.0) / 1000.0,
            logical_reads: f(r, 4),
            last_used: int(r, 5),
            forced: int(r, 6) == Some(1),
        });
    }
    let mut waits: HashMap<String, Vec<StatementWait>> = HashMap::new();
    match refused(s.rows(&waits_sql(views, opts, &ids), &[]).await)? {
        Ok(rows) => {
            for r in rows.iter() {
                let (Some(q), Some(name)) = (int(r, 0), text(r, 1)) else {
                    continue;
                };
                waits.entry(q.to_string()).or_default().push(StatementWait {
                    category: category(&name),
                    name,
                    ms: f(r, 2).unwrap_or(0.0),
                });
            }
        }
        // SQL Server 2016 keeps no waits per query.
        Err(e) => {
            tracing::debug!("sqlserver: query_store_wait_stats not read: {e}");
            out.support.waits = false;
        }
    }
    for t in &mut out.statements {
        t.plans = plans.remove(&t.id).unwrap_or_default();
        t.waits = waits.remove(&t.id).unwrap_or_default();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Plan cache

/// One row per query and plan. `@P1`: the database, when `one_db`.
/// `total_rows` came with SQL Server 2008 R2.
fn cache_sql(opts: &TopStatementsOptions, one_db: bool, total_rows: bool) -> String {
    let total_rows = if total_rows {
        "SUM(c.total_rows)"
    } else {
        "CAST(NULL AS float)"
    };
    let order = match opts.order_by {
        TopStatementsOrder::Total => "SUM(total_elapsed_time)",
        TopStatementsOrder::Mean => "SUM(total_elapsed_time) / NULLIF(SUM(execution_count), 0)",
        TopStatementsOrder::Cpu => "SUM(total_worker_time)",
        TopStatementsOrder::Reads => "SUM(total_logical_reads)",
        TopStatementsOrder::Runs => "SUM(execution_count)",
    };
    let filter = if one_db {
        " WHERE EXISTS (SELECT 1 FROM sys.dm_exec_plan_attributes(qs.plan_handle) a
                        WHERE a.attribute = 'dbid' AND CAST(a.value AS int) = DB_ID(@P1))"
    } else {
        ""
    };
    format!(
        "WITH c AS (SELECT * FROM sys.dm_exec_query_stats qs{filter}),
              t AS (SELECT TOP ({limit}) query_hash FROM c GROUP BY query_hash ORDER BY {order} DESC),
              p AS (SELECT c.query_hash, c.query_plan_hash, SUM(c.execution_count) AS runs,
                           SUM(c.total_elapsed_time) AS total_us, MAX(c.max_elapsed_time) AS max_us,
                           SUM(c.total_worker_time) AS cpu_us, {total_rows} AS row_count,
                           SUM(c.total_logical_reads) AS reads, SUM(c.total_physical_reads) AS disk_reads,
                           MAX(c.last_execution_time) AS last_run
                      FROM c JOIN t ON t.query_hash = c.query_hash
                     GROUP BY c.query_hash, c.query_plan_hash)
         SELECT CONVERT(varchar(20), p.query_hash, 1), CONVERT(varchar(20), p.query_plan_hash, 1),
                CAST(p.runs AS float), CAST(p.total_us AS float), CAST(p.max_us AS float), CAST(p.cpu_us AS float),
                CAST(p.row_count AS float), CAST(p.reads AS float), CAST(p.disk_reads AS float), {last_run},
                LEFT(x.sql, {MAX_TEXT}), x.db
           FROM p
          CROSS APPLY (SELECT TOP (1)
                              SUBSTRING(st.text, c.statement_start_offset / 2 + 1,
                                        (CASE WHEN c.statement_end_offset <= 0 THEN DATALENGTH(st.text) ELSE c.statement_end_offset END
                                         - c.statement_start_offset) / 2 + 1) AS sql,
                              (SELECT DB_NAME(CAST(a.value AS int)) FROM sys.dm_exec_plan_attributes(c.plan_handle) a
                                WHERE a.attribute = 'dbid') AS db
                         FROM c CROSS APPLY sys.dm_exec_sql_text(c.sql_handle) st
                        WHERE c.query_hash = p.query_hash AND c.query_plan_hash = p.query_plan_hash) x
          ORDER BY p.runs DESC",
        limit = opts.limit(),
        // The cache's times are in the server's zone.
        last_run = epoch(
            "DATEADD(minute, DATEDIFF(minute, GETDATE(), GETUTCDATE()), p.last_run)"
        ),
    )
}

fn add(a: &mut Option<f64>, b: Option<f64>) {
    if let Some(b) = b {
        *a = Some(a.unwrap_or(0.0) + b);
    }
}

fn sort_by(order: TopStatementsOrder, list: &mut [TopStatement]) {
    let key = |t: &TopStatement| match order {
        TopStatementsOrder::Total => t.total_ms,
        TopStatementsOrder::Mean => t.total_ms / t.runs.max(1) as f64,
        TopStatementsOrder::Cpu => t.cpu_ms.unwrap_or(0.0),
        TopStatementsOrder::Reads => t.logical_reads.unwrap_or(0.0),
        TopStatementsOrder::Runs => t.runs as f64,
    };
    list.sort_by(|a, b| key(b).total_cmp(&key(a)));
}

async fn cache(
    s: &mut SqlServerSession,
    opts: &TopStatementsOptions,
    notes: Vec<String>,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "sys.dm_exec_query_stats".into(),
        support: CACHE,
        notes,
        ..Default::default()
    };
    let db = opts.database.as_deref().filter(|d| !d.is_empty());
    let columns = "SELECT name FROM sys.all_columns
                    WHERE object_id = OBJECT_ID('sys.dm_exec_query_stats') AND name IN ('query_hash', 'total_rows')";
    let columns: Vec<String> = s
        .rows(columns, &[])
        .await?
        .iter()
        .filter_map(|r| text(r, 0))
        .collect();
    let has = |name: &str| columns.iter().any(|c| c == name);
    if !has("query_hash") {
        out.notes.push(
            "La caché de planes identifica las consultas desde SQL Server 2008: este servidor es anterior."
                .into(),
        );
        return Ok(out);
    }
    let sql = cache_sql(opts, db.is_some(), has("total_rows"));
    let params: Vec<&str> = db.into_iter().collect();
    let rows = match refused(s.rows(&sql, &params).await)? {
        Ok(rows) => rows,
        Err(e) => {
            out.notes.push(format!(
                "No se pudo leer la caché de planes ({e}); hace falta el permiso VIEW SERVER STATE."
            ));
            return Ok(out);
        }
    };
    let mut at: HashMap<String, usize> = HashMap::new();
    for r in rows.iter() {
        let (Some(id), Some(plan)) = (text(r, 0), text(r, 1)) else {
            continue;
        };
        let i = *at.entry(id.clone()).or_insert_with(|| {
            out.statements.push(TopStatement {
                id,
                text: text(r, 10).unwrap_or_default().trim().to_string(),
                database: text(r, 11),
                ..Default::default()
            });
            out.statements.len() - 1
        });
        let t = &mut out.statements[i];
        let total_ms = f(r, 3).unwrap_or(0.0) / 1000.0;
        t.runs += count(r, 2);
        t.total_ms += total_ms;
        t.max_ms = [t.max_ms, f(r, 4).map(|v| v / 1000.0)]
            .into_iter()
            .flatten()
            .reduce(f64::max);
        add(&mut t.cpu_ms, f(r, 5).map(|v| v / 1000.0));
        add(&mut t.rows, f(r, 6));
        add(&mut t.logical_reads, f(r, 7));
        add(&mut t.physical_reads, f(r, 8));
        t.last_run = t.last_run.max(int(r, 9));
        t.plans.push(UsedPlan {
            id: plan,
            runs: count(r, 2),
            total_ms,
            logical_reads: f(r, 7),
            last_used: int(r, 9),
            forced: false,
        });
    }
    sort_by(opts.order_by, &mut out.statements);
    let clock = format!(
        "SELECT {}, {} FROM sys.dm_os_sys_info",
        epoch("DATEADD(minute, DATEDIFF(minute, GETDATE(), GETUTCDATE()), sqlserver_start_time)"),
        epoch("GETUTCDATE()"),
    );
    if let Ok(rows) = refused(s.rows(&clock, &[]).await)? {
        if let Some(r) = rows.first() {
            out.since = int(r, 0);
            out.counters_since = out.since;
            out.read_at = int(r, 1);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// One plan

/// A cache id, checked: `0x` and sixteen hexadecimal digits.
fn hash(id: &str) -> Option<&str> {
    let hex = id.strip_prefix("0x")?;
    (hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

fn number(id: &str) -> Result<i64> {
    id.parse()
        .map_err(|_| Error::Query(format!("«{id}» no es un id de Query Store")))
}

fn gone() -> Error {
    Error::Query("el servidor ya no guarda ese plan".into())
}

pub(crate) async fn plan(
    s: &mut SqlServerSession,
    which: &StatementPlanRef,
) -> Result<StatementPlan> {
    let id = which.plan.as_deref().ok_or_else(gone)?;
    let rows = if let (Some(q), Some(p)) = (hash(&which.statement), hash(id)) {
        let sql = format!(
            "SELECT TOP (1) tp.query_plan
               FROM sys.dm_exec_query_stats qs
              CROSS APPLY sys.dm_exec_text_query_plan(qs.plan_handle, qs.statement_start_offset, qs.statement_end_offset) tp
              WHERE qs.query_hash = {q} AND qs.query_plan_hash = {p} AND tp.query_plan IS NOT NULL
              ORDER BY qs.last_execution_time DESC"
        );
        s.rows(&sql, &[]).await?
    } else {
        let views = match which.database.as_deref() {
            Some(db) => views_of(s, db).await?,
            None => "sys.".into(),
        };
        let sql = format!(
            "SELECT query_plan FROM {views}query_store_plan WHERE plan_id = {} AND query_id = {}",
            number(id)?,
            number(&which.statement)?
        );
        s.rows(&sql, &[]).await?
    };
    let xml = rows.first().and_then(|r| text(r, 0)).ok_or_else(gone)?;
    let plan = plan::parse_showplan(&xml, false)
        .map_err(Error::Query)?
        .into_iter()
        .next()
        .ok_or_else(gone)?;
    Ok(StatementPlan {
        compiled_params: plan::compiled_params(&xml),
        plan,
        estimated_now: false,
    })
}

pub(crate) fn force_script(which: &StatementPlanRef, force: bool) -> Result<String> {
    if hash(&which.statement).is_some() {
        return Err(Error::Unsupported(
            "para forzar un plan, la base necesita Query Store activado".into(),
        ));
    }
    let query = number(&which.statement)?;
    let plan = number(which.plan.as_deref().ok_or_else(gone)?)?;
    let proc = if force {
        "sp_query_store_force_plan"
    } else {
        "sp_query_store_unforce_plan"
    };
    let using = which
        .database
        .as_deref()
        .map(|db| format!("USE {};\n", bracket(db)))
        .unwrap_or_default();
    Ok(format!(
        "{using}EXEC sys.{proc} @query_id = {query}, @plan_id = {plan};\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn which(statement: &str, plan: &str) -> StatementPlanRef {
        StatementPlanRef {
            statement: statement.into(),
            database: Some("ven]tas".into()),
            plan: Some(plan.into()),
        }
    }

    #[test]
    fn each_engine_says_what_it_keeps() {
        for v in Variant::ALL {
            let s = support(v).unwrap();
            let store = matches!(v, Variant::SqlServer | Variant::AzureSql);
            assert_eq!((s.plans, s.force_plan, s.waits), (store, store, store));
            assert_eq!(s.window, v != Variant::Babelfish, "{v:?}");
        }
    }

    #[test]
    fn synapses_zeros_are_no_figures() {
        let mut top = TopStatements {
            support: QUERY_STORE,
            statements: vec![TopStatement {
                runs: 3,
                total_ms: 9.0,
                cpu_ms: Some(0.0),
                rows: Some(0.0),
                logical_reads: Some(0.0),
                physical_reads: Some(0.0),
                plans: vec![UsedPlan {
                    logical_reads: Some(0.0),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        top.support.waits = false;
        without_zeros(&mut top);
        let t = &top.statements[0];
        assert_eq!((t.runs, t.total_ms, t.cpu_ms, t.rows), (3, 9.0, None, None));
        assert_eq!((t.logical_reads, t.plans[0].logical_reads), (None, None));
        assert!(top.support.plans && !top.support.force_plan && !top.support.waits);
    }

    #[test]
    fn sql_server_2008_counts_no_rows() {
        assert!(
            cache_sql(&Default::default(), false, true).contains("SUM(c.total_rows) AS row_count")
        );
        let old = cache_sql(&Default::default(), false, false);
        assert!(!old.contains("total_rows") && old.contains("CAST(NULL AS float) AS row_count"));
    }

    #[test]
    fn the_script_names_the_database_and_both_ids() {
        assert_eq!(
            force_script(&which("4", "5"), true).unwrap(),
            "USE [ven]]tas];\nEXEC sys.sp_query_store_force_plan @query_id = 4, @plan_id = 5;\n"
        );
        assert!(force_script(&which("4", "5"), false)
            .unwrap()
            .contains("sp_query_store_unforce_plan"));
    }

    #[test]
    fn ids_from_outside_never_reach_the_sql() {
        for bad in ["4; DROP TABLE t", "", "0x12", "0x12345678901234zz"] {
            assert!(force_script(&which(bad, "5"), true).is_err(), "{bad}");
            assert!(force_script(&which("4", bad), true).is_err(), "{bad}");
        }
        assert!(hash("0x0123456789ABCDEF").is_some());
        assert!(matches!(
            force_script(&which("0x0123456789ABCDEF", "0x0123456789ABCDEF"), true),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn a_period_filters_the_intervals() {
        let opts = TopStatementsOptions {
            from: Some(1_767_000_000_000),
            to: Some(1_767_003_600_000),
            ..Default::default()
        };
        let sql = top_sql("[db].sys.", &opts);
        assert!(sql.contains("i.end_time > TODATETIMEOFFSET(DATEADD(second, 1767000000,"));
        assert!(sql.contains("i.start_time < TODATETIMEOFFSET(DATEADD(second, 1767003600,"));
        assert!(sql.contains("[db].sys.query_store_query_text"));
        assert!(!top_sql("sys.", &Default::default()).contains("end_time >"));
    }

    #[test]
    fn waits_fall_into_dbines_categories() {
        for (name, c) in [
            ("Lock", WaitCategory::Lock),
            ("Buffer IO", WaitCategory::Disk),
            ("Tran Log IO", WaitCategory::Log),
            ("Parallelism", WaitCategory::Parallelism),
            ("Preemptive", WaitCategory::Other),
        ] {
            assert_eq!(category(name), c, "{name}");
        }
    }

    #[test]
    fn compiled_values_come_from_the_plan() {
        let xml = r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan"><ParameterList>
          <ColumnReference Column="@k" ParameterDataType="int" ParameterCompiledValue="(1)"/>
          <ColumnReference Column="@n" ParameterDataType="nvarchar(10)" ParameterCompiledValue="N'a(b)'"/>
          <ColumnReference Column="@sin"/></ParameterList></ShowPlanXML>"#;
        let p = plan::compiled_params(xml);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].name.as_str(), p[0].value.as_str()), ("@k", "1"));
        assert_eq!(p[1].value, "N'a(b)'");
    }
}
