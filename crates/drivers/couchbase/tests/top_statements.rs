//! "Consultas costosas" against a real Couchbase Server. The test makes the
//! Query service keep every request while it runs, and puts the threshold
//! back; it creates nothing.
//!
//! ```sh
//! DBINE_TEST_COUCHBASE_URL=http://localhost:25993 DBINE_TEST_COUCHBASE_MGMT_PORT=25991 \
//!   cargo test -p dbine-driver-couchbase --test top_statements -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, Error, QueryOutcome, Session, StatementPlanRef, TopStatementsOptions,
};
use std::time::Duration;

const RUNS: u64 = 6;

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_COUCHBASE_URL").ok()?).expect("URL");
    let mut c = ConnectionConfig {
        driver: "couchbase".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("Administrator".into()),
        password: Some("secreto1".into()),
        ..Default::default()
    };
    c.options.insert(
        "mgmt_port".into(),
        std::env::var("DBINE_TEST_COUCHBASE_MGMT_PORT").unwrap_or_else(|_| "8091".into()),
    );
    Some(c)
}

/// The threshold (ms), set first when given one.
async fn threshold(c: &ConnectionConfig, set: Option<i64>) -> i64 {
    let url = format!(
        "http://{}:{}/settings/querySettings",
        c.host, c.options["mgmt_port"]
    );
    let http = reqwest::Client::new();
    let req = match set {
        Some(ms) => http
            .post(url)
            .form(&[("queryCompletedThreshold", ms.to_string())]),
        None => http.get(url),
    };
    let r = req
        .basic_auth("Administrator", Some("secreto1"))
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
    v["queryCompletedThreshold"].as_i64().unwrap()
}

fn check(ok: bool, what: impl Into<String>) -> Result<(), String> {
    ok.then_some(()).ok_or_else(|| what.into())
}

async fn body(s: &mut Box<dyn Session>) -> Result<(), String> {
    let ms = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let alias = format!("top_{ms}");
    for i in 0..RUNS {
        let sql = format!(
            r#"SELECT {alias}.k FROM [{{"k": "ana"}}, {{"k": "eva"}}] AS {alias} WHERE {alias}.k = "ana" AND {i} < 100"#
        );
        s.execute(&sql, 10, &mut QueryOutcome::default())
            .await
            .map_err(|e| e.to_string())?;
    }
    let mut opts = TopStatementsOptions {
        limit: 500,
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
    check(
        top.support.window && top.notes.is_empty(),
        format!("{:?}", top.notes),
    )?;
    let now = top.read_at.unwrap();
    check(top.since.unwrap() <= now, "since")?;
    let t = top
        .statements
        .iter()
        .find(|t| t.text.contains(&alias))
        .ok_or("the query isn't there")?;
    check(
        !t.text.contains("ana") && t.text.contains('?'),
        t.text.clone(),
    )?;
    check(t.runs == RUNS && t.total_ms > 0.0, format!("{t:?}"))?;
    check(
        t.rows == Some(RUNS as f64) && t.p95_ms.is_some(),
        format!("{t:?}"),
    )?;
    check((now - t.last_run.unwrap()).abs() < 60_000, format!("{t:?}"))?;

    let which = StatementPlanRef {
        statement: t.id.clone(),
        database: t.database.clone(),
        plan: None,
    };
    let p = s.statement_plan(&which).await.map_err(|e| e.to_string())?;
    let drawn = serde_json::to_string(&p.plan).unwrap();
    check(p.plan.actual && drawn.contains("Filter"), drawn.clone())?;
    check(!drawn.contains("\\\"ana") && !drawn.contains("eva"), drawn)?;
    let gone = StatementPlanRef {
        statement: "x' OR 1=1".into(),
        ..which
    };
    check(
        matches!(s.statement_plan(&gone).await, Err(Error::Query(_))),
        "a query that isn't",
    )?;

    opts.to = Some(now - 86_400_000);
    let old = s.top_statements(&opts).await.map_err(|e| e.to_string())?;
    check(
        !old.statements.iter().any(|t| t.text.contains(&alias)),
        "the period isn't honoured",
    )
}

#[tokio::test]
#[ignore]
async fn a_query_with_its_runs_and_its_plan() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_COUCHBASE_URL not set; skipping");
        return;
    };
    let mut s = dbine_driver_couchbase::drivers()
        .remove(0)
        .connect(&c, None)
        .await
        .unwrap();
    let was = threshold(&c, None).await;
    threshold(&c, Some(0)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let done = body(&mut s).await;
    assert_eq!(threshold(&c, Some(was)).await, was);
    done.unwrap();
}
