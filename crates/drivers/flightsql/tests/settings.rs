//! "Comparar configuración" against a real Flight SQL server (GizmoSQL,
//! DuckDB behind), skipped without `DBINE_TEST_FLIGHTSQL_URL`:
//!
//! ```sh
//! docker run -d --name dbine-test-flightsql -p 25337:31337 -e TLS_ENABLED=0 \
//!   -e GIZMOSQL_PASSWORD=secreto1 gizmodata/gizmosql
//! DBINE_TEST_FLIGHTSQL_URL=http://localhost:25337 \
//!   cargo test -p dbine-driver-flightsql --test settings -- --ignored
//! ```
//!
//! The DataFusion branch runs against InfluxDB 3's Flight SQL (same port
//! as its HTTP API), skipped without `DBINE_TEST_FLIGHTSQL_INFLUXDB3_URL`:
//!
//! ```sh
//! DBINE_TEST_FLIGHTSQL_INFLUXDB3_URL=http://localhost:25409 \
//!   cargo test -p dbine-driver-flightsql --test settings -- --ignored
//! ```
//!
//! The server is shared: the script's `SET GLOBAL` touches only
//! `http_proxy_username` (nothing here goes through a proxy) and puts it
//! back in the same run, even when an assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_FLIGHTSQL_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "flightsql".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_USER").unwrap_or_else(|_| "gizmosql_user".into()),
        ),
        password: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_PASSWORD").unwrap_or_else(|_| "secreto1".into()),
        ),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

const PROBE: &str = "http_proxy_username";

#[tokio::test]
#[ignore]
async fn flightsql_settings() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_FLIGHTSQL_URL not set: skipped");
        return;
    };
    let d = dbine_driver_flightsql::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&c, None).await.unwrap();
    let db = s.list_databases().await.unwrap().into_iter().next();
    let got = s.server_settings(db.as_deref()).await.unwrap();
    assert!(!got.version.is_empty(), "{got:?}");
    assert!(
        got.edition.as_deref().is_some_and(|e| e.contains("DuckDB")),
        "{:?}",
        got.edition
    );
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.scope == SCOPE_SERVER && x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    // The protocol's own description of the server: reported only.
    let ro = find("FLIGHT_SQL_SERVER_READ_ONLY");
    assert!(ro.read_only);
    assert_eq!(ro.kind.as_deref(), Some("bool"));
    // DuckDB's settings behind it.
    let threads = find("threads");
    assert_eq!(threads.kind.as_deref(), Some("integer"));
    assert!(!threads.read_only);
    assert_eq!(find("access_mode").restart, Some(true));
    assert!(find("temp_directory").host_specific);
    let pw = find("http_proxy_password");
    assert_eq!(pw.value, None);
    assert!(pw.hash.is_some());
    assert!(got
        .extensions
        .iter()
        .any(|e| e.name == "parquet" && e.version.is_some()));
    if db.is_some() {
        assert!(got
            .settings
            .iter()
            .any(|x| x.scope == "database" && x.name == "type"));
    }
    let before = find(PROBE).value;

    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![SettingChange {
                scope: SCOPE_SERVER.into(),
                name: PROBE.into(),
                value: Some("dbine_settings_test".into()),
                unit: None,
                restart: Some(false),
            }],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(
        script.statements,
        vec![format!("SET GLOBAL {PROBE} = 'dbine_settings_test';")]
    );
    let units = tab_units(d.as_ref(), &script);
    let result = async move {
        for sql in &units {
            run(&mut s, sql).await;
        }
        let after = s.server_settings(None).await.unwrap();
        let v = after
            .settings
            .iter()
            .find(|x| x.name == PROBE)
            .and_then(|x| x.value.clone());
        assert_eq!(v.as_deref(), Some("dbine_settings_test"));
    };
    let outcome = tokio::spawn(result).await;
    let mut s = d.connect(&c, None).await.unwrap();
    match before.filter(|v| !v.is_empty()) {
        Some(v) => {
            run(
                &mut s,
                &format!("SET GLOBAL {PROBE} = '{}'", v.replace('\'', "''")),
            )
            .await
        }
        None => run(&mut s, &format!("RESET GLOBAL {PROBE}")).await,
    }
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// InfluxDB 3 (DataFusion) behind Flight SQL: `SqlInfo` and `SHOW ALL`,
/// reads only; its script is only warnings.
#[tokio::test]
#[ignore]
async fn datafusion_settings() {
    let Ok(url) = std::env::var("DBINE_TEST_FLIGHTSQL_INFLUXDB3_URL") else {
        eprintln!("DBINE_TEST_FLIGHTSQL_INFLUXDB3_URL not set: skipped");
        return;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let mut c = ConnectionConfig {
        driver: "flightsql".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    };
    c.options
        .insert("headers".into(), "database: _internal".into());
    let d = dbine_driver_flightsql::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(!got.version.is_empty(), "{got:?}");
    let batch = got
        .settings
        .iter()
        .find(|x| x.name == "datafusion.execution.batch_size")
        .unwrap_or_else(|| panic!("batch_size missing; notes: {:?}", got.notes));
    assert_eq!(batch.kind.as_deref(), Some("integer"));
    assert_eq!(batch.restart, Some(true));
    assert!(got
        .settings
        .iter()
        .any(|x| x.name.starts_with("FLIGHT_SQL_") && x.read_only));

    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![SettingChange {
                scope: SCOPE_SERVER.into(),
                name: batch.name.clone(),
                value: Some("4096".into()),
                unit: None,
                restart: Some(true),
            }],
            extensions: vec![],
        })
        .unwrap();
    assert!(script.statements.is_empty());
    assert!(script
        .warnings
        .iter()
        .any(|w| w.contains("datafusion.execution.batch_size")));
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
