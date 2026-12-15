//! An editor read that stops at the display cap (`QueryOutcome::stop_at_cap`):
//! the `DoGet` stream is dropped at cap + 1, and the total is the server's
//! `FlightInfo.total_records` when it gives one. Against GizmoSQL:
//!
//! ```sh
//! DBINE_TEST_FLIGHTSQL_URL=http://localhost:25337 \
//!   cargo test -p dbine-driver-flightsql --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, StatementResult, TxState};
use std::time::Instant;

const CAP: usize = 5_000;
const TABLE: &str = "rowcap_analytics_flightsql";

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_FLIGHTSQL_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "flightsql".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_USER").unwrap_or_else(|_| "gizmosql_user".into()),
        ),
        password: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_PASSWORD").unwrap_or_else(|_| "secreto1".into()),
        ),
        ..Default::default()
    })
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

#[tokio::test]
#[ignore]
async fn stops_at_the_cap() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_flightsql::drivers().remove(0);
    assert!(d.stops_at_cap());
    let mut s = d.connect(&c, Some("memory")).await.unwrap();
    run(
        &mut s,
        &format!("CREATE OR REPLACE TABLE {TABLE} AS SELECT range AS n, range::VARCHAR AS t FROM range(200000)"),
        10,
        false,
    )
    .await;
    let sql = format!("SELECT n, t FROM {TABLE} ORDER BY n");

    let full = run(&mut s, &sql, CAP, false).await;
    assert_eq!((full.total_rows, full.total_exact), (200_000, true));
    let t = Instant::now();
    let capped = run(&mut s, &sql, CAP, true).await;
    eprintln!("armed: {} ms", t.elapsed().as_millis());
    assert_eq!(capped.rows, full.rows, "the first cap rows, as unarmed");
    assert!(capped.truncated);
    // The server's own count, when it gives one, is the exact total.
    if capped.total_exact {
        eprintln!("total_records given: {}", capped.total_rows);
        assert_eq!(capped.total_rows, 200_000);
    } else {
        eprintln!("no total_records");
        assert_eq!(capped.total_rows, CAP as u64);
    }
    assert_eq!(counts(&mut s, &sql).await, (200_000, 200_000));
    let one = run(&mut s, "SELECT 1", CAP, true).await;
    assert_eq!(one.rows.len(), 1);

    // A stop inside a transaction leaves it open and usable.
    if s.set_autocommit(false).await.is_ok() {
        run(
            &mut s,
            &format!("INSERT INTO {TABLE} VALUES (-1, 'x')"),
            10,
            false,
        )
        .await;
        assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
        let r = run(&mut s, &sql, CAP, true).await;
        assert_eq!(r.rows.len(), CAP);
        let one = run(&mut s, "SELECT 1", 10, true).await;
        assert_eq!(one.rows.len(), 1);
        assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
        let seen = run(
            &mut s,
            &format!("SELECT count(*) FROM {TABLE} WHERE n = -1"),
            10,
            false,
        )
        .await;
        assert_eq!(
            seen.rows[0][0].as_u64(),
            Some(1),
            "the transaction's own insert"
        );
        s.rollback().await.unwrap();
        s.set_autocommit(true).await.unwrap();
    } else {
        eprintln!("no transactions on this server");
    }
    run(&mut s, &format!("DROP TABLE {TABLE}"), 10, false).await;
}

/// Time to the grid on 2M rows × 10 columns, read to the end against
/// stopped at the cap.
#[tokio::test]
#[ignore]
async fn time_to_grid() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_flightsql::drivers().remove(0);
    let mut s = d.connect(&c, Some("memory")).await.unwrap();
    let big = format!("{TABLE}_big");
    run(
        &mut s,
        &format!(
            "CREATE OR REPLACE TABLE {big} AS SELECT range AS c0, range * 2 AS c1, range::VARCHAR AS c2,
             range % 7 AS c3, (range * 3)::VARCHAR AS c4, now() AS c5, range / 3 AS c6, 'abc' AS c7,
             range % 1000 AS c8, (range % 13)::VARCHAR AS c9 FROM range(2000000)"
        ),
        10,
        false,
    )
    .await;
    let sql = format!("SELECT * FROM {big}");
    for armed in [false, true, false, true] {
        let t = Instant::now();
        let r = run(&mut s, &sql, CAP, armed).await;
        println!(
            "flightsql 2M x 10, armed {armed}: {} ms (rows {}, total {}, exact {})",
            t.elapsed().as_millis(),
            r.rows.len(),
            r.total_rows,
            r.total_exact
        );
    }
    run(&mut s, &format!("DROP TABLE {big}"), 10, false).await;
}
