//! "Comparar configuración" against real servers: read the profile's, the
//! configuration file's and a temp database's settings, then run the
//! profile script on a temp settings profile and read it back as a user of
//! that profile. Each test is skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//! DBINE_TEST_CLICKHOUSE_22_URL=http://dbine:dbine@localhost:25124 \
//! DBINE_TEST_TIMEPLUS_URL=http://localhost:25119 \
//!   cargo test -p dbine-driver-clickhouse --test settings -- --ignored --test-threads=1
//! ```
//!
//! The script's profile is `default`, defined in the test servers'
//! users.xml (read-only for SQL): its statements run here on a temp profile
//! instead. `ALTER DATABASE … MODIFY SETTING` needs a MaterializedPostgreSQL
//! or DataLakeCatalog database (another server): unit-tested only.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, ServerSettings, Session, Setting};
use std::sync::Arc;

const DB: &str = "dbine_settings";
const PROFILE: &str = "dbine_settings_p";
const USER: &str = "dbine_settings_u";
const USER_PASSWORD: &str = "dbine_Settings_1";

fn cfg(env: &str, id: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(env).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn quiet(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    let _ = s.execute(sql, 10, &mut out).await;
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

fn unique(got: &ServerSettings) {
    let mut keys: Vec<(&str, &str)> = got
        .settings
        .iter()
        .map(|s| (s.scope.as_str(), s.name.as_str()))
        .collect();
    let n = keys.len();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), n, "a setting is reported twice");
}

#[tokio::test]
#[ignore]
async fn clickhouse() {
    let Some(admin_cfg) = cfg("DBINE_TEST_CLICKHOUSE_URL", "clickhouse") else {
        eprintln!("DBINE_TEST_CLICKHOUSE_URL not set: skipped");
        return;
    };
    let d = driver("clickhouse");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&admin_cfg, None).await.unwrap();
    let cleanup = [
        format!("DROP USER IF EXISTS {USER}"),
        format!("DROP SETTINGS PROFILE IF EXISTS {PROFILE}"),
        format!("DROP DATABASE IF EXISTS {DB}"),
    ];
    for sql in &cleanup {
        quiet(&mut admin, sql).await;
    }
    run(&mut admin, &format!("CREATE DATABASE {DB}")).await;
    run(
        &mut admin,
        &format!("CREATE SETTINGS PROFILE {PROFILE} SETTINGS max_block_size = 1000"),
    )
    .await;
    run(
        &mut admin,
        &format!(
            "CREATE USER {USER} IDENTIFIED WITH sha256_password BY '{USER_PASSWORD}' \
             SETTINGS PROFILE {PROFILE}"
        ),
    )
    .await;

    let result = async {
        let mut s = d.connect(&admin_cfg, Some(DB)).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(!got.version.is_empty());
        assert_eq!(got.edition, None);
        unique(&got);
        // The profile's settings.
        let mem = find(&got, SCOPE_SERVER, "max_memory_usage");
        assert_eq!(mem.kind.as_deref(), Some("integer"));
        assert_eq!(mem.restart, Some(false));
        assert!(mem.description.is_some());
        assert!(mem.default.is_some());
        let timeout = find(&got, SCOPE_SERVER, "receive_timeout");
        assert_eq!(timeout.unit.as_deref(), Some("s"));
        assert_eq!(
            find(&got, SCOPE_SERVER, "max_threads").value.as_deref(),
            Some("auto")
        );
        assert_eq!(
            find(&got, SCOPE_SERVER, "load_balancing").kind.as_deref(),
            Some("enum")
        );
        // Set by DBine's requests, not by the server.
        let format = find(&got, SCOPE_SERVER, "default_format");
        assert!(format.host_specific);
        assert_eq!(format.source.as_deref(), Some("client"));
        // A credential is sealed.
        let cred = find(&got, SCOPE_SERVER, "ai_function_text_default_credentials");
        assert_eq!(cred.value, None);
        assert_eq!(cred.hash.as_deref().map(str::len), Some(64));
        // The configuration file's.
        let queries = find(&got, SCOPE_SERVER, "config.max_concurrent_queries");
        assert_eq!(queries.restart, Some(false));
        assert_eq!(queries.kind.as_deref(), Some("integer"));
        assert_eq!(
            find(&got, SCOPE_SERVER, "config.keep_alive_timeout").restart,
            Some(true)
        );
        assert!(find(&got, SCOPE_SERVER, "config.path").host_specific);
        assert!(find(&got, SCOPE_SERVER, "config.tmp_path").host_specific);
        assert!(!find(&got, SCOPE_SERVER, "config.logger.level").host_specific);
        let parts = find(
            &got,
            SCOPE_SERVER,
            "config.merge_tree.parts_to_throw_insert",
        );
        assert_eq!(parts.kind.as_deref(), Some("integer"));
        // Settings of both kinds share names: the profile's obsolete copy
        // is left out.
        assert!(got
            .settings
            .iter()
            .all(|x| x.name != "background_pool_size"));
        // The database's.
        let engine = find(&got, SCOPE_DATABASE, "engine");
        assert_eq!(engine.value.as_deref(), Some("Atomic"));
        assert!(engine.read_only);
        assert!(got.extensions.is_empty());
        drop(s);

        // Read-only mode: `readonly` is DBine's.
        let mut ro_cfg = admin_cfg.clone();
        ro_cfg.read_only = true;
        let mut ro = d.connect(&ro_cfg, None).await.unwrap();
        let got = ro.server_settings(None).await.unwrap();
        let readonly = find(&got, SCOPE_SERVER, "readonly");
        assert!(readonly.host_specific);
        assert_eq!(readonly.value.as_deref(), Some("1"));
        drop(ro);

        // The profile script, run on the temp profile.
        let change = |name: &str, value: Option<&str>| SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        };
        let script = d
            .settings_script(&SettingsChanges {
                database: None,
                settings: vec![
                    change("max_threads", Some("3")),
                    change("log_comment", Some("dbine's")),
                    change("max_block_size", None),
                    change("config.max_concurrent_queries", Some("150")),
                ],
                extensions: vec![],
            })
            .unwrap();
        assert_eq!(script.statements.len(), 2, "{:?}", script.statements);
        assert!(script
            .warnings
            .iter()
            .any(|w| w.contains("<max_concurrent_queries>150</max_concurrent_queries>")));
        let mut s = d.connect(&admin_cfg, None).await.unwrap();
        for sql in &tab_units(d.as_ref(), &script) {
            run(&mut s, &sql.replace("`default`", PROFILE)).await;
        }
        drop(s);
        let mut user_cfg = admin_cfg.clone();
        user_cfg.username = Some(USER.into());
        user_cfg.password = Some(USER_PASSWORD.into());
        let mut u = d.connect(&user_cfg, None).await.unwrap();
        let after = u.server_settings(None).await.unwrap();
        // Without a grant on system.server_settings: a note, not an error.
        assert!(
            after
                .notes
                .iter()
                .any(|n| n.contains("system.server_settings")),
            "{:?}",
            after.notes
        );
        let threads = find(&after, SCOPE_SERVER, "max_threads");
        assert_eq!(threads.value.as_deref(), Some("3"));
        assert_eq!(threads.source.as_deref(), Some("settings profile"));
        assert_eq!(
            find(&after, SCOPE_SERVER, "log_comment").value.as_deref(),
            Some("dbine's")
        );
        let block = find(&after, SCOPE_SERVER, "max_block_size");
        assert_eq!(block.source.as_deref(), Some("default"));
        drop(u);
    };
    // Clean up even when an assertion fails.
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    for sql in &cleanup {
        run(&mut admin, sql).await;
    }
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

/// 22.8 has no `system.server_settings`: a note, and the profile's
/// settings (no `default` column, no tiers).
#[tokio::test]
#[ignore]
async fn clickhouse_22() {
    let Some(c) = cfg("DBINE_TEST_CLICKHOUSE_22_URL", "clickhouse") else {
        eprintln!("DBINE_TEST_CLICKHOUSE_22_URL not set: skipped");
        return;
    };
    let mut s = driver("clickhouse").connect(&c, None).await.unwrap();
    let got = s.server_settings(Some("default")).await.unwrap();
    assert!(got.version.starts_with("22."), "{}", got.version);
    unique(&got);
    assert!(got
        .notes
        .iter()
        .any(|n| n.contains("system.server_settings")));
    let mem = find(&got, SCOPE_SERVER, "max_memory_usage");
    assert_eq!(mem.kind.as_deref(), Some("integer"));
    assert!(find(
        &got,
        SCOPE_SERVER,
        "config.merge_tree.parts_to_throw_insert"
    )
    .value
    .is_some());
    assert_eq!(
        find(&got, SCOPE_DATABASE, "engine").value.as_deref(),
        Some("Atomic")
    );
}

#[tokio::test]
#[ignore]
async fn timeplus() {
    let Some(c) = cfg("DBINE_TEST_TIMEPLUS_URL", "timeplus") else {
        eprintln!("DBINE_TEST_TIMEPLUS_URL not set: skipped");
        return;
    };
    let d = driver("timeplus");
    assert!(d.capabilities().server_settings);
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(Some("default")).await.unwrap();
    assert!(!got.version.is_empty());
    assert_eq!(got.edition.as_deref(), Some("Timeplus Proton"));
    unique(&got);
    let block = find(&got, SCOPE_SERVER, "max_block_size");
    assert_eq!(block.kind.as_deref(), Some("integer"));
    assert!(
        find(&got, SCOPE_SERVER, "kafka_schema_registry_credentials")
            .hash
            .is_some()
    );
    assert!(got.settings.iter().any(|x| x.name.starts_with("config.")));
    // Proton has no MergeTree settings table: nothing, and no note.
    assert!(!got
        .settings
        .iter()
        .any(|x| x.name.starts_with("config.merge_tree.")));
    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![SettingChange {
                scope: SCOPE_SERVER.into(),
                name: "max_threads".into(),
                value: Some("4".into()),
                unit: None,
                restart: Some(false),
            }],
            extensions: vec![],
        })
        .unwrap();
    assert!(script.statements.is_empty());
    assert!(script.warnings.iter().any(|w| w.contains("users.d/")));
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
