//! "Comparar configuración" against DynamoDB Local, skipped without
//! `DBINE_TEST_DYNAMODB_URL`:
//!
//! ```sh
//! DBINE_TEST_DYNAMODB_URL=http://localhost:25300 \
//!   cargo test -p dbine-driver-dynamodb --test settings -- --ignored
//! ```
//!
//! Reads a temp table's settings, runs the script that changes its
//! throughput, deletion protection and TTL, and reads them back. The table
//! goes away even when an assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Session};

const TABLE: &str = "DbineSettings";

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_DYNAMODB_URL").ok()?;
    let mut c = ConnectionConfig {
        driver: "dynamodb".into(),
        ..Default::default()
    };
    for (k, v) in [
        ("region", "us-east-1"),
        ("auth_mode", "keys"),
        ("access_key_id", "dummy"),
        ("secret_access_key", "dummy"),
        ("endpoint_url", url.as_str()),
    ] {
        c.options.insert(k.into(), v.into());
    }
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    s.execute(text, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
}

fn value(got: &ServerSettings, name: &str) -> Option<String> {
    got.settings
        .iter()
        .find(|x| x.scope == SCOPE_DATABASE && x.name == format!("{TABLE}/{name}"))
        .unwrap_or_else(|| panic!("{name} missing: {:?}", got.settings))
        .value
        .clone()
}

fn change(name: &str, value: &str) -> SettingChange {
    SettingChange {
        scope: SCOPE_DATABASE.into(),
        name: format!("{TABLE}/{name}"),
        value: Some(value.into()),
        unit: None,
        restart: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn dynamodb_local() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_DYNAMODB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_dynamodb::drivers().into_iter().next().unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let drop = format!("DROP TABLE IF EXISTS \"{TABLE}\"");
    run(&mut s, &drop).await;
    run(
        &mut s,
        &format!(
            "CREATE TABLE \"{TABLE}\" {{\"AttributeDefinitions\": [{{\"AttributeName\": \"pk\", \
             \"AttributeType\": \"S\"}}], \"KeySchema\": [{{\"AttributeName\": \"pk\", \
             \"KeyType\": \"HASH\"}}], \"BillingMode\": \"PROVISIONED\", \
             \"ProvisionedThroughput\": {{\"ReadCapacityUnits\": 1, \"WriteCapacityUnits\": 1}}}}"
        ),
    )
    .await;

    let outcome = {
        let (d, cfg) = (d.clone(), cfg.clone());
        tokio::spawn(async move {
            let mut s = d.connect(&cfg, None).await.unwrap();
            let got = s.server_settings(None).await.unwrap();
            assert_eq!(got.edition.as_deref(), Some("DynamoDB local"));
            assert_eq!(got.version, "2012-08-10");
            let region = got
                .settings
                .iter()
                .find(|x| x.scope == SCOPE_SERVER && x.name == "region")
                .unwrap();
            assert_eq!(region.value.as_deref(), Some("us-east-1"));
            assert!(region.host_specific && region.read_only);
            assert_eq!(value(&got, "BillingMode").as_deref(), Some("PROVISIONED"));
            assert_eq!(
                value(&got, "ProvisionedThroughput").as_deref(),
                Some(r#"{"ReadCapacityUnits":1,"WriteCapacityUnits":1}"#)
            );
            assert_eq!(
                value(&got, "DeletionProtectionEnabled").as_deref(),
                Some("false")
            );
            // What DynamoDB Local lacks is noted, not an error.
            eprintln!("notes: {:?}", got.notes);

            let script = d
                .settings_script(&SettingsChanges {
                    database: None,
                    settings: vec![
                        change(
                            "ProvisionedThroughput",
                            r#"{"ReadCapacityUnits":2,"WriteCapacityUnits":3}"#,
                        ),
                        change("DeletionProtectionEnabled", "true"),
                        change(
                            "TimeToLiveSpecification",
                            r#"{"AttributeName":"exp","Enabled":true}"#,
                        ),
                    ],
                    extensions: vec![],
                })
                .unwrap();
            assert_eq!(script.statements.len(), 1, "{:?}", script.statements);
            for sql in &tab_units(d.as_ref(), &script) {
                run(&mut s, sql).await;
            }
            let after = s.server_settings(None).await.unwrap();
            assert_eq!(
                value(&after, "ProvisionedThroughput").as_deref(),
                Some(r#"{"ReadCapacityUnits":2,"WriteCapacityUnits":3}"#)
            );
            assert_eq!(
                value(&after, "DeletionProtectionEnabled").as_deref(),
                Some("true")
            );
            assert_eq!(
                value(&after, "TimeToLiveSpecification").as_deref(),
                Some(r#"{"AttributeName":"exp","Enabled":true}"#)
            );
        })
        .await
    };
    // Deletion protection would keep the table: take it off first.
    let mut out = QueryOutcome::default();
    let _ = s
        .execute(
            &format!("ALTER TABLE \"{TABLE}\" {{\"DeletionProtectionEnabled\": false}}"),
            10,
            &mut out,
        )
        .await;
    run(&mut s, &drop).await;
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
