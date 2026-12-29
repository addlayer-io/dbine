//! "Consultas costosas" on an IoTDB older than 2.0.8, which has no
//! `current_queries`: a note, not an error. Skipped without
//! `DBINE_TEST_IOTDB2_URL`:
//!
//! ```sh
//! DBINE_TEST_IOTDB2_URL=http://localhost:27150 \
//!   cargo test -p dbine-driver-iotdb --test top_statements -- --ignored
//! ```

use dbine_driver::ConnectionConfig;

#[tokio::test]
#[ignore]
async fn a_server_without_the_table_says_so() {
    let Ok(url) = std::env::var("DBINE_TEST_IOTDB2_URL") else {
        eprintln!("DBINE_TEST_IOTDB2_URL not set; skipping");
        return;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let cfg = ConnectionConfig {
        driver: "iotdb".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(0),
        username: Some("root".into()),
        password: Some("root".into()),
        ..Default::default()
    };
    let mut s = dbine_driver_iotdb::drivers()
        .remove(0)
        .connect(&cfg, None)
        .await
        .unwrap();
    let top = s.top_statements(&Default::default()).await.unwrap();
    assert!(top.statements.is_empty());
    assert!(top.notes[0].contains("2.0.8"), "{:?}", top.notes);
}
