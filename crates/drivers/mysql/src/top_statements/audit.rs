//! StarRocks, Doris and VeloDB: their audit table, with a row per run.
//! Doris fills its own (`__internal_schema.audit_log`, on by default since
//! 3.1.2); StarRocks needs its AuditLoader plugin.
//!
//! The digest they write is only there for slow runs, which would split a
//! statement in two, so it's grouped by its text without values.

use super::{is_digest, num, plan_of_sample, refused};
use crate::session::{at, lit, MySqlSession};
use crate::Variant;
use dbine_driver::sql::without_values;
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use std::collections::{BTreeSet, HashSet};

/// Characters of a statement that tell it from others: a load's values can
/// take megabytes.
const KEY_TEXT: usize = 4000;

/// Strings and numbers.
const VALUES: &str = r#"(?s)'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*"|\b[0-9]+(?:\.[0-9]+)?\b"#;

pub(super) fn support(v: Variant) -> TopStatementsSupport {
    TopStatementsSupport {
        window: true,
        // The time in the queue.
        waits: v == Variant::StarRocks,
        plans: true,
        force_plan: false,
    }
}

/// The audit table and its columns for the same figures.
struct Audit {
    /// Quoted.
    table: String,
    /// For people.
    name: String,
    time: &'static str,
    ms: &'static str,
    /// As milliseconds.
    cpu: Option<&'static str>,
    rows: &'static str,
    examined: &'static str,
    queued: Option<&'static str>,
    only: &'static str,
}

impl Audit {
    fn starrocks(schema: &str, columns: &HashSet<String>) -> Audit {
        let has = |c: &str| columns.contains(&c.to_ascii_lowercase());
        Audit {
            table: format!("`{}`.`starrocks_audit_tbl__`", schema.replace('`', "``")),
            name: format!("{schema}.starrocks_audit_tbl__"),
            time: "`timestamp`",
            ms: "`queryTime`",
            cpu: has("cpuCostNs").then_some("`cpuCostNs` / 1000000"),
            rows: "`returnRows`",
            examined: "`scanRows`",
            queued: has("pendingTimeMs").then_some("`pendingTimeMs`"),
            only: "`queryType` <> 'connection'",
        }
    }

    fn doris(columns: &HashSet<String>) -> Audit {
        Audit {
            table: "`__internal_schema`.`audit_log`".into(),
            name: "__internal_schema.audit_log".into(),
            time: "`time`",
            ms: "`query_time`",
            cpu: columns.contains("cpu_time_ms").then_some("`cpu_time_ms`"),
            rows: "`return_rows`",
            examined: "`scan_rows`",
            queued: None,
            // Its own statistics and this very table's loads.
            only: if columns.contains("is_internal") {
                "COALESCE(`is_internal`, 0) = 0"
            } else {
                "TRUE"
            },
        }
    }

    /// What a run is grouped by: the MD5 of its text with a `?` for each
    /// value, for each list of them and a space for each gap.
    fn key() -> String {
        let mut text = format!("LEFT(`stmt`, {KEY_TEXT})");
        for (pattern, with) in [(VALUES, "?"), (r"\?(?:\s*,\s*\?)+", "?"), (r"\s+", " ")] {
            text = format!("REGEXP_REPLACE({text}, {}, '{with}')", lit(pattern));
        }
        format!("MD5(TRIM({text}))")
    }

    fn filter(&self, opts: &TopStatementsOptions) -> String {
        let mut out = format!("`stmt` <> '' AND {}", self.only);
        for (op, at) in [(">=", opts.from), ("<", opts.to)] {
            if let Some(ms) = at {
                out.push_str(&format!(
                    " AND {} {op} FROM_UNIXTIME({})",
                    self.time,
                    ms.div_euclid(1000)
                ));
            }
        }
        if let Some(db) = opts.database.as_deref().filter(|d| !d.is_empty()) {
            out.push_str(&format!(" AND `db` = {}", lit(db)));
        }
        out
    }

    fn top_sql(&self, opts: &TopStatementsOptions) -> String {
        // -1 where the engine didn't measure it.
        let sum = |c: Option<&str>| {
            c.map_or("NULL".into(), |c| {
                format!("SUM(CASE WHEN {c} >= 0 THEN {c} END)")
            })
        };
        let order = match opts.order_by {
            TopStatementsOrder::Total => "total_ms",
            TopStatementsOrder::Mean => "total_ms / runs",
            TopStatementsOrder::Cpu => "cpu_ms DESC, total_ms",
            TopStatementsOrder::Reads => "examined",
            TopStatementsOrder::Runs => "runs",
        };
        format!(
            "SELECT id, db, sample, runs, total_ms, max_ms, p95_ms, cpu_ms, result_rows, examined, queued, last_run
               FROM (SELECT {key} AS id, `db` AS db, ANY_VALUE(LEFT(`stmt`, {KEY_TEXT})) AS sample, COUNT(*) AS runs,
                            SUM({ms}) AS total_ms, MAX({ms}) AS max_ms, PERCENTILE_APPROX({ms}, 0.95) AS p95_ms,
                            {cpu} AS cpu_ms, {rows} AS result_rows, {examined} AS examined, {queued} AS queued,
                            UNIX_TIMESTAMP(MAX({time})) AS last_run
                       FROM {table}
                      WHERE {filter}
                      GROUP BY 1, 2) t
              ORDER BY {order} DESC
              LIMIT {limit}",
            key = Self::key(),
            ms = self.ms,
            cpu = sum(self.cpu),
            rows = sum(Some(self.rows)),
            examined = sum(Some(self.examined)),
            queued = sum(self.queued),
            time = self.time,
            table = self.table,
            filter = self.filter(opts),
            limit = opts.limit(),
        )
    }
}

/// AuditLoader's own schema.
const STARROCKS_DB: &str = "starrocks_audit_db__";

/// The schema whose audit table is read, of those that have one, and what to
/// say about it. Anyone who can create a table can make one with that name.
fn choose(schemas: &BTreeSet<String>) -> Option<(&str, Option<String>)> {
    if let Some(own) = schemas.get(STARROCKS_DB) {
        return Some((own, None));
    }
    let first = schemas.first()?;
    let note = (schemas.len() > 1).then(|| {
        format!(
            "Hay una tabla starrocks_audit_tbl__ en más de una base y ninguna es {STARROCKS_DB}: se leyó la de {first}."
        )
    });
    Some((first, note))
}

/// The table and what to say about it, or why there isn't one.
async fn find(
    s: &mut MySqlSession,
) -> Result<std::result::Result<(Audit, Option<String>), String>> {
    let doris = s.variant == Variant::Doris;
    let table = if doris {
        "TABLE_SCHEMA = '__internal_schema' AND TABLE_NAME = 'audit_log'"
    } else {
        "TABLE_NAME = 'starrocks_audit_tbl__'"
    };
    let rows = s
        .rows(&format!(
            "SELECT TABLE_SCHEMA, COLUMN_NAME FROM information_schema.COLUMNS WHERE {table}"
        ))
        .await?;
    let schemas: BTreeSet<String> = rows.iter().filter_map(|r| at(r, 0)).collect();
    let Some((schema, note)) = choose(&schemas) else {
        return Ok(Err(if doris {
            "No se encontró la tabla de auditoría __internal_schema.audit_log: hacen falta Doris 2.1 o posterior y el permiso SELECT sobre ella."
        } else {
            "No se encontró la tabla de auditoría: StarRocks guarda las consultas terminadas con el plugin AuditLoader instalado, en starrocks_audit_db__.starrocks_audit_tbl__. Si ya está, falta el permiso SELECT sobre esa tabla."
        }
        .into()));
    };
    let columns: HashSet<String> = rows
        .iter()
        .filter(|r| at(r, 0).as_deref() == Some(schema))
        .filter_map(|r| at(r, 1))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let audit = if doris {
        Audit::doris(&columns)
    } else {
        Audit::starrocks(schema, &columns)
    };
    Ok(Ok((audit, note)))
}

pub(super) async fn read(
    s: &mut MySqlSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "audit_log".into(),
        support: support(s.variant),
        ..Default::default()
    };
    out.read_at = s
        .rows("SELECT UNIX_TIMESTAMP()")
        .await?
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| (n * 1000.0) as i64);
    let audit = match find(s).await? {
        Ok((audit, note)) => {
            out.notes.extend(note);
            audit
        }
        Err(note) => {
            out.notes.push(note);
            return Ok(out);
        }
    };
    out.source = audit.name.clone();
    if s.variant == Variant::Doris {
        let mut on = true;
        let mut lag = 60.0;
        for r in &s
            .optional_rows("SHOW GLOBAL VARIABLES LIKE '%audit_plugin%'")
            .await
        {
            match at(r, 0).as_deref() {
                Some("enable_audit_plugin") => {
                    on = !matches!(at(r, 1).as_deref(), Some("false" | "0" | "OFF"));
                }
                Some("audit_plugin_max_batch_interval_sec") => lag = num(r, 1).unwrap_or(lag),
                _ => {}
            }
        }
        out.notes.push(if on {
            format!("Doris pasa las consultas a su tabla de auditoría cada {lag} segundos: las últimas pueden faltar.")
        } else {
            "La auditoría está apagada, así que Doris no guarda las consultas nuevas. Se activa con SET GLOBAL enable_audit_plugin = true.".into()
        });
    } else {
        out.notes.push(
            "El plugin AuditLoader pasa las consultas a la tabla por tandas, cada un minuto si no se configuró otra cosa: las últimas pueden faltar."
                .into(),
        );
    }
    let rows = match s.rows(&audit.top_sql(opts)).await {
        Ok(rows) => rows,
        Err(e) => {
            return refused(out, e, |e| {
                format!(
                    "No se pudo leer {} ({e}); hace falta el permiso SELECT sobre esa tabla.",
                    audit.name
                )
            })
        }
    };
    let dialect = s.dialect().await;
    for r in &rows {
        let Some(id) = at(r, 0) else { continue };
        out.statements.push(TopStatement {
            id,
            database: at(r, 1).filter(|d| !d.is_empty()),
            // The engine keeps other users' values.
            text: without_values(&at(r, 2).unwrap_or_default(), &dialect),
            runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
            total_ms: num(r, 4).unwrap_or(0.0),
            max_ms: num(r, 5),
            p95_ms: num(r, 6),
            cpu_ms: num(r, 7),
            rows: num(r, 8),
            rows_examined: num(r, 9),
            waits: num(r, 10)
                .filter(|v| *v > 0.0)
                .map(|ms| StatementWait {
                    category: WaitCategory::Other,
                    name: "pendingTimeMs".into(),
                    ms,
                })
                .into_iter()
                .collect(),
            last_run: num(r, 11).map(|n| (n * 1000.0) as i64),
            ..Default::default()
        });
    }
    out.since = s
        .optional_rows(&format!(
            "SELECT UNIX_TIMESTAMP(MIN({})) FROM {}",
            audit.time, audit.table
        ))
        .await
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| (n * 1000.0) as i64);
    Ok(out)
}

/// The plan the statement's last run would have now.
pub(super) async fn plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    if !is_digest(&which.statement) {
        return Err(Error::Query(format!(
            "«{}» no es un digest",
            which.statement
        )));
    }
    let (audit, _) = find(s).await?.map_err(Error::Query)?;
    let database = which.database.as_deref().filter(|d| !d.is_empty());
    let filter = audit.filter(&TopStatementsOptions {
        database: database.map(Into::into),
        ..Default::default()
    });
    let sample = s
        .rows(&format!(
            "SELECT `stmt` FROM {} WHERE {filter} AND {} = '{}' ORDER BY {} DESC LIMIT 1",
            audit.table,
            Audit::key(),
            which.statement,
            audit.time
        ))
        .await?
        .first()
        .and_then(|r| at(r, 0))
        .ok_or_else(|| Error::Query("el servidor ya no tiene esa consulta".into()))?;
    plan_of_sample(s, &sample, database).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_and_a_database_bound_the_read() {
        let opts = TopStatementsOptions {
            from: Some(1_767_000_000_999),
            to: Some(1_767_003_600_000),
            database: Some("o'b".into()),
            order_by: TopStatementsOrder::Runs,
            ..Default::default()
        };
        let sql = Audit::doris(&HashSet::new()).top_sql(&opts);
        assert!(sql.contains("`time` >= FROM_UNIXTIME(1767000000)"));
        assert!(sql.contains("`time` < FROM_UNIXTIME(1767003600)"));
        assert!(sql.contains("`db` = 'o''b'") && sql.contains("ORDER BY runs DESC"));
        assert!(!sql.contains("cpu_time_ms") && !sql.contains("is_internal"));
    }

    #[test]
    fn a_table_planted_in_another_schema_is_not_read() {
        let of = |l: &[&str]| -> BTreeSet<String> { l.iter().map(|s| s.to_string()).collect() };
        let own = of(&["a_planted", STARROCKS_DB, "z"]);
        assert_eq!(choose(&own), Some((STARROCKS_DB, None)));
        assert_eq!(choose(&of(&["audit"])), Some(("audit", None)));
        let several = of(&["b", "a"]);
        let (schema, note) = choose(&several).unwrap();
        assert!(schema == "a" && note.unwrap().ends_with("la de a."));
        assert_eq!(choose(&of(&[])), None);
    }

    #[test]
    fn older_tables_lack_columns() {
        let old = Audit::starrocks("a`b", &HashSet::new());
        assert_eq!(old.table, "`a``b`.`starrocks_audit_tbl__`");
        assert!(old.cpu.is_none() && old.queued.is_none());
        let new = ["cpucostns", "pendingtimems"].map(String::from).into();
        let sql = Audit::starrocks("a", &new).top_sql(&Default::default());
        assert!(sql.contains("`cpuCostNs` / 1000000 >= 0") && sql.contains("`pendingTimeMs`"));
    }
}
