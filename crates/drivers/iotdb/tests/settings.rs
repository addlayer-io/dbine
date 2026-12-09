//! "Comparar configuración" against real servers (see `integration.rs` for
//! the containers; user root / root), each skipped without its variable:
//!
//! ```sh
//! DBINE_TEST_IOTDB_URL=http://localhost:25405 DBINE_TEST_IOTDB2_URL=http://localhost:27150 \
//!   cargo test -p dbine-driver-iotdb --test settings -- --ignored --test-threads=1
//! ```
//!
//! The database options run on a database the test creates and drops. Of
//! the cluster, only `cluster_name` is set, to the value it already has
//! (IoTDB 2 only: 1.3.2 has no `SET CONFIGURATION`), so nothing changes.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::collections::BTreeMap;

const DB: &str = "dbine_settings";

fn change(scope: &str, name: &str, value: &str) -> SettingChange {
    SettingChange {
        scope: scope.into(),
        name: name.into(),
        value: Some(value.into()),
        unit: None,
        restart: None,
    }
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Drops the test's database and its TTL rules. IoTDB 2 keeps the rules
/// of a dropped database and `UNSET TTL TO root.x` then leaves `root.x.**`
/// behind, so they go first, while the database exists.
async fn clean(s: &mut Box<dyn Session>) {
    for sql in [
        format!("UNSET TTL TO root.{DB}"),
        format!("UNSET TTL TO root.{DB}.**"),
    ] {
        let mut out = QueryOutcome::default();
        let _ = s.execute(&sql, 10, &mut out).await;
    }
    let _ = s.drop_database(DB).await;
}

async fn check(env: &str, v1: bool) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "iotdb".into(),
        host: url,
        username: Some("root".into()),
        password: Some("root".into()),
        ..Default::default()
    };
    let d = dbine_driver_iotdb::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    clean(&mut admin).await;
    let opts: BTreeMap<String, String> = [("ttl".to_string(), "1h".to_string())].into();
    admin.create_database_with(DB, &opts).await.unwrap();

    let d2 = d.clone();
    let cfg2 = cfg.clone();
    let check = async move {
        let got = admin.server_settings(Some(DB)).await.unwrap();
        assert!(
            got.version.starts_with(if v1 { "1." } else { "2." }),
            "{}",
            got.version
        );
        assert_eq!(got.edition.as_deref(), Some("Apache IoTDB"));
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{scope} {name} missing: {:?}", got.settings))
        };
        let cluster = find(SCOPE_SERVER, "cluster_name");
        assert_eq!(cluster.restart, Some(false));
        assert!(find(SCOPE_SERVER, "data_replication_factor").read_only);
        assert_eq!(
            find(SCOPE_SERVER, "time_partition_interval")
                .unit
                .as_deref(),
            Some("ms")
        );
        assert_eq!(find(SCOPE_DATABASE, "ttl").value.as_deref(), Some("1h"));
        assert!(!find(SCOPE_DATABASE, "data_region_group_num").read_only);
        assert!(find(SCOPE_DATABASE, "schema_replication_factor").read_only);
        // Only what someone registered, never the built-ins.
        assert!(got
            .extensions
            .iter()
            .all(|e| e.name != "IOTDB-SOURCE" && e.name != "ABS"));

        let mut settings = vec![
            change(SCOPE_DATABASE, "ttl", "2d"),
            change(SCOPE_DATABASE, "data_region_group_num", "3"),
            change(SCOPE_DATABASE, "time_partition_interval", "1"),
        ];
        if !v1 {
            settings.push(change(
                SCOPE_SERVER,
                "cluster_name",
                cluster.value.as_deref().unwrap(),
            ));
        }
        let script = d2
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings,
                extensions: vec![],
            })
            .unwrap();
        assert!(script
            .warnings
            .iter()
            .any(|w| w.contains("«time_partition_interval»")));
        assert_eq!(
            script.statements.len(),
            if v1 { 2 } else { 3 },
            "{:?}",
            script.statements
        );
        let mut s = d2.connect(&cfg2, None).await.unwrap();
        for sql in &tab_units(d2.as_ref(), &script) {
            run(&mut s, sql).await;
        }
        let after = s.server_settings(Some(DB)).await.unwrap();
        let value = |scope: &str, name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(value(SCOPE_DATABASE, "ttl").as_deref(), Some("2d"));
        assert_eq!(
            value(SCOPE_DATABASE, "data_region_group_num").as_deref(),
            Some("3")
        );
        assert_eq!(value(SCOPE_SERVER, "cluster_name"), cluster.value);
    };
    let outcome = tokio::spawn(check).await;
    let mut admin = d.connect(&cfg, None).await.unwrap();
    clean(&mut admin).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test]
#[ignore]
async fn iotdb1_settings() {
    check("DBINE_TEST_IOTDB_URL", true).await;
}

#[tokio::test]
#[ignore]
async fn iotdb2_settings() {
    check("DBINE_TEST_IOTDB2_URL", false).await;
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
