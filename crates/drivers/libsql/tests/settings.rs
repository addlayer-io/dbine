//! "Comparar configuración" against a real libSQL server
//! (`DBINE_TEST_LIBSQL_URL`, optionally `DBINE_TEST_LIBSQL_TOKEN`), skipped
//! without it:
//!
//! ```sh
//! DBINE_TEST_LIBSQL_URL=http://localhost:25880 \
//!   cargo test -p dbine-driver-libsql --test settings -- --ignored
//! ```
//!
//! A server has one database, so the script's `user_version` is put back
//! in the same run, even when an assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_LIBSQL_URL").ok()?;
    let mut cfg = ConnectionConfig {
        driver: "libsql".into(),
        host: url,
        ..Default::default()
    };
    if let Ok(t) = std::env::var("DBINE_TEST_LIBSQL_TOKEN") {
        cfg.options.insert("auth_token".into(), t);
    }
    Some(cfg)
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

#[tokio::test]
#[ignore]
async fn libsql_settings() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_LIBSQL_URL not set; skipping");
        return;
    };
    let d = dbine_driver_libsql::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(Some("main")).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(
        got.edition
            .as_deref()
            .is_some_and(|e| e.starts_with("libSQL")),
        "{:?}",
        got.edition
    );
    let find = |scope: &str, name: &str| {
        got.settings
            .iter()
            .find(|x| x.scope == scope && x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{scope} {name} missing: {:?}", got.settings))
    };
    assert_eq!(
        find(SCOPE_DATABASE, "journal_mode").value.as_deref(),
        Some("WAL")
    );
    let page = find(SCOPE_DATABASE, "page_size");
    assert_eq!(page.unit.as_deref(), Some("B"));
    assert!(find(SCOPE_DATABASE, "encoding").read_only);
    assert!(find(SCOPE_SERVER, "foreign_keys").host_specific);
    assert!(got.extensions.iter().any(|e| e.kind == "option"));
    let before = find(SCOPE_DATABASE, "user_version").value.unwrap();
    let next = (before.parse::<i32>().unwrap() + 1).to_string();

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
                change(SCOPE_DATABASE, "user_version", &next),
                change(SCOPE_DATABASE, "page_size", "8192"),
                change(SCOPE_SERVER, "cache_size", "-4000"),
                change(SCOPE_SERVER, "defer_foreign_keys", "1"),
            ],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(
        script.statements,
        vec![
            format!("PRAGMA main.user_version = {next};"),
            "PRAGMA defer_foreign_keys = 1;".to_string(),
        ]
    );
    // What sqld refuses is left out with a warning.
    assert!(script
        .warnings
        .iter()
        .any(|w| w.contains("page_size, cache_size")));
    // On its own task, so a failed assertion still puts it back below.
    let expected = next.clone();
    let units = tab_units(d.as_ref(), &script);
    let result = async move {
        for sql in &units {
            run(&mut s, sql).await;
        }
        let after = s.server_settings(Some("main")).await.unwrap();
        let value = after
            .settings
            .iter()
            .find(|x| x.scope == SCOPE_DATABASE && x.name == "user_version")
            .and_then(|x| x.value.clone());
        assert_eq!(value.as_deref(), Some(expected.as_str()));
    };
    let outcome = tokio::spawn(result).await;
    let mut s = d.connect(&cfg, None).await.unwrap();
    run(&mut s, &format!("PRAGMA main.user_version = {before}")).await;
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
