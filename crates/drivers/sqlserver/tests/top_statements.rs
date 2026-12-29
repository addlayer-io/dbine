//! "Consultas costosas" against a real server (`DBINE_TEST_SQLSERVER_URL`,
//! `mssql://user:pass@host:port`); skipped without it:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver --test top_statements -- --ignored
//! ```
//!
//! Each test makes its own databases and login, and drops them.

use dbine_driver::{
    ConnectionConfig, Driver, Error, QueryOutcome, Session, StatementPlanRef, TopStatement,
    TopStatementsOptions, TopStatementsOrder,
};
use std::sync::Arc;

fn cfg() -> Option<ConnectionConfig> {
    parse(&std::env::var("DBINE_TEST_SQLSERVER_URL").ok()?)
}

fn parse(url: &str) -> Option<ConnectionConfig> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "sqlserver".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        trust_server_certificate: true,
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_sqlserver::drivers()
        .into_iter()
        .find(|d| d.info().id == "sqlserver")
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{sql}"));
    out
}

/// A name no other test uses: they start in the same millisecond.
fn tag() -> String {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("dbine_top_{t}_{}_{n}", std::process::id())
}

async fn drop_db(s: &mut Box<dyn Session>, db: &str) {
    run(
        s,
        &format!(
            "ALTER DATABASE [{db}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{db}]"
        ),
    )
    .await;
}

fn find<'a>(list: &'a [TopStatement], what: &str) -> &'a TopStatement {
    list.iter()
        .find(|t| t.text.contains(what))
        .unwrap_or_else(|| panic!("«{what}» isn't there"))
}

/// One query with two plans: with the index for the value it was first
/// compiled for, and a scan for the other. Query Store tells them apart, and
/// the server lets go of the plan its own scripts force.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn query_store_tells_a_querys_plans_apart() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let d = driver();
    let db = tag();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE [{db}]")).await;
    run(&mut admin, &format!("ALTER DATABASE [{db}] SET QUERY_STORE = ON (OPERATION_MODE = READ_WRITE, QUERY_CAPTURE_MODE = ALL, INTERVAL_LENGTH_MINUTES = 1)")).await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    run(&mut s, "CREATE TABLE t (id int IDENTITY PRIMARY KEY, k int, pad char(400) DEFAULT 'x'); CREATE TABLE sink (n int)").await;
    run(&mut s, "INSERT t (k) SELECT TOP (60000) CASE WHEN ROW_NUMBER() OVER (ORDER BY (SELECT 1)) <= 50 THEN 1 ELSE 2 END FROM sys.all_objects a CROSS JOIN sys.all_objects b; CREATE INDEX ix ON t (k)").await;
    run(
        &mut s,
        "CREATE PROCEDURE p @k int AS INSERT sink SELECT SUM(LEN(pad)) FROM t WHERE k = @k",
    )
    .await;
    run(
        &mut s,
        "DECLARE @i int = 0; WHILE @i < 10 BEGIN EXEC p 1; SET @i += 1 END;
         SET @i = 0; WHILE @i < 5 BEGIN EXEC p 2; SET @i += 1 END;
         EXEC sp_recompile 'p';
         SET @i = 0; WHILE @i < 8 BEGIN EXEC p 2; SET @i += 1 END;
         EXEC sp_query_store_flush_db",
    )
    .await;

    let opts = TopStatementsOptions {
        database: Some(db.clone()),
        ..Default::default()
    };
    // From the Monitor's session, which is on another database.
    let top = admin.top_statements(&opts).await.unwrap();
    assert_eq!(top.source, "Query Store", "{:?}", top.notes);
    assert!(top.support.window && top.support.force_plan);
    let now = top.read_at.unwrap();
    assert!(top.since.unwrap() <= now);
    let t = find(&top.statements, "INSERT sink").clone();
    assert_eq!(t.runs, 23);
    assert!(t.total_ms > 0.0 && t.cpu_ms.unwrap() > 0.0);
    assert!((now - t.last_run.unwrap()).abs() < 600_000, "{t:?}");
    assert_eq!(t.plans.len(), 2, "{:?}", t.plans);
    assert_eq!(t.plans.iter().map(|p| p.runs).sum::<u64>(), 23);
    let reads = |i: usize| t.plans[i].logical_reads.unwrap() / t.plans[i].runs as f64;
    assert!(reads(0) > reads(1) * 2.0, "{:?}", t.plans);

    // Each plan opens, with the value it was compiled for.
    let mut values = vec![];
    for p in &t.plans {
        let which = StatementPlanRef {
            statement: t.id.clone(),
            database: t.database.clone(),
            plan: Some(p.id.clone()),
        };
        let sp = admin.statement_plan(&which).await.unwrap();
        assert!(!sp.plan.root.children.is_empty() && !sp.estimated_now);
        assert_eq!(sp.compiled_params[0].name, "@k");
        values.push(sp.compiled_params[0].value.clone());
    }
    values.sort();
    assert_eq!(values, ["1", "2"]);

    // Asking for the script changes nothing; running it does.
    let which = StatementPlanRef {
        statement: t.id.clone(),
        database: t.database.clone(),
        plan: Some(t.plans[1].id.clone()),
    };
    let script = admin.plan_force_script(&which, true).await.unwrap();
    let forced = |top: &dbine_driver::TopStatements| {
        let t = find(&top.statements, "INSERT sink");
        t.plans.iter().find(|p| p.forced).map(|p| p.id.clone())
    };
    let top = admin.top_statements(&opts).await.unwrap();
    assert_eq!(forced(&top), None);
    run(&mut s, &script).await;
    let top = admin.top_statements(&opts).await.unwrap();
    assert_eq!(forced(&top), which.plan);
    let release = admin.plan_force_script(&which, false).await.unwrap();
    run(&mut s, &release).await;
    let top = admin.top_statements(&opts).await.unwrap();
    assert_eq!(forced(&top), None);

    // A period before the database existed has nothing.
    let old = TopStatementsOptions {
        from: Some(now - 7_200_000),
        to: Some(now - 3_600_000),
        ..opts
    };
    assert!(admin
        .top_statements(&old)
        .await
        .unwrap()
        .statements
        .is_empty());

    drop(s);
    drop_db(&mut admin, &db).await;
}

/// Without Query Store, the plan cache, which says so; and a login with no
/// permission is told which one it lacks.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_plan_cache_when_query_store_is_off() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let d = driver();
    let db = tag();
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE [{db}]")).await;
    run(
        &mut admin,
        &format!("ALTER DATABASE [{db}] SET QUERY_STORE = OFF"),
    )
    .await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    let q = format!("SELECT COUNT_BIG(*) AS [{db}] FROM sys.all_columns WHERE object_id > 7");
    for _ in 0..3 {
        run(&mut s, &q).await;
    }
    let opts = TopStatementsOptions {
        database: Some(db.clone()),
        ..Default::default()
    };
    let top = admin.top_statements(&opts).await.unwrap();
    assert!(!top.support.window && !top.support.force_plan);
    assert!(
        top.notes[0].contains("Query Store está apagado"),
        "{:?}",
        top.notes
    );
    let t = find(&top.statements, &db);
    assert_eq!((t.runs, t.database.as_deref()), (3, Some(db.as_str())));
    let which = StatementPlanRef {
        statement: t.id.clone(),
        database: t.database.clone(),
        plan: Some(t.plans[0].id.clone()),
    };
    let sp = admin.statement_plan(&which).await.unwrap();
    assert!(!sp.plan.root.children.is_empty());
    assert!(matches!(
        admin.plan_force_script(&which, true).await,
        Err(Error::Unsupported(_))
    ));
    // The whole server has it too.
    let all = TopStatementsOptions {
        limit: 500,
        order_by: dbine_driver::TopStatementsOrder::Mean,
        ..Default::default()
    };
    assert!(!admin
        .top_statements(&all)
        .await
        .unwrap()
        .statements
        .is_empty());

    run(&mut admin, &format!("CREATE LOGIN [{db}] WITH PASSWORD = 'Pw_12345!x', CHECK_POLICY = OFF; USE [{db}]; CREATE USER [{db}] FOR LOGIN [{db}]; USE master")).await;
    let mut poor = d
        .connect(
            &ConnectionConfig {
                username: Some(db.clone()),
                password: Some("Pw_12345!x".into()),
                ..cfg.clone()
            },
            Some(&db),
        )
        .await
        .unwrap();
    let top = poor.top_statements(&opts).await.unwrap();
    assert!(top.statements.is_empty());
    assert!(
        top.notes.iter().any(|n| n.contains("VIEW SERVER STATE")),
        "{:?}",
        top.notes
    );
    drop(poor);
    drop(s);
    drop_db(&mut admin, &db).await;
    run(&mut admin, &format!("DROP LOGIN [{db}]")).await;
}

/// Babelfish, with pg_stat_statements preloaded
/// (`DBINE_TEST_BABELFISH_URL`): the extension is made here if it isn't
/// there, and dropped then.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn babelfish_reads_pg_stat_statements() {
    let Some(mut cfg) = std::env::var("DBINE_TEST_BABELFISH_URL")
        .ok()
        .and_then(|url| parse(&url))
    else {
        eprintln!("DBINE_TEST_BABELFISH_URL not set; skipping");
        return;
    };
    cfg.driver = "babelfish".into();
    let d = dbine_driver_sqlserver::drivers()
        .into_iter()
        .find(|d| d.info().id == "babelfish")
        .unwrap();
    let mut s = d.connect(&cfg, None).await.unwrap();
    let opts = TopStatementsOptions::default();
    let top = s.top_statements(&opts).await.unwrap();
    let missing = top.notes.iter().any(|n| n.contains("CREATE EXTENSION"));
    if missing {
        assert!(top.statements.is_empty());
        run(
            &mut s,
            "EXEC sp_execute_postgresql 'CREATE EXTENSION pg_stat_statements WITH SCHEMA sys'",
        )
        .await;
    }
    let t = tag();
    run(&mut s, &format!("CREATE TABLE dbo.{t} (id int, k int)")).await;
    run(
        &mut s,
        &format!("INSERT INTO dbo.{t} VALUES (1, 2), (3, 4)"),
    )
    .await;
    for i in 0..6 {
        run(&mut s, &format!("SELECT k FROM dbo.{t} WHERE id = {i}")).await;
    }
    for order_by in [
        TopStatementsOrder::Total,
        TopStatementsOrder::Mean,
        TopStatementsOrder::Cpu,
        TopStatementsOrder::Reads,
        TopStatementsOrder::Runs,
    ] {
        let opts = TopStatementsOptions {
            order_by,
            limit: 500,
            database: Some("master".into()),
            ..Default::default()
        };
        let top = s.top_statements(&opts).await.unwrap();
        // Its own user doesn't see the others' statements, which is noted too.
        assert!(top.notes[0].contains("Babelfish"), "{:?}", top.notes);
        let q = top
            .statements
            .iter()
            .find(|q| q.text.contains(&t) && q.text.contains("WHERE id"))
            .unwrap_or_else(|| panic!("{:?}", top.statements));
        assert_eq!((q.runs, q.rows), (6, Some(2.0)), "{q:?}");
        assert!(q.total_ms > 0.0 && q.max_ms.unwrap() <= q.total_ms);
        assert!(q.text.contains("id = $1"), "{}", q.text);
        assert!(top.counters_since.unwrap() <= top.read_at.unwrap());
    }
    run(&mut s, &format!("DROP TABLE dbo.{t}")).await;
    if missing {
        run(
            &mut s,
            "EXEC sp_execute_postgresql 'DROP EXTENSION pg_stat_statements'",
        )
        .await;
    }
}
