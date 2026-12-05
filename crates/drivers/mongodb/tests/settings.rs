//! "Comparar configuración" against real servers: read the server's
//! parameters, startup options and a temp database's profiling level, then
//! run the script that changes them and read them back. Each test reads a
//! connection string and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_MONGODB_URL='mongodb://root:secret@localhost:25201/?authSource=admin' \
//! DBINE_TEST_MONGODB_RS_URL='mongodb://localhost:25209/?directConnection=true' \
//! DBINE_TEST_FERRETDB_URL='mongodb://root:secret@localhost:25203/' \
//!   cargo test -p dbine-driver-mongodb --test settings -- --ignored --test-threads=1
//! ```
//!
//! The replica set (tests/blocking.rs) has the cluster parameters; its
//! script sets `changeStreamOptions` to the value it already has.
//!
//! The one server-wide change (`maxIndexBuildMemoryUsageMegabytes`, the
//! memory an index build may use) is harmless and set back in the same run,
//! even when an assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

const DB: &str = "dbine_settings";
const PARAM: &str = "maxIndexBuildMemoryUsageMegabytes";

fn cfg(env: &str, driver: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let mut c = ConnectionConfig {
        driver: driver.into(),
        ..Default::default()
    };
    c.options.insert("connection_string".into(), url);
    Some(c)
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mongodb::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
    SettingChange {
        scope: scope.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart: Some(false),
    }
}

async fn run_script(d: &Arc<dyn Driver>, s: &mut Box<dyn Session>, changes: SettingsChanges) {
    let script = d.settings_script(&changes).unwrap();
    for sql in &script.statements {
        let mut out = QueryOutcome::default();
        s.execute(sql, 10, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn mongodb() {
    let Some(c) = cfg("DBINE_TEST_MONGODB_URL", "mongodb") else {
        eprintln!("DBINE_TEST_MONGODB_URL not set; skipping");
        return;
    };
    let d = driver("mongodb");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&c, None).await.unwrap();
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.unwrap();
    let before = admin.server_settings(None).await.unwrap();
    let original = before
        .settings
        .iter()
        .find(|x| x.name == PARAM)
        .and_then(|x| x.value.clone())
        .expect("maxIndexBuildMemoryUsageMegabytes");

    let result = async {
        let mut s = d.connect(&c, Some(DB)).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(!got.version.is_empty());
        assert!(got.edition.is_some());
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{scope} {name} missing"))
        };
        let p = find(SCOPE_SERVER, PARAM);
        assert_eq!(p.unit.as_deref(), Some("MB"));
        assert_eq!(p.kind.as_deref(), Some("integer"));
        assert_eq!(p.restart, Some(false));
        assert!(!p.read_only);
        let mechs = find(SCOPE_SERVER, "authenticationMechanisms");
        assert_eq!(mechs.kind.as_deref(), Some("list"));
        assert_eq!(mechs.restart, Some(true));
        assert!(find(SCOPE_SERVER, "authSchemaVersion").read_only);
        let fcv = find(SCOPE_SERVER, "featureCompatibilityVersion");
        assert!(!fcv.read_only);
        assert!(got.version.starts_with(fcv.value.as_deref().unwrap()));
        assert_eq!(find(SCOPE_SERVER, "slowms").unit.as_deref(), Some("ms"));
        assert!(find(SCOPE_SERVER, "diagnosticDataCollectionDirectoryPath").host_specific);
        // The test server starts with --auth --bind_ip_all.
        let bind = find(SCOPE_SERVER, "net.bindIp");
        assert!(bind.host_specific);
        assert_eq!(bind.restart, Some(true));
        assert_eq!(
            find(SCOPE_SERVER, "security.authorization")
                .value
                .as_deref(),
            Some("enabled")
        );
        assert_eq!(find(SCOPE_DATABASE, "profile").value.as_deref(), Some("0"));
        // The login's password never shows up.
        assert!(!got
            .settings
            .iter()
            .any(|x| x.value.as_deref().is_some_and(|v| v.contains("secret"))));

        let bumped = (original.parse::<i64>().unwrap() + 1).to_string();
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    change(SCOPE_SERVER, PARAM, Some(&bumped)),
                    change(SCOPE_DATABASE, "profile", Some("1")),
                ],
                extensions: vec![],
            },
        )
        .await;
        let after = s.server_settings(Some(DB)).await.unwrap();
        let value = |scope: &str, name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(value(SCOPE_SERVER, PARAM), Some(bumped));
        assert_eq!(value(SCOPE_DATABASE, "profile").as_deref(), Some("1"));
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                database: Some(DB.into()),
                settings: vec![change(SCOPE_DATABASE, "profile", None)],
                extensions: vec![],
            },
        )
        .await;
    };
    // Set the server back and clean up even when an assertion fails.
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    run_script(
        &d,
        &mut admin,
        SettingsChanges {
            database: None,
            settings: vec![change(SCOPE_SERVER, PARAM, Some(&original))],
            extensions: vec![],
        },
    )
    .await;
    admin.drop_database(DB).await.unwrap();
    let restored = admin.server_settings(None).await.unwrap();
    assert_eq!(
        restored
            .settings
            .iter()
            .find(|x| x.name == PARAM)
            .and_then(|x| x.value.clone()),
        Some(original)
    );
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn mongodb_replica_set() {
    let Some(c) = cfg("DBINE_TEST_MONGODB_RS_URL", "mongodb") else {
        eprintln!("DBINE_TEST_MONGODB_RS_URL not set; skipping");
        return;
    };
    let d = driver("mongodb");
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let opts = got
        .settings
        .iter()
        .find(|x| x.name == "changeStreamOptions")
        .expect("changeStreamOptions");
    assert_eq!(opts.category.as_deref(), Some("Cluster parameters"));
    assert!(!opts.read_only);
    let value = opts.value.clone().unwrap();
    assert!(value.contains("preAndPostImages"), "{value}");
    assert!(got
        .settings
        .iter()
        .any(|x| x.name == "replication.replSet" && x.host_specific));
    // Its own value again: runs, changes nothing.
    run_script(
        &d,
        &mut s,
        SettingsChanges {
            database: None,
            settings: vec![change(SCOPE_SERVER, "changeStreamOptions", Some(&value))],
            extensions: vec![],
        },
    )
    .await;
    let after = s.server_settings(None).await.unwrap();
    assert_eq!(
        after
            .settings
            .iter()
            .find(|x| x.name == "changeStreamOptions")
            .and_then(|x| x.value.clone()),
        Some(value)
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn ferretdb() {
    let Some(c) = cfg("DBINE_TEST_FERRETDB_URL", "ferretdb") else {
        eprintln!("DBINE_TEST_FERRETDB_URL not set; skipping");
        return;
    };
    let d = driver("ferretdb");
    assert!(d.capabilities().server_settings);
    // No setParameter.
    assert!(!d.supports_settings_script());
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(Some("test")).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(got.edition.as_deref().unwrap().starts_with("FerretDB"));
    assert!(!got.notes.is_empty());
    let mechs = got
        .settings
        .iter()
        .find(|x| x.name == "authenticationMechanisms")
        .unwrap();
    assert_eq!(mechs.kind.as_deref(), Some("list"));
    assert!(mechs.read_only);
}
