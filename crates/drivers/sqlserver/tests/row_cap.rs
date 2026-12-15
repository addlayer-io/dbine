//! The display cap against a real server: an interactive read of one
//! SELECT (`QueryOutcome::stop_at_cap`) gets the same first rows as a whole
//! read and ends there with an attention, its total not exact, while the
//! session (its transaction, `#temp` tables and SET options) lives on; any
//! other batch, or an open transaction under XACT_ABORT ON, is read whole
//! with an exact total. The count on click gives the real total. Each test
//! reads `DBINE_TEST_SQLSERVER_URL` and is skipped without it; its tables
//! live in tempdb (`rowcap_sqlserver_…`) and are dropped at the end:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver --test row_cap -- --ignored --nocapture
//! ```
//!
//! `time_to_grid` (1M rows × 10 columns) prints the time of a capped read
//! with and without the stop.

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session, StatementResult, TxState};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ENV: &str = "DBINE_TEST_SQLSERVER_URL";

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var(ENV).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "sqlserver".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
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
    assert!(
        out.errors.is_empty() && out.error.is_none(),
        "{sql}: {:?}",
        out.errors
    );
    out
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    run_with(s, sql, 1_000, false).await
}

fn sets(out: &QueryOutcome) -> Vec<&StatementResult> {
    out.results
        .iter()
        .filter(|r| !r.columns.is_empty())
        .collect()
}

fn first(out: &QueryOutcome) -> &StatementResult {
    sets(out)[0]
}

async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> String {
    match &first(&run(s, sql).await).rows[0][0] {
        serde_json::Value::String(t) => t.clone(),
        v => v.to_string(),
    }
}

/// `tempdb.dbo.<table>`: `n` rows of 10 columns, `id` 1..=n.
async fn fixture(s: &mut Box<dyn Session>, table: &str, n: u64) {
    run(s, &format!("DROP TABLE IF EXISTS tempdb.dbo.{table}")).await;
    run(
        s,
        &format!(
            "SELECT id, CAST(CONCAT('name-', id) AS varchar(40)) AS a, CAST(id % 1000 AS int) AS b, \
               CAST(id / 7.0 AS decimal(12,2)) AS c, \
               DATEADD(day, CAST(id % 3000 AS int), CAST('2020-01-01' AS date)) AS d, \
               CAST(id * 1.5 AS float) AS e, RIGHT(CONCAT('0000000000', id), 10) AS f, \
               id * 31 AS g, CAST('constant' AS char(8)) AS h, CAST(id % 100 AS tinyint) AS i \
             INTO tempdb.dbo.{table} \
             FROM (SELECT TOP ({n}) CAST(ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS bigint) AS id \
                   FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c) x"
        ),
    )
    .await;
}

/// `body` on a session, then `tempdb.dbo.<table>` dropped whatever happened.
async fn with_session<F, Fut>(table: &'static str, body: F)
where
    F: FnOnce(Box<dyn Session>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let Some(c) = cfg() else {
        eprintln!("{ENV} not set: skipped");
        return;
    };
    let s = driver().connect(&c, None).await.unwrap();
    let r = tokio::spawn(body(s)).await;
    let mut s = driver().connect(&c, None).await.unwrap();
    run(&mut s, &format!("DROP TABLE IF EXISTS tempdb.dbo.{table}")).await;
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

const N: u64 = 12_345;
const CAP: usize = 1_000;

#[tokio::test]
#[ignore]
async fn sqlserver_stops_at_the_cap() {
    const T: &str = "rowcap_sqlserver_sqlserver";
    with_session(T, |mut s| async move {
        fixture(&mut s, T, N).await;
        let sql = format!("SELECT * FROM tempdb.dbo.{T} ORDER BY id");

        // Unarmed (MCP, CLI, exports…): the whole total, exact.
        let whole = run_with(&mut s, &sql, CAP, false).await;
        let w = first(&whole);
        assert_eq!((w.rows.len(), w.total_rows), (CAP, N));
        assert!(w.truncated && w.total_exact);

        // Armed: the same first rows, the total not exact; the session
        // with its #temp table and SET options goes on.
        run(
            &mut s,
            "CREATE TABLE #kept (a int); INSERT INTO #kept VALUES (7)",
        )
        .await;
        run(&mut s, "SET LANGUAGE Spanish").await;
        let t = Instant::now();
        let capped = run_with(&mut s, &sql, CAP, true).await;
        let took = t.elapsed();
        let c = first(&capped);
        assert_eq!(c.rows, w.rows, "the first rows");
        assert_eq!(
            (c.total_rows, c.truncated, c.total_exact),
            (CAP as u64, true, false)
        );
        assert_eq!(sets(&capped).len(), 1);
        assert!(capped
            .log
            .iter()
            .all(|m| m.level != dbine_driver::MessageLevel::Error));
        assert_eq!(scalar(&mut s, "SELECT 1").await, "1");
        assert_eq!(scalar(&mut s, "SELECT a FROM #kept").await, "7");
        assert_eq!(scalar(&mut s, "SELECT @@LANGUAGE").await, "Español");
        run(&mut s, "SET LANGUAGE us_english").await;
        eprintln!("sqlserver: {N} rows, stopped at {CAP} in {took:?}");

        // A result within the cap stays exact.
        let small = run_with(
            &mut s,
            &format!("SELECT TOP ({CAP}) * FROM tempdb.dbo.{T}"),
            CAP,
            true,
        )
        .await;
        let r = first(&small);
        assert_eq!(
            (r.total_rows, r.truncated, r.total_exact),
            (CAP as u64, false, true)
        );

        // More than one statement in the batch: no attention (the second
        // would be left unrun), the first read whole and exact.
        let two = run_with(&mut s, &format!("{sql}\nSELECT 42 AS answer"), CAP, true).await;
        let both = sets(&two);
        assert_eq!(both.len(), 2);
        assert_eq!(
            (both[0].rows.len(), both[0].total_rows, both[0].total_exact),
            (CAP, N, true)
        );
        assert_eq!(both[1].rows[0][0], serde_json::json!(42));

        // The count on click: the wrap (without the top-level ORDER BY),
        // and the fallback (every row counted).
        let wrapped =
            format!("SELECT count(*) FROM (\nSELECT * FROM tempdb.dbo.{T}\n) dbine_count");
        assert_eq!(scalar(&mut s, &wrapped).await, N.to_string());
        let counted = run_with(&mut s, &sql, 0, false).await;
        let r = first(&counted);
        assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (0, N, true));

        // Inside an open transaction (XACT_ABORT OFF): the attention leaves
        // it open, the session goes on, and the rollback undoes it.
        s.set_autocommit(false).await.unwrap();
        run(
            &mut s,
            &format!("UPDATE tempdb.dbo.{T} SET b = -1 WHERE id = 1"),
        )
        .await;
        assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
        let capped = run_with(&mut s, &sql, CAP, true).await;
        let c = first(&capped);
        assert!(!c.total_exact);
        assert_eq!(c.rows[0][2], serde_json::json!(-1));
        assert_eq!(scalar(&mut s, "SELECT 1").await, "1");
        assert_eq!(
            s.transaction_state().await.unwrap(),
            Some(TxState::Open),
            "the transaction survives the stop"
        );

        // XACT_ABORT ON would roll it back on an attention: read whole.
        run(&mut s, "SET XACT_ABORT ON").await;
        let whole = run_with(&mut s, &sql, CAP, true).await;
        let r = first(&whole);
        assert_eq!((r.total_rows, r.total_exact), (N, true));
        assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
        run(&mut s, "SET XACT_ABORT OFF").await;
        s.rollback().await.unwrap();
        s.set_autocommit(true).await.unwrap();
        assert_eq!(
            scalar(
                &mut s,
                &format!("SELECT b FROM tempdb.dbo.{T} WHERE id = 1")
            )
            .await,
            "1"
        );

        // No transaction at all: XACT_ABORT ON doesn't matter.
        run(&mut s, "SET XACT_ABORT ON").await;
        let capped = run_with(&mut s, &sql, CAP, true).await;
        assert!(!first(&capped).total_exact);
        assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Idle));
        run(&mut s, "SET XACT_ABORT OFF").await;
    })
    .await;
}

/// `INSERT … OUTPUT` (T-SQL's RETURNING) never stops, armed or not.
#[tokio::test]
#[ignore]
async fn sqlserver_output_reads_whole() {
    const T: &str = "rowcap_sqlserver_output";
    with_session(T, |mut s| async move {
        fixture(&mut s, T, 50).await;
        let out = run_with(
            &mut s,
            &format!("DELETE FROM tempdb.dbo.{T} OUTPUT deleted.id WHERE id <= 20"),
            5,
            true,
        )
        .await;
        let r = first(&out);
        assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (5, 20, true));
        assert_eq!(
            scalar(&mut s, &format!("SELECT count(*) FROM tempdb.dbo.{T}")).await,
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

#[tokio::test]
#[ignore]
async fn time_to_grid() {
    const T: &str = "rowcap_sqlserver_big";
    with_session(T, |mut s| async move {
        fixture(&mut s, T, 1_000_000).await;
        let sql = format!("SELECT * FROM tempdb.dbo.{T}");
        let (before, total, exact) = best_of(&mut s, &sql, false).await;
        assert_eq!((total, exact), (1_000_000, true));
        let (after, total, exact) = best_of(&mut s, &sql, true).await;
        assert_eq!((total, exact), (5_000, false));
        let t = Instant::now();
        let n = scalar(&mut s, &format!("SELECT count(*) FROM (\n{sql}\n) dbine_count")).await;
        let count = t.elapsed().as_secs_f64() * 1e3;
        assert_eq!(n, "1000000");
        eprintln!(
            "sqlserver: 1M×10 time to grid: {before:.0} ms whole read → {after:.1} ms stopped at the cap; count on click {count:.0} ms"
        );
    })
    .await;
}
