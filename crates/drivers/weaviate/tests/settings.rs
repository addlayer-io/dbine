//! "Comparar configuración" against a real Weaviate: the version, the
//! license's edition, what /v1/meta and /v1/nodes report, and the modules
//! as extensions. Reads `DBINE_TEST_WEAVIATE_URL` (and
//! `DBINE_TEST_WEAVIATE_GRPC_PORT`, see `integration.rs`) and is skipped
//! without it; it changes nothing (Weaviate's API changes no setting).
//!
//! ```sh
//! DBINE_TEST_WEAVIATE_URL=http://127.0.0.1:25067 DBINE_TEST_WEAVIATE_GRPC_PORT=25068 \
//!   cargo test -p dbine-driver-weaviate --test settings -- --ignored
//! ```

use dbine_driver::settings::{SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Error};

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "weaviate".into(),
        host: url.into(),
        ..Default::default()
    };
    if let Ok(p) = std::env::var("DBINE_TEST_WEAVIATE_GRPC_PORT") {
        c.options.insert("grpc_port".into(), p);
    }
    c
}

#[tokio::test]
#[ignore]
async fn meta_nodes_and_modules() {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set: skipped");
        return;
    };
    let d = dbine_driver_weaviate::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    assert!(matches!(
        d.settings_script(&SettingsChanges::default()),
        Err(Error::Unsupported(_))
    ));
    let mut s = d.connect(&cfg(&url), None).await.unwrap();
    let got = s.server_settings(Some("default")).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(got.edition.is_some());
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    assert!(got.settings.iter().all(|x| x.scope == SCOPE_SERVER));
    let grpc = find("grpcMaxMessageSize");
    assert_eq!(grpc.unit.as_deref(), Some("B"));
    assert_eq!(grpc.kind.as_deref(), Some("integer"));
    assert_eq!(grpc.restart, Some(true));
    assert!(find("hostname").host_specific);
    assert!(find("operationalMode").value.is_some());
    assert!(find("gitHash").read_only);
    assert_eq!(find("nodes").value.as_deref(), Some("1"));
    // The test server enables the filesystem backups (ENABLE_MODULES).
    let backup = got
        .extensions
        .iter()
        .find(|e| e.name == "backup-filesystem")
        .expect("backup-filesystem");
    assert_eq!(backup.kind, "module");
    assert!(find("backup-filesystem.backupsPath").host_specific);
    assert!(got.notes.iter().any(|n| n.contains("variables de entorno")));
}
