//! OceanBase 4: the statistics of the plans in the plan cache, totals since
//! each one got in, with the plans themselves and the outlines that fix them.

use super::{ms_of, num, quoted_list, refused, MAX_TEXT};
use crate::plan;
use crate::session::{at, lit, MySqlSession};
use dbine_driver::{
    CompiledParam, Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement,
    TopStatements, TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan,
    WaitCategory,
};
use mysql_async::Row;
use std::collections::HashMap;

/// With each plan's database, which the view only has by its id.
const PLANS: &str = "oceanbase.`GV$OB_PLAN_CACHE_PLAN_STAT` p
           LEFT JOIN oceanbase.__all_database d ON d.database_id = p.DB_ID";

const WAITS: [(&str, WaitCategory); 3] = [
    ("USER_IO_WAIT_TIME", WaitCategory::Disk),
    ("APPLICATION_WAIT_TIME", WaitCategory::Lock),
    ("CONCURRENCY_WAIT_TIME", WaitCategory::Lock),
];

pub(super) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: false,
    waits: true,
    plans: true,
    force_plan: true,
};

/// Statements only: the cache has stored code too.
fn filter(database: Option<&str>) -> String {
    let db = database
        .filter(|d| !d.is_empty())
        .map(|d| format!(" AND d.database_name = {}", lit(d)))
        .unwrap_or_default();
    format!("p.TYPE BETWEEN 1 AND 3 AND p.SQL_ID <> '' AND p.EXECUTIONS > 0{db}")
}

fn top_sql(opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "SUM(p.ELAPSED_TIME)",
        TopStatementsOrder::Mean => "SUM(p.ELAPSED_TIME) / SUM(p.EXECUTIONS)",
        TopStatementsOrder::Cpu => "SUM(p.CPU_TIME)",
        TopStatementsOrder::Reads => "SUM(p.BUFFER_GETS)",
        TopStatementsOrder::Runs => "SUM(p.EXECUTIONS)",
    };
    let waits: String = WAITS.iter().map(|(c, _)| format!(", SUM(p.{c})")).collect();
    format!(
        "SELECT p.SQL_ID, d.database_name, LEFT(MAX(p.STATEMENT), {MAX_TEXT}), SUM(p.EXECUTIONS), SUM(p.ELAPSED_TIME),
                MAX(p.SLOWEST_EXE_USEC), SUM(p.CPU_TIME), SUM(p.ROWS_PROCESSED), SUM(p.BUFFER_GETS), SUM(p.DISK_READS),
                FLOOR(UNIX_TIMESTAMP(MAX(p.LAST_ACTIVE_TIME)) * 1000){waits}
           FROM {PLANS}
          WHERE {filter}
          GROUP BY p.SQL_ID, d.database_name
          ORDER BY {order} DESC
          LIMIT {limit}",
        filter = filter(opts.database.as_deref()),
        limit = opts.limit(),
    )
}

fn plans_sql(opts: &TopStatementsOptions, ids: &str) -> String {
    format!(
        "SELECT p.SQL_ID, d.database_name, p.PLAN_HASH, SUM(p.EXECUTIONS), SUM(p.ELAPSED_TIME), SUM(p.BUFFER_GETS),
                FLOOR(UNIX_TIMESTAMP(MAX(p.LAST_ACTIVE_TIME)) * 1000), MAX(p.OUTLINE_ID)
           FROM {PLANS}
          WHERE p.SQL_ID IN ({ids}) AND {filter}
          GROUP BY p.SQL_ID, d.database_name, p.PLAN_HASH
          ORDER BY 4 DESC",
        filter = filter(opts.database.as_deref()),
    )
}

fn waits(r: &Row, first: usize) -> Vec<StatementWait> {
    let mut out: Vec<StatementWait> = WAITS
        .iter()
        .enumerate()
        .filter_map(|(i, (name, category))| {
            Some(StatementWait {
                category: *category,
                name: (*name).into(),
                ms: ms_of(r, first + i, 1e3).filter(|v| *v > 0.0)?,
            })
        })
        .collect();
    out.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    out
}

pub(super) async fn read(
    s: &mut MySqlSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "GV$OB_PLAN_CACHE_PLAN_STAT".into(),
        support: SUPPORT,
        ..Default::default()
    };
    out.read_at = s
        .rows("SELECT FLOOR(UNIX_TIMESTAMP(NOW(3)) * 1000)")
        .await?
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| n as i64);
    let rows = match s.rows(&top_sql(opts)).await {
        Ok(rows) => rows,
        Err(e) => {
            return refused(out, e, |e| {
                format!("No se pudieron leer las estadísticas del plan cache ({e}); hacen falta OceanBase 4 y el permiso SELECT sobre la base oceanbase.")
            })
        }
    };
    for r in &rows {
        let Some(id) = at(r, 0) else { continue };
        out.statements.push(TopStatement {
            id,
            database: at(r, 1),
            text: at(r, 2).unwrap_or_default(),
            runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
            total_ms: ms_of(r, 4, 1e3).unwrap_or(0.0),
            max_ms: ms_of(r, 5, 1e3),
            cpu_ms: ms_of(r, 6, 1e3),
            rows: num(r, 7),
            logical_reads: num(r, 8),
            physical_reads: num(r, 9),
            last_run: num(r, 10).map(|n| n as i64),
            waits: waits(r, 11),
            ..Default::default()
        });
    }
    let ids = quoted_list(out.statements.iter().map(|t| t.id.as_str()));
    if !ids.is_empty() {
        let mut plans: HashMap<(String, Option<String>), Vec<UsedPlan>> = HashMap::new();
        for r in &s.rows(&plans_sql(opts, &ids)).await? {
            let (Some(sql), Some(id)) = (at(r, 0), at(r, 2)) else {
                continue;
            };
            plans.entry((sql, at(r, 1))).or_default().push(UsedPlan {
                id,
                runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
                total_ms: ms_of(r, 4, 1e3).unwrap_or(0.0),
                logical_reads: num(r, 5),
                last_used: num(r, 6).map(|n| n as i64),
                // -1: none.
                forced: num(r, 7).is_some_and(|n| n > 0.0),
            });
        }
        for t in &mut out.statements {
            if let Some(p) = plans.remove(&(t.id.clone(), t.database.clone())) {
                t.plans = p;
            }
        }
    }
    out.since = s
        .optional_rows(&format!(
            "SELECT FLOOR(UNIX_TIMESTAMP(MIN(p.FIRST_LOAD_TIME)) * 1000) FROM {PLANS} WHERE {}",
            filter(None)
        ))
        .await
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| n as i64);
    Ok(out)
}

fn ids(which: &StatementPlanRef) -> Result<(&str, &str)> {
    let id = which.statement.as_str();
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Query(format!("«{id}» no es un SQL_ID")));
    }
    let plan = which.plan.as_deref().unwrap_or_default();
    if plan.is_empty() || !plan.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Query(format!("«{plan}» no es un plan")));
    }
    Ok((id, plan))
}

fn gone() -> Error {
    Error::Query("el servidor ya no tiene ese plan".into())
}

/// The newest copy of the plan in the cache.
async fn cached(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<Row> {
    let (id, hash) = ids(which)?;
    s.rows(&format!(
        "SELECT p.SVR_IP, p.SVR_PORT, p.PLAN_ID, LEFT(p.STATEMENT, {MAX_TEXT}), p.OUTLINE_DATA
           FROM {PLANS}
          WHERE p.SQL_ID = '{id}' AND p.PLAN_HASH = {hash} AND {}
          ORDER BY p.LAST_ACTIVE_TIME DESC LIMIT 1",
        filter(which.database.as_deref())
    ))
    .await?
    .into_iter()
    .next()
    .ok_or_else(gone)
}

/// The values the plan was made for: `:0 => 1` under "Parameters:".
fn params(other: &str) -> Vec<CompiledParam> {
    other
        .lines()
        .skip_while(|l| l.trim() != "Parameters:")
        .skip(1)
        .map_while(|l| {
            let (name, value) = l.trim().split_once(" => ")?;
            name.starts_with(':').then(|| CompiledParam {
                name: name.into(),
                data_type: None,
                value: value.trim_end_matches(',').into(),
            })
        })
        .collect()
}

pub(super) async fn plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    let plan = cached(s, which).await?;
    let text = |i| at(&plan, i).unwrap_or_default();
    let (header, rows) = s
        .string_rows(&format!(
            "SELECT ID, DEPTH, OPERATOR, OBJECT_NAME, CARDINALITY, COST, REAL_CARDINALITY, FILTER_PREDICATES,
                    ACCESS_PREDICATES, STARTUP_PREDICATES, SPECIAL_PREDICATES, PROJECTION, PARTITION_START, OTHER
               FROM oceanbase.`GV$OB_SQL_PLAN`
              WHERE SQL_ID = '{}' AND SVR_IP = {} AND SVR_PORT = {} AND PLAN_ID = {}
              ORDER BY ID",
            which.statement,
            lit(&text(0)),
            num(&plan, 1).unwrap_or(0.0),
            num(&plan, 2).unwrap_or(0.0),
        ))
        .await?;
    let other = rows
        .first()
        .and_then(|r| r.last())
        .cloned()
        .ok_or_else(gone)?;
    Ok(StatementPlan {
        plan: plan::oceanbase(&text(3), &header, &rows),
        compiled_params: params(&other),
        estimated_now: false,
    })
}

fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// The outline that keeps the statement on the plan its hints describe.
/// OceanBase takes one per statement, so one that's there is replaced.
fn outline(id: &str, database: &str, name: Option<&str>, hints: &str) -> Result<String> {
    let hints = hints.trim();
    let inside = hints
        .strip_prefix("/*+")
        .and_then(|h| h.strip_suffix("*/"))
        .filter(|h| !h.trim().is_empty() && !h.contains("*/"))
        .ok_or_else(|| {
            Error::Unsupported("OceanBase no guardó las indicaciones de ese plan".into())
        })?;
    let name = name.map_or_else(|| format!("dbine_{}", id.to_ascii_lowercase()), Into::into);
    Ok(format!(
        "USE {};\nCREATE OR REPLACE OUTLINE {} ON '{id}' USING HINT /*+{inside}*/;\n",
        quote(database),
        quote(&name)
    ))
}

pub(super) async fn force_script(
    s: &mut MySqlSession,
    which: &StatementPlanRef,
    force: bool,
) -> Result<String> {
    let (id, _) = ids(which)?;
    let database = which
        .database
        .as_deref()
        .filter(|d| !d.is_empty())
        .ok_or_else(|| {
            Error::Unsupported("para fijar un plan, la consulta tiene que ser de una base".into())
        })?;
    let name = s
        .rows(&format!(
            "SELECT OUTLINE_NAME FROM oceanbase.DBA_OB_OUTLINES WHERE SQL_ID = '{id}' AND DATABASE_NAME = {}",
            lit(database)
        ))
        .await?
        .first()
        .and_then(|r| at(r, 0));
    if force {
        let hints = at(&cached(s, which).await?, 4).unwrap_or_default();
        return outline(id, database, name.as_deref(), &hints);
    }
    let name = name.ok_or_else(|| Error::Query("ese plan no está forzado".into()))?;
    Ok(format!(
        "USE {};\nDROP OUTLINE {};\n",
        quote(database),
        quote(&name)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "464BA23748503BD411F370ADE4B12AC7";

    #[test]
    fn the_database_goes_quoted() {
        let sql = top_sql(&TopStatementsOptions {
            database: Some("o'b".into()),
            order_by: TopStatementsOrder::Mean,
            ..Default::default()
        });
        assert!(sql.contains("d.database_name = 'o''b'"));
        assert!(sql.contains("ORDER BY SUM(p.ELAPSED_TIME) / SUM(p.EXECUTIONS) DESC"));
    }

    #[test]
    fn only_ids_reach_the_sql() {
        let which = |statement: &str, plan: &str| StatementPlanRef {
            statement: statement.into(),
            database: None,
            plan: Some(plan.into()),
        };
        assert!(ids(&which(ID, "3997253290511530469")).is_ok());
        assert!(ids(&which(ID, "1 OR 1")).is_err());
        assert!(ids(&which(ID, "")).is_err());
        assert!(ids(&which("x' OR '1", "1")).is_err());
    }

    #[test]
    fn the_outline_takes_only_a_hint() {
        let sql = outline(
            ID,
            "ve`ntas",
            None,
            "/*+BEGIN_OUTLINE_DATA END_OUTLINE_DATA*/",
        )
        .unwrap();
        assert_eq!(
            sql,
            format!("USE `ve``ntas`;\nCREATE OR REPLACE OUTLINE `dbine_{}` ON '{ID}' USING HINT /*+BEGIN_OUTLINE_DATA END_OUTLINE_DATA*/;\n", ID.to_lowercase())
        );
        assert!(outline(ID, "v", Some("mio"), "/*+ a */")
            .unwrap()
            .contains("OUTLINE `mio` ON"));
        for bad in ["", "/*+ */", "/*+ a */; DROP TABLE t; /* */"] {
            assert!(outline(ID, "v", None, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_values_it_was_planned_for() {
        let p = params("  Plan Type:\n      LOCAL\n\n  Parameters:\n      :0 => 1\n      :1 => 'a'\n\n  Note:\n      x => y");
        let p: Vec<_> = p
            .iter()
            .map(|p| (p.name.as_str(), p.value.as_str()))
            .collect();
        assert_eq!(p, [(":0", "1"), (":1", "'a'")]);
        assert!(params("Note:").is_empty());
    }
}
