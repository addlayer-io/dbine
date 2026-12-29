//! "Consultas costosas" against a real server. Skipped without `DBINE_TEST_DREMIO_URL`:
//!
//! ```sh
//! DBINE_TEST_DREMIO_URL=http://localhost:25947 \
//!   cargo test -p dbine-driver-dremio --test top_statements -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, StatementPlanRef, TopStatementsOptions};

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn statement_with_its_runs_and_its_plan() {
    let Ok(url) = std::env::var("DBINE_TEST_DREMIO_URL") else {
        eprintln!("DBINE_TEST_DREMIO_URL not set; skipping");
        return;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let cfg = ConnectionConfig {
        driver: "dremio".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap(),
        username: Some("dbine".into()),
        password: Some("secreto123".into()),
        ..Default::default()
    };
    let d = dbine_driver_dremio::drivers().remove(0);
    assert!(d.capabilities().top_statements.unwrap().plans);
    let mut s = d.connect(&cfg, None).await.unwrap();
    // A column alias of this run only: the server keeps earlier ones.
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let alias = format!("top_{t}");
    for n in 0..4 {
        let sql = format!("SELECT count(*) AS {alias} FROM INFORMATION_SCHEMA.\"TABLES\" WHERE TABLE_NAME <> 'secreto{n}'");
        s.execute(&sql, 10, &mut QueryOutcome::default())
            .await
            .unwrap();
    }
    let opts = |from, to| TopStatementsOptions {
        from,
        to,
        ..Default::default()
    };
    // The history can take a moment to have the last one.
    let mut top = Default::default();
    for _ in 0..30 {
        top = s
            .top_statements(&opts(Some(t - 60_000), None))
            .await
            .unwrap();
        let runs = |x: &dbine_driver::TopStatement| x.text.contains(&alias) && x.runs == 4;
        if top.statements.iter().any(runs) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let found = top
        .statements
        .iter()
        .find(|x| x.text.contains(&alias))
        .unwrap_or_else(|| panic!("{top:?}"));
    assert_eq!(found.runs, 4);
    assert!(!found.text.contains("secreto"), "{}", found.text);
    assert!(found.total_ms > 0.0 && found.last_run.unwrap() >= t - 60_000);
    assert!(found.cpu_ms.is_some());
    assert!(top.since.unwrap() <= found.last_run.unwrap());

    let before = s
        .top_statements(&opts(None, Some(t - 60_000)))
        .await
        .unwrap();
    assert!(!before.statements.iter().any(|x| x.text.contains(&alias)));

    let which = StatementPlanRef {
        statement: found.id.clone(),
        database: found.database.clone(),
        plan: None,
    };
    let plan = s.statement_plan(&which).await.unwrap();
    assert!(!plan.estimated_now && plan.plan.actual);
    assert!(!plan.plan.statement.contains("secreto"));
    let gone = StatementPlanRef {
        statement: "x".into(),
        ..which
    };
    assert!(s.statement_plan(&gone).await.is_err());
}
