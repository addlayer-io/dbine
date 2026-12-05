//! "Comparar configuración" against Pinecone Local: Pinecone has no server
//! configuration to read with an API key, so the driver doesn't offer it
//! and says why; each index's configuration is "Comparar esquemas"'. Reads
//! `DBINE_TEST_PINECONE_URL` (the emulator's control plane) and is skipped
//! without it; it changes nothing.
//!
//! ```sh
//! DBINE_TEST_PINECONE_URL=http://127.0.0.1:25076 \
//!   cargo test -p dbine-driver-pinecone --test settings -- --ignored
//! ```

use dbine_driver::settings::SettingsChanges;
use dbine_driver::{ConnectionConfig, Error};

#[tokio::test]
#[ignore]
async fn the_project_has_no_configuration_to_compare() {
    let Ok(url) = std::env::var("DBINE_TEST_PINECONE_URL") else {
        eprintln!("DBINE_TEST_PINECONE_URL not set: skipped");
        return;
    };
    let d = dbine_driver_pinecone::drivers().remove(0);
    assert!(!d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    let mut c = ConnectionConfig {
        driver: "pinecone".into(),
        host: url,
        ..Default::default()
    };
    c.options.insert("api_key".into(), "test-key".into());
    let mut s = d.connect(&c, None).await.unwrap();
    let why = |e: Error| match e {
        Error::Unsupported(m) => m,
        other => panic!("{other:?}"),
    };
    let read = why(s.server_settings(None).await.unwrap_err());
    assert!(read.contains("Comparar esquemas"), "{read}");
    let script = why(d.settings_script(&SettingsChanges::default()).unwrap_err());
    assert_eq!(read, script);
}
