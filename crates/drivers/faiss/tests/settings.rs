//! "Comparar configuración" on Faiss: there's nothing to compare (a folder
//! of index files DBine reads and writes itself), so the driver doesn't
//! offer it and says why. Runs on a temporary folder, removed at the end.

use dbine_driver::settings::SettingsChanges;
use dbine_driver::{ConnectionConfig, Error};

#[tokio::test]
async fn a_folder_has_no_configuration_to_compare() {
    let d = dbine_driver_faiss::drivers().remove(0);
    assert!(!d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnectionConfig {
        driver: "faiss".into(),
        host: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    let why = |e: Error| match e {
        Error::Unsupported(m) => m,
        other => panic!("{other:?}"),
    };
    let read = why(s.server_settings(None).await.unwrap_err());
    assert!(
        read.starts_with("Faiss") && read.contains("Comparar esquemas"),
        "{read}"
    );
    let script = why(d.settings_script(&SettingsChanges::default()).unwrap_err());
    assert_eq!(read, script);
    drop(s);
    dir.close().unwrap();
}
