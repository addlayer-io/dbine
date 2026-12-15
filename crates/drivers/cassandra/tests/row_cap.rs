//! The display cap against a real server: a SELECT past the cap stops
//! paging there, its total marked as not exact ("5.000+"), rows past the
//! cap in the last page counted but never converted; the count on click
//! (`max_rows` 0) pages to the end counting each page's rows, none
//! converted, equal to the real number. Prints the time to the capped grid
//! and to the count, and drops its keyspace at the end.
//!
//! ```sh
//! DBINE_TEST_CASSANDRA_URL=localhost:25402 \
//!   cargo test -p dbine-driver-cassandra --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{async_trait, ConnectionConfig, QueryOutcome, Session};
use futures::StreamExt;
use scylla::errors::TranslationError;
use scylla::policies::address_translator::{AddressTranslator, UntranslatedPeer};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

const KS: &str = "rowcap_nonsql_cassandra";
const ROWS: i32 = 1_000_000;
const CAP: usize = 5_000;

fn cfg(url: &str) -> ConnectionConfig {
    let (host, port) = url.rsplit_once(':').unwrap();
    ConnectionConfig {
        driver: "cassandra".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        ..Default::default()
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// The node advertises its container address; every connection goes to the
/// published port instead.
struct ContactPoint(SocketAddr);

#[async_trait]
impl AddressTranslator for ContactPoint {
    async fn translate_address(
        &self,
        _: &UntranslatedPeer,
    ) -> Result<SocketAddr, TranslationError> {
        Ok(self.0)
    }
}

/// Drops the keyspace however the test ends.
struct Cleanup(String);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let url = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = dbine_driver_cassandra::drivers().remove(0);
                if let Ok(mut s) = d.connect(&cfg(&url), None).await {
                    let mut out = QueryOutcome::default();
                    let _ = s
                        .execute(&format!("DROP KEYSPACE IF EXISTS {KS}"), 1, &mut out)
                        .await;
                }
            })
        })
        .join();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn selects_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_CASSANDRA_URL") else {
        return;
    };
    let d = dbine_driver_cassandra::drivers().remove(0);
    let mut s = d.connect(&cfg(&url), None).await.unwrap();
    let _cleanup = Cleanup(url.clone());
    run(
        &mut s,
        &format!(
            "DROP KEYSPACE IF EXISTS {KS};
             CREATE KEYSPACE {KS} WITH replication = {{'class': 'SimpleStrategy', 'replication_factor': 1}};
             CREATE TABLE {KS}.t (id int PRIMARY KEY, g int, s text)"
        ),
        1,
    )
    .await;
    // The fixture through the client directly, many writes at a time.
    let started = Instant::now();
    let contact = tokio::net::lookup_host(url.as_str())
        .await
        .unwrap()
        .next()
        .unwrap();
    let raw = scylla::client::session_builder::SessionBuilder::new()
        .known_node(&url)
        .address_translator(Arc::new(ContactPoint(contact)))
        .build()
        .await
        .unwrap();
    let insert = raw
        .prepare(format!("INSERT INTO {KS}.t (id, g, s) VALUES (?, ?, ?)"))
        .await
        .unwrap();
    futures::stream::iter(0..ROWS)
        .map(|i| {
            let (raw, insert) = (&raw, &insert);
            async move {
                raw.execute_unpaged(insert, (i, i % 10, format!("row {i}")))
                    .await
                    .unwrap();
            }
        })
        .buffer_unordered(256)
        .collect::<Vec<_>>()
        .await;
    eprintln!("fixture: {ROWS} rows in {:?}", started.elapsed());

    let sql = format!("SELECT * FROM {KS}.t");
    let t = Instant::now();
    let capped = run(&mut s, &sql, CAP).await;
    let to_grid = t.elapsed();
    let r = &capped.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    // Token order is stable: the same rows a larger cap gives first.
    let wider = run(&mut s, &sql, CAP + 10).await;
    assert_eq!(r.rows[..], wider.results[0].rows[..CAP]);
    let small = run(
        &mut s,
        &format!("SELECT * FROM {KS}.t WHERE id IN (1, 2, 3)"),
        CAP,
    )
    .await;
    assert_eq!(
        (small.results[0].total_rows, small.results[0].total_exact),
        (3, true)
    );

    for (text, real) in [
        (sql.clone(), ROWS as u64),
        (
            format!("SELECT id FROM {KS}.t WHERE g = 3 ALLOW FILTERING"),
            (ROWS / 10) as u64,
        ),
        (format!("SELECT id FROM {KS}.t LIMIT 12345"), 12_345),
    ] {
        let t = Instant::now();
        let out = run(&mut s, &text, 0).await;
        let r = &out.results[0];
        eprintln!("count {text}: {} in {:?}", r.total_rows, t.elapsed());
        assert!(r.rows.is_empty() && r.total_exact, "{text}");
        assert_eq!(r.total_rows, real, "{text}");
    }
    // The count's cost the old way: every row converted (an unarmed read
    // with a cap that holds them all).
    let t = Instant::now();
    let all = run(&mut s, &sql, ROWS as usize).await;
    eprintln!(
        "time to grid (cap {CAP}): {to_grid:?}; reading and converting all {} rows: {:?}",
        all.results[0].total_rows,
        t.elapsed()
    );
}
