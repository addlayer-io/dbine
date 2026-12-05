//! "Comparar configuración" against a real Chroma: the API's version, the
//! server's limits and the notes for what Chroma doesn't report. Reads
//! `DBINE_TEST_CHROMA_URL` and is skipped without it; it changes nothing.
//!
//! ```sh
//! docker run -d --name dbine-test-chroma -p 127.0.0.1:25064:8000 chromadb/chroma:latest
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 \
//!   cargo test -p dbine-driver-chroma --test settings -- --ignored
//! ```

use dbine_driver::settings::{SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Error};

#[tokio::test]
#[ignore]
async fn the_version_and_the_limits() {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        eprintln!("DBINE_TEST_CHROMA_URL not set: skipped");
        return;
    };
    let d = dbine_driver_chroma::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    assert!(matches!(
        d.settings_script(&SettingsChanges::default()),
        Err(Error::Unsupported(_))
    ));
    let cfg = ConnectionConfig {
        driver: "chroma".into(),
        host: url,
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(Some("default_database")).await.unwrap();
    assert!(!got.version.is_empty());
    let batch = got
        .settings
        .iter()
        .find(|x| x.name == "max_batch_size")
        .expect("max_batch_size");
    assert!(batch.read_only);
    assert_eq!(batch.scope, SCOPE_SERVER);
    assert_eq!(batch.kind.as_deref(), Some("integer"));
    assert!(batch
        .value
        .as_deref()
        .is_some_and(|v| v.parse::<u64>().is_ok()));
    assert!(got.extensions.is_empty());
    assert!(got.notes.iter().any(|n| n.contains("API v2")));
    assert!(got.notes.iter().any(|n| n.contains("configuración propia")));
}
