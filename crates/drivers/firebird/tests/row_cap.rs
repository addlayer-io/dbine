//! The display cap against a real server: an interactive read
//! (`QueryOutcome::stop_at_cap`) gets the same first rows as a whole read,
//! ends its fetch loop at the first row past the cap with its total not
//! exact, frees its statement, and leaves the session and its open
//! transaction as they were; the count on click gives the real total.
//!
//! ```sh
//! docker start dbine-test-firebird   # see tests/integration.rs
//! DBINE_TEST_FIREBIRD_URL=firebird://dbine:dbine@localhost:25602//var/lib/firebird/data/test.fdb \
//!   cargo test -p dbine-driver-firebird --test row_cap -- --ignored --nocapture
//! ```
//!
//! Its tables are `ROWCAP_FIREBIRD_…`, dropped at the end. `time_to_grid`
//! (1M rows × 10 columns) prints the time of a capped read with and
//! without the stop.

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, StatementResult, TxState};
use std::time::{Duration, Instant};

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_FIREBIRD_URL").ok()?;
    let rest = url
        .strip_prefix("firebird://")
        .expect("firebird://user:pass@host:port/path");
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (hostport, path) = addr.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    Some(ConnectionConfig {
        driver: "firebird".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        database: path.into(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    })
}

async fn connect(c: &ConnectionConfig) -> Box<dyn Session> {
    let driver = dbine_driver_firebird::drivers().remove(0);
    driver.connect(c, None).await.expect("connect")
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
        serde_json::Value::String(t) => t.trim().to_string(),
        v => v.to_string(),
    }
}

async fn drop_table(s: &mut Box<dyn Session>, table: &str) {
    let _ = s
        .execute(
            &format!("DROP TABLE {table}"),
            10,
            &mut QueryOutcome::default(),
        )
        .await;
}

/// `n` rows of 10 columns, `ID` 1..=n.
async fn fixture(s: &mut Box<dyn Session>, table: &str, n: u64) {
    drop_table(s, table).await;
    run(
        s,
        &format!(
            "CREATE TABLE {table} (id BIGINT PRIMARY KEY, a VARCHAR(40), b INTEGER, \
             c NUMERIC(12,2), d DATE, e DOUBLE PRECISION, f VARCHAR(20), g BIGINT, h CHAR(8), \
             i SMALLINT)"
        ),
    )
    .await;
    // 1,000 × 1,000 numbers from a recursion of 1,000 (under the limit).
    run(
        s,
        &format!(
            "INSERT INTO {table} \
             WITH RECURSIVE k (n) AS (SELECT 0 FROM rdb$database UNION ALL \
                                      SELECT n + 1 FROM k WHERE n < 999), \
                  x (id) AS (SELECT a.n * 1000 + b.n + 1 FROM k a CROSS JOIN k b) \
             SELECT id, 'name-' || id, MOD(id, 1000), id / 7.0, \
                    DATEADD(MOD(id, 3000) DAY TO DATE '2020-01-01'), id * 1.5, \
                    LPAD(id, 20, '0'), id * 31, 'constant', MOD(id, 100) \
             FROM x WHERE id <= {n}"
        ),
    )
    .await;
}

/// `body` on a session, then the table dropped whatever happened.
async fn with_session<F, Fut>(table: &'static str, body: F)
where
    F: FnOnce(Box<dyn Session>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let Some(c) = config() else {
        eprintln!("DBINE_TEST_FIREBIRD_URL not set: skipped");
        return;
    };
    let s = connect(&c).await;
    let r = tokio::spawn(body(s)).await;
    let mut s = connect(&c).await;
    drop_table(&mut s, table).await;
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

const N: u64 = 12_345;
const CAP: usize = 1_000;

#[tokio::test]
#[ignore]
async fn firebird_stops_at_the_cap() {
    const T: &str = "ROWCAP_FIREBIRD_FIREBIRD";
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
        assert_eq!(scalar(&mut s, "SELECT 1 FROM rdb$database").await, "1");

        // A result within the cap stays exact.
        let small = run_with(&mut s, &format!("{sql} ROWS {CAP}"), CAP, true).await;
        let r = first(&small);
        assert_eq!(
            (r.total_rows, r.truncated, r.total_exact),
            (CAP as u64, false, true)
        );

        // A locking read reads on: every row it reads is locked.
        let locked = run_with(&mut s, &format!("SELECT * FROM {T} WITH LOCK"), CAP, true).await;
        let r = first(&locked);
        assert_eq!((r.total_rows, r.total_exact), (N, true));

        // The count on click: the wrap, and the fallback (every row counted).
        let wrapped = format!("SELECT count(*) FROM (\n{sql}\n) dbine_count");
        assert_eq!(scalar(&mut s, &wrapped).await, N.to_string());
        let counted = run_with(&mut s, &sql, 0, false).await;
        let r = first(&counted);
        assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (0, N, true));

        // Inside an open transaction: the stop leaves it open, the session
        // goes on, and the rollback undoes it.
        s.set_autocommit(false).await.unwrap();
        run(&mut s, &format!("UPDATE {T} SET b = -1 WHERE id = 1")).await;
        assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
        let capped = run_with(&mut s, &sql, CAP, true).await;
        let c = first(&capped);
        assert!(!c.total_exact);
        assert_eq!(c.rows[0][2], serde_json::json!(-1));
        assert_eq!(scalar(&mut s, "SELECT 1 FROM rdb$database").await, "1");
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
    })
    .await;
}

/// `UPDATE … RETURNING` is never cut, armed or not.
#[tokio::test]
#[ignore]
async fn firebird_returning_is_not_cut() {
    const T: &str = "ROWCAP_FIREBIRD_RETURNING";
    with_session(T, |mut s| async move {
        fixture(&mut s, T, 50).await;
        run_with(
            &mut s,
            &format!("UPDATE {T} SET b = 0 WHERE id <= 20 RETURNING id"),
            5,
            true,
        )
        .await;
        assert_eq!(
            scalar(&mut s, &format!("SELECT count(*) FROM {T} WHERE b = 0")).await,
            "20"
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
    const T: &str = "ROWCAP_FIREBIRD_BIG";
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
            "firebird: 1M×10 time to grid: {before:.0} ms whole read → {after:.1} ms stopped at the cap; count on click {count:.0} ms"
        );
    })
    .await;
}
