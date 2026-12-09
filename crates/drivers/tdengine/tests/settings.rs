//! "Comparar configuración" against a real TDengine (taosAdapter's REST
//! port), skipped without `DBINE_TEST_TDENGINE_URL`:
//!
//! ```sh
//! docker run -d --name dbine-test-tdengine -p 25641:6041 tdengine/tdengine
//! DBINE_TEST_TDENGINE_URL=http://localhost:25641 \
//!   cargo test -p dbine-driver-tdengine --test settings -- --ignored
//! ```
//!
//! The database options run on a database the test creates and drops. Of
//! the server, only `debugFlag` (the log level) changes, and it's put back
//! in the same run, even when an assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

const DB: &str = "dbine_settings";

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_TDENGINE_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "tdengine".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("root".into()),
        password: Some("taosdata".into()),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn change(scope: &str, name: &str, value: &str) -> SettingChange {
    SettingChange {
        scope: scope.into(),
        name: name.into(),
        value: Some(value.into()),
        unit: None,
        restart: None,
    }
}

#[tokio::test]
#[ignore]
async fn tdengine_settings() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_TDENGINE_URL not set: skipped");
        return;
    };
    let d = dbine_driver_tdengine::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&c, None).await.unwrap();
    run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(
        &mut admin,
        &format!("CREATE DATABASE {DB} KEEP 3650d BUFFER 96"),
    )
    .await;
    let got = admin.server_settings(Some(DB)).await.unwrap();
    let debug_before = got
        .settings
        .iter()
        .find(|x| x.scope == SCOPE_SERVER && x.name == "debugFlag")
        .and_then(|x| x.value.clone())
        .expect("debugFlag");
    let other = if debug_before == "131" { "135" } else { "131" }.to_string();

    let check = async move {
        assert!(!got.version.is_empty());
        assert!(
            got.edition
                .as_deref()
                .is_some_and(|e| e.contains("TDengine")),
            "{:?}",
            got.edition
        );
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{scope} {name} missing"))
        };
        assert_eq!(
            find(SCOPE_SERVER, "supportVnodes").kind.as_deref(),
            Some("integer")
        );
        assert!(find(SCOPE_SERVER, "fqdn").host_specific);
        assert!(find(SCOPE_SERVER, "dataDir").host_specific);
        if let Some(key) = got.settings.iter().find(|x| x.name == "s3Accesskey") {
            assert_eq!(key.value, None);
            assert!(key.hash.is_some());
        }
        let keep = find(SCOPE_DATABASE, "keep");
        assert_eq!(keep.value.as_deref(), Some("3650d"));
        assert!(!keep.read_only);
        let buffer = find(SCOPE_DATABASE, "buffer");
        assert_eq!(buffer.value.as_deref(), Some("96"));
        assert_eq!(buffer.unit.as_deref(), Some("MB"));
        assert!(find(SCOPE_DATABASE, "precision").read_only);

        let script = d
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    change(SCOPE_DATABASE, "keep", "365d"),
                    change(SCOPE_DATABASE, "buffer", "128"),
                    change(SCOPE_DATABASE, "precision", "us"),
                    change(SCOPE_SERVER, "debugFlag", &other),
                ],
                extensions: vec![],
            })
            .unwrap();
        assert!(script.warnings.iter().any(|w| w.contains("«precision»")));
        let mut s = d.connect(&c, None).await.unwrap();
        for sql in &tab_units(d.as_ref(), &script) {
            run(&mut s, sql).await;
        }
        let after = s.server_settings(Some(DB)).await.unwrap();
        let value = |scope: &str, name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(value(SCOPE_DATABASE, "keep").as_deref(), Some("365d"));
        assert_eq!(value(SCOPE_DATABASE, "buffer").as_deref(), Some("128"));
        assert_eq!(
            value(SCOPE_SERVER, "debugFlag").as_deref(),
            Some(other.as_str())
        );
    };
    let outcome = tokio::spawn(check).await;
    run(
        &mut admin,
        &format!("ALTER ALL DNODES 'debugFlag' '{debug_before}'"),
    )
    .await;
    run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// What the app's query tab runs of `script`: the statements joined with a
/// blank line, cut by the driver's splitter, one unit per statement (each
/// without its `;`).
fn tab_units(d: &dyn dbine_driver::Driver, script: &dbine_driver::SyncScript) -> Vec<String> {
    let text = script.statements.join("\n\n");
    let units = d.split_script(&text);
    assert_eq!(units.len(), script.statements.len(), "{text}");
    units.into_iter().map(|u| u.text).collect()
}
