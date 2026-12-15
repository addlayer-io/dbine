//! The display cap against a real server: a SQL read past the cap ends at
//! it (its cursor closed) with a total marked as not exact ("5.000+"), and
//! the count on click (`max_rows` 0) equals the real number: a plain read,
//! bare or through `POST _sql`, through `_count` with the translated query
//! (its LIMIT applied), a GROUP BY by paging the cursor to the end,
//! counting rows without converting them. A `_search` comes whole and stays exact. Prints the
//! time to the capped grid and to the count on a 1,000,000-document index,
//! and deletes the index at the end.
//!
//! ```sh
//! DBINE_TEST_ELASTICSEARCH_URL=http://localhost:25520 \
//!   cargo test -p dbine-driver-elasticsearch --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::fmt::Write;
use std::time::Instant;

const INDEX: &str = "rowcap_nonsql_es";
const ROWS: u64 = 1_000_000;
const CAP: usize = 5_000;

async fn run(s: &mut Box<dyn Session>, q: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(q, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    out
}

/// Deletes the test's index however the test ends.
struct Cleanup(ConnectionConfig);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let cfg = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = dbine_driver_elasticsearch::drivers().remove(0);
                if let Ok(mut s) = d.connect(&cfg, None).await {
                    let mut out = QueryOutcome::default();
                    let _ = s.execute(&format!("DELETE /{INDEX}"), 1, &mut out).await;
                }
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn sql_reads_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_ELASTICSEARCH_URL") else {
        return;
    };
    let d = dbine_driver_elasticsearch::drivers().remove(0);
    let cfg = ConnectionConfig {
        driver: "elasticsearch".into(),
        host: url,
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let _cleanup = Cleanup(cfg.clone());
    let mut out = QueryOutcome::default();
    s.execute(&format!("DELETE /{INDEX}"), 10, &mut out)
        .await
        .ok();
    {
        run(
            &mut s,
            &format!(
                r#"PUT /{INDEX}
{{ "settings": {{ "number_of_replicas": 0, "refresh_interval": "-1" }}, "mappings": {{ "properties": {{ "k": {{ "type": "long" }}, "g": {{ "type": "integer" }} }} }} }}"#
            ),
            10,
        )
        .await;
        // The fixture straight over HTTP (the console parses what it runs).
        let started = Instant::now();
        let http = reqwest::Client::new();
        let mut k = 0u64;
        while k < ROWS {
            let mut bulk = String::new();
            for _ in 0..50_000 {
                writeln!(bulk, "{{\"index\":{{}}}}\n{{\"k\":{k},\"g\":{}}}", k % 10).unwrap();
                k += 1;
            }
            let r = http
                .post(format!("{}/{INDEX}/_bulk", cfg.host))
                .header("Content-Type", "application/x-ndjson")
                .body(bulk)
                .send()
                .await
                .unwrap();
            assert!(r.status().is_success());
        }
        run(&mut s, &format!("POST /{INDEX}/_refresh"), 1).await;
        eprintln!("fixture: {ROWS} documents in {:?}", started.elapsed());

        let sql = format!("SELECT k, g FROM {INDEX} ORDER BY k");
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
        // Within the cap: exact.
        let small = run(&mut s, &format!("SELECT k FROM {INDEX} WHERE k < 10"), CAP).await;
        assert_eq!(
            (small.results[0].total_rows, small.results[0].total_exact),
            (10, true)
        );
        // A search: the hits of its one answer, exact.
        let hits = run(
            &mut s,
            &format!("GET /{INDEX}/_search\n{{\"size\": 20}}"),
            CAP,
        )
        .await;
        assert_eq!(
            (hits.results[0].total_rows, hits.results[0].total_exact),
            (20, true)
        );

        for (q, real) in [
            (sql.clone(), ROWS),
            (format!("SELECT k FROM {INDEX} WHERE g = 3"), ROWS / 10),
            (
                format!("SELECT k FROM {INDEX} WHERE g = 3 LIMIT 70000"),
                70_000,
            ),
            (format!("SELECT g, COUNT(*) FROM {INDEX} GROUP BY g"), 10),
            (
                format!(
                    "POST /_sql?format=json\n{{\"query\": \"SELECT k FROM {INDEX} WHERE g < 5\"}}"
                ),
                ROWS / 2,
            ),
        ] {
            let t = Instant::now();
            let out = run(&mut s, &q, 0).await;
            let r = &out.results[0];
            eprintln!(
                "count {}: {} in {:?}",
                q.lines().last().unwrap(),
                r.total_rows,
                t.elapsed()
            );
            assert!(r.rows.is_empty() && r.total_exact, "{q}");
            assert_eq!(r.total_rows, real, "{q}");
        }
        eprintln!("time to grid (cap {CAP}): {to_grid:?}");
    }
}
