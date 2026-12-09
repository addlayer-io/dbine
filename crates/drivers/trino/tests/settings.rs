//! "Comparar configuración" against a real Trino and Presto: read the
//! session properties (the tpcds catalog's as the database's) and the
//! catalogs, then run the script in the same session and read the new
//! values back. `SET SESSION` lasts only for the session, so nothing on the
//! shared servers changes. Each test is skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_TRINO_URL=http://localhost:25180 DBINE_TEST_PRESTO_URL=http://localhost:25181 \
//!   cargo test -p dbine-driver-trino --test settings -- --ignored
//! ```
//!
//! `DROP CATALOG` needs `catalog.management=dynamic`, which the test
//! servers don't have: unit-tested only.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Setting};

fn cfg(id: &str, env: &str, catalog: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(env).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("dbine".into()),
        database: catalog.into(),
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

async fn check(id: &str, env: &str, catalog: &str) {
    let Some(c) = cfg(id, env, catalog) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let d = dbine_driver_trino::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(Some(catalog)).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(
        got.version.chars().next().unwrap().is_ascii_digit(),
        "{}",
        got.version
    );
    assert_eq!(got.edition.as_deref(), (id == "presto").then_some("Presto"));
    assert!(got.notes.iter().any(|n| n.contains("config.properties")));
    let join = find(&got, SCOPE_SERVER, "join_distribution_type");
    assert_eq!(join.kind.as_deref(), Some("string"));
    assert_eq!(join.value, join.default);
    assert_eq!(join.restart, Some(false));
    assert!(join.description.is_some());
    assert!(!join.host_specific);
    assert!(got
        .settings
        .iter()
        .any(|x| x.kind.as_deref() == Some("bool")));
    let tpch = got
        .extensions
        .iter()
        .find(|e| e.name == "tpch")
        .expect("tpch catalog");
    assert_eq!(tpch.kind, "catalog");
    assert_eq!(tpch.status.as_deref(), Some("tpch"));
    assert!(got.extensions.iter().all(|e| e.name != "system"));

    let mut changes = vec![SettingChange {
        scope: SCOPE_SERVER.into(),
        name: "join_distribution_type".into(),
        value: Some("BROADCAST".into()),
        unit: None,
        restart: Some(false),
    }];
    if id == "trino" {
        // The tpcds catalog's own properties are the database's.
        let splits = find(&got, SCOPE_DATABASE, "splits_per_node");
        assert_eq!(splits.kind.as_deref(), Some("integer"));
        assert!(got
            .settings
            .iter()
            .all(|x| !x.name.starts_with(&format!("{catalog}."))));
        // Without a catalog asked, they're the server's, with their prefix.
        let all = s.server_settings(None).await.unwrap();
        find(&all, SCOPE_SERVER, &format!("{catalog}.splits_per_node"));
        changes.push(SettingChange {
            scope: SCOPE_DATABASE.into(),
            name: "splits_per_node".into(),
            value: Some("7".into()),
            unit: None,
            restart: Some(false),
        });
    }
    let script = d
        .settings_script(&SettingsChanges {
            database: Some(catalog.into()),
            settings: changes,
            extensions: vec![],
        })
        .unwrap();
    let mut out = QueryOutcome::default();
    for sql in &tab_units(d.as_ref(), &script) {
        s.execute(sql, 10, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let after = s.server_settings(Some(catalog)).await.unwrap();
    let join = find(&after, SCOPE_SERVER, "join_distribution_type");
    assert_eq!(join.value.as_deref(), Some("BROADCAST"));
    assert_eq!(join.source.as_deref(), Some("session"));
    assert!(join.host_specific);
    if id == "trino" {
        assert_eq!(
            find(&after, SCOPE_DATABASE, "splits_per_node")
                .value
                .as_deref(),
            Some("7")
        );
    }
}

#[tokio::test]
#[ignore]
async fn trino() {
    check("trino", "DBINE_TEST_TRINO_URL", "tpcds").await;
}

#[tokio::test]
#[ignore]
async fn presto() {
    check("presto", "DBINE_TEST_PRESTO_URL", "tpcds").await;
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
