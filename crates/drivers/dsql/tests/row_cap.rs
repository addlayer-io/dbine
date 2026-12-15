//! The editor's display cap on DSQL: it has no cursors, so a read is never
//! stopped (the app doesn't arm it) and its total stays exact; past the
//! cap the rows are only counted, never converted, and the count on click
//! (a read with nothing kept) gives the total. Against a plain PostgreSQL,
//! as `integration.rs`:
//!   DBINE_TEST_DSQL_URL=localhost:25301 cargo test -p dbine-driver-dsql --test row_cap -- --ignored

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

#[test]
fn dsql_reads_whole_results() {
    let d = dbine_driver_dsql::drivers()
        .into_iter()
        .find(|d| d.info().id == "dsql")
        .unwrap();
    assert!(!d.stops_at_cap());
}

async fn exec(s: &mut Box<dyn Session>, sql: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, max_rows, &mut out).await.unwrap();
    out
}

#[tokio::test]
#[ignore]
async fn past_the_cap_rows_are_counted() {
    let Ok(url) = std::env::var("DBINE_TEST_DSQL_URL") else {
        return;
    };
    let (host, port) = url.split_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: "dsql".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some("postgres".into()),
        ..Default::default()
    };
    let mut s = dbine_driver_dsql::connect_with_password(&cfg, "dbine")
        .await
        .unwrap();
    exec(
        &mut s,
        "DROP TABLE IF EXISTS rowcap_pg_dsql;
         CREATE TABLE rowcap_pg_dsql (id int PRIMARY KEY, v text);
         INSERT INTO rowcap_pg_dsql SELECT g, 'v' || g FROM generate_series(1, 1234) g;",
        10,
    )
    .await;
    let q = "SELECT id, v FROM rowcap_pg_dsql ORDER BY id";
    let all = exec(&mut s, q, 10_000).await;
    let capped = exec(&mut s, q, 100).await;
    let r = &capped.results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
        (100, 1234, true, true)
    );
    assert_eq!(r.rows[..], all.results[0].rows[..100]);
    assert_eq!(r.columns[0].type_name, "int4");
    // The count on click's fallback: nothing kept, the exact total.
    let n = exec(&mut s, q, 0).await;
    let r = &n.results[0];
    assert_eq!((r.rows.len(), r.total_rows, r.total_exact), (0, 1234, true));
    exec(&mut s, "DROP TABLE rowcap_pg_dsql", 10).await;
}
