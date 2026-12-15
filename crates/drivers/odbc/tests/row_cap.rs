//! The display cap through a real ODBC driver, with the generic "odbc"
//! preset in front of SQL Server: an armed read stops at the first row past
//! the cap and closes its cursor (`SQLFreeStmt(SQL_CLOSE)`), leaving the
//! session and its open transaction usable; an unarmed read counts the
//! rows past the cap without reading their cells.
//!
//! Each test works in its own database (`dbine_rowcap_local_odbc*`),
//! dropped at the end (and first, should an interrupted run have left it).
//!
//! ```sh
//! DBINE_TEST_ODBC_CONN='DRIVER={ODBC Driver 18 for SQL Server};SERVER=127.0.0.1,25013;UID=sa;PWD={Pw_12345!};TrustServerCertificate=yes' \
//!   cargo test --release -p dbine-driver-odbc --test row_cap -- --ignored --nocapture --test-threads 1
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, TxState};
use std::time::Instant;

fn cfg() -> Option<ConnectionConfig> {
    let conn = std::env::var("DBINE_TEST_ODBC_CONN").ok()?;
    Some(ConnectionConfig {
        driver: "odbc".into(),
        options: [
            ("connection_string".to_string(), conn),
            ("batch_mode".to_string(), "go".to_string()),
        ]
        .into(),
        ..Default::default()
    })
}

async fn open(cfg: &ConnectionConfig, db: Option<&str>) -> Box<dyn Session> {
    let d = dbine_driver_odbc::drivers()
        .into_iter()
        .find(|d| d.info().id == "odbc")
        .unwrap();
    d.connect(cfg, db).await.expect("connect")
}

async fn run(s: &mut Box<dyn Session>, sql: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
    out
}

async fn armed(s: &mut Box<dyn Session>, sql: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome {
        stop_at_cap: true,
        ..Default::default()
    };
    s.execute(sql, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    out
}

fn first_cell(out: &QueryOutcome) -> serde_json::Value {
    out.results[0].rows[0][0].clone()
}

/// A database of its own with `rows` rows × 10 columns in
/// `dbo.rowcap_local_odbc`; dropped by [`drop_db`].
async fn fixture(cfg: &ConnectionConfig, db: &str, rows: u64) -> Box<dyn Session> {
    let mut master = open(cfg, None).await;
    drop_db(&mut master, db).await;
    run(&mut master, &format!("CREATE DATABASE {db}"), 0).await;
    let mut s = open(cfg, Some(db)).await;
    run(
        &mut s,
        &format!(
            "SELECT TOP ({rows}) CAST(ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS BIGINT) AS id
             INTO dbo.rowcap_local_odbc_n
             FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c"
        ),
        0,
    )
    .await;
    run(
        &mut s,
        "SELECT id, id * 2 AS c1, id % 97 AS c2, CONCAT('name ', id) AS c3,
                CAST(id / 3.0 AS FLOAT) AS c4, DATEADD(day, id % 3650, CAST('2020-01-01' AS DATE)) AS c5,
                CAST(id % 2 AS BIT) AS c6, CONVERT(VARCHAR(32), HASHBYTES('MD5', CAST(id AS VARCHAR(20))), 2) AS c7,
                CAST(id * 1.5 AS FLOAT) AS c8, 'x' AS c9
         INTO dbo.rowcap_local_odbc FROM dbo.rowcap_local_odbc_n",
        0,
    )
    .await;
    run(&mut s, "DROP TABLE dbo.rowcap_local_odbc_n", 0).await;
    s
}

async fn drop_db(master: &mut Box<dyn Session>, db: &str) {
    run(
        master,
        &format!(
            "IF DB_ID('{db}') IS NOT NULL BEGIN ALTER DATABASE {db} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {db}; END"
        ),
        0,
    )
    .await;
}

const READ: &str = "SELECT * FROM dbo.rowcap_local_odbc ORDER BY id";

/// Armed: the first rows are those of an unarmed read, the result ends at
/// the first row past the cap (total not exact), and the session goes on.
/// Unarmed: the exact total, the rows past the cap counted. The count on
/// click (its wrap, and its re-read with nothing kept) gives the real one.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn stops_at_the_cap_and_counts() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_ODBC_CONN not set; skipping");
        return;
    };
    const DB: &str = "dbine_rowcap_local_odbc";
    let mut s = fixture(&cfg, DB, 12_345).await;

    let full = run(&mut s, READ, 5_000).await;
    let f = &full.results[0];
    assert_eq!(
        (f.rows.len(), f.total_rows, f.truncated, f.total_exact),
        (5_000, 12_345, true, true)
    );
    let capped = armed(&mut s, READ, 5_000).await;
    let r = &capped.results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
        (5_000, 5_000, true, false)
    );
    assert_eq!(r.rows, f.rows);
    assert_eq!(
        first_cell(&run(&mut s, "SELECT 1", 10).await),
        serde_json::json!(1)
    );
    // A batch of two reads (`go` batches): no cursor closed, which would
    // drop the second result; the first one is counted whole instead.
    let two = armed(&mut s, &format!("{READ}; SELECT 42"), 5_000).await;
    assert_eq!(two.results.len(), 2);
    let r = &two.results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.total_exact),
        (5_000, 12_345, true)
    );
    assert_eq!(two.results[1].rows[0][0], serde_json::json!(42));
    // Within the cap an armed read is whole and exact.
    let r = &armed(&mut s, "SELECT TOP 7 id FROM dbo.rowcap_local_odbc", 7)
        .await
        .results[0];
    assert_eq!((r.total_rows, r.truncated, r.total_exact), (7, false, true));

    // The count on click: the wrap the app sends, then the re-read.
    let wrapped = "SELECT count(*) FROM (\nSELECT * FROM dbo.rowcap_local_odbc\n) dbine_count";
    assert_eq!(
        first_cell(&run(&mut s, wrapped, 1).await),
        serde_json::json!(12_345)
    );
    let r = &run(&mut s, READ, 0).await.results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.total_exact),
        (0, 12_345, true)
    );

    // An OUTPUT clause (SQL Server's RETURNING), unarmed as the app runs it:
    // every row counted.
    let r = &run(
        &mut s,
        "UPDATE dbo.rowcap_local_odbc SET c9 = 'y' OUTPUT inserted.id WHERE id <= 300",
        10,
    )
    .await
    .results[0];
    assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (10, 300, true));

    drop(s);
    let mut master = open(&cfg, None).await;
    drop_db(&mut master, DB).await;
}

/// Inside an open transaction a stop leaves it open: `SELECT 1` runs, the
/// transaction's own write is still there, and it rolls back.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_stop_keeps_the_transaction() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_ODBC_CONN not set; skipping");
        return;
    };
    const DB: &str = "dbine_rowcap_local_odbc_tx";
    let mut s = fixture(&cfg, DB, 9_000).await;
    s.set_autocommit(false).await.unwrap();
    run(
        &mut s,
        "DELETE FROM dbo.rowcap_local_odbc WHERE id <= 10",
        0,
    )
    .await;
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let r = &armed(&mut s, READ, 100).await.results[0];
    assert_eq!((r.rows.len(), r.total_exact), (100, false));
    assert_eq!(r.rows[0][0], serde_json::json!(11));
    assert_eq!(
        first_cell(&run(&mut s, "SELECT 1", 10).await),
        serde_json::json!(1)
    );
    assert_eq!(
        first_cell(&run(&mut s, "SELECT @@TRANCOUNT", 10).await),
        serde_json::json!(1)
    );
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let n = run(&mut s, "SELECT count(*) FROM dbo.rowcap_local_odbc", 10).await;
    assert_eq!(first_cell(&n), serde_json::json!(8_990));
    s.rollback().await.unwrap();
    s.set_autocommit(true).await.unwrap();
    let n = run(&mut s, "SELECT count(*) FROM dbo.rowcap_local_odbc", 10).await;
    assert_eq!(first_cell(&n), serde_json::json!(9_000));

    drop(s);
    let mut master = open(&cfg, None).await;
    drop_db(&mut master, DB).await;
}

/// Time to the grid's 5,000 rows of a 2M×10 read: unarmed (today's full
/// read) and armed.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn time_to_grid() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_ODBC_CONN not set; skipping");
        return;
    };
    const DB: &str = "dbine_rowcap_local_odbc_big";
    let mut s = fixture(&cfg, DB, 2_000_000).await;
    const BIG: &str = "SELECT * FROM dbo.rowcap_local_odbc";
    for _ in 0..2 {
        for stop in [false, true] {
            let t = Instant::now();
            let out = if stop {
                armed(&mut s, BIG, 5_000).await
            } else {
                run(&mut s, BIG, 5_000).await
            };
            let r = &out.results[0];
            eprintln!(
                "{}: {:?} ({} rows kept, total {}, exact {})",
                if stop { "armed" } else { "unarmed" },
                t.elapsed(),
                r.rows.len(),
                r.total_rows,
                r.total_exact
            );
        }
        let t = Instant::now();
        let n = run(&mut s, "SELECT 1", 1).await;
        eprintln!("SELECT 1 after: {:?} ({})", t.elapsed(), first_cell(&n));
    }
    drop(s);
    let mut master = open(&cfg, None).await;
    drop_db(&mut master, DB).await;
}
