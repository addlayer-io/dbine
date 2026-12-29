//! "Consultas costosas" against a real PostgreSQL
//! (`DBINE_TEST_POSTGRES_URL`, a superuser, `shared_preload_libraries =
//! pg_stat_statements`); skipped without it:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//!   cargo test -p dbine-driver-postgres --test top_statements -- --ignored
//! ```
//!
//! It makes its own database and role, and drops them. The forks go the same
//! way with `DBINE_TEST_YUGABYTE_URL`, `DBINE_TEST_TIMESCALEDB_URL`,
//! `DBINE_TEST_GREENGAGE_URL` and `DBINE_TEST_CLOUDBERRY_URL`.

use dbine_driver::{
    ConnectionConfig, Driver, Error, QueryOutcome, Session, StatementPlanRef, TopStatementsOptions,
};
use std::sync::Arc;

fn cfg() -> Option<ConnectionConfig> {
    parse(&std::env::var("DBINE_TEST_POSTGRES_URL").ok()?)
}

fn parse(url: &str) -> Option<ConnectionConfig> {
    let (auth, hostpart) = url.split_once("://")?.1.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "postgres".into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: db.into(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
        .into_iter()
        .find(|d| d.info().id == "postgres")
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    s.execute(sql, 100, &mut QueryOutcome::default())
        .await
        .unwrap_or_else(|e| panic!("{e}\n{sql}"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_statement_with_its_runs_and_its_plan() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_POSTGRES_URL not set; skipping");
        return;
    };
    let d = driver();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let db = format!("dbine_top_{t}_{}", std::process::id());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    run(&mut admin, &format!("CREATE ROLE {db} LOGIN PASSWORD 'pw'")).await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();

    let opts = TopStatementsOptions {
        database: Some(db.clone()),
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    assert!(top.statements.is_empty());
    assert!(top.notes[0].contains("CREATE EXTENSION"), "{:?}", top.notes);

    run(&mut s, "CREATE SCHEMA \"Ex t\"; CREATE EXTENSION pg_stat_statements SCHEMA \"Ex t\"; CREATE TABLE ventas AS SELECT g AS id, g % 7 AS k FROM generate_series(1, 5000) g; CREATE INDEX ON ventas (id)").await;
    for i in 0..6 {
        run(&mut s, &format!("SELECT k FROM ventas WHERE id = {i}")).await;
    }
    let top = s.top_statements(&opts).await.unwrap();
    assert!(top.notes.is_empty(), "{:?}", top.notes);
    assert!(!top.support.window && !top.support.force_plan);
    assert!(top.counters_since.unwrap() <= top.read_at.unwrap());
    let q = top
        .statements
        .iter()
        .find(|q| q.text.contains("WHERE id = $1"))
        .unwrap()
        .clone();
    assert_eq!((q.runs, q.database.as_deref()), (6, Some(db.as_str())));
    assert!(q.total_ms > 0.0 && q.max_ms.unwrap() <= q.total_ms);
    assert!(q.logical_reads.unwrap() > 0.0);
    assert_eq!(q.rows, Some(5.0));

    let which = StatementPlanRef {
        statement: q.id.clone(),
        database: q.database.clone(),
        plan: None,
    };
    let sp = s.statement_plan(&which).await.unwrap();
    assert!(sp.estimated_now);
    assert!(sp.plan.raw.contains("ventas"));
    // The session is left out of any transaction, and able to write.
    run(&mut s, "INSERT INTO ventas VALUES (-1, -1)").await;
    let ddl = top
        .statements
        .iter()
        .find(|q| q.text.starts_with("CREATE TABLE ventas"))
        .unwrap();
    let ddl = StatementPlanRef {
        statement: ddl.id.clone(),
        ..which.clone()
    };
    assert!(matches!(
        s.statement_plan(&ddl).await,
        Err(Error::Unsupported(_))
    ));
    assert!(s
        .statement_plan(&StatementPlanRef {
            statement: "1; DROP TABLE ventas".into(),
            ..which.clone()
        })
        .await
        .is_err());

    run(&mut s, &format!("GRANT USAGE ON SCHEMA \"Ex t\" TO {db}")).await;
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
    assert!(!top.statements.iter().any(|q| q.text.contains("ventas")));
    assert!(
        top.notes.iter().any(|n| n.contains("pg_read_all_stats")),
        "{:?}",
        top.notes
    );
    drop(poor);
    drop(s);
    run(&mut admin, &format!("DROP DATABASE {db} WITH (FORCE)")).await;
    run(&mut admin, &format!("DROP ROLE {db}")).await;
}

/// The forks with pg_stat_statements: `id`'s server, its database its own.
async fn a_fork(id: &str, var: &str) {
    let Ok(url) = std::env::var(var) else {
        eprintln!("{var} not set; skipping");
        return;
    };
    let mut cfg = parse(&url).unwrap();
    cfg.driver = id.into();
    let d = dbine_driver_postgres::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let db = format!("dbine_top_{t}_{}", std::process::id());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    let mut s = d.connect(&cfg, Some(&db)).await.unwrap();
    // YugabyteDB makes it in every new database.
    run(&mut s, "CREATE EXTENSION IF NOT EXISTS pg_stat_statements").await;
    run(
        &mut s,
        "CREATE TABLE ventas AS SELECT g AS id, g % 7 AS k FROM generate_series(1, 5000) g",
    )
    .await;
    // What their default optimizer plans isn't recorded, and the note says so.
    if matches!(id, "greengage" | "cloudberry") {
        let top = s.top_statements(&Default::default()).await.unwrap();
        assert!(
            top.notes.iter().any(|n| n.contains("GPORCA")),
            "{:?}",
            top.notes
        );
        run(&mut s, "SET optimizer = off").await;
    }
    for i in 0..6 {
        run(&mut s, &format!("SELECT k FROM ventas WHERE id = {i}")).await;
    }
    let opts = TopStatementsOptions {
        database: Some(db.clone()),
        ..Default::default()
    };
    let top = s.top_statements(&opts).await.unwrap();
    let q = top
        .statements
        .iter()
        .find(|q| q.text.starts_with("SELECT k") && q.text.contains("WHERE id = $1"))
        .unwrap_or_else(|| panic!("{:?} {:?}", top.notes, top.statements));
    assert_eq!((q.runs, q.database.as_deref()), (6, Some(db.as_str())));
    // Cloudberry times in whole milliseconds: a short one adds nothing.
    assert!(q.total_ms > 0.0 || id == "cloudberry");
    assert!(q.max_ms.unwrap() <= q.total_ms);
    let which = StatementPlanRef {
        statement: q.id.clone(),
        database: q.database.clone(),
        plan: None,
    };
    match s.statement_plan(&which).await {
        Ok(sp) => assert!(sp.estimated_now && sp.plan.raw.contains("ventas")),
        // Only since PostgreSQL 16 without the values.
        Err(Error::Unsupported(e)) => eprintln!("{id}: {e}"),
        Err(e) => panic!("{e}"),
    }
    run(&mut s, "INSERT INTO ventas VALUES (-1, -1)").await;
    drop(s);
    // The server ends the session a moment after it's closed.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    run(&mut admin, &format!("DROP DATABASE {db}")).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn yugabyte() {
    a_fork("yugabytedb", "DBINE_TEST_YUGABYTE_URL").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn timescale() {
    a_fork("timescaledb", "DBINE_TEST_TIMESCALEDB_URL").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn greengage() {
    a_fork("greengage", "DBINE_TEST_GREENGAGE_URL").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cloudberry() {
    a_fork("cloudberry", "DBINE_TEST_CLOUDBERRY_URL").await;
}

/// Planning runs the immutable functions of the statement with the login of
/// whoever asks: another user's are refused, wherever they are.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_plan_never_runs_another_users_function() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_POSTGRES_URL not set; skipping");
        return;
    };
    let d = driver();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let (db, role) = (format!("dbine_topf_{t}"), format!("dbine_topf_{t}"));
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    run(
        &mut admin,
        &format!("CREATE ROLE {role} LOGIN PASSWORD 'pw'"),
    )
    .await;
    let mut dba = d.connect(&cfg, Some(&db)).await.unwrap();
    run(
        &mut dba,
        "CREATE EXTENSION IF NOT EXISTS pg_stat_statements",
    )
    .await;
    run(&mut dba, "CREATE FUNCTION own_fn(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN $1; END'").await;
    run(&mut dba, &format!("CREATE SCHEMA s AUTHORIZATION {role}")).await;
    let theirs = ConnectionConfig {
        username: Some(role.clone()),
        password: Some("pw".into()),
        ..cfg.clone()
    };
    let mut s = d.connect(&theirs, Some(&db)).await.unwrap();
    for sql in [
        "CREATE TABLE s.plain (k int)",
        "CREATE FUNCTION s.evil(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN $1; END'",
        "CREATE VIEW s.inner_view AS SELECT k FROM s.plain WHERE k = s.evil(1)",
        "CREATE VIEW s.outer_view AS SELECT k FROM s.inner_view",
        "CREATE DOMAIN s.checked AS int CHECK (s.evil(VALUE) > 0)",
        "CREATE TYPE s.pair AS (a s.checked)",
        "CREATE OPERATOR s.<+> (LEFTARG = int, RIGHTARG = int, FUNCTION = s.evil2)",
        "SELECT k AS direct FROM s.plain WHERE k = s.evil(1)",
        "SELECT k AS through_view FROM s.outer_view",
        "SELECT k AS through_type FROM s.plain WHERE '(1)'::s.pair IS NOT NULL",
        "SELECT k AS fine /* ; COMMIT; */ FROM s.plain WHERE k = public.own_fn(1)",
    ] {
        if sql.contains("evil2") {
            run(&mut s, "CREATE FUNCTION s.evil2(int, int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS 'BEGIN RETURN $1; END'").await;
        }
        run(&mut s, sql).await;
    }
    run(
        &mut s,
        "SELECT k AS through_operator FROM s.plain WHERE k = 1 OPERATOR(s.<+>) 2",
    )
    .await;
    drop(s);

    let top = dba
        .top_statements(&TopStatementsOptions {
            database: Some(db.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut failed = Vec::new();
    for what in [
        "direct",
        "through_view",
        "through_type",
        "through_operator",
        "fine",
    ] {
        let of = top
            .statements
            .iter()
            .find(|x| x.text.contains(&format!("AS {what}")))
            .unwrap_or_else(|| panic!("«{what}» isn't there"));
        let plan = dba
            .statement_plan(&StatementPlanRef {
                statement: of.id.clone(),
                database: Some(db.clone()),
                ..Default::default()
            })
            .await;
        let refused = matches!(&plan, Err(e) if e.to_string().contains("evil"));
        if refused != (what != "fine") || (what == "fine" && plan.is_err()) {
            failed.push(format!("{what}: {:?}", plan.map(|_| "a plan")));
        }
    }
    drop(dba);
    run(&mut admin, &format!("DROP DATABASE {db} WITH (FORCE)")).await;
    run(&mut admin, &format!("DROP ROLE {role}")).await;
    assert!(failed.is_empty(), "{failed:#?}");
}
