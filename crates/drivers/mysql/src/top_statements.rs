//! "Consultas costosas" from performance_schema's digest summary (MySQL and
//! MariaDB): totals since the server started or the table was emptied.
//!
//! MySQL 8 also keeps percentiles and a sample of each statement, which is
//! only used to estimate its plan when the user asks: it has other users'
//! values, so it's never given as the statement's text.
//!
//! The other engines have a source of their own, each in its module.

mod audit;
mod databend;
mod greptime;
mod oceanbase;
mod singlestore;
mod tidb;

use crate::plan::{self, Flavor, StmtKind};
use crate::session::{at, lit, MySqlSession};
use crate::Variant;
use dbine_driver::sql::without_values;
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use mysql_async::Row;
use std::collections::HashSet;

const TABLE: &str = "performance_schema.events_statements_summary_by_digest";

/// Characters of a statement's text read at most.
const MAX_TEXT: usize = 32_000;

pub(crate) fn support(v: Variant) -> Option<TopStatementsSupport> {
    match v.base() {
        base @ (Variant::MySql | Variant::MariaDb) => Some(TopStatementsSupport {
            window: false,
            // Only the time it waited for locks.
            waits: true,
            plans: base == Variant::MySql,
            force_plan: false,
        }),
        Variant::TiDb => Some(tidb::SUPPORT),
        Variant::OceanBase => Some(oceanbase::SUPPORT),
        Variant::SingleStore => Some(singlestore::SUPPORT),
        Variant::Databend => Some(databend::SUPPORT),
        Variant::GreptimeDb => Some(greptime::SUPPORT),
        base @ (Variant::StarRocks | Variant::Doris) => Some(audit::support(base)),
        // Manticore only shows what runs now, and its log is a file.
        _ => None,
    }
}

fn num(r: &Row, i: usize) -> Option<f64> {
    at(r, i).and_then(|v| v.trim().parse().ok())
}

/// A time in units of which a millisecond has `per_ms`.
fn ms_of(r: &Row, i: usize, per_ms: f64) -> Option<f64> {
    num(r, i).map(|v| v / per_ms)
}

/// Picoseconds as milliseconds.
fn ms(r: &Row, i: usize) -> Option<f64> {
    ms_of(r, i, 1e9)
}

/// A SHA-256 or an MD5, as the engines write them.
fn is_digest(id: &str) -> bool {
    matches!(id.len(), 32 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `'a','b'`, each once.
fn quoted_list<'a>(ids: impl Iterator<Item = &'a str>) -> String {
    let once: std::collections::BTreeSet<&str> = ids.collect();
    once.into_iter().map(lit).collect::<Vec<_>>().join(",")
}

/// A refused read is a note; a lost connection, an error.
fn refused(
    mut out: TopStatements,
    e: Error,
    note: impl FnOnce(String) -> String,
) -> Result<TopStatements> {
    match e {
        Error::Query(e) => {
            out.notes.push(note(e));
            Ok(out)
        }
        e => Err(e),
    }
}

fn top_sql(columns: &HashSet<String>, opts: &TopStatementsOptions) -> String {
    let has = |c: &str| {
        if columns.contains(c) {
            c.to_string()
        } else {
            "NULL".into()
        }
    };
    let order = match opts.order_by {
        TopStatementsOrder::Total => "SUM_TIMER_WAIT".into(),
        TopStatementsOrder::Mean => "AVG_TIMER_WAIT".into(),
        TopStatementsOrder::Cpu if columns.contains("SUM_CPU_TIME") => {
            "SUM_CPU_TIME DESC, SUM_TIMER_WAIT".to_string()
        }
        TopStatementsOrder::Cpu => "SUM_TIMER_WAIT".into(),
        TopStatementsOrder::Reads => "SUM_ROWS_EXAMINED".into(),
        TopStatementsOrder::Runs => "COUNT_STAR".into(),
    };
    let filter = opts
        .database
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| format!(" AND SCHEMA_NAME = {}", lit(d)))
        .unwrap_or_default();
    format!(
        "SELECT DIGEST, SCHEMA_NAME, LEFT(DIGEST_TEXT, {MAX_TEXT}), COUNT_STAR, SUM_TIMER_WAIT, MAX_TIMER_WAIT,
                {p95}, {cpu}, SUM_ROWS_SENT + SUM_ROWS_AFFECTED, SUM_ROWS_EXAMINED, SUM_LOCK_TIME,
                FLOOR(UNIX_TIMESTAMP(LAST_SEEN) * 1000)
           FROM {TABLE}
          WHERE DIGEST IS NOT NULL AND COUNT_STAR > 0{filter}
          ORDER BY {order} DESC
          LIMIT {limit}",
        p95 = has("QUANTILE_95"),
        cpu = has("SUM_CPU_TIME"),
        limit = opts.limit(),
    )
}

async fn columns(s: &mut MySqlSession) -> Result<HashSet<String>> {
    let rows = s
        .rows(
            "SELECT COLUMN_NAME FROM information_schema.COLUMNS
              WHERE TABLE_SCHEMA = 'performance_schema' AND TABLE_NAME = 'events_statements_summary_by_digest'",
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|r| at(r, 0))
        .map(|c| c.to_ascii_uppercase())
        .collect())
}

pub(crate) async fn read(
    s: &mut MySqlSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let Some(support) = support(s.variant) else {
        return Err(Error::Unsupported(
            "este motor no informa sus consultas costosas".into(),
        ));
    };
    match s.variant {
        Variant::TiDb => return tidb::read(s, opts).await,
        Variant::OceanBase => return oceanbase::read(s, opts).await,
        Variant::SingleStore => return singlestore::read(s, opts).await,
        Variant::Databend => return databend::read(s, opts).await,
        Variant::GreptimeDb => return greptime::read(s, opts).await,
        Variant::StarRocks | Variant::Doris => return audit::read(s, opts).await,
        _ => {}
    }
    let mut out = TopStatements {
        source: "events_statements_summary_by_digest".into(),
        support,
        ..Default::default()
    };
    let clock = s
        .rows("SELECT FLOOR(UNIX_TIMESTAMP(NOW(3)) * 1000), @@performance_schema")
        .await?;
    let clock = clock.first();
    out.read_at = clock.and_then(|r| num(r, 0)).map(|n| n as i64);
    if clock.and_then(|r| num(r, 1)) == Some(0.0) {
        out.notes.push(
            "performance_schema está apagado, así que el servidor no guarda estadísticas de las consultas. Se activa con performance_schema = ON en su configuración y un reinicio."
                .into(),
        );
        return Ok(out);
    }
    let columns = columns(s).await?;
    let rows = match s.rows(&top_sql(&columns, opts)).await {
        Ok(rows) => rows,
        Err(Error::Query(e)) => {
            out.notes.push(format!(
                "No se pudo leer el resumen de sentencias ({e}); hace falta el permiso SELECT sobre performance_schema."
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    for r in &rows {
        let Some(id) = at(r, 0) else { continue };
        let lock = ms(r, 10).filter(|v| *v > 0.0);
        out.statements.push(TopStatement {
            id,
            database: at(r, 1),
            text: at(r, 2).unwrap_or_default(),
            runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
            total_ms: ms(r, 4).unwrap_or(0.0),
            max_ms: ms(r, 5),
            p95_ms: ms(r, 6),
            // 0 with its consumer off, as it is by default.
            cpu_ms: ms(r, 7).filter(|v| *v > 0.0),
            rows: num(r, 8),
            rows_examined: num(r, 9),
            last_run: num(r, 11).map(|n| n as i64),
            waits: lock
                .map(|ms| StatementWait {
                    category: WaitCategory::Lock,
                    name: "SUM_LOCK_TIME".into(),
                    ms,
                })
                .into_iter()
                .collect(),
            ..Default::default()
        });
    }
    if let Some(up) = s
        .optional_rows("SHOW GLOBAL STATUS LIKE 'Uptime'")
        .await
        .first()
        .and_then(|r| num(r, 1))
    {
        out.since = out.read_at.map(|now| now - (up * 1000.0) as i64);
        out.counters_since = out.since;
    }
    // The row of what no longer fitted in the table.
    let full = format!("SELECT COUNT_STAR FROM {TABLE} WHERE DIGEST IS NULL AND COUNT_STAR > 0");
    if !s.optional_rows(&full).await.is_empty() {
        out.notes.push(
            "El resumen de sentencias se llenó y hay consultas que el servidor suma juntas, sin mostrarlas: se agranda con performance_schema_digests_size."
                .into(),
        );
    }
    Ok(out)
}

pub(crate) async fn force_script(
    s: &mut MySqlSession,
    which: &StatementPlanRef,
    force: bool,
) -> Result<String> {
    match s.variant {
        Variant::TiDb => tidb::force_script(s, which, force).await,
        Variant::OceanBase => oceanbase::force_script(s, which, force).await,
        _ => Err(Error::Unsupported(
            "este motor no permite forzar un plan".into(),
        )),
    }
}

pub(crate) async fn plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    match s.variant {
        Variant::TiDb => tidb::plan(s, which).await,
        Variant::OceanBase => oceanbase::plan(s, which).await,
        Variant::SingleStore => singlestore::plan(s, which).await,
        Variant::Databend => databend::plan(s, which).await,
        Variant::GreptimeDb => greptime::plan(s, which).await,
        Variant::StarRocks | Variant::Doris => audit::plan(s, which).await,
        _ => mysql_plan(s, which).await,
    }
}

/// The plan a kept run of a statement would have now. Another user may have
/// written it, so it takes one query that only reads, and says where it's
/// from when the session is on another database.
async fn plan_of_sample(
    s: &mut MySqlSession,
    sample: &str,
    database: Option<&str>,
) -> Result<StatementPlan> {
    let here = s.current_database().await;
    if let Some(db) = database.filter(|d| !d.is_empty() && here.as_deref() != Some(d)) {
        return Err(Error::Query(format!(
            "la consulta es de la base «{db}»: su plan se pide desde ahí"
        )));
    }
    let mut parts = plan::split_keeping_hints(s.variant, sample).into_iter();
    let stmt = match (parts.next(), parts.next()) {
        (Some(one), None) if plan::classify(&one) == StmtKind::Read => one,
        _ => {
            return Err(Error::Unsupported(
                "sólo se estima el plan de las consultas de lectura".into(),
            ))
        }
    };
    let mut plan = s.plan_of(Flavor::Plain, &stmt, false).await?;
    let dialect = s.dialect().await;
    plan.statement = without_values(sample, &dialect);
    Ok(StatementPlan {
        plan,
        compiled_params: vec![],
        estimated_now: true,
    })
}

/// The statement as MySQL would plan it now, from its sample. Another
/// user wrote it, so it takes one query or DML statement and goes in a
/// read-only transaction that is rolled back.
async fn mysql_plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    if !support(s.variant).is_some_and(|x| x.plans)
        || !columns(s).await?.contains("QUERY_SAMPLE_TEXT")
    {
        return Err(Error::Unsupported(
            "este motor no guarda los planes de las consultas".into(),
        ));
    }
    if which.statement.is_empty() || !which.statement.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Query(format!(
            "«{}» no es un digest",
            which.statement
        )));
    }
    let rows = s
        .rows(&format!(
            "SELECT QUERY_SAMPLE_TEXT, DIGEST_TEXT, SCHEMA_NAME, DATABASE(), VERSION(), @@performance_schema_max_sql_text_length
               FROM {TABLE}
              WHERE DIGEST = '{}' AND SCHEMA_NAME <=> {}",
            which.statement,
            which.database.as_deref().map_or("NULL".into(), lit)
        ))
        .await?;
    let gone = || Error::Query("el servidor ya no tiene esa consulta".into());
    let row = rows.first().ok_or_else(gone)?;
    let sample = at(row, 0).ok_or_else(gone)?;
    let (db, here) = (at(row, 2), at(row, 3));
    if db.is_some() && db != here {
        return Err(Error::Query(format!(
            "la consulta es de la base «{}»: su plan se pide desde ahí",
            db.unwrap_or_default()
        )));
    }
    if sample.len() as f64 >= num(row, 5).unwrap_or(1024.0) {
        return Err(Error::Unsupported(
            "el servidor guardó la consulta cortada y no puede estimar su plan: el largo lo fija performance_schema_max_sql_text_length"
                .into(),
        ));
    }
    let mut parts = plan::split_keeping_hints(s.variant, &sample).into_iter();
    let stmt = match (parts.next(), parts.next()) {
        (Some(one), None) if plan::classify(&one) != StmtKind::Other => one,
        _ => {
            return Err(Error::Unsupported(
                "MySQL no da un plan de este tipo de sentencia".into(),
            ))
        }
    };
    let flavor = Flavor::detect(s.variant, &at(row, 4).unwrap_or_default());
    s.rows("START TRANSACTION READ ONLY").await?;
    let plan = s.plan_of(flavor, &stmt, false).await;
    s.rows("ROLLBACK").await?;
    let mut plan = plan?;
    plan.statement = at(row, 1).unwrap_or_default();
    Ok(StatementPlan {
        plan,
        compiled_params: vec![],
        estimated_now: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_and_mariadb_report_only_mysql_plans() {
        assert!(support(Variant::MySql).unwrap().plans);
        assert!(!support(Variant::MariaDb).unwrap().plans);
    }

    #[test]
    fn every_engine_but_manticore_reports() {
        for v in Variant::ALL {
            assert_eq!(support(v).is_none(), v == Variant::Manticore, "{v:?}");
        }
        assert_eq!(support(Variant::VeloDb), support(Variant::Doris));
    }

    #[test]
    fn the_query_uses_the_columns_the_version_has() {
        let opts = TopStatementsOptions {
            database: Some("o'b".into()),
            order_by: TopStatementsOrder::Cpu,
            ..Default::default()
        };
        let old = top_sql(&HashSet::new(), &opts);
        assert!(!old.contains("QUANTILE_95") && !old.contains("SUM_CPU_TIME"));
        assert!(old.contains(&format!("SCHEMA_NAME = {}", lit("o'b"))));
        let new: HashSet<String> = ["QUANTILE_95", "SUM_CPU_TIME"].map(String::from).into();
        assert!(top_sql(&new, &opts).contains("ORDER BY SUM_CPU_TIME DESC"));
    }
}
