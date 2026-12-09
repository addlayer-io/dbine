//! "Comparar configuración" against real servers, each test skipped
//! without its variable (see `integration.rs` for the containers):
//!
//! ```sh
//! DBINE_TEST_INFLUXDB1_URL=http://localhost:25404 \
//! DBINE_TEST_INFLUXDB_URL=http://localhost:25403 \
//! DBINE_TEST_INFLUXDB3_URL=http://localhost:25409 \
//!   cargo test -p dbine-driver-influxdb --test settings -- --ignored
//! ```
//!
//! Every version reads its configuration at start, so only the test's own
//! database (or bucket) changes; it's dropped at the end, even when an
//! assertion fails.

use dbine_driver::settings::{
    ServerSettings, Setting, SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome};
use std::collections::BTreeMap;
use std::sync::Arc;

const DB: &str = "dbine_settings";

fn driver(id: &str) -> Arc<dyn Driver> {
    let d = dbine_driver_influxdb::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    d
}

fn change(scope: &str, name: &str, value: &str) -> SettingChange {
    SettingChange {
        scope: scope.into(),
        name: name.into(),
        value: Some(value.into()),
        unit: None,
        restart: None,
    }
}

fn find<'a>(got: &'a ServerSettings, scope: &str, name: &str) -> &'a Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .unwrap_or_else(|| panic!("{scope} {name} missing; notes: {:?}", got.notes))
}

fn script(d: &Arc<dyn Driver>, settings: Vec<SettingChange>) -> dbine_driver::SyncScript {
    d.settings_script(&SettingsChanges {
        database: Some(DB.into()),
        settings,
        extensions: vec![],
    })
    .unwrap()
}

/// Runs `check`, drops the test's database and re-raises a failure.
async fn finish(
    d: &Arc<dyn Driver>,
    cfg: &ConnectionConfig,
    outcome: Result<(), tokio::task::JoinError>,
) {
    let mut s = d.connect(cfg, None).await.unwrap();
    let _ = s.drop_database(DB).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test]
#[ignore]
async fn influxdb1_settings() {
    let Ok(url) = std::env::var("DBINE_TEST_INFLUXDB1_URL") else {
        eprintln!("DBINE_TEST_INFLUXDB1_URL not set: skipped");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "influxdb1".into(),
        host: url,
        ..Default::default()
    };
    let d = driver("influxdb1");
    let mut s = d.connect(&cfg, None).await.unwrap();
    let _ = s.drop_database(DB).await;
    s.create_database_with(DB, &BTreeMap::new()).await.unwrap();
    let d2 = d.clone();
    let check = async move {
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(got.version.starts_with("1."), "{}", got.version);
        assert!(got
            .edition
            .as_deref()
            .is_some_and(|e| e.starts_with("InfluxDB")));
        let cache = find(&got, SCOPE_SERVER, "data.cache-max-memory-size");
        assert_eq!(cache.unit.as_deref(), Some("B"));
        assert_eq!(cache.restart, Some(true));
        assert!(find(&got, SCOPE_SERVER, "http.bind-address").host_specific);
        assert!(find(&got, SCOPE_SERVER, "data.dir").host_specific);
        assert_eq!(
            find(&got, SCOPE_DATABASE, "rp:autogen:duration")
                .value
                .as_deref(),
            Some("INF")
        );

        let sc = script(
            &d2,
            vec![
                change(SCOPE_SERVER, "data.max-series-per-database", "0"),
                change(SCOPE_DATABASE, "rp:autogen:duration", "30d"),
                change(SCOPE_DATABASE, "rp:autogen:shard_duration", "1d"),
            ],
        );
        assert!(sc
            .warnings
            .iter()
            .any(|w| w.contains("INFLUXDB_DATA_MAX_SERIES_PER_DATABASE=0")));
        assert_eq!(sc.statements.len(), 1, "{:?}", sc.statements);
        for q in &tab_units(d2.as_ref(), &sc) {
            let mut out = QueryOutcome::default();
            s.execute(q, 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("{q}: {e}"));
        }
        let after = s.server_settings(Some(DB)).await.unwrap();
        assert_eq!(
            find(&after, SCOPE_DATABASE, "rp:autogen:duration")
                .value
                .as_deref(),
            Some("720h")
        );
        assert_eq!(
            find(&after, SCOPE_DATABASE, "rp:autogen:shard_duration")
                .value
                .as_deref(),
            Some("24h")
        );
    };
    let outcome = tokio::spawn(check).await;
    finish(&d, &cfg, outcome).await;
}

#[tokio::test]
#[ignore]
async fn influxdb2_settings() {
    let Ok(url) = std::env::var("DBINE_TEST_INFLUXDB_URL") else {
        eprintln!("DBINE_TEST_INFLUXDB_URL not set: skipped");
        return;
    };
    let mut cfg = ConnectionConfig {
        driver: "influxdb".into(),
        host: url,
        ..Default::default()
    };
    cfg.options.insert(
        "org".into(),
        std::env::var("DBINE_TEST_INFLUXDB_ORG").unwrap_or("dbine".into()),
    );
    cfg.options.insert(
        "token".into(),
        std::env::var("DBINE_TEST_INFLUXDB_TOKEN").unwrap_or("dbinetoken".into()),
    );
    let d = driver("influxdb");
    let mut s = d.connect(&cfg, None).await.unwrap();
    let _ = s.drop_database(DB).await;
    let opts: BTreeMap<String, String> = [("retention".to_string(), "30d".to_string())].into();
    s.create_database_with(DB, &opts).await.unwrap();
    let d2 = d.clone();
    let check = async move {
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(got.version.starts_with("v2."), "{}", got.version);
        assert!(!find(&got, SCOPE_SERVER, "log-level").host_specific);
        assert!(find(&got, SCOPE_SERVER, "bolt-path").host_specific);
        assert_eq!(
            find(&got, SCOPE_SERVER, "http-idle-timeout")
                .unit
                .as_deref(),
            Some("ns")
        );
        assert_eq!(
            find(&got, SCOPE_SERVER, "vault-token").value,
            None,
            "sealed"
        );
        assert_eq!(
            find(&got, SCOPE_DATABASE, "retention").value.as_deref(),
            Some("30d")
        );

        let sc = script(
            &d2,
            vec![
                change(SCOPE_SERVER, "log-level", "debug"),
                change(SCOPE_DATABASE, "retention", "2d"),
            ],
        );
        assert!(sc.statements[0].starts_with("PATCH /api/v2/buckets/"));
        assert!(sc
            .warnings
            .iter()
            .any(|w| w.contains("INFLUXD_LOG_LEVEL=debug")));
        // The request is what "Propiedades" sends.
        let changes: BTreeMap<String, String> =
            [("retention".to_string(), "2d".to_string())].into();
        assert_eq!(
            d2.alter_database_script(DB, &changes).unwrap(),
            sc.statements[0]
        );
        s.alter_database(DB, &changes).await.unwrap();
        let after = s.server_settings(Some(DB)).await.unwrap();
        assert_eq!(
            find(&after, SCOPE_DATABASE, "retention").value.as_deref(),
            Some("2d")
        );
    };
    let outcome = tokio::spawn(check).await;
    finish(&d, &cfg, outcome).await;
}

#[tokio::test]
#[ignore]
async fn influxdb3_settings() {
    let Ok(url) = std::env::var("DBINE_TEST_INFLUXDB3_URL") else {
        eprintln!("DBINE_TEST_INFLUXDB3_URL not set: skipped");
        return;
    };
    let cfg = ConnectionConfig {
        driver: "influxdb3".into(),
        host: url,
        ..Default::default()
    };
    let d = driver("influxdb3");
    let mut s = d.connect(&cfg, None).await.unwrap();
    let _ = s.drop_database(DB).await;
    s.create_database_with(DB, &BTreeMap::new()).await.unwrap();
    let d2 = d.clone();
    let check = async move {
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(got.version.starts_with("3."), "{}", got.version);
        assert!(got
            .edition
            .as_deref()
            .is_some_and(|e| e.starts_with("InfluxDB 3")));
        assert!(find(&got, SCOPE_SERVER, "node-id").host_specific);
        // `--without-auth` comes masked: left out (its hash would match any
        // server's) and named in a note.
        assert!(!got.settings.iter().any(|x| x.name == "without-auth"));
        assert!(
            got.notes.iter().any(|n| n.contains("without-auth")),
            "{:?}",
            got.notes
        );
        let batch = find(&got, SCOPE_SERVER, "datafusion.execution.batch_size");
        assert_eq!(batch.kind.as_deref(), Some("integer"));
        assert!(batch.description.is_some());
        assert_eq!(find(&got, SCOPE_DATABASE, "retention").value, None);

        let sc = script(
            &d2,
            vec![
                change(SCOPE_SERVER, "datafusion.execution.batch_size", "4096"),
                change(SCOPE_DATABASE, "retention", "7d"),
            ],
        );
        assert!(sc.statements[0].starts_with("PUT /api/v3/configure/database"));
        assert!(sc
            .warnings
            .iter()
            .any(|w| w.contains("--datafusion-config datafusion.execution.batch_size:4096 ")));
        let changes: BTreeMap<String, String> =
            [("retention".to_string(), "7d".to_string())].into();
        assert_eq!(
            d2.alter_database_script(DB, &changes).unwrap(),
            sc.statements[0]
        );
        s.alter_database(DB, &changes).await.unwrap();
        let after = s.server_settings(Some(DB)).await.unwrap();
        assert_eq!(
            find(&after, SCOPE_DATABASE, "retention").value.as_deref(),
            Some("7d")
        );
    };
    let outcome = tokio::spawn(check).await;
    finish(&d, &cfg, outcome).await;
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
