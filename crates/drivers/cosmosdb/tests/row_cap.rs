//! The display cap against the emulator: a query past the cap reads one
//! item past it and stops, its total marked as not exact ("5.000+"), never
//! counted on its own (every read is paid); the count on click (`max_rows`
//! 0) is `SELECT VALUE COUNT(1) FROM (<query>)`, equal to the real number
//! across partitions, with an ORDER BY, a filter and OFFSET … LIMIT.
//! Deletes its database at the end.
//!
//! ```sh
//! DBINE_TEST_COSMOSDB_URL=https://localhost:25213 \
//!   cargo test -p dbine-driver-cosmosdb --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::fmt::Write;
use std::time::Instant;

const EMULATOR_KEY: &str =
    "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==";
const DB: &str = "rowcap_nonsql_cosmos";
const ROWS: u64 = 12_000;
const CAP: usize = 5_000;

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// Deletes the database however the test ends.
struct Cleanup(ConnectionConfig);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let c = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = dbine_driver_cosmosdb::drivers().remove(0);
                if let Ok(mut admin) = d.connect(&c, None).await {
                    let _ = admin.drop_database(DB).await;
                }
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn queries_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_COSMOSDB_URL") else {
        return;
    };
    let key = std::env::var("DBINE_TEST_COSMOSDB_KEY").unwrap_or_else(|_| EMULATOR_KEY.into());
    let d = dbine_driver_cosmosdb::drivers().remove(0);
    let mut c = ConnectionConfig {
        driver: "cosmosdb".into(),
        host: url,
        trust_server_certificate: true,
        ..Default::default()
    };
    c.options.insert("account_key".into(), key);
    let mut admin = d.connect(&c, None).await.expect("connect");
    let _ = admin.drop_database(DB).await;
    let _cleanup = Cleanup(c.clone());
    admin.create_database(DB).await.unwrap();
    let mut s = d.connect(&c, Some(DB)).await.unwrap();
    run(
        &mut s,
        r#"CREATE CONTAINER "t" { "partitionKey": { "paths": ["/p"], "kind": "Hash" } }"#,
        1,
    )
    .await;
    let started = Instant::now();
    let mut i = 0u64;
    while i < ROWS {
        let mut script = String::from("USE \"t\";\n");
        for _ in 0..500 {
            writeln!(
                script,
                r#"INSERT INTO "t" {{ "id": "{i}", "p": "p{}", "n": {i}, "g": {} }};"#,
                i % 4,
                i % 10
            )
            .unwrap();
            i += 1;
        }
        run(&mut s, &script, 1).await;
    }
    eprintln!("fixture: {ROWS} items in {:?}", started.elapsed());

    let sql = "SELECT c.id, c.n FROM c ORDER BY c.n";
    let t = Instant::now();
    let capped = run(&mut s, sql, CAP).await;
    let to_grid = t.elapsed();
    let r = &capped.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    let wider = run(&mut s, sql, CAP + 10).await;
    assert_eq!(r.rows[..], wider.results[0].rows[..CAP]);
    let small = run(&mut s, "SELECT * FROM c WHERE c.n < 10", CAP).await;
    assert_eq!(
        (small.results[0].total_rows, small.results[0].total_exact),
        (10, true)
    );

    for (text, real) in [
        (sql, ROWS),
        ("SELECT * FROM c WHERE c.g = 3", ROWS / 10),
        (
            "SELECT c.id FROM c WHERE c.p = 'p1' ORDER BY c.n DESC",
            ROWS / 4,
        ),
        ("SELECT * FROM c ORDER BY c.n OFFSET 100 LIMIT 7000", 7_000),
    ] {
        let t = Instant::now();
        let out = run(&mut s, text, 0).await;
        let r = &out.results[0];
        eprintln!("count {text}: {} in {:?}", r.total_rows, t.elapsed());
        assert!(r.rows.is_empty() && r.total_exact, "{text}");
        assert_eq!(r.total_rows, real, "{text}");
    }
    eprintln!("time to grid (cap {CAP}): {to_grid:?}");
}
