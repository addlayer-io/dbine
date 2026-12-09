//! "Comparar configuración", skipped without `DBINE_TEST_SPANNER_URL`.
//! Against the Cloud Spanner emulator's REST gateway:
//!
//! ```sh
//! docker run -d --name dbine-test-spanner -p 25303:9020 gcr.io/cloud-spanner-emulator/emulator
//! DBINE_TEST_SPANNER_URL=http://localhost:25303 \
//!   cargo test -p dbine-driver-spanner --test settings -- --ignored --nocapture
//! ```
//!
//! The instance and the database's options are read; the script that
//! gives a temporary database other options runs and they're read back,
//! from the session's catalog and from another session (the DDL). The
//! emulator has no editions, autoscaler nor drop protection.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Setting};
use serde_json::json;

const DB: &str = "dbine_settings";

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn spanner_settings() {
    let Ok(url) = std::env::var("DBINE_TEST_SPANNER_URL") else {
        eprintln!("DBINE_TEST_SPANNER_URL not set; skipping");
        return;
    };
    let http = reqwest::Client::new();
    let _ = http
        .post(format!("{url}/v1/projects/test/instances"))
        .json(&json!({ "instanceId": "i1", "instance": { "config": "projects/test/instanceConfigs/emulator-config", "displayName": "i1", "nodeCount": 1 } }))
        .send()
        .await;
    let _ = http
        .post(format!("{url}/v1/projects/test/instances/i1/databases"))
        .json(&json!({ "createStatement": "CREATE DATABASE `db1`" }))
        .send()
        .await;

    let mut cfg = ConnectionConfig {
        driver: "spanner".into(),
        database: "db1".into(),
        ..Default::default()
    };
    for (k, v) in [
        ("project_id", "test"),
        ("instance", "i1"),
        ("endpoint_url", url.as_str()),
    ] {
        cfg.options.insert(k.into(), v.into());
    }
    let d = dbine_driver_spanner::drivers().pop().unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.unwrap();

    // Its own task, so the database is dropped even when an assertion fails.
    let (d2, cfg2) = (d.clone(), cfg.clone());
    let result = tokio::spawn(async move {
        let (d, cfg) = (d2, cfg2);
        let mut s = d.connect(&cfg, Some(DB)).await.unwrap();
        let mut other = d.connect(&cfg, None).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        assert!(got.extensions.is_empty());
        assert_eq!(got.edition.as_deref(), Some("emulador"));
        let config = find(&got, SCOPE_SERVER, "config");
        assert_eq!(config.value.as_deref(), Some("emulator-config"));
        assert!(config.read_only);
        let nodes = find(&got, SCOPE_SERVER, "node_count");
        assert_eq!(nodes.value.as_deref(), Some("1"));
        assert_eq!(nodes.kind.as_deref(), Some("integer"));
        let retention = find(&got, SCOPE_DATABASE, "version_retention_period");
        assert_eq!(retention.value.as_deref(), Some("1h"));
        assert_eq!(retention.source.as_deref(), Some("default"));
        assert_eq!(
            find(&got, SCOPE_DATABASE, "database_dialect")
                .value
                .as_deref(),
            Some("GOOGLE_STANDARD_SQL")
        );
        assert!(find(&got, SCOPE_DATABASE, "database_dialect").read_only);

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
                    change("version_retention_period", "3d"),
                    change("default_time_zone", "Europe/Madrid"),
                ],
                extensions: vec![],
            })
            .unwrap();
        assert_eq!(script.statements.len(), 1, "{script:?}");
        let mut out = QueryOutcome::default();
        s.execute(&tab_units(d.as_ref(), &script)[0], 10, &mut out)
            .await
            .unwrap();
        assert!(out.error.is_none(), "{:?}", out.error);

        // From the session's catalog, and from another database's session
        // (the DDL).
        for session in [&mut s, &mut other] {
            let after = session.server_settings(Some(DB)).await.unwrap();
            let retention = find(&after, SCOPE_DATABASE, "version_retention_period");
            assert_eq!(retention.value.as_deref(), Some("3d"));
            assert_eq!(retention.source.as_deref(), Some("ALTER DATABASE"));
            assert_eq!(
                find(&after, SCOPE_DATABASE, "default_time_zone")
                    .value
                    .as_deref(),
                Some("Europe/Madrid")
            );
        }

        // An option the driver doesn't know is written as a GoogleSQL
        // string, a backslash before `\` and `'`: a value with a quote and
        // a trailing backslash stays one statement that parses (the
        // emulator may still refuse the option itself), and the escapes
        // read back as the value.
        let hostile = "it's; DROP TABLE t; --\\";
        let script = d
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings: vec![change("read_lease_regions", hostile)],
                extensions: vec![],
            })
            .unwrap();
        let units = tab_units(d.as_ref(), &script);
        assert_eq!(units.len(), 1, "{script:?}");
        let mut out = QueryOutcome::default();
        let error = match s.execute(&units[0], 10, &mut out).await {
            Err(e) => e.to_string(),
            Ok(_) => out.error.unwrap_or_default(),
        };
        eprintln!("unknown option: {error}");
        assert!(!error.to_lowercase().contains("syntax error"), "{error}");
        let literal = units[0]
            .split_once("read_lease_regions = ")
            .unwrap()
            .1
            .trim_end_matches(')');
        let mut out = QueryOutcome::default();
        s.execute(&format!("SELECT {literal} AS v"), 10, &mut out)
            .await
            .unwrap();
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.results[0].rows[0], vec![json!(hostile)]);
    })
    .await;
    admin.drop_database(DB).await.unwrap();
    if let Err(e) = result {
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
