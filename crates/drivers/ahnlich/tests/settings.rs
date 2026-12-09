//! "Comparar configuración" against a real Ahnlich: what `INFOSERVER` and
//! `ClusterInfo` report about the DB and the AI proxy. Reads
//! `DBINE_TEST_AHNLICH_URL` (the DB) and `DBINE_TEST_AHNLICH_AI_URL` (the
//! proxy); each test is skipped without its own. They change nothing
//! (Ahnlich's protocol changes no setting).
//!
//! ```sh
//! DBINE_TEST_AHNLICH_URL=127.0.0.1:25080 DBINE_TEST_AHNLICH_AI_URL=127.0.0.1:25081 \
//!   cargo test -p dbine-driver-ahnlich --test settings -- --ignored
//! ```

use dbine_driver::settings::{ServerSettings, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, Error};
use std::sync::Arc;

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_ahnlich::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap_or_else(|| panic!("{id}"))
}

async fn read(id: &str, url: &str) -> ServerSettings {
    let d = driver(id);
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    match d.settings_script(&SettingsChanges::default()) {
        Err(Error::Unsupported(m)) => assert!(m.contains("--allocator-size"), "{m}"),
        other => panic!("{other:?}"),
    }
    let mut c = ConnectionConfig {
        driver: id.into(),
        host: url.into(),
        read_only: true,
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(Some("default")).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(got.settings.iter().all(|x| x.scope == SCOPE_SERVER));
    let mem = got
        .settings
        .iter()
        .find(|x| x.name == "allocator-size")
        .expect("allocator-size");
    assert!(mem
        .value
        .as_deref()
        .is_some_and(|v| v.parse::<u64>().is_ok_and(|n| n > 0)));
    assert_eq!(mem.default.as_deref(), Some("10073741824"));
    assert_eq!(mem.unit.as_deref(), Some("B"));
    let address = got.settings.iter().find(|x| x.name == "address").unwrap();
    assert!(address.host_specific && address.read_only);
    got
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_db() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_URL not set: skipped");
        return;
    };
    let got = read("ahnlich", &url).await;
    assert_eq!(got.edition.as_deref(), Some("Ahnlich DB"));
    // A standalone server answers ClusterInfo with itself.
    let nodes = got.settings.iter().find(|x| x.name == "cluster.nodes");
    assert_eq!(nodes.and_then(|n| n.value.as_deref()), Some("1"));
    assert!(got.notes.iter().any(|n| n.contains("ahnlich-db")));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_ai_proxy() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_AI_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_AI_URL not set: skipped");
        return;
    };
    let got = read("ahnlich-ai", &url).await;
    assert_eq!(got.edition.as_deref(), Some("Ahnlich AI"));
    assert!(!got.settings.iter().any(|x| x.name == "cluster.nodes"));
    assert!(got.notes.iter().any(|n| n.contains("--supported-models")));
}
