//! The display cap against a real server: a `SELECT` the server won't hand
//! out whole is asked again with a `LIMIT` one past the cap, and its total
//! is marked as not exact ("5.000+"); the count on click (`max_rows` 0)
//! pages `LIMIT … OFFSET …` (or takes one answer for a statement with a
//! `LIMIT` of its own) and counts rows without converting them, equal to
//! the real number. Prints the time to the capped grid and to the count on
//! 1,000,000 rows, and deletes its database at the end.
//!
//! ```sh
//! DBINE_TEST_IOTDB_URL=http://localhost:25405 \
//!   cargo test -p dbine-driver-iotdb --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::fmt::Write;
use std::time::Instant;

const DB: &str = "root.rowcap_nonsql";
const ROWS: u64 = 1_000_000;
const CAP: usize = 5_000;

fn cfg(url: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: "iotdb".into(),
        host: url.into(),
        username: Some("root".into()),
        password: Some("root".into()),
        ..Default::default()
    }
}

async fn run(s: &mut Box<dyn Session>, sql: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    out
}

/// Deletes the database however the test ends.
struct Cleanup(String);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let url = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = dbine_driver_iotdb::drivers()
                    .into_iter()
                    .find(|d| d.info().id == "iotdb")
                    .unwrap();
                if let Ok(mut s) = d.connect(&cfg(&url), None).await {
                    let mut out = QueryOutcome::default();
                    let _ = s
                        .execute(&format!("DELETE DATABASE {DB}"), 1, &mut out)
                        .await;
                }
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn selects_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_IOTDB_URL") else {
        return;
    };
    let d = dbine_driver_iotdb::drivers()
        .into_iter()
        .find(|d| d.info().id == "iotdb")
        .unwrap();
    let mut s = d.connect(&cfg(&url), None).await.unwrap();
    let mut out = QueryOutcome::default();
    let _ = s
        .execute(&format!("DELETE DATABASE {DB}"), 1, &mut out)
        .await;
    let _cleanup = Cleanup(url.clone());
    run(&mut s, &format!("CREATE DATABASE {DB}"), 1).await;
    run(
        &mut s,
        &format!("CREATE TIMESERIES {DB}.d.g WITH DATATYPE=INT64, ENCODING=PLAIN"),
        1,
    )
    .await;
    let started = Instant::now();
    let mut t = 1u64;
    while t <= ROWS {
        let mut sql = format!("INSERT INTO {DB}.d(timestamp, g) VALUES ");
        for _ in 0..10_000 {
            write!(sql, "({t}, {}),", t % 10).unwrap();
            t += 1;
        }
        sql.pop();
        run(&mut s, &sql, 1).await;
    }
    eprintln!("fixture: {ROWS} rows in {:?}", started.elapsed());

    let sql = format!("SELECT g FROM {DB}.d");
    let t = Instant::now();
    let capped = run(&mut s, &sql, CAP).await;
    let to_grid = t.elapsed();
    let r = &capped.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    let wider = run(&mut s, &sql, CAP + 10).await;
    assert_eq!(r.rows[..], wider.results[0].rows[..CAP]);
    // Whole in one answer, past the cap or not: exact.
    let small = run(
        &mut s,
        &format!("SELECT g FROM {DB}.d WHERE time <= 10"),
        CAP,
    )
    .await;
    assert_eq!(
        (small.results[0].total_rows, small.results[0].total_exact),
        (10, true)
    );
    let past = run(
        &mut s,
        &format!("SELECT g FROM {DB}.d WHERE time <= {}", CAP + 1),
        CAP,
    )
    .await;
    let p = &past.results[0];
    assert_eq!(
        (p.rows.len(), p.total_rows, p.total_exact),
        (CAP, CAP as u64 + 1, true)
    );

    for (text, real) in [
        (sql.clone(), ROWS),
        (format!("SELECT g FROM {DB}.d WHERE g = 3"), ROWS / 10),
        (format!("SELECT g FROM {DB}.d LIMIT 20000"), 20_000),
        (format!("SELECT g FROM {DB}.d WHERE time > 999990"), 10),
    ] {
        let t = Instant::now();
        let out = run(&mut s, &text, 0).await;
        let r = &out.results[0];
        eprintln!("count {text}: {} in {:?}", r.total_rows, t.elapsed());
        assert!(r.rows.is_empty() && r.total_exact, "{text}");
        assert_eq!(r.total_rows, real, "{text}");
    }
    eprintln!("time to grid (cap {CAP}): {to_grid:?}");
}
