//! "Comparar configuración" against a real Snowflake account (there's no
//! emulator), skipped without one: read the account's and a temp
//! database's parameters, then run the script that gives the database
//! other values and read them back. `ALTER ACCOUNT` isn't run (the
//! account is shared): its statements are unit-tested. The role needs
//! CREATE DATABASE:
//!
//! ```sh
//! DBINE_TEST_SNOWFLAKE_ACCOUNT=miorg-micuenta DBINE_TEST_SNOWFLAKE_USER=JDOE DBINE_TEST_SNOWFLAKE_TOKEN=<PAT> \
//! DBINE_TEST_SNOWFLAKE_WAREHOUSE=COMPUTE_WH \
//!   cargo test -p dbine-driver-snowflake --test settings -- --ignored --nocapture
//! ```

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Setting};
use std::collections::BTreeMap;

const DB: &str = "DBINE_SETTINGS";

fn config() -> Option<ConnectionConfig> {
    let var = |k: &str| {
        std::env::var(format!("DBINE_TEST_SNOWFLAKE_{k}"))
            .ok()
            .filter(|v| !v.is_empty())
    };
    let mut options = BTreeMap::from([
        ("account".to_string(), var("ACCOUNT")?),
        ("token".to_string(), var("TOKEN")?),
    ]);
    if let Some(w) = var("WAREHOUSE") {
        options.insert("warehouse".into(), w);
    }
    Some(ConnectionConfig {
        driver: "snowflake".into(),
        username: var("USER"),
        options: options.into_iter().collect(),
        ..Default::default()
    })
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
async fn snowflake() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_SNOWFLAKE_* not set: skipped");
        return;
    };
    let d = dbine_driver_snowflake::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.unwrap();

    let (d2, cfg2) = (d.clone(), cfg.clone());
    // On its own task, so a failed assertion still reaches the cleanup.
    let result = tokio::spawn(async move {
        let (d, cfg) = (d2, cfg2);
        let mut s = d.connect(&cfg, Some(DB)).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        eprintln!("{} {:?} {:?}", got.version, got.edition, got.notes);
        assert!(!got.version.is_empty());
        let timeout = find(&got, SCOPE_SERVER, "STATEMENT_TIMEOUT_IN_SECONDS");
        assert_eq!(timeout.unit.as_deref(), Some("s"));
        assert_eq!(timeout.kind.as_deref(), Some("integer"));
        assert!(timeout.default.is_some());
        assert!(timeout.description.is_some());
        assert_eq!(
            find(&got, SCOPE_SERVER, "QUOTED_IDENTIFIERS_IGNORE_CASE")
                .kind
                .as_deref(),
            Some("bool")
        );
        let retention = find(&got, SCOPE_DATABASE, "DATA_RETENTION_TIME_IN_DAYS");
        assert_eq!(retention.unit.as_deref(), Some("d"));

        let change = |name: &str, value: Option<&str>| SettingChange {
            scope: SCOPE_DATABASE.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        };
        let script = d
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    change("DATA_RETENTION_TIME_IN_DAYS", Some("0")),
                    change("DEFAULT_DDL_COLLATION", Some("en-ci")),
                ],
                extensions: vec![],
            })
            .unwrap();
        let mut out = QueryOutcome::default();
        for sql in &tab_units(d.as_ref(), &script) {
            s.execute(sql, 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let after = s.server_settings(Some(DB)).await.unwrap();
        let db = |name: &str| find(&after, SCOPE_DATABASE, name);
        assert_eq!(
            db("DATA_RETENTION_TIME_IN_DAYS").value.as_deref(),
            Some("0")
        );
        assert_eq!(
            db("DEFAULT_DDL_COLLATION").source.as_deref(),
            Some("DATABASE")
        );
        assert_eq!(db("DEFAULT_DDL_COLLATION").value.as_deref(), Some("en-ci"));
    });
    let outcome = result.await;
    admin.drop_database(DB).await.unwrap();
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
