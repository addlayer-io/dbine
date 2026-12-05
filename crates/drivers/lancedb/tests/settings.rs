//! "Comparar configuración" against a real LanceDB database: the
//! connection's options, the libraries, each table's configuration and
//! format, and the script that gives two tables other configuration, run
//! and read back. Like the other tests of this crate, it makes its own
//! directory under the system's temp dir and removes it at the end
//! (tempfile), so it runs everywhere, no server needed.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Error, QueryOutcome, Session};

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

fn value(got: &dbine_driver::settings::ServerSettings, scope: &str, name: &str) -> Option<String> {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .and_then(|x| x.value.clone())
}

#[tokio::test]
async fn the_connection_and_its_tables() {
    let d = dbine_driver_lancedb::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    cfg.options.insert(
        "storage_options".into(),
        "new_table_enable_stable_row_ids=true".into(),
    );
    let mut s = d.connect(&cfg, None).await.unwrap();
    for t in ["docs", "other"] {
        run(
            &mut s,
            &format!("CREATE TABLE {t} (id BIGINT NOT NULL, vec FLOAT[3])"),
        )
        .await
        .unwrap();
    }
    run(
        &mut s,
        "ALTER TABLE docs SET CONFIG ('lance.auto_cleanup.interval' = '7', 'dbine.k' = 'a')",
    )
    .await
    .unwrap();

    // Only the server's without a database.
    let server = s.server_settings(None).await.unwrap();
    assert!(server.settings.iter().all(|x| x.scope == SCOPE_SERVER));
    assert!(!server.version.is_empty());
    assert_eq!(
        server.edition.as_deref(),
        Some("LanceDB OSS (carpeta local)")
    );
    let libs: Vec<_> = server.extensions.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(libs, ["datafusion", "lance"]);
    let rows = server
        .settings
        .iter()
        .find(|x| x.name == "new_table_enable_stable_row_ids")
        .unwrap();
    assert_eq!(rows.value.as_deref(), Some("true"));
    assert_eq!(rows.source.as_deref(), Some("connection"));
    assert_eq!(
        value(&server, SCOPE_SERVER, "new_table_data_storage_version"),
        server
            .settings
            .iter()
            .find(|x| x.name == "new_table_data_storage_version")
            .and_then(|x| x.default.clone())
    );

    let got = s.server_settings(Some("default")).await.unwrap();
    let format = got
        .settings
        .iter()
        .find(|x| x.name == "docs/format")
        .expect("docs/format");
    assert!(format.read_only && format.scope == SCOPE_DATABASE);
    assert!(format.value.as_deref().is_some_and(|v| v.starts_with('2')));
    assert_eq!(
        value(&got, SCOPE_DATABASE, "docs/lance.auto_cleanup.interval").as_deref(),
        Some("7")
    );
    assert_eq!(
        value(&got, SCOPE_DATABASE, "docs/dbine.k").as_deref(),
        Some("a")
    );
    assert!(got.notes.iter().any(|n| n.contains("embebida")));

    // The script, run as the app's query tab would.
    let change = |name: &str, v: Option<&str>| SettingChange {
        scope: SCOPE_DATABASE.into(),
        name: name.into(),
        value: v.map(str::to_string),
        unit: None,
        restart: Some(false),
    };
    let script = d
        .settings_script(&SettingsChanges {
            database: Some("default".into()),
            settings: vec![
                change("other/lance.auto_cleanup.interval", Some("9")),
                change("docs/dbine.k", None),
                change("docs/dbine.new", Some("b")),
            ],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(script.statements.len(), 3);
    assert!(script.warnings.is_empty());
    for text in &script.statements {
        run(&mut s, text)
            .await
            .unwrap_or_else(|e| panic!("{text}: {e}"));
    }
    let after = s.server_settings(Some("default")).await.unwrap();
    assert_eq!(
        value(&after, SCOPE_DATABASE, "other/lance.auto_cleanup.interval").as_deref(),
        Some("9")
    );
    assert_eq!(value(&after, SCOPE_DATABASE, "docs/dbine.k"), None);
    assert_eq!(
        value(&after, SCOPE_DATABASE, "docs/dbine.new").as_deref(),
        Some("b")
    );
    assert_eq!(
        value(&after, SCOPE_DATABASE, "docs/lance.auto_cleanup.interval").as_deref(),
        Some("7")
    );
    drop(s);
    dir.close().unwrap();
}
