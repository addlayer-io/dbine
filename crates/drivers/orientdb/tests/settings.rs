//! "Comparar configuración" against a real server
//! (`DBINE_TEST_ORIENTDB_URL`, `user:pass@host:port`, a server user such as
//! root), skipped without it:
//!
//! ```sh
//! DBINE_TEST_ORIENTDB_URL=root:dbine-test-pass@localhost:22480 \
//!   cargo test -p dbine-driver-orientdb --test settings -- --ignored
//! ```
//!
//! Reads the global configuration and the attributes of a database of its
//! own (`dbine_settings`), runs the script that changes some of them and
//! reads them back; the database is dropped also when an assertion fails.
//! The global configuration has no SQL: its warnings are unit-tested.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Setting};

const DB: &str = "dbine_settings";

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_ORIENTDB_URL").ok()?;
    let (auth, hp) = url.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (host, port) = hp.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "orientdb".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    })
}

fn driver() -> std::sync::Arc<dyn dbine_driver::Driver> {
    dbine_driver_orientdb::drivers()
        .into_iter()
        .find(|d| d.info().id == "orientdb")
        .unwrap()
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn orientdb() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORIENTDB_URL not set: skipped");
        return;
    };
    let mut admin = driver().connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.unwrap();
    let outcome = tokio::spawn(body(cfg.clone())).await;
    let _ = admin.drop_database(DB).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn body(cfg: ConnectionConfig) {
    let d = driver();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, Some(DB)).await.unwrap();
    let got = s.server_settings(Some(DB)).await.unwrap();
    assert!(got.version.starts_with(|c: char| c.is_ascii_digit()));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let timeout = find(&got, SCOPE_SERVER, "command.timeout");
    assert_eq!(timeout.unit.as_deref(), Some("ms"));
    assert_eq!(timeout.kind.as_deref(), Some("integer"));
    assert_eq!(timeout.restart, Some(false));
    assert!(timeout.description.is_some());
    assert!(timeout.default.is_some());
    let key = find(&got, SCOPE_SERVER, "storage.encryptionKey");
    assert_eq!(key.value, None);
    assert_eq!(key.hash.as_deref().map(str::len), Some(64));
    assert_eq!(key.restart, Some(true));
    assert!(find(&got, SCOPE_SERVER, "storage.wal.path").host_specific);
    assert_eq!(
        find(&got, SCOPE_DATABASE, "validation").value.as_deref(),
        Some("true")
    );
    assert_eq!(
        find(&got, SCOPE_DATABASE, "strict_sql").kind.as_deref(),
        Some("bool")
    );
    assert!(find(&got, SCOPE_DATABASE, "timezone").value.is_some());

    let change = |name: &str, value: &str| SettingChange {
        scope: SCOPE_DATABASE.into(),
        name: name.into(),
        value: Some(value.into()),
        unit: None,
        restart: Some(false),
    };
    let script = d
        .settings_script(&SettingsChanges {
            database: Some(DB.into()),
            settings: vec![
                change("timezone", "America/Argentina/Buenos_Aires"),
                change("minimum_clusters", "2"),
                change("validation", "false"),
                change("custom:dbineNota", "it's ok"),
            ],
            extensions: vec![],
        })
        .unwrap();
    for st in &tab_units(d.as_ref(), &script) {
        let mut out = QueryOutcome::default();
        s.execute(st, 10, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{st}: {e}"));
    }
    let after = s.server_settings(Some(DB)).await.unwrap();
    let db = |name: &str| find(&after, SCOPE_DATABASE, name).value;
    assert_eq!(
        db("timezone").as_deref(),
        Some("America/Argentina/Buenos_Aires")
    );
    assert_eq!(db("minimum_clusters").as_deref(), Some("2"));
    assert_eq!(db("validation").as_deref(), Some("false"));
    assert_eq!(db("custom:dbineNota").as_deref(), Some("it's ok"));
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
