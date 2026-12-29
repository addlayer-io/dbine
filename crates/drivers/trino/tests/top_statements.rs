//! "Consultas costosas" from the coordinator's query list, against real
//! servers, each skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_TRINO_URL=http://localhost:25180 \
//! DBINE_TEST_PRESTO_URL=http://localhost:25181 \
//!   cargo test -p dbine-driver-trino --test top_statements -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, StatementPlanRef, TopStatementsOptions};

async fn statement_with_its_runs_and_its_plan(env: &str, id: &str) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let cfg = ConnectionConfig {
        driver: id.into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap(),
        username: Some("dbine".into()),
        database: "tpch".into(),
        ..Default::default()
    };
    let d = dbine_driver_trino::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    assert!(d.capabilities().top_statements.unwrap().plans);
    let mut s = d.connect(&cfg, None).await.unwrap();
    // A column alias of this run only: the coordinator keeps earlier ones.
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let alias = format!("top_{t}");
    for n in 0..4 {
        let sql = format!(
            "SELECT count(*) AS {alias} FROM tpch.tiny.nation WHERE name <> 'secreto{n}' AND regionkey < {n}"
        );
        s.execute(&sql, 10, &mut QueryOutcome::default())
            .await
            .unwrap();
    }
    let opts = |from, to| TopStatementsOptions {
        from,
        to,
        database: Some("tpch".into()),
        ..Default::default()
    };
    let top = s
        .top_statements(&opts(Some(t - 60_000), None))
        .await
        .unwrap();
    let found = top
        .statements
        .iter()
        .find(|x| x.text.contains(&alias))
        .unwrap_or_else(|| panic!("{top:?}"));
    assert_eq!(found.runs, 4);
    assert!(!found.text.contains("secreto"));
    assert!(found.total_ms > 0.0 && found.cpu_ms.is_some() && found.last_run.is_some());
    assert!(top.since.is_some());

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
    assert!(!plan.estimated_now && !plan.plan.root.children.is_empty());
    let gone = StatementPlanRef {
        statement: "x".into(),
        ..which
    };
    assert!(s.statement_plan(&gone).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn trino() {
    statement_with_its_runs_and_its_plan("DBINE_TEST_TRINO_URL", "trino").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn presto() {
    statement_with_its_runs_and_its_plan("DBINE_TEST_PRESTO_URL", "presto").await;
}
