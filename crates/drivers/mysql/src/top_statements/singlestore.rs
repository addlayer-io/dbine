//! SingleStore: the plan cache of the aggregator, totals since each plan got
//! in it. Two clients with other settings can have a plan each of the same
//! statement, which the activity's name joins.

use super::{num, quoted_list, refused, MAX_TEXT};
use crate::plan;
use crate::session::{at, lit, MySqlSession};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan, WaitCategory,
};
use std::collections::{HashMap, HashSet};

const TABLE: &str = "information_schema.PLANCACHE";

const WAITS: [(&str, WaitCategory); 4] = [
    ("ROWLOCK_TIME", WaitCategory::Lock),
    ("LOGFLUSH_TIME", WaitCategory::Log),
    ("LOGBUFFER_TIME", WaitCategory::Log),
    ("QUEUED_TIME", WaitCategory::Other),
];

pub(super) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: false,
    waits: true,
    plans: true,
    force_plan: false,
};

fn filter(opts: &TopStatementsOptions) -> String {
    opts.database
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| format!(" AND DATABASE_NAME = {}", lit(d)))
        .unwrap_or_default()
}

fn has(columns: &HashSet<String>, name: &str, sql: String) -> String {
    if columns.contains(name) {
        sql
    } else {
        "NULL".into()
    }
}

fn last(columns: &HashSet<String>) -> String {
    has(
        columns,
        "LAST_EXECUTED",
        "FLOOR(UNIX_TIMESTAMP(MAX(LAST_EXECUTED)) * 1000)".into(),
    )
}

fn top_sql(columns: &HashSet<String>, opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "SUM(EXECUTION_TIME)",
        TopStatementsOrder::Mean => "SUM(EXECUTION_TIME) / SUM(COMMITS + ROLLBACKS)",
        TopStatementsOrder::Cpu if columns.contains("CPU_TIME") => "SUM(CPU_TIME)",
        TopStatementsOrder::Cpu => "SUM(EXECUTION_TIME)",
        // It has no reads by statement.
        TopStatementsOrder::Reads => "SUM(EXECUTION_TIME)",
        TopStatementsOrder::Runs => "SUM(COMMITS + ROLLBACKS)",
    };
    let waits: String = WAITS
        .iter()
        .map(|(c, _)| format!(", {}", has(columns, c, format!("SUM({c})"))))
        .collect();
    format!(
        "SELECT ACTIVITY_NAME, DATABASE_NAME, LEFT(MAX(QUERY_TEXT), {MAX_TEXT}), SUM(COMMITS + ROLLBACKS), SUM(EXECUTION_TIME),
                {cpu}, SUM(ROWCOUNT), {last}{waits}
           FROM {TABLE}
          WHERE ACTIVITY_NAME <> '' AND COMMITS + ROLLBACKS > 0{filter}
          GROUP BY ACTIVITY_NAME, DATABASE_NAME
          ORDER BY {order} DESC
          LIMIT {limit}",
        cpu = has(columns, "CPU_TIME", "SUM(CPU_TIME)".into()),
        last = last(columns),
        filter = filter(opts),
        limit = opts.limit(),
    )
}

fn plans_sql(columns: &HashSet<String>, opts: &TopStatementsOptions, names: &str) -> String {
    format!(
        "SELECT ACTIVITY_NAME, DATABASE_NAME, PLAN_ID, SUM(COMMITS + ROLLBACKS), SUM(EXECUTION_TIME), {last}
           FROM {TABLE}
          WHERE ACTIVITY_NAME IN ({names}) AND COMMITS + ROLLBACKS > 0{filter}
          GROUP BY ACTIVITY_NAME, DATABASE_NAME, PLAN_ID
          ORDER BY 4 DESC",
        last = last(columns),
        filter = filter(opts),
    )
}

pub(super) async fn read(
    s: &mut MySqlSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "PLANCACHE".into(),
        support: SUPPORT,
        ..Default::default()
    };
    out.read_at = s
        .rows("SELECT FLOOR(UNIX_TIMESTAMP(NOW(3)) * 1000)")
        .await?
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| n as i64);
    let columns: HashSet<String> = s
        .rows(
            "SELECT COLUMN_NAME FROM information_schema.COLUMNS
              WHERE LOWER(TABLE_SCHEMA) = 'information_schema' AND UPPER(TABLE_NAME) = 'PLANCACHE'",
        )
        .await?
        .iter()
        .filter_map(|r| at(r, 0))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let rows = match s.rows(&top_sql(&columns, opts)).await {
        Ok(rows) => rows,
        Err(e) => {
            return refused(out, e, |e| {
                format!("No se pudo leer el plan cache ({e}); hacen falta los permisos PROCESS y SHOW METADATA.")
            })
        }
    };
    for r in &rows {
        let Some(id) = at(r, 0) else { continue };
        let mut waits: Vec<StatementWait> = WAITS
            .iter()
            .enumerate()
            .filter_map(|(i, (name, category))| {
                Some(StatementWait {
                    category: *category,
                    name: (*name).into(),
                    ms: num(r, 8 + i).filter(|v| *v > 0.0)?,
                })
            })
            .collect();
        waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
        out.statements.push(TopStatement {
            id,
            database: at(r, 1).filter(|d| !d.is_empty()),
            text: at(r, 2).unwrap_or_default(),
            runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
            total_ms: num(r, 4).unwrap_or(0.0),
            cpu_ms: num(r, 5),
            rows: num(r, 6),
            last_run: num(r, 7).map(|n| n as i64),
            waits,
            ..Default::default()
        });
    }
    let names = quoted_list(out.statements.iter().map(|t| t.id.as_str()));
    if !names.is_empty() {
        let mut plans: HashMap<(String, Option<String>), Vec<UsedPlan>> = HashMap::new();
        for r in &s.rows(&plans_sql(&columns, opts, &names)).await? {
            let (Some(name), Some(id)) = (at(r, 0), at(r, 2)) else {
                continue;
            };
            plans
                .entry((name, at(r, 1).filter(|d| !d.is_empty())))
                .or_default()
                .push(UsedPlan {
                    id,
                    runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
                    total_ms: num(r, 4).unwrap_or(0.0),
                    last_used: num(r, 5).map(|n| n as i64),
                    ..Default::default()
                });
        }
        for t in &mut out.statements {
            if let Some(p) = plans.remove(&(t.id.clone(), t.database.clone())) {
                t.plans = p;
            }
        }
    }
    if columns.contains("FIRST_LOAD_TIME") {
        out.since = s
            .optional_rows(&format!(
                "SELECT FLOOR(UNIX_TIMESTAMP(MIN(FIRST_LOAD_TIME)) * 1000) FROM {TABLE}"
            ))
            .await
            .first()
            .and_then(|r| num(r, 0))
            .map(|n| n as i64);
    }
    Ok(out)
}

fn plan_id(which: &StatementPlanRef) -> Result<&str> {
    let id = which.plan.as_deref().unwrap_or_default();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Query(format!("«{id}» no es un plan")));
    }
    Ok(id)
}

pub(super) async fn plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    let id = plan_id(which)?;
    // The ids start over when the server does.
    let text = s
        .rows(&format!(
            "SELECT LEFT(QUERY_TEXT, {MAX_TEXT}) FROM {TABLE} WHERE PLAN_ID = {id} AND ACTIVITY_NAME = {}",
            lit(&which.statement)
        ))
        .await?
        .first()
        .and_then(|r| at(r, 0))
        .ok_or_else(|| Error::Query("el servidor ya no tiene ese plan".into()))?;
    let raw = s
        .rows(&format!("SHOW PLAN {id}"))
        .await?
        .iter()
        .filter_map(|r| at(r, 0))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(StatementPlan {
        plan: plan::text_lines(&text, &raw),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_uses_the_columns_the_version_has() {
        let opts = TopStatementsOptions {
            database: Some("o'b".into()),
            order_by: TopStatementsOrder::Cpu,
            ..Default::default()
        };
        let old = top_sql(&HashSet::new(), &opts);
        assert!(!old.contains("CPU_TIME") && !old.contains("LAST_EXECUTED"));
        assert!(old.contains("DATABASE_NAME = 'o''b'"));
        let new: HashSet<String> = ["CPU_TIME", "ROWLOCK_TIME"].map(String::from).into();
        let new = top_sql(&new, &opts);
        assert!(new.contains("ORDER BY SUM(CPU_TIME) DESC") && new.contains("SUM(ROWLOCK_TIME)"));
    }

    #[test]
    fn a_plan_is_a_number() {
        let which = |plan: &str| StatementPlanRef {
            plan: Some(plan.into()),
            ..Default::default()
        };
        assert_eq!(plan_id(&which("25")).unwrap(), "25");
        for bad in ["", "25; DROP", "-1"] {
            assert!(plan_id(&which(bad)).is_err());
        }
    }
}
