//! "Comparar configuración" against a real SAP HANA (no Docker image: see
//! tests/integration.rs): the ini files' parameters, the tenant's own
//! ones, the plugins and the version. Only reads: the configuration of a
//! HANA system is shared, so the script's statements are checked by the
//! unit tests. Skipped without the URL:
//!
//! ```sh
//! DBINE_TEST_HANA_URL=hana://USER:PASSWORD@host:443?tls \
//!   cargo test -p dbine-driver-hana --test settings -- --ignored --nocapture
//! ```
//!
//! The user needs CATALOG READ (or INIFILE ADMIN) to see the parameters;
//! without it, the reply carries a note instead.

use dbine_driver::settings::{SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::ConnectionConfig;

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_HANA_URL").ok()?;
    let rest = url.strip_prefix("hana://")?;
    let (rest, tls) = match rest.split_once('?') {
        Some((r, q)) => (r, q.contains("tls")),
        None => (rest, false),
    };
    let (cred, addr) = rest.split_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (host, port) = addr.split_once(':')?;
    Some(ConnectionConfig {
        driver: "hana".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        encrypt: tls,
        ..Default::default()
    })
}

#[tokio::test]
#[ignore]
async fn server_settings() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_HANA_URL not set; skipping");
        return;
    };
    let d = dbine_driver_hana::drivers()
        .into_iter()
        .find(|d| d.info().id == "hana")
        .unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let schema = cfg.username.clone().unwrap().to_ascii_uppercase();
    let mut s = d.connect(&cfg, None).await.unwrap();

    let got = s.server_settings(Some(&schema)).await.unwrap();
    eprintln!(
        "{} {:?}: {} settings ({} of the tenant), {} plugins, notes {:#?}",
        got.version,
        got.edition,
        got.settings.len(),
        got.settings
            .iter()
            .filter(|x| x.scope == SCOPE_DATABASE)
            .count(),
        got.extensions.len(),
        got.notes
    );
    assert!(!got.version.is_empty());
    if got.settings.is_empty() {
        // No CATALOG READ: said, not failed.
        assert!(got.notes.iter().any(|n| n.contains("M_INIFILE_CONTENTS")));
        return;
    }
    for x in got.settings.iter().take(5) {
        eprintln!("{x:?}");
    }
    // Every parameter is file/section/key, with its layer as the source.
    for x in &got.settings {
        assert_eq!(x.name.splitn(3, '/').count(), 3, "{}", x.name);
        assert!(x.name.split('/').next().unwrap().ends_with(".ini"));
        assert!(matches!(
            x.source.as_deref(),
            Some("DEFAULT" | "SYSTEM" | "DATABASE" | "HOST")
        ));
    }
    let limit = got
        .settings
        .iter()
        .find(|x| {
            x.scope == SCOPE_SERVER && x.name == "global.ini/memorymanager/global_allocation_limit"
        })
        .expect("global_allocation_limit");
    eprintln!("{limit:?}");
    assert!(limit.default.is_some());
    // A secret never comes in the clear.
    assert!(got
        .settings
        .iter()
        .filter(|x| x.name.to_ascii_lowercase().contains("password"))
        .all(|x| x.value.is_none()));
    // The tenant's own values are DATABASE-layer ones.
    assert!(got
        .settings
        .iter()
        .filter(|x| x.scope == SCOPE_DATABASE)
        .all(|x| x.source.as_deref() == Some("DATABASE")));
    // Without a database, the server's values include the tenant's.
    let server = s.server_settings(None).await.unwrap();
    assert!(!server.settings.iter().any(|x| x.scope == SCOPE_DATABASE));
}
