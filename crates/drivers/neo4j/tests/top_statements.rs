//! "Consultas costosas" of Neo4j's query collector, against a real server:
//!
//! ```sh
//! DBINE_TEST_NEO4J_URL=neo4j:dbine-test-pass@localhost:17688 \
//!   cargo test -p dbine-driver-neo4j --test top_statements -- --ignored
//! ```
//!
//! It only reads: the query it looks for matches no node.

use dbine_driver::{ConnectionConfig, Error, QueryOutcome, StatementPlanRef, TopStatementsOptions};

const RUNS: u64 = 6;

#[tokio::test]
#[ignore]
async fn a_query_with_its_runs_and_its_plan() {
    let Ok(url) = std::env::var("DBINE_TEST_NEO4J_URL") else {
        eprintln!("DBINE_TEST_NEO4J_URL not set; skipping");
        return;
    };
    let (auth, hp) = url.rsplit_once('@').unwrap();
    let (user, pass) = auth.split_once(':').unwrap();
    let (host, port) = hp.rsplit_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: "neo4j".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    let d = dbine_driver_neo4j::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    let ms = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
    let var = format!("top_{ms}");
    for i in 0..RUNS {
        let q =
            format!("MATCH ({var}:DbineTTop {{k: 'ana{i}'}}) WHERE {var}.n > {i} RETURN {var}.k");
        s.execute(&q, 10, &mut QueryOutcome::default())
            .await
            .unwrap();
    }
    let mut opts = TopStatementsOptions {
        limit: 500,
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    assert!(
        top.support.window && top.notes.is_empty(),
        "{:?}",
        top.notes
    );
    let now = top.read_at.unwrap();
    assert!(top.since.unwrap() <= now);
    let t = top
        .statements
        .iter()
        .find(|t| t.text.contains(&var))
        .unwrap();
    assert!(
        !t.text.contains("ana") && t.text.contains("k: ?"),
        "{}",
        t.text
    );
    assert_eq!((t.runs, t.database.as_deref()), (RUNS, Some("neo4j")));
    assert!(t.total_ms > 0.0 && t.p95_ms.is_some());
    assert!((now - t.last_run.unwrap()).abs() < 60_000);

    let which = StatementPlanRef {
        statement: t.id.clone(),
        database: t.database.clone(),
        plan: None,
    };
    let p = s.statement_plan(&which).await.unwrap().plan;
    let drawn = serde_json::to_string(&p).unwrap();
    assert_eq!(p.root.op, "ProduceResults");
    assert!(
        !p.root.children.is_empty() && !drawn.contains("ana"),
        "{drawn}"
    );
    let gone = StatementPlanRef {
        statement: "x".into(),
        ..which
    };
    assert!(matches!(
        s.statement_plan(&gone).await,
        Err(Error::Query(_))
    ));

    opts.to = Some(now - 86_400_000);
    let old = s.top_statements(&opts).await.unwrap();
    assert!(!old.statements.iter().any(|t| t.text.contains(&var)));
}
