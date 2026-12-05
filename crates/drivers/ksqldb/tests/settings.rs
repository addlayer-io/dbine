//! "Comparar configuración" against a real ksqlDB (`dbine-test-ksqldb`
//! with `dbine-test-kafka`), skipped without `DBINE_TEST_KSQLDB_URL`:
//!
//! ```sh
//! DBINE_TEST_KSQLDB_URL=http://localhost:25188 \
//!   cargo test -p dbine-driver-ksqldb --test settings -- --ignored
//! ```
//!
//! The script's `ALTER SYSTEM` sets `ksql.streams.commit.interval.ms` to
//! the value it already has: without the shared runtime the server
//! refuses it, and with it nothing changes.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome};

#[tokio::test]
#[ignore]
async fn ksqldb_settings() {
    let Ok(url) = std::env::var("DBINE_TEST_KSQLDB_URL") else {
        eprintln!("DBINE_TEST_KSQLDB_URL not set: skipped");
        return;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let cfg = ConnectionConfig {
        driver: "ksqldb".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    };
    let d = dbine_driver_ksqldb::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    eprintln!("{} {:?} {:?}", got.version, got.edition, got.notes);
    assert!(
        got.version
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit()),
        "{}",
        got.version
    );
    assert!(got.edition.is_some());
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.scope == SCOPE_SERVER && x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    let commit = find("ksql.streams.commit.interval.ms");
    assert_eq!(commit.unit.as_deref(), Some("ms"));
    assert_eq!(commit.restart, Some(false));
    let bootstrap = find("ksql.streams.bootstrap.servers");
    assert!(bootstrap.host_specific);
    assert_eq!(bootstrap.restart, Some(true));
    // The session's own `auto.offset.reset` isn't the server's.
    assert!(got
        .settings
        .iter()
        .filter(|x| x.name.ends_with("auto.offset.reset"))
        .all(|x| x.value.as_deref() != Some("earliest") || x.source.as_deref() == Some("default")));
    // The test image's fixture UDFs aren't the user's.
    assert!(got.extensions.iter().all(|e| e.name != "TEST_UDF"));

    let value = commit.value.clone().unwrap();
    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![
                SettingChange {
                    scope: SCOPE_SERVER.into(),
                    name: commit.name.clone(),
                    value: Some(value.clone()),
                    unit: None,
                    restart: Some(false),
                },
                SettingChange {
                    scope: SCOPE_SERVER.into(),
                    name: bootstrap.name.clone(),
                    value: Some("other:9092".into()),
                    unit: None,
                    restart: Some(true),
                },
            ],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(
        script.statements,
        vec![format!(
            "ALTER SYSTEM 'ksql.streams.commit.interval.ms'='{value}';"
        )]
    );
    assert!(script
        .warnings
        .iter()
        .any(|w| w.contains("ksql.streams.bootstrap.servers=other:9092")));
    let mut out = QueryOutcome::default();
    match s.execute(&script.statements[0], 10, &mut out).await {
        Ok(()) => {}
        Err(e) => assert!(
            e.to_string().contains("SHARED_RUNTIME"),
            "unexpected refusal: {e}"
        ),
    }
    let after = s.server_settings(None).await.unwrap();
    assert_eq!(
        after
            .settings
            .iter()
            .find(|x| x.name == commit.name)
            .and_then(|x| x.value.clone()),
        Some(value)
    );
}
