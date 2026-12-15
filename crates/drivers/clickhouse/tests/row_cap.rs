//! An editor read that stops at the display cap (`QueryOutcome::stop_at_cap`):
//! the server cuts it at cap + 1 (`max_result_rows`, `result_overflow_mode =
//! break`), or the client where a `readonly = 1` profile refuses those
//! settings. Against a real server:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//!   cargo test -p dbine-driver-clickhouse --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session, StatementResult};
use std::sync::Arc;
use std::time::Instant;

const DB: &str = "rowcap_analytics_clickhouse";
const CAP: usize = 5_000;

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_CLICKHOUSE_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "clickhouse".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == "clickhouse")
        .unwrap()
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

/// The count on click: the app's `count(*)` wrap, then its fallback (the
/// statement again, nothing kept).
async fn counts(s: &mut Box<dyn Session>, sql: &str) -> (u64, u64) {
    let wrapped = run(
        s,
        &format!("SELECT count(*) FROM (\n{sql}\n) dbine_count"),
        1,
        false,
    )
    .await;
    let v = &wrapped.rows[0][0];
    let n = v
        .as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap();
    let again = run(s, sql, 0, false).await;
    assert!(again.total_exact && again.rows.is_empty());
    (n, again.total_rows)
}

#[tokio::test]
#[ignore]
async fn stops_at_the_cap() {
    let Some(c) = cfg() else { return };
    let d = driver();
    assert!(d.stops_at_cap());
    let mut s = d.connect(&c, None).await.unwrap();
    run(
        &mut s,
        &format!(
            "DROP DATABASE IF EXISTS {DB}; CREATE DATABASE {DB};
             CREATE TABLE {DB}.t (n UInt64, s String) ENGINE = MergeTree ORDER BY n;
             INSERT INTO {DB}.t SELECT number, toString(number) FROM numbers(20000)"
        ),
        10,
        false,
    )
    .await;
    let sql = format!("SELECT n, s FROM {DB}.t ORDER BY n");

    let full = run(&mut s, &sql, CAP, false).await;
    assert_eq!(
        (full.total_rows, full.truncated, full.total_exact),
        (20_000, true, true)
    );
    let capped = run(&mut s, &sql, CAP, true).await;
    assert_eq!(capped.rows, full.rows, "the first cap rows, as unarmed");
    assert_eq!(
        (capped.total_rows, capped.truncated, capped.total_exact),
        (CAP as u64, true, false)
    );
    assert_eq!(counts(&mut s, &sql).await, (20_000, 20_000));

    // Within the cap: exact, nothing cut. Exactly cap + 1: stopped.
    let small = run(&mut s, &format!("{sql} LIMIT {CAP}"), CAP, true).await;
    assert_eq!(
        (small.total_rows, small.truncated, small.total_exact),
        (CAP as u64, false, true)
    );
    let one_more = run(&mut s, &format!("{sql} LIMIT {}", CAP + 1), CAP, true).await;
    assert!(!one_more.total_exact);

    // The session goes on: its temporary table and settings are still there,
    // and the cap's settings were only the request's.
    run(
        &mut s,
        "CREATE TEMPORARY TABLE rowcap_tmp (x UInt8) ENGINE = Memory; INSERT INTO rowcap_tmp VALUES (1)",
        10,
        false,
    )
    .await;
    run(&mut s, &sql, CAP, true).await;
    let r = run(
        &mut s,
        "SELECT (SELECT count() FROM rowcap_tmp), getSetting('max_result_rows'), getSetting('result_overflow_mode')",
        10,
        false,
    )
    .await;
    assert_eq!(r.rows[0][0].as_u64(), Some(1), "{:?}", r.rows);
    assert_eq!(r.rows[0][1].to_string().trim_matches('"'), "0");
    assert_eq!(r.rows[0][2], serde_json::json!("throw"));
    let one = run(&mut s, "SELECT 1", 10, true).await;
    assert_eq!((one.rows.len(), one.total_exact), (1, true));

    // A statement with its own FORMAT is text: never cut by the server, read
    // to the end and counted.
    let text = run(&mut s, &format!("{sql} FORMAT TSV"), CAP, true).await;
    assert_eq!((text.total_rows, text.total_exact), (20_000, true));

    // A `readonly = 1` profile refuses the cap's settings: the client stops
    // reading instead, its total still exact (read on, unconverted).
    run(
        &mut s,
        &format!(
            "DROP USER IF EXISTS rowcap_ro1; DROP SETTINGS PROFILE IF EXISTS rowcap_ro1;
             CREATE SETTINGS PROFILE rowcap_ro1 SETTINGS readonly = 1;
             CREATE USER rowcap_ro1 IDENTIFIED BY 'x' SETTINGS PROFILE 'rowcap_ro1';
             GRANT SELECT ON {DB}.* TO rowcap_ro1"
        ),
        10,
        false,
    )
    .await;
    let ro_cfg = ConnectionConfig {
        username: Some("rowcap_ro1".into()),
        password: Some("x".into()),
        ..c.clone()
    };
    let mut ro = d.connect(&ro_cfg, None).await.unwrap();
    let r = run(&mut ro, &sql, CAP, true).await;
    assert_eq!(r.rows, full.rows);
    assert!(r.truncated);
    if r.total_exact {
        assert_eq!(r.total_rows, 20_000);
    }
    let r = run(&mut ro, "SELECT 1", 10, false).await;
    assert_eq!(r.rows.len(), 1);
    drop(ro);

    run(
        &mut s,
        &format!(
            "DROP USER IF EXISTS rowcap_ro1; DROP SETTINGS PROFILE IF EXISTS rowcap_ro1; DROP DATABASE {DB}"
        ),
        10,
        false,
    )
    .await;
}

/// Time to the grid on 2M rows × 10 columns, before (read to the end) and
/// after (stopped at the cap).
#[tokio::test]
#[ignore]
async fn time_to_grid() {
    let Some(c) = cfg() else { return };
    let d = driver();
    let mut s = d.connect(&c, None).await.unwrap();
    let db = format!("{DB}_big");
    run(
        &mut s,
        &format!(
            "DROP DATABASE IF EXISTS {db}; CREATE DATABASE {db};
             CREATE TABLE {db}.t ENGINE = MergeTree ORDER BY c0 AS
             SELECT number AS c0, number * 2 AS c1, toString(number) AS c2, number % 7 AS c3,
                    toString(number * 3) AS c4, now() AS c5, number / 3 AS c6, 'abc' AS c7,
                    number % 1000 AS c8, toString(number % 13) AS c9
             FROM numbers(2000000)"
        ),
        10,
        false,
    )
    .await;
    let sql = format!("SELECT * FROM {db}.t");
    for armed in [false, true, false, true] {
        let t = Instant::now();
        let r = run(&mut s, &sql, CAP, armed).await;
        println!(
            "clickhouse 2M x 10, armed {armed}: {} ms (rows {}, total {}, exact {})",
            t.elapsed().as_millis(),
            r.rows.len(),
            r.total_rows,
            r.total_exact
        );
    }
    run(&mut s, &format!("DROP DATABASE {db}"), 10, false).await;
}
