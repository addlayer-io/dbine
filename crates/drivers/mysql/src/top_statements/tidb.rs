//! TiDB: the statement summary's history, of every instance, by period (30
//! minutes each and a day of them unless configured otherwise) and with the
//! plans each statement used.

use super::{is_digest, ms_of, num, quoted_list, refused, MAX_TEXT};
use crate::plan;
use crate::session::{at, lit, named, MySqlSession};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan, WaitCategory,
};
use mysql_async::Row;
use std::collections::{HashMap, HashSet};

const TABLE: &str = "information_schema.CLUSTER_STATEMENTS_SUMMARY_HISTORY";

/// Time a statement waited, by run and in nanoseconds.
const WAITS: [(&str, WaitCategory); 6] = [
    // In the queue of the storage nodes' reading threads.
    ("AVG_WAIT_TIME", WaitCategory::Cpu),
    ("AVG_BACKOFF_TIME", WaitCategory::Other),
    ("AVG_COMMIT_BACKOFF_TIME", WaitCategory::Other),
    ("AVG_LOCAL_LATCH_WAIT_TIME", WaitCategory::Lock),
    ("AVG_GET_COMMIT_TS_TIME", WaitCategory::Network),
    ("AVG_QUEUED_RC_TIME", WaitCategory::Other),
];

pub(super) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: true,
    plans: true,
    force_plan: true,
};

/// Bindings from a plan of the history came with 6.6.
fn binds_history(version: &str) -> bool {
    let v = version.split_once("TiDB-v").map_or("", |(_, v)| v);
    let mut n = v
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse::<u32>().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0)) >= (6, 6)
}

fn filter(opts: &TopStatementsOptions) -> String {
    let mut out = String::new();
    if let Some(from) = opts.from {
        out.push_str(&format!(
            " AND SUMMARY_END_TIME > FROM_UNIXTIME({})",
            from.div_euclid(1000)
        ));
    }
    if let Some(to) = opts.to {
        out.push_str(&format!(
            " AND SUMMARY_BEGIN_TIME < FROM_UNIXTIME({})",
            to.div_euclid(1000)
        ));
    }
    if let Some(db) = opts.database.as_deref().filter(|d| !d.is_empty()) {
        // It keeps them in lower case.
        out.push_str(&format!(" AND LOWER(SCHEMA_NAME) = LOWER({})", lit(db)));
    }
    out
}

/// The total of columns that hold the mean of a run.
fn total(columns: &HashSet<String>, means: &[&str]) -> String {
    let sum: Vec<&str> = means
        .iter()
        .copied()
        .filter(|c| columns.contains(*c))
        .collect();
    if sum.is_empty() {
        "NULL".into()
    } else {
        format!("SUM(({}) * EXEC_COUNT)", sum.join(" + "))
    }
}

fn logical(columns: &HashSet<String>) -> String {
    total(
        columns,
        &[
            "AVG_ROCKSDB_BLOCK_CACHE_HIT_COUNT",
            "AVG_ROCKSDB_BLOCK_READ_COUNT",
        ],
    )
}

fn top_sql(columns: &HashSet<String>, opts: &TopStatementsOptions) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "5",
        TopStatementsOrder::Mean => "SUM(SUM_LATENCY) / SUM(EXEC_COUNT)",
        TopStatementsOrder::Cpu => "7 DESC, 5",
        TopStatementsOrder::Reads => "11",
        TopStatementsOrder::Runs => "4",
    };
    let waits: String = WAITS
        .iter()
        .map(|(c, _)| format!(", {}", total(columns, &[c])))
        .collect();
    format!(
        "SELECT DIGEST, SCHEMA_NAME, LEFT(MAX(DIGEST_TEXT), {MAX_TEXT}), SUM(EXEC_COUNT), SUM(SUM_LATENCY),
                MAX(MAX_LATENCY), {cpu}, {rows}, {logical}, {physical}, {examined},
                FLOOR(UNIX_TIMESTAMP(MAX(LAST_SEEN)) * 1000){waits}
           FROM {TABLE}
          WHERE DIGEST <> '' AND EXEC_COUNT > 0{filter}
          GROUP BY DIGEST, SCHEMA_NAME
          ORDER BY {order} DESC
          LIMIT {limit}",
        cpu = total(columns, &["AVG_TIDB_CPU_TIME", "AVG_TIKV_CPU_TIME"]),
        rows = total(columns, &["AVG_RESULT_ROWS", "AVG_AFFECTED_ROWS"]),
        logical = logical(columns),
        physical = total(columns, &["AVG_ROCKSDB_BLOCK_READ_COUNT"]),
        examined = total(columns, &["AVG_PROCESSED_KEYS"]),
        filter = filter(opts),
        limit = opts.limit(),
    )
}

fn plans_sql(columns: &HashSet<String>, opts: &TopStatementsOptions, digests: &str) -> String {
    format!(
        "SELECT DIGEST, SCHEMA_NAME, PLAN_DIGEST, SUM(EXEC_COUNT), SUM(SUM_LATENCY), {logical},
                FLOOR(UNIX_TIMESTAMP(MAX(LAST_SEEN)) * 1000)
           FROM {TABLE}
          WHERE DIGEST IN ({digests}) AND PLAN_DIGEST <> '' AND EXEC_COUNT > 0{filter}
          GROUP BY DIGEST, SCHEMA_NAME, PLAN_DIGEST
          ORDER BY 4 DESC",
        logical = logical(columns),
        filter = filter(opts),
    )
}

fn waits(r: &Row, first: usize) -> Vec<StatementWait> {
    let mut out: Vec<StatementWait> = WAITS
        .iter()
        .enumerate()
        .filter_map(|(i, (name, category))| {
            let ms = ms_of(r, first + i, 1e6).filter(|v| *v > 0.0)?;
            Some(StatementWait {
                category: *category,
                name: (*name).into(),
                ms,
            })
        })
        .collect();
    out.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    out
}

/// Every global binding: its plan's digest and its statement's.
async fn bindings(s: &mut MySqlSession) -> Vec<(String, String)> {
    s.optional_rows("SHOW GLOBAL BINDINGS")
        .await
        .iter()
        .filter(|r| {
            named(r, &["Status"]).is_some_and(|v| matches!(v.as_str(), "enabled" | "using"))
        })
        .filter_map(|r| {
            Some((
                named(r, &["Plan_digest"]).filter(|d| is_digest(d))?,
                named(r, &["Sql_digest"]).filter(|d| is_digest(d))?,
            ))
        })
        .collect()
}

pub(super) async fn read(
    s: &mut MySqlSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "STATEMENTS_SUMMARY_HISTORY".into(),
        support: SUPPORT,
        ..Default::default()
    };
    let clock = s
        .rows("SELECT FLOOR(UNIX_TIMESTAMP(NOW(3)) * 1000), VERSION()")
        .await?;
    if let Some(r) = clock.first() {
        out.read_at = num(r, 0).map(|n| n as i64);
        out.support.force_plan = binds_history(&at(r, 1).unwrap_or_default());
    }
    let enabled = s
        .optional_rows("SELECT @@global.tidb_enable_stmt_summary")
        .await;
    if enabled.first().and_then(|r| num(r, 0)) == Some(0.0) {
        out.notes.push(
            "El resumen de sentencias está apagado, así que TiDB no guarda estadísticas de las consultas. Se activa con SET GLOBAL tidb_enable_stmt_summary = ON."
                .into(),
        );
        return Ok(out);
    }
    let columns: HashSet<String> = s
        .rows(
            "SELECT COLUMN_NAME FROM information_schema.COLUMNS
              WHERE LOWER(TABLE_SCHEMA) = 'information_schema' AND TABLE_NAME = 'CLUSTER_STATEMENTS_SUMMARY_HISTORY'",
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
                format!("No se pudo leer el resumen de sentencias ({e}); hace falta el privilegio PROCESS.")
            })
        }
    };
    for r in &rows {
        let Some(id) = at(r, 0) else { continue };
        out.statements.push(TopStatement {
            id,
            database: at(r, 1).filter(|d| !d.is_empty()),
            text: at(r, 2).unwrap_or_default(),
            runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
            total_ms: ms_of(r, 4, 1e6).unwrap_or(0.0),
            max_ms: ms_of(r, 5, 1e6),
            // 0 unless the server measures it, which is off by default.
            cpu_ms: ms_of(r, 6, 1e6).filter(|v| *v > 0.0),
            rows: num(r, 7),
            logical_reads: num(r, 8),
            physical_reads: num(r, 9),
            rows_examined: num(r, 10),
            last_run: num(r, 11).map(|n| n as i64),
            waits: waits(r, 12),
            ..Default::default()
        });
    }
    let digests = quoted_list(out.statements.iter().map(|t| t.id.as_str()));
    if !digests.is_empty() {
        let forced: HashSet<String> = bindings(s).await.into_iter().map(|(p, _)| p).collect();
        let mut plans: HashMap<(String, Option<String>), Vec<UsedPlan>> = HashMap::new();
        for r in &s.rows(&plans_sql(&columns, opts, &digests)).await? {
            let (Some(digest), Some(id)) = (at(r, 0), at(r, 2)) else {
                continue;
            };
            plans
                .entry((digest, at(r, 1).filter(|d| !d.is_empty())))
                .or_default()
                .push(UsedPlan {
                    forced: forced.contains(&id),
                    id,
                    runs: num(r, 3).unwrap_or(0.0).max(0.0) as u64,
                    total_ms: ms_of(r, 4, 1e6).unwrap_or(0.0),
                    logical_reads: num(r, 5),
                    last_used: num(r, 6).map(|n| n as i64),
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
            "SELECT FLOOR(UNIX_TIMESTAMP(MIN(SUMMARY_BEGIN_TIME)) * 1000) FROM {TABLE}"
        ))
        .await
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| n as i64);
    let grants = s.optional_rows("SHOW GRANTS").await;
    if !grants.is_empty() && !grants.iter().filter_map(|r| at(r, 0)).any(|g| sees_all(&g)) {
        out.notes.push(
            "Sólo se ven tus propias consultas: para ver las de todos hace falta el privilegio PROCESS."
                .into(),
        );
    }
    let evicted = s
        .optional_rows(
            "SELECT SUM(EVICTED_COUNT) FROM information_schema.CLUSTER_STATEMENTS_SUMMARY_EVICTED",
        )
        .await;
    if evicted.first().and_then(|r| num(r, 0)).unwrap_or(0.0) > 0.0 {
        out.notes.push(
            "El resumen de sentencias se llenó y TiDB descartó algunas consultas: se agranda con tidb_stmt_summary_max_stmt_count."
                .into(),
        );
    }
    Ok(out)
}

/// This grant lets the user see everyone's statements.
fn sees_all(grant: &str) -> bool {
    let g = grant.to_ascii_uppercase();
    g.split_once(" ON *.* ").is_some_and(|(what, _)| {
        what.trim_start_matches("GRANT ")
            .split(',')
            .any(|p| matches!(p.trim(), "PROCESS" | "ALL PRIVILEGES"))
    })
}

/// The table of a kept plan: a tab before each cell and a line per
/// operator, with the object at the start of "operator info".
fn cells(raw: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = raw.lines().filter(|l| !l.trim().is_empty());
    let split = |l: &str| -> Vec<String> {
        l.strip_prefix('\t')
            .unwrap_or(l)
            .split('\t')
            .map(|c| c.trim_end().to_string())
            .collect()
    };
    let mut header = lines.next().map(split).unwrap_or_default();
    let mut rows: Vec<Vec<String>> = lines.map(split).collect();
    if let Some(i) = header.iter().position(|h| h == "operator info") {
        for r in rows.iter_mut().filter(|r| r.len() > i) {
            let (object, info) = split_object(&r[i]);
            r[i] = info;
            r.insert(i, object);
        }
        header.insert(i, "access object".into());
    }
    (header, rows)
}

/// `table:t, index:k(a, b), range:…` as its object and the rest.
fn split_object(info: &str) -> (String, String) {
    let mut at = 0;
    while ["table:", "partition:", "index:"]
        .iter()
        .any(|p| info[at..].starts_with(p))
    {
        let rest = &info[at..];
        // An index names its columns, with commas of their own.
        let from = if rest.starts_with("index:") {
            rest.find(')').unwrap_or(0)
        } else {
            0
        };
        at += rest[from..].find(", ").map_or(rest.len(), |n| from + n + 2);
    }
    (
        info[..at].trim_end_matches(", ").to_string(),
        info[at..].to_string(),
    )
}

pub(super) async fn plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    let (digest, plan_digest) = ids(which)?;
    let rows = s
        .rows(&format!(
            "SELECT PLAN, DIGEST_TEXT FROM {TABLE}
              WHERE DIGEST = '{digest}' AND PLAN_DIGEST = '{plan_digest}' AND PLAN <> ''
              ORDER BY LAST_SEEN DESC LIMIT 1"
        ))
        .await?;
    let gone = || Error::Query("el servidor ya no tiene ese plan".into());
    let row = rows.first().ok_or_else(gone)?;
    let (header, rows) = cells(&at(row, 0).ok_or_else(gone)?);
    // A plan too big to keep leaves a mark instead.
    if rows.is_empty() || !header.iter().any(|h| h == "id") {
        return Err(gone());
    }
    let actual = header.iter().any(|h| h == "actRows");
    Ok(StatementPlan {
        plan: plan::tidb(&at(row, 1).unwrap_or_default(), &header, &rows, actual),
        ..Default::default()
    })
}

fn ids(which: &StatementPlanRef) -> Result<(&str, &str)> {
    let plan = which.plan.as_deref().unwrap_or_default();
    for id in [which.statement.as_str(), plan] {
        if !is_digest(id) {
            return Err(Error::Query(format!("«{id}» no es un digest")));
        }
    }
    Ok((&which.statement, plan))
}

pub(super) async fn force_script(
    s: &mut MySqlSession,
    which: &StatementPlanRef,
    force: bool,
) -> Result<String> {
    let (_, plan) = ids(which)?;
    if force {
        return Ok(format!(
            "CREATE GLOBAL BINDING FROM HISTORY USING PLAN DIGEST '{plan}';\n"
        ));
    }
    // The binding's own digest: its statement has every table's database.
    let bound: Vec<String> = bindings(s)
        .await
        .into_iter()
        .filter(|(p, _)| p == plan)
        .map(|(_, sql)| format!("DROP GLOBAL BINDING FOR SQL DIGEST '{sql}';\n"))
        .collect();
    if bound.is_empty() {
        return Err(Error::Query("ese plan no está forzado".into()));
    }
    Ok(bound.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "ee53db56899cbd184cf63cb6c42994a0ef27a558ea42af457a182970ccf79392";

    #[test]
    fn a_period_takes_the_intervals_it_touches() {
        let opts = TopStatementsOptions {
            from: Some(1_767_000_000_999),
            to: Some(1_767_003_600_000),
            database: Some("O'b".into()),
            order_by: TopStatementsOrder::Mean,
            ..Default::default()
        };
        let sql = top_sql(&HashSet::new(), &opts);
        assert!(sql.contains("SUMMARY_END_TIME > FROM_UNIXTIME(1767000000)"));
        assert!(sql.contains("SUMMARY_BEGIN_TIME < FROM_UNIXTIME(1767003600)"));
        assert!(sql.contains("LOWER('O''b')"));
        assert!(!sql.contains("AVG_"), "columns the version lacks: {sql}");
        assert!(plans_sql(&HashSet::new(), &opts, "'a'").contains("FROM_UNIXTIME(1767000000)"));
    }

    #[test]
    fn means_become_totals() {
        let has: HashSet<String> = ["AVG_TIDB_CPU_TIME"].map(String::from).into();
        assert_eq!(
            total(&has, &["AVG_TIDB_CPU_TIME", "AVG_TIKV_CPU_TIME"]),
            "SUM((AVG_TIDB_CPU_TIME) * EXEC_COUNT)"
        );
    }

    #[test]
    fn the_kept_plan_reads_as_an_explain() {
        let raw = "\tid                 \ttask     \testRows\toperator info       \tactRows\texecution info  \tmemory\tdisk\n\
                   \tIndexReader_6      \troot     \t10     \tindex:IndexRangeScan_5\t2      \ttime:1.5ms, loops:2\t221 Bytes\tN/A\n\
                   \t└─IndexRangeScan_5 \tcop[tikv]\t10     \ttable:v, index:k(k, id), range:[1,1], stats:pseudo\t2\t\tN/A\tN/A";
        let (header, rows) = cells(raw);
        let p = plan::tidb("select ?", &header, &rows, true);
        assert_eq!(p.root.op, "IndexReader");
        assert_eq!(p.root.actual_ms, Some(1.5));
        let scan = &p.root.children[0];
        assert_eq!(
            (scan.op.as_str(), scan.actual_rows),
            ("IndexRangeScan", Some(2.0))
        );
        assert_eq!(scan.object.as_deref(), Some("v, k(k, id)"));
    }

    #[test]
    fn an_object_ends_where_the_details_start() {
        let o = |s: &str| split_object(s);
        assert_eq!(
            o("table:v, keep order:false"),
            ("table:v".into(), "keep order:false".into())
        );
        assert_eq!(o("table:v"), ("table:v".into(), String::new()));
        assert_eq!(o("eq(a, 1)"), (String::new(), "eq(a, 1)".into()));
    }

    #[test]
    fn only_digests_reach_the_sql() {
        let which = |statement: &str, plan: Option<&str>| StatementPlanRef {
            statement: statement.into(),
            database: None,
            plan: plan.map(Into::into),
        };
        assert!(ids(&which(DIGEST, Some(DIGEST))).is_ok());
        assert!(ids(&which(DIGEST, None)).is_err());
        assert!(ids(&which(DIGEST, Some("a' OR '1"))).is_err());
        assert!(ids(&which("", Some(DIGEST))).is_err());
    }

    #[test]
    fn who_sees_every_statement() {
        assert!(sees_all(
            "GRANT ALL PRIVILEGES ON *.* TO 'root'@'%' WITH GRANT OPTION"
        ));
        assert!(sees_all("GRANT SELECT,PROCESS ON *.* TO 'a'@'%'"));
        assert!(!sees_all("GRANT ALL PRIVILEGES ON ventas.* TO 'a'@'%'"));
        assert!(!sees_all("GRANT USAGE ON *.* TO 'a'@'%'"));
        assert!(binds_history("8.0.11-TiDB-v7.5.1") && binds_history("8.0.11-TiDB-v6.6.0"));
        assert!(!binds_history("5.7.25-TiDB-v6.5.3"));
    }
}
