//! "Consultas costosas" from Phoenix's `SYSTEM.LOG`, with rows written the
//! way Phoenix does (the server's own log level is off by default). Skipped
//! without `DBINE_TEST_PHOENIX_URL`:
//!
//! ```sh
//! DBINE_TEST_PHOENIX_URL=http://localhost:25165 \
//!   cargo test -p dbine-driver-phoenix --test top_statements -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, QueryOutcome, Session, StatementPlanRef, TopStatementsOptions,
};

const TABLE: &str = "DBINE_TOP:VENTAS";

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out).await.unwrap();
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn statement_with_its_runs_and_plan() {
    let Ok(url) = std::env::var("DBINE_TEST_PHOENIX_URL") else {
        eprintln!("DBINE_TEST_PHOENIX_URL not set; skipping");
        return;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let cfg = ConnectionConfig {
        driver: "phoenix".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    };
    let drivers = dbine_driver_phoenix::drivers();
    for d in &drivers {
        let has = d.capabilities().top_statements.is_some();
        assert_eq!(has, d.info().id == "phoenix");
    }
    let mut s = drivers[0].connect(&cfg, None).await.unwrap();
    let clean = format!("DELETE FROM SYSTEM.LOG WHERE TABLE_NAME = '{TABLE}'");
    run(&mut s, &clean).await;
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for n in 0..4i64 {
        run(
            &mut s,
            &format!(
                "UPSERT INTO SYSTEM.LOG (START_TIME, TABLE_NAME, QUERY_ID, QUERY, EXPLAIN_PLAN, \
                 NO_OF_RESULTS_ITERATED, QUERY_STATUS, WALL_CLOCK_TIME_MS) VALUES ({}, '{TABLE}', \
                 '742c5cc3-857b-49c4-9b1e-86b3f654850{n}', \
                 'SELECT * FROM DBINE_TOP.VENTAS WHERE CLIENTE = ''secreto{n}''', \
                 'CLIENT 1-CHUNK PARALLEL 1-WAY FULL SCAN OVER {TABLE}', 2, 'COMPLETED', {})",
                t - 1000 * (n + 1),
                10 * (n + 1),
            ),
        )
        .await;
    }
    let opts = |from, to| TopStatementsOptions {
        from,
        to,
        ..Default::default()
    };
    let top = s.top_statements(&opts(Some(t - 60_000), None)).await;
    let before = s.top_statements(&opts(None, Some(t - 60_000))).await;
    let mine = |x: &&dbine_driver::TopStatement| x.text.contains("DBINE_TOP.VENTAS");
    let found = top
        .as_ref()
        .ok()
        .and_then(|t| t.statements.iter().find(mine).cloned());
    let plan = match &found {
        Some(x) => Some(
            s.statement_plan(&StatementPlanRef {
                statement: x.id.clone(),
                database: x.database.clone(),
                ..Default::default()
            })
            .await,
        ),
        None => None,
    };
    run(&mut s, &clean).await;

    let x = found.unwrap_or_else(|| panic!("{top:?}"));
    assert_eq!(x.text, "SELECT * FROM DBINE_TOP.VENTAS WHERE CLIENTE = ?");
    assert_eq!((x.runs, x.total_ms, x.rows), (4, 100.0, Some(8.0)));
    assert_eq!(x.last_run, Some(t - 1000));
    assert!(!before.unwrap().statements.iter().any(|x| mine(&x)));
    let plan = plan.unwrap().unwrap().plan;
    assert!(format!("{plan:?}").contains("FULL SCAN"), "{plan:?}");
}
