//! A push query and the display cap: it stops at the cap (the query closed
//! on the server) with a total marked as not exact ("5.000+"); one cut by
//! its time is not exact either; run for the count on click (`max_rows` 0)
//! nothing runs, since a push query never ends, and the total stays not
//! exact, which the app reports as not countable. Drops its stream (and
//! topic) at the end. Setup in `tests/integration.rs`.
//!
//! ```sh
//! DBINE_TEST_KSQLDB_URL=http://localhost:25188 \
//!   cargo test -p dbine-driver-ksqldb --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::fmt::Write;
use std::time::{Duration, Instant};

const STREAM: &str = "ROWCAP_NONSQL_KSQLDB";
const ROWS: usize = 60;
const CAP: usize = 20;

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_KSQLDB_URL").ok()?).expect("URL");
    let mut c = ConnectionConfig {
        driver: "ksqldb".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    };
    c.options.insert("push_timeout".into(), "20".into());
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// Drops the stream and its topic however the test ends.
struct Cleanup(ConnectionConfig);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let c = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = dbine_driver_ksqldb::drivers().remove(0);
                if let Ok(mut s) = d.connect(&c, None).await {
                    let mut out = QueryOutcome::default();
                    let _ = s
                        .execute(
                            &format!("DROP STREAM IF EXISTS {STREAM} DELETE TOPIC"),
                            1,
                            &mut out,
                        )
                        .await;
                }
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn push_queries_stop_at_the_cap_and_are_never_counted() {
    let Some(c) = cfg() else { return };
    let d = dbine_driver_ksqldb::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    let _cleanup = Cleanup(c.clone());
    run(
        &mut s,
        &format!("DROP STREAM IF EXISTS {STREAM} DELETE TOPIC"),
        1,
    )
    .await;
    let mut script = format!(
        "CREATE STREAM {STREAM} (ID INT KEY, V INT) WITH (KAFKA_TOPIC='rowcap_nonsql_ksqldb', VALUE_FORMAT='JSON', PARTITIONS=1);\n"
    );
    for i in 0..ROWS {
        writeln!(script, "INSERT INTO {STREAM} (ID, V) VALUES ({i}, {i});").unwrap();
    }
    run(&mut s, &script, 1).await;
    let sql =
        format!("SET 'auto.offset.reset' = 'earliest'; SELECT ID, V FROM {STREAM} EMIT CHANGES");
    let t = Instant::now();
    let out = run(&mut s, &sql, CAP).await;
    let r = out.results.last().unwrap();
    eprintln!("time to grid (cap {CAP}): {:?}", t.elapsed());
    assert_eq!(r.rows.len(), CAP);
    assert_eq!((r.truncated, r.total_exact), (true, false));

    // Stopped by its time before the cap: not its whole result either.
    let out = run(&mut s, &sql, ROWS + 10).await;
    let r = out.results.last().unwrap();
    assert_eq!(r.rows.len(), ROWS);
    assert_eq!((r.truncated, r.total_exact), (true, false));

    // The count: nothing runs, not exact, at once.
    let t = Instant::now();
    let out = run(&mut s, &sql, 0).await;
    let r = out.results.last().unwrap();
    assert!(t.elapsed() < Duration::from_secs(1));
    assert!(r.rows.is_empty() && !r.total_exact && r.truncated);
}
