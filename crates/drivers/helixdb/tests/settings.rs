//! "Comparar configuración" against a real HelixDB. Reads
//! `DBINE_TEST_HELIXDB_URL` (see `integration.rs`):
//!
//! ```sh
//! DBINE_TEST_HELIXDB_URL=http://127.0.0.1:25096 \
//!   cargo test -p dbine-driver-helixdb --test settings -- --ignored
//! ```
//!
//! Only reads: HelixDB is configured at startup, and nothing changes it.

mod common;

#[tokio::test]
#[ignore]
async fn helixdb() {
    let Some(url) = common::url() else { return };
    let d = &dbine_driver_helixdb::drivers()[0];
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    assert!(d.settings_script(&Default::default()).is_err());
    let mut s = common::connect(&common::cfg(&url, true)).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert_eq!(got.version, "API v2");
    assert_eq!(got.edition.as_deref(), Some("HelixDB"));
    assert_eq!(got.notes.len(), 2, "{:?}", got.notes);
    let find = |n: &str| {
        got.settings
            .iter()
            .find(|x| x.name == n)
            .unwrap_or_else(|| panic!("{n} missing: {:?}", got.settings))
    };
    assert_eq!(find("mode").value.as_deref(), Some("writer"));
    // The test image keeps its data in memory (no HELIX_DATA_DIR).
    let storage = find("storage");
    assert_eq!(storage.value.as_deref(), Some("memory"));
    assert_eq!(storage.kind.as_deref(), Some("enum"));
    assert_eq!(storage.restart, Some(true));
    assert_eq!(find("cypher_sql").value.as_deref(), Some("true"));
    let limit = find("memory_limit");
    assert!(limit.read_only);
    assert!(limit.value.as_deref().unwrap().ends_with('B'));
    assert!(find("cache_budget").value.is_some());
    assert!(got.settings.iter().all(|x| x.description.is_some()));
}
