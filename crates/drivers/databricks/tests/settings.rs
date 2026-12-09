//! "Comparar configuración" against a real Databricks SQL warehouse (there's
//! no container for it), skipped without one: read the warehouse, the SQL
//! parameters, the workspace's SQL configuration (a note unless the user is
//! a workspace admin) and a temp catalog, then run the script that changes
//! the catalog's predictive optimization and read it back. The warehouse
//! and the workspace aren't changed (they're shared): their warnings are
//! unit-tested. The temp catalog is dropped even when an assertion fails.
//! The user needs CREATE CATALOG on the metastore:
//!
//! ```sh
//! DBINE_TEST_DATABRICKS_HOST=dbc-….cloud.databricks.com \
//! DBINE_TEST_DATABRICKS_WAREHOUSE=abcdef1234567890 \
//! DBINE_TEST_DATABRICKS_TOKEN=dapi… DBINE_TEST_DATABRICKS_CATALOG=main \
//!   cargo test -p dbine-driver-databricks --test settings -- --ignored --nocapture
//! ```

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Setting};

const CATALOG: &str = "dbine_settings";

fn env(k: &str) -> Option<String> {
    std::env::var(format!("DBINE_TEST_DATABRICKS_{k}"))
        .ok()
        .filter(|v| !v.is_empty())
}

fn cfg() -> Option<ConnectionConfig> {
    let mut c = ConnectionConfig {
        driver: "databricks".into(),
        host: env("HOST")?,
        database: env("CATALOG")?,
        ..Default::default()
    };
    c.options.insert("warehouse".into(), env("WAREHOUSE")?);
    c.options.insert("token".into(), env("TOKEN")?);
    Some(c)
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Option<Setting> {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn databricks() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_DATABRICKS_* not set: skipped");
        return;
    };
    let d = dbine_driver_databricks::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(CATALOG).await;
    admin.create_database(CATALOG).await.unwrap();

    let (d2, cfg2) = (d.clone(), cfg.clone());
    // On its own task, so a failed assertion still reaches the cleanup.
    let result = tokio::spawn(async move {
        let (d, cfg) = (d2, cfg2);
        let mut s = d.connect(&cfg, None).await.unwrap();
        let got = s.server_settings(Some(CATALOG)).await.unwrap();
        eprintln!("{} {:?} {:?}", got.version, got.edition, got.notes);
        assert!(!got.version.is_empty());
        assert!(got.edition.is_some());
        let size = find(&got, SCOPE_SERVER, "warehouse.cluster_size").expect("cluster size");
        assert!(size.value.is_some());
        let stop = find(&got, SCOPE_SERVER, "warehouse.auto_stop_mins").expect("auto stop");
        assert_eq!(stop.unit.as_deref(), Some("min"));
        let timezone = find(&got, SCOPE_SERVER, "TIMEZONE").expect("TIMEZONE");
        assert_eq!(timezone.default.as_deref(), Some("UTC"));
        assert!(timezone.source.is_some());
        let admin_config = got
            .settings
            .iter()
            .any(|x| x.name.starts_with("workspace."));
        assert!(
            admin_config || got.notes.iter().any(|n| n.contains("administrador")),
            "{:?}",
            got.notes
        );
        let mut names: Vec<_> = got.settings.iter().map(|x| (&x.scope, &x.name)).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);

        // Predictive optimization, where the account has it.
        if find(&got, SCOPE_DATABASE, "predictive_optimization").is_none() {
            eprintln!("no predictive optimization on this account: script not run");
            return;
        }
        let script = d
            .settings_script(&SettingsChanges {
                database: Some(CATALOG.into()),
                settings: vec![SettingChange {
                    scope: SCOPE_DATABASE.into(),
                    name: "predictive_optimization".into(),
                    value: Some("DISABLE".into()),
                    unit: None,
                    restart: Some(false),
                }],
                extensions: vec![],
            })
            .unwrap();
        let mut out = QueryOutcome::default();
        for sql in &tab_units(d.as_ref(), &script) {
            s.execute(sql, 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let after = s.server_settings(Some(CATALOG)).await.unwrap();
        let po = find(&after, SCOPE_DATABASE, "predictive_optimization").unwrap();
        assert_eq!(po.value.as_deref(), Some("DISABLE"));
        assert_eq!(po.source.as_deref(), Some("catalog"));
    });
    let outcome = result.await;
    admin.drop_database(CATALOG).await.unwrap();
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
