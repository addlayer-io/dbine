//! The display cap against a real server: an interactive read
//! (`QueryOutcome::stop_at_cap`) gets the same first rows as a whole read,
//! ends its fetch loop at the first row past the cap with its total not
//! exact, closes its cursor with the next call, and leaves the session and
//! its open transaction as they were; the count on click gives the real
//! total.
//!
//! ```sh
//! docker start dbine-test-oracle   # -p 25601:1521, user dbine/Dbine123, FREEPDB1
//! cargo test -p dbine-driver-oracle --test row_cap -- --ignored --nocapture
//! ```
//!
//! `DBINE_TEST_ORACLE_URL` overrides the server (default
//! `oracle://dbine:Dbine123@localhost:25601/FREEPDB1`). Its tables are
//! `ROWCAP_ORACLE_…`, dropped at the end. `time_to_grid` (1M rows × 10
//! columns) prints the time of a capped read with and without the stop.

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, StatementResult, TxState};
use std::time::{Duration, Instant};

fn config() -> ConnectionConfig {
    let url = std::env::var("DBINE_TEST_ORACLE_URL")
        .unwrap_or_else(|_| "oracle://dbine:Dbine123@localhost:25601/FREEPDB1".into());
    let rest = url
        .strip_prefix("oracle://")
        .expect("oracle://user:pass@host:port/service");
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (hostport, service) = addr.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    cfg
}

async fn connect() -> Box<dyn Session> {
    let driver = dbine_driver_oracle::drivers().remove(0);
    driver.connect(&config(), None).await.expect("connect")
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

async fn drop_table(s: &mut Box<dyn Session>, table: &str) {
    run(
        s,
        &format!(
            "BEGIN EXECUTE IMMEDIATE 'DROP TABLE {table} PURGE'; \
             EXCEPTION WHEN OTHERS THEN IF SQLCODE != -942 THEN RAISE; END IF; END;"
        ),
    )
    .await;
}

/// `n` rows of 10 columns, `ID` 1..=n.
async fn fixture(s: &mut Box<dyn Session>, table: &str, n: u64) {
    drop_table(s, table).await;
    run(
        s,
        &format!(
            "CREATE TABLE {table} (id NUMBER(19) PRIMARY KEY, a VARCHAR2(40), b NUMBER(10), \
             c NUMBER(12,2), d DATE, e BINARY_DOUBLE, f VARCHAR2(20), g NUMBER(19), h CHAR(8), \
             i NUMBER(3))"
        ),
    )
    .await;
    run(
        s,
        &format!(
            "INSERT /*+ APPEND */ INTO {table} \
             SELECT x.id, 'name-' || x.id, MOD(x.id, 1000), x.id / 7, \
                    DATE '2020-01-01' + MOD(x.id, 3000), x.id * 1.5, LPAD(x.id, 20, '0'), \
                    x.id * 31, 'constant', MOD(x.id, 100) \
             FROM (SELECT (a.n - 1) * 1000 + b.n AS id \
                   FROM (SELECT level AS n FROM dual CONNECT BY level <= 1000) a \
                   CROSS JOIN (SELECT level AS n FROM dual CONNECT BY level <= 1000) b) x \
             WHERE x.id <= {n}"
        ),
    )
    .await;
    run(s, "COMMIT").await;
}

/// `body` on a session, then the table dropped whatever happened.
async fn with_session<F, Fut>(table: &'static str, body: F)
where
    F: FnOnce(Box<dyn Session>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let s = connect().await;
    let r = tokio::spawn(body(s)).await;
    let mut s = connect().await;
    drop_table(&mut s, table).await;
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// The session's open cursors, when it may read its own statistics.
async fn open_cursors(s: &mut Box<dyn Session>) -> Option<u64> {
    let mut out = QueryOutcome::default();
    s.execute(
        "SELECT m.value FROM v$mystat m JOIN v$statname n ON n.statistic# = m.statistic# \
         WHERE n.name = 'opened cursors current'",
        1,
        &mut out,
    )
    .await
    .ok()?;
    if !out.errors.is_empty() {
        return None;
    }
    first(&out).rows.first()?.first()?.as_u64()
}

const N: u64 = 12_345;
const CAP: usize = 1_000;

#[tokio::test]
#[ignore]
async fn oracle_stops_at_the_cap() {
    const T: &str = "ROWCAP_ORACLE_ORACLE";
    with_session(T, |mut s| async move {
        fixture(&mut s, T, N).await;
        let sql = format!("SELECT * FROM {T} ORDER BY id");

        // Unarmed (MCP, CLI, exports…): the whole total, exact.
        let whole = run_with(&mut s, &sql, CAP, false).await;
        let w = first(&whole);
        assert_eq!((w.rows.len(), w.total_rows), (CAP, N));
        assert!(w.truncated && w.total_exact);

        // Armed: the same first rows, the total not exact.
        let capped = run_with(&mut s, &sql, CAP, true).await;
        let c = first(&capped);
        assert_eq!(c.rows, w.rows, "the first rows");
        assert_eq!(
            (c.total_rows, c.truncated, c.total_exact),
            (CAP as u64, true, false)
        );
        assert_eq!(scalar(&mut s, "SELECT 1 FROM dual").await, "1");

        // The stopped cursors are closed, not left open per run.
        if let Some(before) = open_cursors(&mut s).await {
            for _ in 0..30 {
                run_with(&mut s, &sql, CAP, true).await;
            }
            let after = open_cursors(&mut s).await.unwrap();
            assert!(after <= before + 2, "open cursors {before} → {after}");
        } else {
            eprintln!("oracle: v$mystat not readable: the cursor check skipped");
        }

        // A result within the cap stays exact.
        let small = run_with(
            &mut s,
            &format!("{sql} FETCH FIRST {CAP} ROWS ONLY"),
            CAP,
            true,
        )
        .await;
        let r = first(&small);
        assert_eq!(
            (r.total_rows, r.truncated, r.total_exact),
            (CAP as u64, false, true)
        );

        // The count on click: the wrap (no AS before the alias), and the
        // fallback (every row counted).
        let wrapped = format!("SELECT count(*) FROM (\n{sql}\n) dbine_count");
        assert_eq!(scalar(&mut s, &wrapped).await, N.to_string());
        let counted = run_with(&mut s, &sql, 0, false).await;
        let r = first(&counted);
        assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (0, N, true));

        // Inside an open transaction: the stop leaves it open, the session
        // goes on, and the rollback undoes it.
        s.set_autocommit(false).await.unwrap();
        let upd = run_with(
            &mut s,
            &format!("UPDATE {T} SET b = -1 WHERE id <= 3"),
            CAP,
            true,
        )
        .await;
        assert_eq!(upd.results[0].rows_affected, Some(3), "a write isn't cut");
        assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
        let capped = run_with(&mut s, &sql, CAP, true).await;
        let c = first(&capped);
        assert!(!c.total_exact);
        assert_eq!(c.rows[0][2], serde_json::json!(-1));
        assert_eq!(scalar(&mut s, "SELECT 1 FROM dual").await, "1");
        assert_eq!(
            s.transaction_state().await.unwrap(),
            Some(TxState::Open),
            "the transaction survives the stop"
        );
        s.rollback().await.unwrap();
        s.set_autocommit(true).await.unwrap();
        assert_eq!(
            scalar(&mut s, &format!("SELECT b FROM {T} WHERE id = 1")).await,
            "1"
        );

        // The same statement again, unarmed: cached as before, whole.
        for _ in 0..2 {
            let r = run_with(&mut s, &sql, CAP, false).await;
            assert_eq!(first(&r).total_rows, N);
        }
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
    const T: &str = "ROWCAP_ORACLE_BIG";
    with_session(T, |mut s| async move {
        fixture(&mut s, T, 1_000_000).await;
        let sql = format!("SELECT * FROM {T}");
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
            "oracle: 1M×10 time to grid: {before:.0} ms whole read → {after:.1} ms stopped at the cap; count on click {count:.0} ms"
        );
    })
    .await;
}
