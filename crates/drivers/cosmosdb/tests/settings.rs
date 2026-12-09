//! "Comparar configuración" against the emulator or an account, skipped
//! without `DBINE_TEST_COSMOSDB_URL`:
//!
//! ```sh
//! DBINE_TEST_COSMOSDB_URL=https://localhost:25213 \
//!   cargo test -p dbine-driver-cosmosdb --test settings -- --ignored
//! ```
//! The key defaults to the emulator's well-known one
//! (`DBINE_TEST_COSMOSDB_KEY` overrides it).
//!
//! Reads the account and a temp database's container, runs the script that
//! changes the container's TTL and indexing policy, and the one that takes
//! the TTL off. The database goes away even when an assertion fails. The
//! emulator has no offers: on an account with provisioned throughput the
//! container's RU/s are changed too.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, ServerSettings, Session};
use std::sync::Arc;

const EMULATOR_KEY: &str =
    "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==";
const DB: &str = "dbine_settings";

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_COSMOSDB_URL").ok()?;
    let key = std::env::var("DBINE_TEST_COSMOSDB_KEY").unwrap_or_else(|_| EMULATOR_KEY.into());
    let mut c = ConnectionConfig {
        driver: "cosmosdb".into(),
        host: url,
        trust_server_certificate: true,
        ..Default::default()
    };
    c.options.insert("account_key".into(), key);
    Some(c)
}

fn change(name: &str, value: Option<&str>) -> SettingChange {
    SettingChange {
        scope: SCOPE_DATABASE.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart: None,
    }
}

fn get(got: &ServerSettings, scope: &str, name: &str) -> dbine_driver::Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

async fn run_script(d: &Arc<dyn Driver>, s: &mut Box<dyn Session>, settings: Vec<SettingChange>) {
    let script = d
        .settings_script(&SettingsChanges {
            database: Some(DB.into()),
            settings,
            extensions: vec![],
        })
        .unwrap();
    assert!(!script.statements.is_empty(), "{:?}", script.warnings);
    for sql in &tab_units(d.as_ref(), &script) {
        let mut out = QueryOutcome::default();
        s.execute(sql, 10, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cosmosdb() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_COSMOSDB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_cosmosdb::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.unwrap();

    let outcome = {
        let (d, cfg) = (d.clone(), cfg.clone());
        tokio::spawn(async move {
            let mut s = d.connect(&cfg, Some(DB)).await.unwrap();
            let mut out = QueryOutcome::default();
            s.execute(
                "CREATE CONTAINER \"items\" {\"partitionKey\": {\"paths\": [\"/pk\"], \"kind\": \"Hash\"}, \"defaultTtl\": 3600}",
                10,
                &mut out,
            )
            .await
            .unwrap();

            let got = s.server_settings(Some(DB)).await.unwrap();
            assert!(!got.version.is_empty());
            assert!(got.edition.as_deref().unwrap().contains("Cosmos DB"));
            let level = get(&got, SCOPE_SERVER, "userConsistencyPolicy.defaultConsistencyLevel");
            assert!(level.read_only && level.value.is_some());
            assert!(get(&got, SCOPE_SERVER, "id").host_specific);
            assert_eq!(
                get(&got, SCOPE_DATABASE, "items/defaultTtl").value.as_deref(),
                Some("3600")
            );
            let pk = get(&got, SCOPE_DATABASE, "items/partitionKey");
            assert!(pk.read_only && pk.value.unwrap().contains("/pk"));
            assert!(get(&got, SCOPE_DATABASE, "items/indexingPolicy")
                .value
                .unwrap()
                .contains("consistent"));
            // Both throughputs are there, with or without offers.
            get(&got, SCOPE_DATABASE, "throughput");
            get(&got, SCOPE_DATABASE, "items/autoscaleMaxThroughput");
            eprintln!("version {} · {:?}\nnotes: {:?}", got.version, got.edition, got.notes);

            let policy = r#"{"indexingMode":"consistent","automatic":true,"includedPaths":[{"path":"/*"}],"excludedPaths":[{"path":"/big/*"},{"path":"/\"_etag\"/?"}]}"#;
            run_script(
                &d,
                &mut s,
                vec![
                    change("items/defaultTtl", Some("-1")),
                    change("items/indexingPolicy", Some(policy)),
                ],
            )
            .await;
            let after = s.server_settings(Some(DB)).await.unwrap();
            assert_eq!(
                get(&after, SCOPE_DATABASE, "items/defaultTtl").value.as_deref(),
                Some("-1")
            );
            assert!(get(&after, SCOPE_DATABASE, "items/indexingPolicy")
                .value
                .unwrap()
                .contains("/big/*"));
            // The partition key stays as it was.
            assert_eq!(
                get(&after, SCOPE_DATABASE, "items/partitionKey").value,
                get(&got, SCOPE_DATABASE, "items/partitionKey").value
            );

            run_script(&d, &mut s, vec![change("items/defaultTtl", None)]).await;
            let after = s.server_settings(Some(DB)).await.unwrap();
            assert_eq!(get(&after, SCOPE_DATABASE, "items/defaultTtl").value, None);
        })
        .await
    };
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
