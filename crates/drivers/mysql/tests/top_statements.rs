//! "Consultas costosas" against real servers, each skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//! DBINE_TEST_TIDB_URL=mysql://root@localhost:25044 \
//! DBINE_TEST_OCEANBASE_URL=mysql://root@test:pw@localhost:25035 \
//!   cargo test -p dbine-driver-mysql --test top_statements -- --ignored
//! ```
//!
//! MariaDB is read as it comes, with performance_schema off, and with it on
//! when the server has it. Each test drops the database and user it makes.

use dbine_driver::{
    ConnectionConfig, Driver, Error, QueryOutcome, Session, StatementPlanRef, TopStatement,
    TopStatementsOptions,
};
use std::sync::Arc;

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.trim_end_matches('/').rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    s.execute(sql, 100, &mut QueryOutcome::default())
        .await
        .unwrap_or_else(|e| panic!("{e}\n{sql}"));
}

fn tag() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("dbine_top_{t}")
}

fn find<'a>(list: &'a [TopStatement], what: &str) -> &'a TopStatement {
    list.iter()
        .find(|t| t.text.contains(what))
        .unwrap_or_else(|| panic!("«{what}» isn't there"))
}

const SETUP: &str = "CREATE TABLE ventas (id INT PRIMARY KEY, k INT); INSERT INTO ventas VALUES (1, 1), (2, 2), (3, 1), (4, 2)";

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn mysql_statement_with_its_runs_and_its_plan() {
    let Some(cfg) = cfg("mysql", "DBINE_TEST_MYSQL_URL") else {
        eprintln!("DBINE_TEST_MYSQL_URL not set; skipping");
        return;
    };
    let d = driver("mysql");
    let db = tag();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    run(&mut s, SETUP).await;
    for i in 1..=6 {
        run(
            &mut s,
            &format!("SELECT k FROM ventas WHERE k = 1 AND id < {i}00"),
        )
        .await;
    }
    let opts = TopStatementsOptions {
        database: Some(db.clone()),
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    assert!(!top.support.window && top.support.plans);
    let now = top.read_at.unwrap();
    assert!(top.counters_since.unwrap() < now);
    let q = find(&top.statements, "FROM `ventas` WHERE").clone();
    assert!(!q.text.contains("00"), "{}", q.text);
    assert_eq!((q.runs, q.database.as_deref()), (6, Some(db.as_str())));
    assert!(q.total_ms > 0.0 && q.max_ms.unwrap() <= q.total_ms);
    assert!(q.p95_ms.unwrap() > 0.0);
    assert_eq!((q.rows, q.rows_examined), (Some(12.0), Some(24.0)));
    assert!((now - q.last_run.unwrap()).abs() < 60_000);

    let which = StatementPlanRef {
        statement: q.id.clone(),
        database: q.database.clone(),
        plan: None,
    };
    let sp = s.statement_plan(&which).await.unwrap();
    assert!(sp.estimated_now && sp.plan.raw.contains("ventas"));
    assert_eq!(sp.plan.statement, q.text);
    // The session is left out of the read-only transaction.
    run(&mut s, "INSERT INTO ventas VALUES (9, 9)").await;
    // From another database it says where to ask.
    let e = admin.statement_plan(&which).await.unwrap_err();
    assert!(e.to_string().contains(&db), "{e}");
    let ddl = StatementPlanRef {
        statement: find(&top.statements, "CREATE TABLE").id.clone(),
        ..which
    };
    assert!(matches!(
        s.statement_plan(&ddl).await,
        Err(Error::Unsupported(_))
    ));

    run(&mut admin, &format!("CREATE USER {db} IDENTIFIED BY 'pw'")).await;
    run(&mut admin, &format!("GRANT ALL ON {db}.* TO {db}")).await;
    let mut poor = d
        .connect(
            &ConnectionConfig {
                username: Some(db.clone()),
                password: Some("pw".into()),
                ..cfg.clone()
            },
            Some(&db),
        )
        .await
        .unwrap();
    let top = poor.top_statements(&opts).await.unwrap();
    assert!(top.statements.is_empty());
    assert!(
        top.notes.iter().any(|n| n.contains("permiso SELECT")),
        "{:?}",
        top.notes
    );
    drop(poor);
    drop(s);
    run(&mut admin, &format!("DROP USER {db}")).await;
    run(&mut admin, &format!("DROP DATABASE {db}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn mariadb_with_and_without_performance_schema() {
    let Some(cfg) = cfg("mariadb", "DBINE_TEST_MARIADB_URL") else {
        eprintln!("DBINE_TEST_MARIADB_URL not set; skipping");
        return;
    };
    let d = driver("mariadb");
    let db = tag();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    run(&mut s, SETUP).await;
    for i in 1..=3 {
        run(
            &mut s,
            &format!("SELECT k FROM ventas WHERE k = 1 AND id < {i}00"),
        )
        .await;
    }
    let opts = TopStatementsOptions {
        database: Some(db.clone()),
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    assert!(!top.support.plans);
    if top.notes.iter().any(|n| n.contains("está apagado")) {
        assert!(top.statements.is_empty());
    } else {
        let q = find(&top.statements, "FROM `ventas` WHERE");
        assert_eq!((q.runs, q.p95_ms), (3, None));
        assert_eq!((q.rows, q.rows_examined), (Some(6.0), Some(12.0)));
        let which = StatementPlanRef {
            statement: q.id.clone(),
            database: q.database.clone(),
            plan: None,
        };
        assert!(matches!(
            s.statement_plan(&which).await,
            Err(Error::Unsupported(_))
        ));
    }
    drop(s);
    run(&mut admin, &format!("DROP DATABASE {db}")).await;
}

/// The statement run six times on `db`, found with its runs and its plan.
/// Returns it and a reference to that plan.
async fn six_runs(s: &mut Box<dyn Session>, db: &str) -> (TopStatement, StatementPlanRef) {
    run(s, SETUP).await;
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    for i in 1..=6 {
        run(
            s,
            &format!("SELECT k FROM ventas WHERE k = 1 AND id < {i}00"),
        )
        .await;
    }
    let opts = TopStatementsOptions {
        database: Some(db.into()),
        from: Some(before - 60_000),
        to: Some(before + 600_000),
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    assert_eq!(top.notes, Vec::<String>::new());
    assert!(top.support.waits && top.support.plans && top.support.force_plan);
    let now = top.read_at.unwrap();
    assert!(top.since.unwrap() <= now);
    let q = top
        .statements
        .iter()
        .find(|t| t.text.to_lowercase().starts_with("select") && t.text.contains("ventas"))
        .unwrap_or_else(|| panic!("not there: {top:?}"))
        .clone();
    assert!(!q.text.contains("00"), "{}", q.text);
    assert_eq!((q.runs, q.database.as_deref()), (6, Some(db)));
    assert_eq!(q.rows, Some(12.0));
    assert!(q.total_ms > 0.0 && q.max_ms.unwrap() <= q.total_ms);
    assert!((now - q.last_run.unwrap()).abs() < 60_000);
    assert_eq!(q.plans.iter().map(|p| p.runs).sum::<u64>(), 6);
    assert!(!q.plans[0].forced);
    if top.support.window {
        let past = TopStatementsOptions {
            from: Some(before - 7_200_000),
            to: Some(before - 3_600_000),
            ..opts
        };
        assert!(s.top_statements(&past).await.unwrap().statements.is_empty());
    }
    let which = StatementPlanRef {
        statement: q.id.clone(),
        database: q.database.clone(),
        plan: Some(q.plans[0].id.clone()),
    };
    let sp = s.statement_plan(&which).await.unwrap();
    assert!(!sp.estimated_now && sp.plan.raw.contains("ventas"));
    assert_eq!(sp.plan.statement, q.text);
    (q, which)
}

/// The scripts run as they are: the plan ends up forced, and then released.
async fn force_and_release(s: &mut Box<dyn Session>, db: &str, which: &StatementPlanRef) {
    assert!(s.plan_force_script(which, false).await.is_err());
    let force = s.plan_force_script(which, true).await.unwrap();
    // A second plan of the statement can take the first one's place.
    for _ in 0..2 {
        run(s, &force).await;
        run(s, "SELECT k FROM ventas WHERE k = 1 AND id < 700").await;
    }
    let opts = TopStatementsOptions {
        database: Some(db.into()),
        ..Default::default()
    };
    let forced = |top: &dbine_driver::TopStatements| {
        top.statements
            .iter()
            .filter(|t| t.id == which.statement)
            .flat_map(|t| &t.plans)
            .any(|p| p.forced)
    };
    assert!(forced(&s.top_statements(&opts).await.unwrap()));
    let release = s.plan_force_script(which, false).await.unwrap();
    run(s, &release).await;
    run(s, "SELECT k FROM ventas WHERE k = 1 AND id < 700").await;
    assert!(!forced(&s.top_statements(&opts).await.unwrap()));
}

/// What a user with rights on its database only is told.
async fn notes_of_a_plain_user(
    d: &Arc<dyn Driver>,
    cfg: &ConnectionConfig,
    admin: &mut Box<dyn Session>,
    db: &str,
) -> Vec<String> {
    run(admin, &format!("CREATE USER {db} IDENTIFIED BY 'pw'")).await;
    run(admin, &format!("GRANT ALL ON {db}.* TO {db}")).await;
    // OceanBase's users go with their tenant.
    let tenant = cfg.username.as_deref().and_then(|u| u.split_once('@'));
    let poor = ConnectionConfig {
        username: Some(tenant.map_or(db.into(), |(_, t)| format!("{db}@{t}"))),
        password: Some("pw".into()),
        ..cfg.clone()
    };
    let mut s = d.connect(&poor, Some(db)).await.unwrap();
    let top = s.top_statements(&TopStatementsOptions::default()).await;
    drop(s);
    run(admin, &format!("DROP USER {db}")).await;
    top.unwrap().notes
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn tidb_statement_with_its_plan_forced_and_released() {
    let Some(cfg) = cfg("tidb", "DBINE_TEST_TIDB_URL") else {
        eprintln!("DBINE_TEST_TIDB_URL not set; skipping");
        return;
    };
    let d = driver("tidb");
    let db = tag();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    let (_, which) = six_runs(&mut s, &db).await;
    let plan = s.statement_plan(&which).await.unwrap().plan;
    assert!(plan.actual && plan.root.actual_rows.is_some(), "{plan:?}");
    force_and_release(&mut s, &db, &which).await;
    let notes = notes_of_a_plain_user(&d, &cfg, &mut admin, &db).await;
    assert!(notes.iter().any(|n| n.contains("PROCESS")), "{notes:?}");
    drop(s);
    run(&mut admin, &format!("DROP DATABASE {db}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn oceanbase_statement_with_its_plan_forced_and_released() {
    let Some(cfg) = cfg("oceanbase", "DBINE_TEST_OCEANBASE_URL") else {
        eprintln!("DBINE_TEST_OCEANBASE_URL not set; skipping");
        return;
    };
    let d = driver("oceanbase");
    let db = tag();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    let (q, which) = six_runs(&mut s, &db).await;
    assert!(q.cpu_ms.unwrap() > 0.0);
    let sp = s.statement_plan(&which).await.unwrap();
    assert_eq!(sp.plan.root.object.as_deref(), Some("ventas"));
    assert_eq!(sp.compiled_params.len(), 2, "{:?}", sp.compiled_params);
    force_and_release(&mut s, &db, &which).await;
    let notes = notes_of_a_plain_user(&d, &cfg, &mut admin, &db).await;
    assert!(
        notes.iter().any(|n| n.contains("permiso SELECT")),
        "{notes:?}"
    );
    drop(s);
    run(&mut admin, &format!("DROP DATABASE {db}")).await;
}
