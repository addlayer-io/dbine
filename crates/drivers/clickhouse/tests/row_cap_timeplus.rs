//! Timeplus Proton (same crate) and the display cap. On the batch endpoint
//! (8123) a read past the cap stops there with a total marked as not exact
//! ("5.000+"), and the count on click (`max_rows` 0) is `count()` over the
//! query. On the streaming endpoint (3218) a read stops at the cap and is
//! never counted: run for the count it answers at once, nothing run, with a
//! total that isn't exact, which the app reports as not countable.
//! Drops its streams at the end.
//!
//! ```sh
//! DBINE_TEST_TIMEPLUS_URL=http://localhost:25119 \
//! DBINE_TEST_TIMEPLUS_STREAM_URL=http://localhost:25118 \
//!   cargo test -p dbine-driver-clickhouse --test row_cap_timeplus -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::time::{Duration, Instant};

const STREAM: &str = "rowcap_nonsql_timeplus";
const RANDOM: &str = "rowcap_nonsql_timeplus_random";
const ROWS: u64 = 20_000;
const CAP: usize = 5_000;

fn cfg(url: &str) -> ConnectionConfig {
    let url = reqwest::Url::parse(url).expect("URL");
    ConnectionConfig {
        driver: "timeplus".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    }
}

async fn session(url: &str) -> Box<dyn Session> {
    let d = dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == "timeplus")
        .unwrap();
    d.connect(&cfg(url), None).await.expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// Drops the stream however the test ends.
struct Cleanup(String, &'static str);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let (url, name) = (self.0.clone(), self.1);
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let mut s = session(&url).await;
                let mut out = QueryOutcome::default();
                let _ = s
                    .execute(&format!("DROP STREAM IF EXISTS {name}"), 1, &mut out)
                    .await;
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn batch_reads_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_TIMEPLUS_URL") else {
        return;
    };
    let mut s = session(&url).await;
    let _cleanup = Cleanup(url.clone(), STREAM);
    run(&mut s, &format!("DROP STREAM IF EXISTS {STREAM}"), 1).await;
    run(&mut s, &format!("CREATE STREAM {STREAM} (id int64)"), 1).await;
    run(
        &mut s,
        &format!("INSERT INTO {STREAM} (id) SELECT number FROM numbers({ROWS})"),
        1,
    )
    .await;
    // The historical store takes a moment to show what was written.
    let sql = format!("SELECT id FROM {STREAM} ORDER BY id");
    let started = Instant::now();
    loop {
        let out = run(&mut s, &format!("SELECT count() FROM {STREAM}"), 1).await;
        if out.results[0].rows[0][0].to_string().trim_matches('"') == ROWS.to_string() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "{out:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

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
    // The session is still usable.
    let one = run(&mut s, "SELECT 1", 1).await;
    assert_eq!(one.results[0].rows.len(), 1);

    for (text, real) in [
        (sql.clone(), ROWS),
        (
            format!("SELECT id FROM {STREAM} WHERE id % 10 = 3"),
            ROWS / 10,
        ),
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

#[tokio::test]
#[ignore]
async fn streaming_reads_stop_at_the_cap_and_are_never_counted() {
    let Ok(url) = std::env::var("DBINE_TEST_TIMEPLUS_STREAM_URL") else {
        return;
    };
    let mut s = session(&url).await;
    let _cleanup = Cleanup(url.clone(), RANDOM);
    run(
        &mut s,
        &format!(
            "DROP STREAM IF EXISTS {RANDOM};
             CREATE RANDOM STREAM {RANDOM} (a int64 DEFAULT rand()) SETTINGS eps = 100000"
        ),
        1,
    )
    .await;
    let sql = format!("SELECT a FROM {RANDOM}");
    let t = Instant::now();
    let out = tokio::time::timeout(Duration::from_secs(60), run(&mut s, &sql, CAP))
        .await
        .expect("the streaming read stops at the cap");
    eprintln!("streaming: time to grid (cap {CAP}): {:?}", t.elapsed());
    let r = &out.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    // The session is still usable.
    let one = run(&mut s, "SELECT 1", 1).await;
    assert_eq!(one.results[0].rows.len(), 1);
    // The count: nothing runs, not exact, at once.
    let t = Instant::now();
    let out = tokio::time::timeout(Duration::from_secs(5), run(&mut s, &sql, 0))
        .await
        .expect("a streaming read is never counted");
    let r = &out.results[0];
    eprintln!("streaming: count answered in {:?}", t.elapsed());
    assert!(r.rows.is_empty() && !r.total_exact && r.truncated);
}
