//! "Comparar configuración" on a temporary database file (DuckDB is
//! embedded, so no server or env var is needed): read the instance's
//! settings and extensions, run the script that changes some of them, and
//! read them back. The instance is the test's own (its file), so its
//! `SET GLOBAL`s touch nothing else.

use dbine_driver::settings::{
    ExtensionChange, SettingChange, SettingsChanges, EXTENSION_INSTALL, SCOPE_DATABASE,
    SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, QueryOutcome};

#[tokio::test]
async fn duckdb_settings() {
    let path =
        std::env::temp_dir().join(format!("dbine-duck-settings-{}.duckdb", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_duckdb::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: path.to_string_lossy().into(),
        ..Default::default()
    };
    let result = async {
        let mut s = d.connect(&cfg, None).await.unwrap();
        let mut out = QueryOutcome::default();
        s.execute("SET GLOBAL http_proxy_password = 'hunter2'", 10, &mut out)
            .await
            .unwrap();
        let db = s.list_databases().await.unwrap().remove(0);
        let got = s.server_settings(Some(&db)).await.unwrap();
        assert!(got.version.starts_with('v'), "{}", got.version);
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{scope} {name} missing"))
        };
        let threads = find(SCOPE_SERVER, "threads");
        assert_eq!(threads.kind.as_deref(), Some("integer"));
        assert_eq!(threads.restart, Some(false));
        assert!(threads.description.is_some());
        assert!(!threads.read_only && !threads.host_specific);
        assert_eq!(
            find(SCOPE_SERVER, "preserve_insertion_order")
                .kind
                .as_deref(),
            Some("bool")
        );
        assert_eq!(find(SCOPE_SERVER, "access_mode").restart, Some(true));
        assert!(find(SCOPE_SERVER, "standard_vector_size").read_only);
        assert!(find(SCOPE_SERVER, "temp_directory").host_specific);
        // Per connection (LOCAL): this session's, not the instance's.
        assert!(find(SCOPE_SERVER, "schema").host_specific);
        let pw = find(SCOPE_SERVER, "http_proxy_password");
        assert_eq!(pw.value, None);
        assert_eq!(
            pw.hash.as_deref(),
            Some(dbine_driver::settings::seal_value("hunter2").as_str())
        );
        assert_eq!(
            find(SCOPE_DATABASE, "type").value.as_deref(),
            Some("duckdb")
        );
        assert!(find(SCOPE_DATABASE, "encrypted").read_only);
        let json = got
            .extensions
            .iter()
            .find(|e| e.name == "json")
            .expect("json extension");
        assert_eq!(json.status.as_deref(), Some("BUILT-IN"));
        assert!(json.version.is_some());

        // The script, run as the app's query tab would.
        let change = |name: &str, value: Option<&str>| SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        };
        let script = d
            .settings_script(&SettingsChanges {
                database: Some(db.clone()),
                settings: vec![
                    change("threads", Some("3")),
                    change("preserve_insertion_order", Some("false")),
                    change("default_order", Some("DESCENDING")),
                    change("http_proxy_password", None),
                ],
                // Built in: INSTALL and LOAD succeed without a download.
                extensions: vec![ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "json".into(),
                    kind: "extension".into(),
                    version: None,
                    action: EXTENSION_INSTALL.into(),
                }],
            })
            .unwrap();
        for sql in &tab_units(d.as_ref(), &script) {
            let mut out = QueryOutcome::default();
            s.execute(sql, 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        // Another connection to the same instance sees the GLOBAL ones.
        let mut s2 = d.connect(&cfg, None).await.unwrap();
        let after = s2.server_settings(None).await.unwrap();
        let value = |name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.scope == SCOPE_SERVER && x.name == name)
                .and_then(|x| x.value.clone().or(x.hash.clone()))
        };
        assert_eq!(value("threads").as_deref(), Some("3"));
        assert_eq!(value("preserve_insertion_order").as_deref(), Some("false"));
        // DuckDB writes it back its own way (`DESC`).
        assert!(value("default_order").is_some_and(|v| v.starts_with("DESC")));
        assert_eq!(
            value("http_proxy_password").as_deref(),
            Some(dbine_driver::settings::seal_value("").as_str())
        );
        assert!(!after.settings.iter().any(|x| x.scope == SCOPE_DATABASE));
    };
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("duckdb.wal"));
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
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
