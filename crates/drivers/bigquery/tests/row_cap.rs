//! The job's `totalRows` is the result's exact total, for free: a read past
//! the display cap shows it with no click. The driver never stops a read
//! itself (it pages up to the cap), so the app never arms it.
//! Against bigquery-emulator:
//!
//! ```sh
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 \
//!   cargo test -p dbine-driver-bigquery --test row_cap -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome};

#[tokio::test]
#[ignore]
async fn the_native_total_is_exact() {
    let Ok(url) = std::env::var("DBINE_TEST_BIGQUERY_URL") else {
        return;
    };
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    let d = dbine_driver_bigquery::drivers().pop().unwrap();
    assert!(!d.stops_at_cap());
    let mut s = d.connect(&c, Some("ds1")).await.unwrap();
    let mut out = QueryOutcome::default();
    s.execute(
        "SELECT x FROM UNNEST(GENERATE_ARRAY(1, 20000)) AS x",
        5_000,
        &mut out,
    )
    .await
    .unwrap();
    let r = &out.results[0];
    assert_eq!(r.rows.len(), 5_000);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (20_000, true, true)
    );
}
