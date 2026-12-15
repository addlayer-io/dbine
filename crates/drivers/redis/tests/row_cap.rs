//! The display cap on a vector set read (Redis 8): `VRANDMEMBER` /
//! `VRANGE` answer every element in one reply; only the cap's elements are
//! made into rows (their vectors and attributes fetched), the rest counted,
//! so the total is the real number and exact. Deletes its key at the end.
//!
//! ```sh
//! DBINE_TEST_REDIS8_URL=localhost:27203 \
//!   cargo test -p dbine-driver-redis --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

const KEY: &str = "rowcap_nonsql_redis";
const ELEMENTS: u64 = 300;
const CAP: usize = 50;

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// Deletes the key however the test ends.
struct Cleanup(ConnectionConfig);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let c = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = dbine_driver_redis::drivers().remove(0);
                if let Ok(mut s) = d.connect(&c, Some("db0")).await {
                    let mut out = QueryOutcome::default();
                    let _ = s.execute(&format!("DEL {KEY}"), 1, &mut out).await;
                }
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn vector_set_reads_count_past_the_cap() {
    let Ok(url) = std::env::var("DBINE_TEST_REDIS8_URL") else {
        return;
    };
    // CI passes `redis://host:port`; a local run may pass `host:port`.
    let url = url.strip_prefix("redis://").unwrap_or(&url);
    let (host, port) = url.rsplit_once(':').unwrap();
    let d = dbine_driver_redis::drivers().remove(0);
    let cfg = ConnectionConfig {
        driver: "redis".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, Some("db0")).await.expect("connect");
    let _cleanup = Cleanup(cfg.clone());
    run(&mut s, &format!("DEL {KEY}"), 1).await;
    let script: String = (0..ELEMENTS)
        .map(|i| format!("VADD {KEY} VALUES 2 {i} {} e{i:04}\n", i % 7))
        .collect();
    run(&mut s, &script, 1).await;

    for text in [
        format!("VRANDMEMBER {KEY} {ELEMENTS}"),
        format!("VRANGE {KEY} - + {ELEMENTS}"),
    ] {
        let out = run(&mut s, &text, CAP).await;
        let r = out.results.last().unwrap();
        assert_eq!(r.rows.len(), CAP, "{text}");
        assert_eq!((r.total_rows, r.total_exact), (ELEMENTS, true), "{text}");
        // Under the cap: all of them, nothing left out.
        let out = run(&mut s, &text, ELEMENTS as usize + 10).await;
        let r = out.results.last().unwrap();
        assert_eq!(r.rows.len() as u64, ELEMENTS, "{text}");
        assert_eq!(r.total_rows, ELEMENTS, "{text}");
    }
}
