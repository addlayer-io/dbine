//! "Comparar configuración" against a real etcd: the version, the command
//! line's flags, the quota from `/metrics` and whether auth is on. Skipped
//! without `DBINE_TEST_ETCD_URL`:
//!
//! ```sh
//! DBINE_TEST_ETCD_URL=http://localhost:25379 \
//!   cargo test -p dbine-driver-etcd --test settings -- --ignored
//! ```
//!
//! The test server starts with `--name dbine-etcd --listen-client-urls …`.
//! Its script only runs `auth disable` when auth is already off (nothing
//! changes); the rest are flags, checked by the unit tests.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome};

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_ETCD_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "etcd".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    })
}

#[tokio::test]
#[ignore]
async fn etcd() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_ETCD_URL not set; skipping");
        return;
    };
    let d = dbine_driver_etcd::drivers().into_iter().next().unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(!got.version.is_empty());
    // The API's limit is said, not hidden.
    assert!(
        got.notes.iter().any(|n| n.contains("ETCD_*")),
        "{:?}",
        got.notes
    );
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    let name = find("name");
    assert!(name.host_specific);
    assert_eq!(name.restart, Some(true));
    assert_eq!(name.source.as_deref(), Some("command line"));
    let urls = find("listen-client-urls");
    assert_eq!(urls.kind.as_deref(), Some("list"));
    assert!(urls.host_specific);
    let quota = find("quota-backend-bytes");
    assert_eq!(quota.unit.as_deref(), Some("B"));
    assert!(quota.value.unwrap().parse::<u64>().unwrap() > 0);
    let cluster = find("cluster-version");
    assert!(cluster.read_only);
    assert!(got.version.starts_with(&cluster.value.unwrap()[..3]));
    let auth = find("auth");
    assert_eq!(auth.kind.as_deref(), Some("bool"));

    if auth.value.as_deref() == Some("false") {
        let script = d
            .settings_script(&SettingsChanges {
                database: None,
                settings: vec![SettingChange {
                    scope: SCOPE_SERVER.into(),
                    name: "auth".into(),
                    value: Some("false".into()),
                    unit: None,
                    restart: Some(false),
                }],
                extensions: vec![],
            })
            .unwrap();
        assert_eq!(script.statements, vec!["auth disable"]);
        let mut out = QueryOutcome::default();
        s.execute(&script.statements[0], 10, &mut out)
            .await
            .unwrap();
        let after = s.server_settings(None).await.unwrap();
        assert_eq!(
            after
                .settings
                .iter()
                .find(|x| x.name == "auth")
                .and_then(|x| x.value.clone())
                .as_deref(),
            Some("false")
        );
    }
}
