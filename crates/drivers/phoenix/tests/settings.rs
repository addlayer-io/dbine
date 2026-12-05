//! "Comparar configuración" against a real Phoenix Query Server with the
//! HBase Master's web UI published, skipped without
//! `DBINE_TEST_PHOENIX_URL`:
//!
//! ```sh
//! docker run -d --name dbine-test-phoenix -p 25165:8765 -p 25166:16010 -p 25167:16030 \
//!   boostport/hbase-phoenix-all-in-one:2.0-5.0
//! DBINE_TEST_PHOENIX_URL=http://localhost:25165 \
//! DBINE_TEST_PHOENIX_HBASE_MASTER=http://localhost:25166 \
//!   cargo test -p dbine-driver-phoenix --test settings -- --ignored
//! ```
//!
//! Only reads: neither Phoenix nor Avatica has a script.

use dbine_driver::settings::SCOPE_SERVER;
use dbine_driver::ConnectionConfig;

fn cfg(driver: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_PHOENIX_URL").ok()?).expect("URL");
    let mut c = ConnectionConfig {
        driver: driver.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    };
    if let Ok(s) = std::env::var("DBINE_TEST_PHOENIX_SERIALIZATION") {
        c.options.insert("serialization".into(), s);
    }
    Some(c)
}

fn driver(id: &str) -> std::sync::Arc<dyn dbine_driver::Driver> {
    dbine_driver_phoenix::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

#[tokio::test]
#[ignore]
async fn phoenix_settings() {
    let Some(mut c) = cfg("phoenix") else {
        eprintln!("DBINE_TEST_PHOENIX_URL not set: skipped");
        return;
    };
    let master = std::env::var("DBINE_TEST_PHOENIX_HBASE_MASTER").ok();
    if let Some(m) = &master {
        c.options.insert("hbase_master".into(), m.clone());
    }
    let d = driver("phoenix");
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(!got.version.is_empty(), "{:?}", got.notes);
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.scope == SCOPE_SERVER && x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing; notes: {:?}", got.notes))
    };
    let iso = find("GET_DEFAULT_TRANSACTION_ISOLATION");
    assert!(iso.read_only);
    if master.is_none() {
        return;
    }
    assert!(
        got.edition.as_deref().is_some_and(|e| e.contains("HBase")),
        "{:?}",
        got.edition
    );
    let handlers = find("hbase.regionserver.handler.count");
    assert_eq!(handlers.kind.as_deref(), Some("integer"));
    assert!(handlers.source.is_some());
    assert!(!handlers.read_only);
    // hbase-site.xml of the test image.
    let ns = find("phoenix.schema.isNamespaceMappingEnabled");
    assert_eq!(ns.source.as_deref(), Some("hbase-site.xml"));
    assert_eq!(ns.kind.as_deref(), Some("bool"));
    assert!(find("hbase.rootdir").host_specific);
    assert!(!got.settings.iter().any(|x| x.name.starts_with("yarn.")));
}

#[tokio::test]
#[ignore]
async fn avatica_settings() {
    let Some(mut c) = cfg("avatica") else {
        eprintln!("DBINE_TEST_PHOENIX_URL not set: skipped");
        return;
    };
    // The Query Server speaks protobuf unless configured otherwise.
    c.options
        .entry("serialization".into())
        .or_insert_with(|| "protobuf".into());
    let d = driver("avatica");
    assert!(d.capabilities().server_settings);
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(got.settings.iter().all(|x| x.read_only));
    assert!(got
        .settings
        .iter()
        .any(|x| x.name == "GET_DATABASE_PRODUCT_NAME"));
    assert!(!got.notes.is_empty());
}
