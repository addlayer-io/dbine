//! "Consultas costosas" against real servers, each skipped without its URL:
//!
//! ```sh
//! # The profiler (any MongoDB); $queryStats (Atlas, or its local container)
//! DBINE_TEST_MONGODB_URL='mongodb://root:secret@localhost:25201/?authSource=admin' \
//! DBINE_TEST_MONGODB_ATLAS_URL='mongodb://localhost:27205/?directConnection=true' \
//!   cargo test -p dbine-driver-mongodb --test top_statements -- --ignored
//! ```
//!
//! Each test works in its own database and drops it; the second one records
//! every query while it runs and puts the server's sample rate back.

use dbine_driver::{
    ConnectionConfig, Error, QueryOutcome, Session, StatementPlanRef, TopStatements,
    TopStatementsOptions, TopStatementsOrder,
};
use serde_json::Value;

const RUNS: u64 = 6;

async fn connect(env: &str, database: &str) -> Option<Box<dyn Session>> {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return None;
    };
    let mut c = ConnectionConfig {
        driver: "mongodb".into(),
        database: database.into(),
        ..Default::default()
    };
    c.options.insert("connection_string".into(), url);
    let d = dbine_driver_mongodb::drivers()
        .into_iter()
        .find(|d| d.info().id == "mongodb")
        .unwrap();
    Some(d.connect(&c, None).await.expect("connect"))
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(text, 100, &mut out)
        .await
        .map_err(|e| format!("{text}: {e}"))?;
    match out.error.take() {
        Some(e) => Err(format!("{text}: {e}")),
        None => Ok(out),
    }
}

fn check(ok: bool, what: impl Into<String>) -> Result<(), String> {
    ok.then_some(()).ok_or_else(|| what.into())
}

async fn top(s: &mut Box<dyn Session>, o: &TopStatementsOptions) -> Result<TopStatements, String> {
    s.top_statements(o).await.map_err(|e| e.to_string())
}

async fn work(s: &mut Box<dyn Session>) -> Result<(), String> {
    run(
        s,
        r#"db.ventas.insertMany([{ _id: 1, k: "ana" }, { _id: 2, k: "eva" }, { _id: 3, k: "ana" }])"#,
    )
    .await?;
    for i in 0..RUNS {
        run(
            s,
            &format!(r#"db.ventas.find({{ k: "ana", _id: {{ $lt: {i}00 }} }})"#),
        )
        .await?;
    }
    Ok(())
}

async fn profiled(s: &mut Box<dyn Session>, db: &str) -> Result<(), String> {
    let mut opts = TopStatementsOptions {
        database: Some(db.into()),
        ..Default::default()
    };
    let none = top(s, &opts).await?;
    check(none.statements.is_empty(), "something before the profiler")?;
    check(
        none.notes.iter().any(|n| n.contains("apagado")),
        format!("{:?}", none.notes),
    )?;

    run(s, "db.runCommand({ profile: 2 })").await?;
    work(s).await?;
    run(s, "db.runCommand({ profile: 0 })").await?;

    for order_by in [
        TopStatementsOrder::Mean,
        TopStatementsOrder::Cpu,
        TopStatementsOrder::Reads,
        TopStatementsOrder::Runs,
        TopStatementsOrder::Total,
    ] {
        opts.order_by = order_by;
        let l = top(s, &opts).await?;
        check(
            l.statements.iter().any(|t| t.text.contains(".find(")),
            format!("{order_by:?}"),
        )?;
    }
    let l = top(s, &opts).await?;
    check(
        l.source == "system.profile" && l.support.window && l.support.plans,
        "source",
    )?;
    let now = l.read_at.unwrap();
    let q = l
        .statements
        .iter()
        .find(|t| t.text.contains(".find("))
        .unwrap();
    check(
        q.text == r#"db.ventas.find({"k":"?","_id":{"$lt":"?"}})"#,
        q.text.clone(),
    )?;
    check(
        (q.runs, q.database.as_deref()) == (RUNS, Some(db)),
        format!("{q:?}"),
    )?;
    check(
        (q.rows, q.rows_examined.unwrap() >= 10.0) == (Some(10.0), true),
        format!("{q:?}"),
    )?;
    check((now - q.last_run.unwrap()).abs() < 60_000, format!("{q:?}"))?;
    check(
        l.statements.iter().any(|t| t.text.contains("insertMany")),
        "the insert",
    )?;

    let which = StatementPlanRef {
        statement: q.id.clone(),
        database: q.database.clone(),
        plan: q.plans.first().map(|p| p.id.clone()),
    };
    let p = s.statement_plan(&which).await.map_err(|e| e.to_string())?;
    let drawn = serde_json::to_string(&p.plan).unwrap();
    check(p.plan.actual && drawn.contains("SCAN"), drawn.clone())?;
    check(!drawn.contains("ana"), drawn)?;
    let gone = StatementPlanRef {
        statement: format!("{}x", q.id),
        ..which
    };
    check(
        matches!(s.statement_plan(&gone).await, Err(Error::Query(_))),
        "a plan that isn't",
    )?;

    opts.to = Some(now - 86_400_000);
    check(
        top(s, &opts).await?.statements.is_empty(),
        "the period isn't honoured",
    )
}

#[tokio::test]
#[ignore]
async fn a_profiled_query_with_its_runs_and_its_plan() {
    const DB: &str = "dbine_t_top";
    let Some(mut s) = connect("DBINE_TEST_MONGODB_URL", DB).await else {
        return;
    };
    run(&mut s, "db.dropDatabase()").await.unwrap();
    let done = profiled(&mut s, DB).await;
    let _ = run(&mut s, "db.runCommand({ profile: 0 })").await;
    run(&mut s, "db.dropDatabase()").await.unwrap();
    done.unwrap();
}

async fn rate(s: &mut Box<dyn Session>, set: Option<f64>) -> Result<f64, String> {
    const RATE: &str = "internalQueryStatsSampleRate";
    if let Some(r) = set {
        run(
            s,
            &format!("db.adminCommand({{ setParameter: 1, {RATE}: {r:?} }})"),
        )
        .await?;
        return Ok(r);
    }
    let out = run(
        s,
        &format!("db.adminCommand({{ getParameter: 1, {RATE}: 1 }})"),
    )
    .await?;
    let r = &out.results[0];
    let at = r
        .columns
        .iter()
        .position(|c| c.name == RATE)
        .ok_or("no rate")?;
    match &r.rows[0][at] {
        Value::String(v) => v.parse().map_err(|_| v.clone()),
        v => v.as_f64().ok_or_else(|| v.to_string()),
    }
}

async fn shapes(s: &mut Box<dyn Session>, db: &str) -> Result<(), String> {
    work(s).await?;
    let l = top(
        s,
        &TopStatementsOptions {
            database: Some(db.into()),
            ..Default::default()
        },
    )
    .await?;
    check(
        l.source == "$queryStats" && !l.support.window,
        format!("{} {:?}", l.source, l.notes),
    )?;
    check(l.notes.is_empty(), format!("{:?}", l.notes))?;
    check(l.counters_since < l.read_at, "counters_since")?;
    let q = l
        .statements
        .iter()
        .find(|t| t.text.contains("$lt"))
        .ok_or("the query isn't there")?;
    check(
        q.text.starts_with("db.ventas.find(") && !q.text.contains("ana"),
        q.text.clone(),
    )?;
    check(
        (q.runs, q.database.as_deref()) == (RUNS, Some(db)),
        format!("{q:?}"),
    )?;
    check(q.total_ms > 0.0 && q.rows == Some(10.0), format!("{q:?}"))
}

#[tokio::test]
#[ignore]
async fn a_query_shape_with_its_runs() {
    let ms = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    // Its own database each time: the statistics outlive it.
    let db = format!("dbine_t_top_{ms}");
    let Some(mut s) = connect("DBINE_TEST_MONGODB_ATLAS_URL", &db).await else {
        return;
    };
    let was = rate(&mut s, None).await.unwrap();
    rate(&mut s, Some(1.0)).await.unwrap();
    let done = shapes(&mut s, &db).await;
    rate(&mut s, Some(was)).await.unwrap();
    run(&mut s, "db.dropDatabase()").await.unwrap();
    done.unwrap();
}
