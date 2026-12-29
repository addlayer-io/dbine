//! "Consultas costosas" against a real Oracle, with the admin URL (SYSTEM on
//! the test container); skipped without it:
//!
//! ```sh
//! DBINE_TEST_ORACLE_ADMIN_URL=oracle://system:Secret123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test top_statements -- --ignored
//! ```
//!
//! It makes its own user, with its tables, and the plan baseline its script
//! creates, and drops them.

use dbine_driver::{
    ConnectionConfig, Driver, QueryOutcome, Session, StatementPlanRef, TopStatements,
    TopStatementsOptions,
};
use std::sync::Arc;

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_ORACLE_ADMIN_URL").ok()?;
    let rest = url.strip_prefix("oracle://")?;
    let (cred, addr) = rest.rsplit_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (hostport, service) = addr.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    Some(cfg)
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_oracle::drivers().remove(0)
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    s.execute(sql, 100, &mut QueryOutcome::default())
        .await
        .unwrap_or_else(|e| panic!("{e}\n{sql}"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_statement_with_its_plan_its_binds_and_its_script() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORACLE_ADMIN_URL not set; skipping");
        return;
    };
    let d = driver();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let user = format!("DBINE_TOP_{t}");
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(
        &mut admin,
        &format!("CREATE USER {user} IDENTIFIED BY \"Pw12345x\" QUOTA UNLIMITED ON USERS"),
    )
    .await;
    run(
        &mut admin,
        &format!("GRANT CREATE SESSION, CREATE TABLE TO {user}"),
    )
    .await;
    let mut s = d
        .connect(
            &ConnectionConfig {
                username: Some(user.clone()),
                password: Some("Pw12345x".into()),
                ..cfg.clone()
            },
            None,
        )
        .await
        .unwrap();
    run(&mut s, "CREATE TABLE ventas AS SELECT LEVEL AS id, MOD(LEVEL, 7) AS k FROM dual CONNECT BY LEVEL <= 5000").await;
    let long = "x".repeat(1500);
    run(
        &mut s,
        &format!(
            "DECLARE n NUMBER; BEGIN FOR i IN 1 .. 6 LOOP EXECUTE IMMEDIATE 'SELECT /* {user} {long} */ COUNT(*) FROM ventas WHERE k = :b1 AND id > :b2' INTO n USING 3, -1.5; END LOOP; END;"
        ),
    )
    .await;

    let opts = TopStatementsOptions {
        database: Some(user.clone()),
        limit: 500,
        ..Default::default()
    };
    let find = |top: &TopStatements| {
        top.statements
            .iter()
            .find(|q| q.text.starts_with(&format!("SELECT /* {user}")))
            .cloned()
            .unwrap_or_else(|| panic!("not there: {:?}", top.notes))
    };
    let top = admin.top_statements(&opts).await.unwrap();
    assert!(!top.support.window && top.support.force_plan);
    let now = top.read_at.unwrap();
    assert!(top.since.unwrap() < now);
    let q = find(&top);
    assert!(q.text.ends_with("id > :b2"), "the text is cut");
    assert_eq!((q.runs, q.database.as_deref()), (6, Some(user.as_str())));
    assert!(q.total_ms > 0.0 && q.logical_reads.unwrap() > 0.0);
    assert!((now - q.last_run.unwrap()).abs() < 120_000, "{q:?}");
    assert_eq!(q.plans.len(), 1);
    assert!(!q.plans[0].forced);

    let which = StatementPlanRef {
        statement: q.id.clone(),
        database: q.database.clone(),
        plan: Some(q.plans[0].id.clone()),
    };
    let sp = admin.statement_plan(&which).await.unwrap();
    assert!(!sp.estimated_now && !sp.plan.root.children.is_empty());
    let binds: Vec<&str> = sp
        .compiled_params
        .iter()
        .map(|p| p.value.as_str())
        .collect();
    assert_eq!(binds, ["3", "-1.5"], "{:?}", sp.compiled_params);

    // Asking for the script changes nothing; running it does.
    let baselines =
        format!("SELECT COUNT(*) FROM dba_sql_plan_baselines WHERE parsing_schema_name = '{user}'");
    assert_eq!(count(&mut admin, &baselines).await, "0");
    let script = admin.plan_force_script(&which, true).await.unwrap();
    assert_eq!(count(&mut admin, &baselines).await, "0");
    run(&mut admin, &script).await;
    assert_eq!(count(&mut admin, &baselines).await, "1");
    let release = admin.plan_force_script(&which, false).await.unwrap();
    run(&mut admin, &release).await;
    assert_eq!(count(&mut admin, &baselines).await, "0");

    // Its own user can't read the shared pool.
    let top = s.top_statements(&opts).await.unwrap();
    assert!(top.statements.is_empty());
    assert!(
        top.notes[0].contains("SELECT_CATALOG_ROLE"),
        "{:?}",
        top.notes
    );
    drop(s);
    run(&mut admin, &format!("DROP USER {user} CASCADE")).await;
}

async fn count(s: &mut Box<dyn Session>, sql: &str) -> String {
    let mut o = QueryOutcome::default();
    s.execute(sql, 10, &mut o).await.unwrap();
    let v = &o.results.last().unwrap().rows[0][0];
    v.as_str()
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string())
}
