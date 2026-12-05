//! "Comparar configuración" through the legacy-TLS host: the sqlserver
//! driver's reads (its own tests/settings.rs covers them whole, with the
//! script run on a temp database), here over the build with the vendored
//! OpenSSL. Only reads: nothing to clean up. Each test is skipped without
//! its URL (`mssql://user:pass@host:port`):
//!
//! ```sh
//! # A server that only speaks TLS 1.0, with LegacyTls on (how to start one:
//! # crates/drivers/sqlserver/src/legacy_tls_live.rs).
//! DBINE_TEST_MSSQL_TLS10_URL='mssql://sa:…@localhost:26090' \
//! # Any SQL Server, through the same host without LegacyTls.
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver_legacy --test settings -- --ignored --test-threads=1
//! ```

use dbine_driver::settings::{
    ServerSettings, Setting, SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::ConnectionConfig;

fn cfg(env: &str, options: &[(&str, &str)]) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "sqlserver".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        trust_server_certificate: true,
        options: options
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Default::default()
    })
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} «{name}» missing; notes: {:?}", got.notes))
}

async fn check(env: &str, options: &[(&str, &str)]) {
    let Some(cfg) = cfg(env, options) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let d = dbine_driver_sqlserver_legacy::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    let mut s = d.connect(&cfg, Some("master")).await.unwrap();
    let got = s.server_settings(Some("master")).await.unwrap();
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    assert!(!got.version.is_empty());
    assert!(got.edition.is_some());
    let memory = find(&got, SCOPE_SERVER, "max server memory (MB)");
    assert_eq!(memory.unit.as_deref(), Some("MB"));
    assert_eq!(memory.kind.as_deref(), Some("integer"));
    assert_eq!(memory.restart, Some(false));
    assert_eq!(
        find(&got, SCOPE_SERVER, "user connections").restart,
        Some(true)
    );
    assert!(find(&got, SCOPE_SERVER, "Collation").read_only);
    assert!(find(&got, SCOPE_SERVER, "ServerName").host_specific);
    assert_eq!(
        find(&got, SCOPE_DATABASE, "RECOVERY").value.as_deref(),
        Some("SIMPLE"),
        "master's recovery model"
    );
    assert_eq!(
        find(&got, SCOPE_DATABASE, "MAXDOP").kind.as_deref(),
        Some("integer")
    );

    // The script for the value the server has: the same statements the
    // regular host writes.
    let max = memory.value.unwrap();
    let script = d
        .settings_script(&SettingsChanges {
            database: Some("master".into()),
            settings: vec![SettingChange {
                scope: SCOPE_SERVER.into(),
                name: "max server memory (MB)".into(),
                value: Some(max.clone()),
                unit: Some("MB".into()),
                restart: Some(false),
            }],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(
        script.statements,
        [
            "EXEC sys.sp_configure N'show advanced options', 1".to_string(),
            "RECONFIGURE".into(),
            format!("EXEC sys.sp_configure N'max server memory (MB)', {max}"),
            "RECONFIGURE".into(),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn legacy_tls() {
    check(
        "DBINE_TEST_MSSQL_TLS10_URL",
        &[
            ("Encrypt", "Mandatory"),
            ("TrustServerCertificate", "true"),
            ("LegacyTls", "true"),
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn regular_tls() {
    check("DBINE_TEST_SQLSERVER_URL", &[]).await;
}
