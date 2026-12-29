//! "Consultas costosas" from InfluxDB 3's `system.queries`. Skipped without
//! `DBINE_TEST_INFLUXDB3_URL`:
//!
//! ```sh
//! DBINE_TEST_INFLUXDB3_URL=http://localhost:25409 \
//!   cargo test -p dbine-driver-influxdb --test top_statements -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, TopStatementsOptions};

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn statement_with_its_runs() {
    let Ok(url) = std::env::var("DBINE_TEST_INFLUXDB3_URL") else {
        eprintln!("DBINE_TEST_INFLUXDB3_URL not set; skipping");
        return;
    };
    let d = |id: &str| {
        dbine_driver_influxdb::drivers()
            .into_iter()
            .find(|d| d.info().id == id)
            .unwrap()
    };
    for other in ["influxdb", "influxdb1"] {
        assert!(d(other).capabilities().top_statements.is_none());
    }
    let cfg = ConnectionConfig {
        driver: "influxdb3".into(),
        host: url,
        ..Default::default()
    };
    let mut s = d("influxdb3")
        .connect(&cfg, Some("_internal"))
        .await
        .unwrap();
    // A column alias of this run only: the server keeps earlier ones.
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let alias = format!("top_{t}");
    for n in 0..4 {
        let sql = format!("SELECT count(*) AS {alias} FROM information_schema.tables WHERE table_name <> 'secreto{n}'");
        s.execute(&sql, 10, &mut QueryOutcome::default())
            .await
            .unwrap();
    }
    let opts = |from, to| TopStatementsOptions {
        from,
        to,
        ..Default::default()
    };
    let top = s
        .top_statements(&opts(Some(t - 60_000), None))
        .await
        .unwrap();
    let found = top
        .statements
        .iter()
        .find(|x| x.text.contains(&alias))
        .unwrap_or_else(|| panic!("{top:?}"));
    assert_eq!(found.runs, 4);
    assert!(!found.text.contains("secreto"));
    assert!(found.total_ms > 0.0 && found.last_run.unwrap() >= t - 60_000);
    assert!(top.since.unwrap() <= found.last_run.unwrap());

    let before = s
        .top_statements(&opts(None, Some(t - 60_000)))
        .await
        .unwrap();
    assert!(!before.statements.iter().any(|x| x.text.contains(&alias)));
}
