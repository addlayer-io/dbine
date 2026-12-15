//! The display cap against SolrCloud: a SQL read without a LIMIT of its own
//! asks for one row past the cap and, when that many come, its total is
//! marked as not exact ("5.000+"); the count on click (`max_rows` 0) is
//! `count(*)` with the statement's filter, capped by its LIMIT, equal to the
//! real number. A GROUP BY isn't counted. Deletes its collection at the end.
//!
//! ```sh
//! DBINE_TEST_SOLRCLOUD_URL=http://localhost:25523 \
//!   cargo test -p dbine-driver-solr --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::time::Instant;

const COLL: &str = "rowcap_nonsql_solr";
const ROWS: u64 = 20_000;
const CAP: usize = 5_000;

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// Deletes the collection however the test ends.
struct Cleanup(String);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let url = format!(
            "{}/solr/admin/collections?action=DELETE&name={COLL}",
            self.0
        );
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(async { reqwest::get(url).await.is_ok() })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn sql_reads_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_SOLRCLOUD_URL") else {
        return;
    };
    let http = reqwest::Client::new();
    let admin = format!("{url}/solr/admin/collections");
    let _ = http
        .get(format!("{admin}?action=DELETE&name={COLL}"))
        .send()
        .await;
    let _cleanup = Cleanup(url.clone());
    let created = http
        .get(format!(
            "{admin}?action=CREATE&name={COLL}&numShards=1&replicationFactor=1"
        ))
        .send()
        .await
        .unwrap();
    assert!(created.status().is_success(), "{:?}", created.text().await);
    let started = Instant::now();
    let docs: Vec<serde_json::Value> = (0..ROWS)
        .map(|i| serde_json::json!({ "id": format!("{i:06}"), "n_l": i, "g_i": i % 10 }))
        .collect();
    let r = http
        .post(format!("{url}/solr/{COLL}/update?commit=true"))
        .json(&docs)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);
    eprintln!("fixture: {ROWS} documents in {:?}", started.elapsed());

    let cfg = ConnectionConfig {
        driver: "solr".into(),
        host: url.clone(),
        ..Default::default()
    };
    let mut s = dbine_driver_solr::drivers()[0]
        .connect(&cfg, None)
        .await
        .expect("connect");

    let sql = format!("SELECT id, n_l FROM {COLL} ORDER BY n_l ASC");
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
    let small = run(
        &mut s,
        &format!("SELECT id FROM {COLL} WHERE n_l < 10"),
        CAP,
    )
    .await;
    assert_eq!(
        (small.results[0].total_rows, small.results[0].total_exact),
        (10, true)
    );

    for (text, real) in [
        (sql.clone(), ROWS),
        (format!("SELECT id FROM {COLL} WHERE g_i = 3"), ROWS / 10),
        (
            format!("SELECT id FROM {COLL} WHERE g_i = 3 ORDER BY n_l ASC LIMIT 700"),
            700,
        ),
    ] {
        let t = Instant::now();
        let out = run(&mut s, &text, 0).await;
        let r = &out.results[0];
        eprintln!("count {text}: {} in {:?}", r.total_rows, t.elapsed());
        assert!(r.rows.is_empty() && r.total_exact, "{text}");
        assert_eq!(r.total_rows, real, "{text}");
    }
    // Groups aren't counted: the run says its total isn't exact.
    let groups = run(
        &mut s,
        &format!("SELECT g_i, count(*) FROM {COLL} GROUP BY g_i"),
        0,
    )
    .await;
    assert!(!groups.results[0].total_exact);
    eprintln!("time to grid (cap {CAP}): {to_grid:?}");
}
