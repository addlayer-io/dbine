//! "Consultas costosas" of Db2 LUW from its package cache, against a real
//! server through IBM's CLI / ODBC driver:
//!
//! ```sh
//! DBINE_TEST_ODBC_DB2='host=127.0.0.1;port=25037;database=testdb;user=db2inst1;password=…;odbc_driver=IBM DB2 ODBC DRIVER' \
//!   cargo test -p dbine-driver-odbc --test top_statements -- --ignored
//! ```
//!
//! The test drops its table, and the explain tables when it installed them.

use dbine_driver::{
    ConnectionConfig, Error, QueryOutcome, Session, StatementPlanRef, TopStatementsOptions,
    TopStatementsOrder,
};
use serde_json::Value;

const TABLE: &str = "DBINE_T_TOP";
const RUNS: u64 = 6;

fn cfg() -> Option<ConnectionConfig> {
    let raw = std::env::var("DBINE_TEST_ODBC_DB2").ok()?;
    let mut c = ConnectionConfig {
        driver: "db2".into(),
        ..Default::default()
    };
    for (k, v) in raw.split(';').filter_map(|p| p.split_once('=')) {
        match k.trim() {
            "host" => c.host = v.into(),
            "port" => c.port = v.parse().unwrap_or(0),
            "database" => c.database = v.into(),
            "user" => c.username = Some(v.into()),
            "password" => c.password = Some(v.into()),
            key => {
                c.options.insert(key.into(), v.into());
            }
        }
    }
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .map_err(|e| format!("{e}\n{sql}"))?;
    match out.error.take() {
        Some(e) => Err(format!("{e}\n{sql}")),
        None => Ok(out),
    }
}

async fn count(s: &mut Box<dyn Session>, sql: &str) -> Result<i64, String> {
    let out = run(s, sql).await?;
    let v = out.results.last().and_then(|r| r.rows.first()?.first());
    v.and_then(|v| match v {
        Value::String(t) => t.parse().ok(),
        v => v.as_i64(),
    })
    .ok_or_else(|| format!("no count: {sql}"))
}

fn check(ok: bool, what: impl Into<String>) -> Result<(), String> {
    ok.then_some(()).ok_or_else(|| what.into())
}

async fn explain_tables(s: &mut Box<dyn Session>, action: char) -> Result<(), String> {
    run(
        s,
        &format!(
            "CALL SYSPROC.SYSINSTALLOBJECTS('EXPLAIN', '{action}', \
             CAST(NULL AS VARCHAR(128)), CAST(NULL AS VARCHAR(128)))"
        ),
    )
    .await
    .map(|_| ())
}

async fn body(s: &mut Box<dyn Session>) -> Result<(), String> {
    run(
        s,
        &format!("CREATE TABLE {TABLE} (ID INTEGER NOT NULL PRIMARY KEY, NAME VARCHAR(20))"),
    )
    .await?;
    run(
        s,
        &format!("INSERT INTO {TABLE} VALUES (1, 'ana'), (2, 'eva'), (3, 'ana')"),
    )
    .await?;
    let mut mine = None;
    for order_by in [
        TopStatementsOrder::Mean,
        TopStatementsOrder::Cpu,
        TopStatementsOrder::Reads,
        TopStatementsOrder::Runs,
        TopStatementsOrder::Total,
    ] {
        let opts = TopStatementsOptions {
            order_by,
            limit: 500,
            ..Default::default()
        };
        // A new server's package cache is so small that compiling the read
        // itself can evict the query: each try runs its own.
        for attempt in 0..4 {
            let query = format!(
                "SELECT MAX(C.LENGTH) AS BY_{order_by:?}_{attempt} FROM {TABLE}, SYSIBM.SYSCOLUMNS C"
            );
            for i in 0..RUNS {
                run(
                    s,
                    &format!("{query} WHERE {TABLE}.NAME = 'ana{i}' OR ID + C.LENGTH > {i}"),
                )
                .await?;
            }
            let top = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
            check(top.notes.is_empty(), format!("{:?}", top.notes))?;
            check(top.counters_since < top.read_at, "counters_since")?;
            mine = top.statements.into_iter().find(|t| t.text.contains(&query));
            if mine.is_some() {
                break;
            }
        }
        check(
            mine.is_some(),
            format!("{order_by:?}: the query isn't there"),
        )?;
    }
    let t = mine.unwrap();
    check(t.runs == RUNS, format!("{t:?}"))?;
    check(
        !t.text.contains("ana") && t.text.contains('?'),
        t.text.clone(),
    )?;
    check(
        t.total_ms > 0.0
            && t.max_ms.is_none_or(|m| m <= t.total_ms)
            && t.logical_reads.unwrap_or(0.0) > 0.0,
        format!("{t:?}"),
    )?;
    check(!t.plans.is_empty(), "no plans")?;

    let which = StatementPlanRef {
        statement: t.id.clone(),
        database: t.database.clone(),
        plan: Some(t.plans[0].id.clone()),
    };
    let mut sp = s.statement_plan(&which).await;
    for _ in 0..4 {
        if sp.is_ok() {
            break;
        }
        // Evicted by its own lookup: back in the cache with the same id.
        let again = t.text.replacen('?', "'ana'", 1).replacen('?', "0", 1);
        run(s, &again).await?;
        sp = s.statement_plan(&which).await;
    }
    let sp = sp.map_err(|e| e.to_string())?;
    let drawn = serde_json::to_string(&sp.plan).unwrap();
    check(drawn.contains(TABLE), drawn.clone())?;
    check(!drawn.contains("ana") && !sp.estimated_now, drawn)?;
    let left = count(s, "SELECT COUNT(*) FROM SYSTOOLS.EXPLAIN_INSTANCE").await?;
    check(left == 0, format!("{left} rows left in the explain tables"))?;

    let gone = StatementPlanRef {
        statement: "1".into(),
        ..which.clone()
    };
    check(
        matches!(s.statement_plan(&gone).await, Err(Error::Query(_))),
        "a statement that is gone",
    )?;
    let bad = StatementPlanRef {
        statement: "1 OR 1=1".into(),
        ..which
    };
    check(
        s.statement_plan(&bad).await.is_err(),
        "an id with SQL in it",
    )
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn db2_statement_with_its_runs_and_the_plan_it_used() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_ODBC_DB2 not set; skipping");
        return;
    };
    let d = dbine_driver_odbc::drivers()
        .into_iter()
        .find(|d| d.info().id == "db2")
        .unwrap();
    let mut s = d.connect(&cfg, None).await.unwrap();
    let _ = run(&mut s, &format!("DROP TABLE {TABLE}")).await;
    let had = count(
        &mut s,
        "SELECT COUNT(*) FROM SYSCAT.TABLES WHERE TABSCHEMA = 'SYSTOOLS' AND TABNAME = 'EXPLAIN_INSTANCE'",
    )
    .await
    .unwrap()
        > 0;
    if !had {
        explain_tables(&mut s, 'C').await.unwrap();
    }
    let done = body(&mut s).await;
    let dropped = run(&mut s, &format!("DROP TABLE {TABLE}")).await;
    if !had {
        explain_tables(&mut s, 'D').await.unwrap();
    }
    done.unwrap();
    dropped.unwrap();
}
