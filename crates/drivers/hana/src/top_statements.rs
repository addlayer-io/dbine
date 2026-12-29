//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]) from the
//! SQL plan cache (`M_SQL_PLAN_CACHE`): totals per cached plan since it was
//! compiled. STATEMENT_HASH changes with the values, so the statements are
//! grouped by their text without them. The plan is the cached one, through
//! `EXPLAIN PLAN … FOR SQL PLAN CACHE ENTRY`.

use crate::monitor::{query, Set};
use crate::tally::{top, Entry};
use dbine_driver::monitor::num;
use dbine_driver::sql::{without_values, ScriptDialect};
use dbine_driver::statement_runs::statement_id;
use dbine_driver::{
    Error, Result, StatementPlanRef, StatementWait, TopStatements, TopStatementsOptions,
    TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use hdbconnect_async::Connection;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: false,
    waits: true,
    plans: true,
    force_plan: false,
};

/// Its times are in microseconds; how long ago things were is measured by
/// the server, so its time zone doesn't matter.
fn cache_sql(order: TopStatementsOrder) -> String {
    let by = match order {
        TopStatementsOrder::Mean => "TOTAL_EXECUTION_TIME / EXECUTION_COUNT",
        TopStatementsOrder::Runs => "EXECUTION_COUNT",
        // The cache has no reads, nor CPU in every version.
        _ => "TOTAL_EXECUTION_TIME",
    };
    format!(
        "SELECT TOP 2000 TO_NVARCHAR(SUBSTR(STATEMENT_STRING, 1, 8000)) AS TXT, PLAN_ID, EXECUTION_COUNT AS RUNS,
       TOTAL_EXECUTION_TIME AS US, MAX_EXECUTION_TIME AS MAXUS, TOTAL_LOCK_WAIT_DURATION AS LOCKUS,
       TOTAL_RESULT_RECORD_COUNT AS NROWS,
       NANO100_BETWEEN(LAST_EXECUTION_TIMESTAMP, CURRENT_TIMESTAMP) / 10000 AS AGO
  FROM SYS.M_SQL_PLAN_CACHE
 WHERE EXECUTION_COUNT > 0 AND USER_NAME NOT LIKE '\\_SYS%' ESCAPE '\\'
 ORDER BY {by} DESC"
    )
}

const CLOCK: &str = "SELECT NANO100_BETWEEN(TO_TIMESTAMP('1970-01-01 00:00:00'), CURRENT_UTCTIMESTAMP) / 10000 AS NOW,
       NANO100_BETWEEN(START_TIME, CURRENT_TIMESTAMP) / 10000 AS UP
  FROM SYS.M_DATABASE";

const SEES_ALL: &str = "SELECT COUNT(*) AS N FROM SYS.EFFECTIVE_PRIVILEGES
 WHERE USER_NAME = CURRENT_USER AND PRIVILEGE IN ('CATALOG READ', 'DATA ADMIN')";

fn entries(set: &Set, now: i64) -> Vec<Entry> {
    (0..set.rows.len())
        .filter_map(|r| {
            let n = |col: &str| set.get(r, col).and_then(num);
            let ms = |col: &str| n(col).map(|us| us / 1000.0);
            Some(Entry {
                text: set.get(r, "TXT")?.to_string(),
                runs: n("RUNS")? as u64,
                ms: ms("US")?,
                max_ms: ms("MAXUS"),
                rows: n("NROWS"),
                last_run: n("AGO").map(|ago| now - ago as i64),
                waits: ms("LOCKUS")
                    .map(|ms| StatementWait {
                        category: WaitCategory::Lock,
                        name: "LOCK_WAIT".into(),
                        ms,
                    })
                    .into_iter()
                    .collect(),
                plan: set.get(r, "PLAN_ID").map(str::to_string),
                ..Default::default()
            })
        })
        .collect()
}

/// `query`, with a lost connection told apart from a refused statement.
async fn read(conn: &Connection, sql: &str) -> Result<Set> {
    match query(conn, sql).await {
        Err(e) if conn.query("SELECT 1 FROM DUMMY").await.is_err() => {
            Err(Error::Connect(e.to_string()))
        }
        other => other,
    }
}

pub(crate) async fn collect(
    conn: &Connection,
    dialect: &ScriptDialect,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "M_SQL_PLAN_CACHE".into(),
        support: SUPPORT,
        ..Default::default()
    };
    let clock = read(conn, CLOCK).await;
    let clock = |col: &str| {
        let set = clock.as_ref().ok()?;
        set.get(0, col).and_then(num).map(|n| n as i64)
    };
    let now = clock("NOW").unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    });
    out.read_at = Some(now);
    out.counters_since = clock("UP").map(|up| now - up);
    match read(conn, &cache_sql(opts.order_by)).await {
        Ok(set) => out.statements = top(entries(&set, now), dialect, false, opts),
        Err(e) if e.is_query() => {
            out.notes.push(format!(
                "No se pudo leer M_SQL_PLAN_CACHE (hace falta el privilegio CATALOG READ): {e}"
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    }
    let sees_all = read(conn, SEES_ALL).await;
    if matches!(&sees_all, Ok(s) if s.get(0, "N").and_then(num) == Some(0.0)) {
        out.notes.push(
            "Sin el privilegio CATALOG READ solo se ven las consultas de tu propio usuario.".into(),
        );
    }
    Ok(out)
}

/// The id of a cached plan of the statement, and its text without values.
pub(crate) async fn cached_plan(
    conn: &Connection,
    dialect: &ScriptDialect,
    which: &StatementPlanRef,
) -> Result<(u64, String)> {
    let plan = which.plan.as_deref().map(plan_id).transpose()?;
    let set = read(conn, &cache_sql(TopStatementsOrder::Total)).await?;
    pick(entries(&set, 0), dialect, which, plan)
        .ok_or_else(|| Error::Query("el servidor ya no tiene ese plan en su caché".into()))
}

fn plan_id(id: &str) -> Result<u64> {
    id.parse()
        .map_err(|_| Error::Query(format!("«{id}» no es el id de un plan")))
}

fn pick(
    entries: Vec<Entry>,
    dialect: &ScriptDialect,
    which: &StatementPlanRef,
    plan: Option<u64>,
) -> Option<(u64, String)> {
    entries.into_iter().find_map(|e| {
        let id = e.plan.as_deref()?.parse().ok()?;
        let text = without_values(&e.text, dialect);
        (plan.is_none_or(|p| p == id) && statement_id(&text) == which.statement)
            .then_some((id, text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set() -> Set {
        let row = |text: &str, plan: &str, runs: &str, us: &str, ago: &str| {
            [text, plan, runs, us, "9000", "2000", "4", ago]
                .iter()
                .map(|v| Some(v.to_string()))
                .collect()
        };
        Set {
            cols: [
                "TXT", "PLAN_ID", "RUNS", "US", "MAXUS", "LOCKUS", "NROWS", "AGO",
            ]
            .map(String::from)
            .to_vec(),
            rows: vec![
                row("SELECT * FROM T WHERE A = 'ana'", "11", "2", "10000", "500"),
                row("SELECT * FROM T WHERE A = 'eva'", "12", "3", "20000", "100"),
                row("SELECT * FROM \"U\"", "13", "1", "1000", "0"),
            ],
        }
    }

    #[test]
    fn plans_of_a_statement_add_up_without_its_values() {
        let list = top(
            entries(&set(), 10_000),
            &crate::dialect(),
            false,
            &Default::default(),
        );
        assert_eq!(list.len(), 2);
        let t = &list[0];
        assert_eq!(t.text, "SELECT * FROM T WHERE A = ?");
        assert_eq!((t.runs, t.total_ms, t.max_ms), (5, 30.0, Some(9.0)));
        assert_eq!((t.last_run, t.cpu_ms), (Some(9_900), None));
        assert_eq!((t.waits[0].ms, t.plans.len()), (4.0, 2));
        assert_eq!(list[1].text, "SELECT * FROM \"U\"");
    }

    #[test]
    fn a_plan_is_asked_by_a_checked_id_of_its_own_statement() {
        let which = |text: &str, plan: Option<&str>| StatementPlanRef {
            statement: statement_id(text),
            database: None,
            plan: plan.map(Into::into),
        };
        let t = "SELECT * FROM T WHERE A = ?";
        let get = |w: &StatementPlanRef, p| pick(entries(&set(), 0), &crate::dialect(), w, p);
        assert_eq!(get(&which(t, None), None), Some((11, t.into())));
        assert_eq!(get(&which(t, None), Some(12)), Some((12, t.into())));
        assert_eq!(get(&which(t, None), Some(13)), None);
        assert!(plan_id("12; DROP TABLE T").is_err());
    }

    #[test]
    fn each_order_reads_its_own_first() {
        assert!(cache_sql(TopStatementsOrder::Runs).ends_with("ORDER BY EXECUTION_COUNT DESC"));
        assert!(cache_sql(TopStatementsOrder::Mean).ends_with("/ EXECUTION_COUNT DESC"));
        assert!(cache_sql(TopStatementsOrder::Cpu).ends_with("TOTAL_EXECUTION_TIME DESC"));
        assert!(cache_sql(TopStatementsOrder::Total).contains(r"'\_SYS%' ESCAPE '\'"));
    }
}
