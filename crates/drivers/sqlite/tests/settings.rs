//! "Comparar configuración" on a real file (no server needed, so it runs
//! by default): read the PRAGMAs, the build's options and modules, run the
//! script that changes the file's settings and a connection one, and read
//! them back.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome};

#[tokio::test]
async fn sqlite_settings() {
    let path =
        std::env::temp_dir().join(format!("dbine-sqlite-settings-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_sqlite::drivers().pop().unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.display().to_string(),
        ..Default::default()
    };
    // Deletes the file and its WAL even when an assertion fails.
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for ext in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{ext}", self.0));
            }
        }
    }
    let _cleanup = Cleanup(path.display().to_string());
    {
        let mut s = d.connect(&cfg, None).await.unwrap();
        let mut out = QueryOutcome::default();
        s.execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a');",
            10,
            &mut out,
        )
        .await
        .unwrap();
        let got = s.server_settings(Some("main")).await.unwrap();
        assert!(got.version.starts_with("3."), "{}", got.version);
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{scope} {name} missing"))
        };
        let page = find(SCOPE_DATABASE, "page_size");
        assert_eq!(page.unit.as_deref(), Some("B"));
        assert_eq!(page.kind.as_deref(), Some("integer"));
        assert!(!page.read_only);
        assert_eq!(
            find(SCOPE_DATABASE, "journal_mode").value.as_deref(),
            Some("DELETE")
        );
        assert!(find(SCOPE_DATABASE, "encoding").read_only);
        // DBine's connection turns it on: not the file's.
        let fk = find(SCOPE_SERVER, "foreign_keys");
        assert_eq!(fk.value.as_deref(), Some("1"));
        assert!(fk.host_specific);
        assert_eq!(
            find(SCOPE_SERVER, "busy_timeout").unit.as_deref(),
            Some("ms")
        );
        assert_eq!(
            find(SCOPE_SERVER, "synchronous").kind.as_deref(),
            Some("enum")
        );
        // The build: options with a value are read-only settings, flags
        // are options.
        assert!(got
            .settings
            .iter()
            .any(|x| x.read_only && x.source.as_deref() == Some("compile_options")));
        assert!(got.extensions.iter().any(|e| e.kind == "option"));
        assert!(got
            .extensions
            .iter()
            .any(|e| e.kind == "module" && e.name == "fts5"));

        let change = |scope: &str, name: &str, value: &str| SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: Some(value.into()),
            unit: None,
            restart: Some(false),
        };
        let script = d
            .settings_script(&SettingsChanges {
                database: Some("main".into()),
                settings: vec![
                    change(SCOPE_DATABASE, "journal_mode", "WAL"),
                    change(SCOPE_DATABASE, "page_size", "8192"),
                    change(SCOPE_DATABASE, "auto_vacuum", "INCREMENTAL"),
                    change(SCOPE_DATABASE, "user_version", "3"),
                    change(SCOPE_DATABASE, "application_id", "42"),
                    change(SCOPE_SERVER, "synchronous", "NORMAL"),
                ],
                extensions: vec![],
            })
            .unwrap();
        for sql in &tab_units(d.as_ref(), &script) {
            let mut out = QueryOutcome::default();
            s.execute(sql, 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let after = s.server_settings(Some("main")).await.unwrap();
        let value = |scope: &str, name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(
            value(SCOPE_DATABASE, "journal_mode").as_deref(),
            Some("WAL")
        );
        assert_eq!(value(SCOPE_DATABASE, "page_size").as_deref(), Some("8192"));
        assert_eq!(
            value(SCOPE_DATABASE, "auto_vacuum").as_deref(),
            Some("INCREMENTAL")
        );
        assert_eq!(value(SCOPE_DATABASE, "user_version").as_deref(), Some("3"));
        assert_eq!(
            value(SCOPE_DATABASE, "application_id").as_deref(),
            Some("42")
        );
        assert_eq!(
            value(SCOPE_SERVER, "synchronous").as_deref(),
            Some("NORMAL")
        );
        drop(s);
        // The file's settings stay; the connection's don't.
        let mut s = d.connect(&cfg, None).await.unwrap();
        let again = s.server_settings(None).await.unwrap();
        let value = |scope: &str, name: &str| {
            again
                .settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(value(SCOPE_DATABASE, "page_size").as_deref(), Some("8192"));
        assert_eq!(
            value(SCOPE_DATABASE, "journal_mode").as_deref(),
            Some("WAL")
        );
        assert_ne!(
            value(SCOPE_SERVER, "synchronous").as_deref(),
            Some("NORMAL")
        );

        // A value from another server that would open a comment (`1--`)
        // goes quoted: it doesn't swallow the `;` and the next statement
        // still runs on its own.
        let script = d
            .settings_script(&SettingsChanges {
                database: Some("main".into()),
                settings: vec![
                    change(SCOPE_DATABASE, "user_version", "1--"),
                    change(SCOPE_DATABASE, "application_id", "77"),
                ],
                extensions: vec![],
            })
            .unwrap();
        let units = tab_units(d.as_ref(), &script);
        assert_eq!(units.len(), 2, "{script:?}");
        for sql in &units {
            let mut out = QueryOutcome::default();
            s.execute(sql, 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert!(out.error.is_none(), "{sql}: {:?}", out.error);
        }
        let last = s.server_settings(Some("main")).await.unwrap();
        assert_eq!(
            last.settings
                .iter()
                .find(|x| x.scope == SCOPE_DATABASE && x.name == "application_id")
                .and_then(|x| x.value.as_deref()),
            Some("77")
        );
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
