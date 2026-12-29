//! "Consultas costosas" against real MySQL and MariaDB servers, each skipped
//! without its URL:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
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
