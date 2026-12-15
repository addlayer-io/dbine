//! An editor read that stops at the display cap (`QueryOutcome::stop_at_cap`):
//! a `DELETE` of its next page ends it at cap + 1, out of a transaction; in
//! one (which a cancel would abort) it reads on, counting. Against a real
//! Trino:
//!
//! ```sh
//! DBINE_TEST_TRINO_URL=http://localhost:25180 \
//!   cargo test -p dbine-driver-trino --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, StatementResult, TxState};
use std::time::Instant;

const CAP: usize = 5_000;
/// tpch.tiny.orders: 15,000 rows.
const SQL: &str = "SELECT orderkey, custkey, orderstatus FROM tpch.tiny.orders ORDER BY orderkey";

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_TRINO_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "trino".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("dbine".into()),
        database: "memory".into(),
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
    let d = dbine_driver_trino::drivers().remove(0);
    assert!(d.stops_at_cap());
    let mut s = d.connect(&c, None).await.unwrap();

    let full = run(&mut s, SQL, CAP, false).await;
    assert_eq!((full.total_rows, full.total_exact), (15_000, true));
    let capped = run(&mut s, SQL, CAP, true).await;
    assert_eq!(capped.rows, full.rows, "the first cap rows, as unarmed");
    assert_eq!(
        (capped.total_rows, capped.truncated, capped.total_exact),
        (CAP as u64, true, false)
    );
    assert_eq!(counts(&mut s, SQL).await, (15_000, 15_000));
    // The session goes on.
    let one = run(&mut s, "SELECT 1", CAP, true).await;
    assert_eq!((one.rows.len(), one.total_exact), (1, true));
    // Within the cap: exact.
    let small = run(&mut s, &format!("{SQL} LIMIT 10"), CAP, true).await;
    assert_eq!((small.total_rows, small.total_exact), (10, true));

    // In a transaction the query isn't cancelled (it would abort the
    // transaction): read on, the total exact, the transaction still open.
    run(&mut s, "START TRANSACTION", 10, false).await;
    let r = run(&mut s, SQL, CAP, true).await;
    assert_eq!(r.rows, full.rows);
    assert_eq!((r.total_rows, r.total_exact), (15_000, true));
    let one = run(&mut s, "SELECT 1", 10, true).await;
    assert_eq!(one.rows.len(), 1);
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    run(&mut s, "ROLLBACK", 10, false).await;
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Idle));
}

/// Time to the grid on 2M rows (tpch.sf1.orders: 1.5M rows × 9 columns),
/// read to the end against stopped at the cap.
#[tokio::test]
#[ignore]
async fn time_to_grid() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_trino::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    let sql = "SELECT * FROM tpch.sf1.orders";
    for armed in [false, true, false, true] {
        let t = Instant::now();
        let r = run(&mut s, sql, CAP, armed).await;
        println!(
            "trino tpch.sf1.orders (1.5M x 9), armed {armed}: {} ms (rows {}, total {}, exact {})",
            t.elapsed().as_millis(),
            r.rows.len(),
            r.total_rows,
            r.total_exact
        );
    }
}
