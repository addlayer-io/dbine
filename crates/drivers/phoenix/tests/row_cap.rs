//! An editor read that stops at the display cap (`QueryOutcome::stop_at_cap`):
//! no frame is fetched past cap + 1, and the statement's next execute
//! closes its result set. Against a real Phoenix Query Server:
//!
//! ```sh
//! DBINE_TEST_PHOENIX_URL=http://localhost:25165 \
//!   cargo test -p dbine-driver-phoenix --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, StatementResult, TxState};
use std::time::Instant;

const CAP: usize = 5_000;
const TABLE: &str = "DBINE.ROWCAP_ANALYTICS_PHOENIX";

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_PHOENIX_URL").ok()?).expect("URL");
    let mut c = ConnectionConfig {
        driver: "phoenix".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    };
    if let Ok(s) = std::env::var("DBINE_TEST_PHOENIX_SERIALIZATION") {
        c.options.insert("serialization".into(), s);
    }
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, sql: &str, max_rows: usize, armed: bool) -> StatementResult {
    let mut out = QueryOutcome {
        stop_at_cap: armed,
        ..Default::default()
    };
    s.execute(sql, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    out.results.pop().expect("a result")
}

/// The count on click: the app's `count(*)` wrap, then its fallback.
async fn counts(s: &mut Box<dyn Session>, sql: &str) -> (u64, u64) {
    let wrapped = run(
        s,
        &format!("SELECT count(*) FROM (\n{sql}\n) dbine_count"),
        1,
        false,
    )
    .await;
    let again = run(s, sql, 0, false).await;
    assert!(again.total_exact && again.rows.is_empty());
    (wrapped.rows[0][0].as_u64().unwrap(), again.total_rows)
}

/// `n` rows into the table, in UPSERT … SELECT doublings.
async fn fill(s: &mut Box<dyn Session>, table: &str, cols: &str, first: &str, n: u64) {
    run(
        s,
        &format!("UPSERT INTO {table} VALUES ({first})"),
        10,
        false,
    )
    .await;
    let mut have = 1;
    while have < n {
        let add = have.min(n - have);
        run(
            s,
            &format!(
                "UPSERT INTO {table} SELECT ID + {have}, {cols} FROM {table} WHERE ID < {add}"
            ),
            10,
            false,
        )
        .await;
        have += add;
    }
}

#[tokio::test]
#[ignore]
async fn stops_at_the_cap() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_phoenix::drivers().remove(0);
    assert!(d.stops_at_cap());
    let mut s = d.connect(&c, None).await.unwrap();
    run(&mut s, &format!("DROP TABLE IF EXISTS {TABLE}"), 10, false).await;
    run(
        &mut s,
        &format!("CREATE TABLE {TABLE} (ID INTEGER PRIMARY KEY, S VARCHAR)"),
        10,
        false,
    )
    .await;
    fill(&mut s, TABLE, "S", "0, 'x'", 20_000).await;
    let sql = format!("SELECT ID, S FROM {TABLE} ORDER BY ID");

    let full = run(&mut s, &sql, CAP, false).await;
    assert_eq!((full.total_rows, full.total_exact), (20_000, true));
    let capped = run(&mut s, &sql, CAP, true).await;
    assert_eq!(capped.rows, full.rows, "the first cap rows, as unarmed");
    assert_eq!(
        (capped.total_rows, capped.truncated, capped.total_exact),
        (CAP as u64, true, false)
    );
    assert_eq!(counts(&mut s, &sql).await, (20_000, 20_000));
    let one = run(&mut s, "SELECT 1 FROM SYSTEM.CATALOG LIMIT 1", CAP, true).await;
    assert_eq!((one.rows.len(), one.total_exact), (1, true));

    // A stop inside a transaction leaves it open, its own write there.
    s.set_autocommit(false).await.unwrap();
    run(
        &mut s,
        &format!("UPSERT INTO {TABLE} VALUES (-1, 'mine')"),
        10,
        false,
    )
    .await;
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let r = run(&mut s, &sql, CAP, true).await;
    assert_eq!((r.rows.len(), r.total_exact), (CAP, false));
    let one = run(&mut s, "SELECT 1 FROM SYSTEM.CATALOG LIMIT 1", 10, true).await;
    assert_eq!(one.rows.len(), 1);
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    s.rollback().await.unwrap();
    s.set_autocommit(true).await.unwrap();

    run(&mut s, &format!("DROP TABLE {TABLE}"), 10, false).await;
}

/// Time to the grid on 1M rows × 10 columns, read to the end against
/// stopped at the cap.
#[tokio::test]
#[ignore]
async fn time_to_grid() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_phoenix::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    let big = format!("{TABLE}_BIG");
    run(&mut s, &format!("DROP TABLE IF EXISTS {big}"), 10, false).await;
    run(
        &mut s,
        &format!(
            "CREATE TABLE {big} (ID INTEGER PRIMARY KEY, C1 BIGINT, C2 VARCHAR, C3 INTEGER, C4 VARCHAR,
             C5 DATE, C6 DOUBLE, C7 VARCHAR, C8 INTEGER, C9 VARCHAR)"
        ),
        10,
        false,
    )
    .await;
    fill(
        &mut s,
        &big,
        "C1, C2, C3, C4, C5, C6, C7, C8, C9",
        "0, 2, 'abc', 7, 'def', CURRENT_DATE(), 1.5, 'ghi', 1000, 'jkl'",
        1_000_000,
    )
    .await;
    let sql = format!("SELECT * FROM {big}");
    for armed in [false, true, false, true] {
        let t = Instant::now();
        let r = run(&mut s, &sql, CAP, armed).await;
        println!(
            "phoenix 1M x 10, armed {armed}: {} ms (rows {}, total {}, exact {})",
            t.elapsed().as_millis(),
            r.rows.len(),
            r.total_rows,
            r.total_exact
        );
    }
    run(&mut s, &format!("DROP TABLE {big}"), 10, false).await;
}
