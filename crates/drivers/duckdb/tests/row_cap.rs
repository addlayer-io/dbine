//! The display cap on DuckDB: a statement's result is materialized, so its
//! row count is free and exact. Only the rows under the cap are read and
//! converted; the total comes from the result, never "5.000+".
//!
//! `time_to_grid` (ignored) measures a 2M×10 read:
//!
//! ```sh
//! cargo test --release -p dbine-driver-duckdb --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, RowSink, RowSinkRef, Session, TxState};
use std::sync::{Arc, Mutex};
use std::time::Instant;

fn cfg() -> ConnectionConfig {
    ConnectionConfig {
        driver: "duckdb".into(),
        host: ":memory:".into(),
        ..Default::default()
    }
}

async fn open() -> Box<dyn Session> {
    let driver = dbine_driver_duckdb::drivers().remove(0);
    driver.connect(&cfg(), None).await.expect("connect")
}

async fn run(s: &mut Box<dyn Session>, sql: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    out
}

const READ: &str = "SELECT i, i * 2 AS d, 'n' || i AS s FROM range(12345) t(i) ORDER BY i";

/// The rows under the cap, then the materialized result's count as an exact
/// total, armed or not; the rows are those a full read keeps.
#[tokio::test]
async fn the_total_is_the_results_own_count() {
    let mut s = open().await;
    let full = run(&mut s, READ, usize::MAX).await;
    assert_eq!(full.results[0].total_rows, 12_345);
    for armed in [false, true] {
        let mut out = QueryOutcome {
            stop_at_cap: armed,
            ..Default::default()
        };
        s.execute(READ, 5_000, &mut out).await.unwrap();
        let r = &out.results[0];
        assert_eq!(
            (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
            (5_000, 12_345, true, true),
            "armed: {armed}"
        );
        assert_eq!(r.rows[..], full.results[0].rows[..5_000]);
    }
    // Within the cap, and exactly at it: no truncation.
    let r = &run(&mut s, "SELECT * FROM range(7)", 7).await.results[0];
    assert_eq!((r.rows.len(), r.total_rows, r.truncated), (7, 7, false));
    let r = &run(&mut s, "SELECT * FROM range(0)", 7).await.results[0];
    assert_eq!((r.rows.len(), r.total_rows, r.truncated), (0, 0, false));
    // The count on click's re-read (nothing kept): only the count.
    let r = &run(&mut s, READ, 0).await.results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.total_exact),
        (0, 12_345, true)
    );
    // A script: each result its own total, the statements after it run.
    let out = run(&mut s, &format!("{READ}; SELECT 42"), 10).await;
    assert_eq!(out.results[0].total_rows, 12_345);
    assert_eq!(out.results[1].rows[0][0], serde_json::json!(42));
}

/// An export (a row sink) still gets every row.
#[tokio::test]
async fn a_sink_gets_every_row() {
    struct Count(usize);
    impl RowSink for Count {
        fn begin(&mut self, _: usize, _: &[dbine_driver::ResultColumn]) -> std::io::Result<()> {
            Ok(())
        }
        fn row(&mut self, _: usize, _: &[serde_json::Value]) -> std::io::Result<()> {
            self.0 += 1;
            Ok(())
        }
    }
    let mut s = open().await;
    let sink = Arc::new(Mutex::new(Count(0)));
    let mut out = QueryOutcome {
        sink: Some(RowSinkRef(sink.clone())),
        ..Default::default()
    };
    s.execute(READ, 5_000, &mut out).await.unwrap();
    assert_eq!(sink.lock().unwrap().0, 12_345);
    assert_eq!(out.results[0].total_rows, 12_345);
}

/// Inside an open transaction a capped read leaves it open and usable.
#[tokio::test]
async fn a_capped_read_keeps_the_transaction() {
    let mut s = open().await;
    run(
        &mut s,
        "CREATE TABLE rowcap_local_duckdb AS SELECT * FROM range(9000) t(i)",
        0,
    )
    .await;
    run(
        &mut s,
        "BEGIN; INSERT INTO rowcap_local_duckdb VALUES (-1)",
        0,
    )
    .await;
    let r = &run(&mut s, "SELECT * FROM rowcap_local_duckdb", 100)
        .await
        .results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.total_exact),
        (100, 9_001, true)
    );
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let one = run(&mut s, "SELECT 1", 10).await;
    assert_eq!(one.results[0].rows[0][0], serde_json::json!(1));
    run(&mut s, "ROLLBACK", 0).await;
    let n = run(&mut s, "SELECT count(*) FROM rowcap_local_duckdb", 10).await;
    assert_eq!(n.results[0].rows[0][0], serde_json::json!(9_000));
    run(&mut s, "DROP TABLE rowcap_local_duckdb", 0).await;
}

/// DML … RETURNING keeps every row's count, as before.
#[tokio::test]
async fn returning_is_counted_whole() {
    let mut s = open().await;
    run(
        &mut s,
        "CREATE TABLE rowcap_local_duckdb_ret (i INTEGER)",
        0,
    )
    .await;
    let r = &run(
        &mut s,
        "INSERT INTO rowcap_local_duckdb_ret SELECT * FROM range(300) RETURNING i",
        10,
    )
    .await
    .results[0];
    assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (10, 300, true));
    let n = run(&mut s, "SELECT count(*) FROM rowcap_local_duckdb_ret", 10).await;
    assert_eq!(n.results[0].rows[0][0], serde_json::json!(300));
    run(&mut s, "DROP TABLE rowcap_local_duckdb_ret", 0).await;
}

/// Time to the grid's first 5,000 rows of a 2M×10 read.
#[tokio::test]
#[ignore]
async fn time_to_grid() {
    let mut s = open().await;
    run(
        &mut s,
        "CREATE TABLE rowcap_local_duckdb_big AS SELECT i AS c0, i * 2 AS c1, i % 97 AS c2, \
         'name ' || i AS c3, i / 3.0 AS c4, DATE '2020-01-01' + (i % 3650)::INT AS c5, \
         i % 2 = 0 AS c6, md5(i::VARCHAR) AS c7, i::DOUBLE * 1.5 AS c8, 'x' AS c9 \
         FROM range(2000000) t(i)",
        0,
    )
    .await;
    for _ in 0..3 {
        let t = Instant::now();
        let out = run(&mut s, "SELECT * FROM rowcap_local_duckdb_big", 5_000).await;
        let r = &out.results[0];
        eprintln!(
            "time to grid: {:?} ({} rows kept, total {}, exact {})",
            t.elapsed(),
            r.rows.len(),
            r.total_rows,
            r.total_exact
        );
    }
    run(&mut s, "DROP TABLE rowcap_local_duckdb_big", 0).await;
}
