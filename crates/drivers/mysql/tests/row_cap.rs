//! The display cap against real servers: an interactive read
//! (`QueryOutcome::stop_at_cap`) gets the same first rows as a whole read,
//! stops with its total not exact, leaves the session's `sql_select_limit`
//! and open transaction as they were, and the count on click gives the real
//! total. Each test reads `DBINE_TEST_<ENGINE>_URL` and is skipped without
//! it; each creates a database
//! `dbine_rowcap_mysql_…` and drops it at the end:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//!   cargo test -p dbine-driver-mysql --test row_cap -- --ignored --nocapture
//! ```
//!
//! `time_to_grid_*` (1M rows × 10 columns) print the time of a capped read
//! with and without the stop.

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session, StatementResult, TxState};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn cfg(env: &str, driver: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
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

async fn run_with(
    s: &mut Box<dyn Session>,
    sql: &str,
    max_rows: usize,
    armed: bool,
) -> QueryOutcome {
    let mut out = QueryOutcome {
        stop_at_cap: armed,
        ..Default::default()
    };
    s.execute(sql, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(out.errors.is_empty(), "{sql}: {:?}", out.errors);
    out
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    run_with(s, sql, 1_000, false).await
}

fn first(out: &QueryOutcome) -> &StatementResult {
    out.results
        .iter()
        .find(|r| !r.columns.is_empty())
        .expect("a result set")
}

async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> String {
    match &first(&run(s, sql).await).rows[0][0] {
        serde_json::Value::String(t) => t.clone(),
        v => v.to_string(),
    }
}

/// `n` rows of 10 columns: `id` 1..=n and nine derived from it.
/// It goes in a database of its own, `dbine_<table>` (tests run at once).
async fn fixture(s: &mut Box<dyn Session>, table: &str, n: u64) {
    run(s, &format!("CREATE DATABASE IF NOT EXISTS dbine_{table}")).await;
    run(s, &format!("DROP TABLE IF EXISTS dbine_{table}.{table}")).await;
    run(
        s,
        &format!(
            "CREATE TABLE dbine_{table}.{table} (id bigint PRIMARY KEY, a varchar(40), b int, \
             c decimal(12,2), d date, e double, f varchar(20), g bigint, h char(8), i tinyint)"
        ),
    )
    .await;
    // 1,000 × 1,000 numbers from a recursion of 1,000 (every server's limit).
    run(
        s,
        &format!(
            "INSERT INTO dbine_{table}.{table} \
             WITH RECURSIVE k(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM k WHERE n < 999) \
             SELECT x.id, CONCAT('name-', x.id), x.id % 1000, x.id / 7, \
                    DATE_ADD('2020-01-01', INTERVAL x.id % 3000 DAY), x.id * 1.5, \
                    LPAD(x.id, 20, '0'), x.id * 31, 'constant', x.id % 100 \
             FROM (SELECT a.n * 1000 + b.n + 1 AS id FROM k a CROSS JOIN k b) x WHERE x.id <= {n}"
        ),
    )
    .await;
}

async fn drop_all(id: &str, env: &str, table: &str) {
    if let Some(c) = cfg(env, id) {
        let mut s = driver(id).connect(&c, None).await.unwrap();
        run(&mut s, &format!("DROP DATABASE IF EXISTS dbine_{table}")).await;
    }
}

/// `body` on a session of `id`, then the database of `table` (see
/// [`fixture`]) dropped whatever happened.
async fn with_session<F, Fut>(id: &'static str, env: &'static str, table: &'static str, body: F)
where
    F: FnOnce(Box<dyn Session>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let Some(c) = cfg(env, id) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let s = driver(id).connect(&c, None).await.unwrap();
    let r = tokio::spawn(body(s)).await;
    drop_all(id, env, table).await;
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

const N: u64 = 12_345;
const CAP: usize = 1_000;

async fn stops_at_the_cap(id: &'static str, table: &'static str, mut s: Box<dyn Session>) {
    fixture(&mut s, table, N).await;
    let sql = format!("SELECT * FROM dbine_{table}.{table} ORDER BY id");
    let limit_before = scalar(&mut s, "SELECT @@SESSION.sql_select_limit").await;

    // Unarmed (MCP, CLI, exports…): the whole total, exact, as before.
    let whole = run_with(&mut s, &sql, CAP, false).await;
    let w = first(&whole);
    assert_eq!((w.rows.len(), w.total_rows), (CAP, N), "{id}");
    assert!(w.truncated && w.total_exact, "{id}");

    // Armed: the same first rows, the total not exact.
    let capped = run_with(&mut s, &sql, CAP, true).await;
    let c = first(&capped);
    assert_eq!(c.rows, w.rows, "{id}: the first rows");
    assert_eq!(c.columns.len(), w.columns.len());
    assert_eq!(
        (c.total_rows, c.truncated, c.total_exact),
        (CAP as u64, true, false),
        "{id}"
    );
    // The session's limit is back.
    assert_eq!(
        scalar(&mut s, "SELECT @@SESSION.sql_select_limit").await,
        limit_before,
        "{id}"
    );
    // A result within the cap stays exact.
    let small = run_with(&mut s, &format!("{sql} LIMIT {CAP}"), CAP, true).await;
    let r = first(&small);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, false, true)
    );

    // The count on click: the wrap, and the fallback (every row counted).
    let wrapped = format!("SELECT count(*) FROM (\n{sql}\n) dbine_count");
    assert_eq!(scalar(&mut s, &wrapped).await, N.to_string(), "{id}");
    let counted = run_with(&mut s, &sql, 0, false).await;
    let r = first(&counted);
    assert_eq!(
        (r.rows.len(), r.total_rows, r.total_exact),
        (0, N, true),
        "{id}"
    );

    // A lower limit the session set stays (and wins).
    run(&mut s, "SET SESSION sql_select_limit = 10").await;
    let ten = run_with(&mut s, &sql, CAP, true).await;
    let r = first(&ten);
    assert_eq!(
        (r.rows.len(), r.total_rows, r.total_exact),
        (10, 10, true),
        "{id}"
    );
    assert_eq!(
        scalar(&mut s, "SELECT @@SESSION.sql_select_limit").await,
        "10"
    );
    run(&mut s, "SET SESSION sql_select_limit = DEFAULT").await;

    // SHOW: limited on the servers that run it as a SELECT, read whole
    // (and counted exactly) on the others.
    let show = run_with(&mut s, "SHOW VARIABLES", 5, true).await;
    let r = first(&show);
    assert_eq!(r.rows.len(), 5, "{id}");
    assert!(r.truncated, "{id}");
    assert!(
        r.total_exact == (r.total_rows > 5),
        "{id}: {}",
        r.total_rows
    );

    // Inside an open transaction: the stop leaves it open, the session
    // goes on, and the rollback undoes what the transaction did.
    s.set_autocommit(false).await.unwrap();
    run(
        &mut s,
        &format!("UPDATE dbine_{table}.{table} SET a = 'changed' WHERE id = 1"),
    )
    .await;
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let capped = run_with(&mut s, &sql, CAP, true).await;
    assert!(!first(&capped).total_exact);
    assert_eq!(first(&capped).rows[0][1], serde_json::json!("changed"));
    assert_eq!(scalar(&mut s, "SELECT 1").await, "1");
    assert_eq!(
        s.transaction_state().await.unwrap(),
        Some(TxState::Open),
        "{id}: the transaction survives the stop"
    );
    s.rollback().await.unwrap();
    s.set_autocommit(true).await.unwrap();
    assert_eq!(
        scalar(
            &mut s,
            &format!("SELECT a FROM dbine_{table}.{table} WHERE id = 1")
        )
        .await,
        "name-1"
    );

    // A failing read puts the limit back too.
    let mut out = QueryOutcome {
        stop_at_cap: true,
        ..Default::default()
    };
    let missing = format!("SELECT * FROM dbine_{table}.missing");
    let failed = s.execute(&missing, CAP, &mut out).await;
    assert!(failed.is_err() || !out.errors.is_empty());
    assert_eq!(
        scalar(&mut s, "SELECT @@SESSION.sql_select_limit").await,
        limit_before,
        "{id}"
    );
}

#[tokio::test]
#[ignore]
async fn mysql_stops_at_the_cap() {
    with_session("mysql", "DBINE_TEST_MYSQL_URL", "rowcap_mysql_mysql", |s| {
        stops_at_the_cap("mysql", "rowcap_mysql_mysql", s)
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn mariadb_stops_at_the_cap() {
    with_session(
        "mariadb",
        "DBINE_TEST_MARIADB_URL",
        "rowcap_mysql_mariadb",
        |s| stops_at_the_cap("mariadb", "rowcap_mysql_mariadb", s),
    )
    .await;
}

/// MariaDB's `DELETE … RETURNING` never stops: its rows aren't a SELECT's,
/// so even a run armed by mistake reads them whole.
#[tokio::test]
#[ignore]
async fn mariadb_returning_reads_whole() {
    const T: &str = "rowcap_mysql_returning";
    with_session("mariadb", "DBINE_TEST_MARIADB_URL", T, |mut s| async move {
        fixture(&mut s, T, 50).await;
        let out = run_with(
            &mut s,
            &format!("DELETE FROM dbine_{T}.{T} WHERE id <= 20 RETURNING id"),
            5,
            true,
        )
        .await;
        let r = first(&out);
        assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (5, 20, true));
        assert_eq!(
            scalar(&mut s, &format!("SELECT count(*) FROM dbine_{T}.{T}")).await,
            "30"
        );
    })
    .await;
}

/// The best of three, in ms.
async fn best_of(s: &mut Box<dyn Session>, sql: &str, armed: bool) -> (f64, u64, bool) {
    let mut best = Duration::MAX;
    let mut last = (0, true);
    for _ in 0..3 {
        let t = Instant::now();
        let out = run_with(s, sql, 5_000, armed).await;
        best = best.min(t.elapsed());
        let r = first(&out);
        last = (r.total_rows, r.total_exact);
    }
    (best.as_secs_f64() * 1e3, last.0, last.1)
}

async fn time_to_grid(id: &'static str, table: &'static str, mut s: Box<dyn Session>) {
    fixture(&mut s, table, 1_000_000).await;
    let sql = format!("SELECT * FROM dbine_{table}.{table}");
    let (before, total, exact) = best_of(&mut s, &sql, false).await;
    assert_eq!((total, exact), (1_000_000, true));
    let (after, total, exact) = best_of(&mut s, &sql, true).await;
    assert_eq!((total, exact), (5_000, false));
    let t = Instant::now();
    let n = scalar(
        &mut s,
        &format!("SELECT count(*) FROM (\n{sql}\n) dbine_count"),
    )
    .await;
    let count = t.elapsed().as_secs_f64() * 1e3;
    assert_eq!(n, "1000000");
    eprintln!(
        "{id}: 1M×10 time to grid: {before:.0} ms whole read → {after:.1} ms stopped at the cap; count on click {count:.0} ms"
    );
}

#[tokio::test]
#[ignore]
async fn time_to_grid_mysql() {
    with_session(
        "mysql",
        "DBINE_TEST_MYSQL_URL",
        "rowcap_mysql_mysql_big",
        |s| time_to_grid("mysql", "rowcap_mysql_mysql_big", s),
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn time_to_grid_mariadb() {
    with_session(
        "mariadb",
        "DBINE_TEST_MARIADB_URL",
        "rowcap_mysql_mariadb_big",
        |s| time_to_grid("mariadb", "rowcap_mysql_mariadb_big", s),
    )
    .await;
}
