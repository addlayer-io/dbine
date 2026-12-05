//! "Comparar configuración": the configuration DSQL reports. There's no
//! DSQL emulator: locally it runs against PostgreSQL 16 (as
//! tests/processes.rs), which proves the reads; a real cluster is reached
//! with the usual connection settings.
//!
//! ```sh
//! docker run -d --name dbine-test-dsqlpg -e POSTGRES_PASSWORD=dbine -p 25301:5432 postgres:16
//! DBINE_TEST_DSQL_URL=localhost:25301 cargo test -p dbine-driver-dsql --test settings -- --ignored --nocapture
//! ```
//!
//! `ALTER SYSTEM` isn't run: DSQL applies it on its own and PostgreSQL
//! needs a reload, so the stand-in would prove nothing. Its text is checked
//! by the unit tests.

use dbine_driver::settings::SCOPE_SERVER;
use dbine_driver::ConnectionConfig;

#[tokio::test]
#[ignore]
async fn dsql_settings() {
    let Ok(url) = std::env::var("DBINE_TEST_DSQL_URL") else {
        eprintln!("DBINE_TEST_DSQL_URL not set; skipping");
        return;
    };
    let d = dbine_driver_dsql::drivers().pop().unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let (host, port) = url.split_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: "dsql".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some("postgres".into()),
        ..Default::default()
    };
    let password = std::env::var("DBINE_TEST_DSQL_PASSWORD").unwrap_or_else(|_| "dbine".into());
    let mut s = dbine_driver_dsql::connect_with_password(&cfg, &password)
        .await
        .unwrap();
    let got = s.server_settings(Some("postgres")).await.unwrap();
    assert!(!got.version.is_empty());
    assert_eq!(got.edition.as_deref(), Some("Aurora DSQL"));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    assert!(got.extensions.is_empty());
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    assert!(got.settings.iter().all(|x| x.scope == SCOPE_SERVER));
    let work_mem = find("work_mem");
    assert_eq!(work_mem.unit.as_deref(), Some("kB"));
    assert_eq!(work_mem.kind.as_deref(), Some("integer"));
    assert_eq!(work_mem.restart, Some(false));
    assert!(work_mem.description.is_some() && work_mem.default.is_some());
    // Only a restart changes it, and DSQL has none to offer.
    assert!(find("shared_buffers").read_only);
    assert!(find("server_version").read_only);
    assert!(find("application_name").host_specific);
    assert_eq!(find("search_path").kind.as_deref(), Some("list"));
    let conninfo = find("primary_conninfo");
    assert_eq!(conninfo.value, None);
    assert_eq!(conninfo.hash.as_deref().map(str::len), Some(64));
}
