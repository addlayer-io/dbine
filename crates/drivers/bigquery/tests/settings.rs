//! "Comparar configuración" against bigquery-emulator, skipped without
//! `DBINE_TEST_BIGQUERY_URL`: a temp dataset with its own options is read
//! back as database settings. The emulator has no
//! `INFORMATION_SCHEMA.EFFECTIVE_PROJECT_OPTIONS` nor `RESERVATIONS`, so the
//! project's options and the edition come back as notes, and it doesn't run
//! `ALTER SCHEMA` or `ALTER PROJECT`: the script is only generated (its text
//! is unit-tested). The dataset is dropped even when an assertion fails.
//!
//! ```sh
//! docker run -d --name dbine-test-bigquery -p 25302:9050 ghcr.io/goccy/bigquery-emulator --project=test --dataset=ds1
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 \
//!   cargo test -p dbine-driver-bigquery --test settings -- --ignored --nocapture
//! ```

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE};
use dbine_driver::{ConnectionConfig, ServerSettings, Setting};
use serde_json::json;

const DATASET: &str = "dbine_settings";

fn cfg() -> Option<(ConnectionConfig, String)> {
    let url = std::env::var("DBINE_TEST_BIGQUERY_URL").ok()?;
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url.clone());
    Some((c, url.trim_end_matches('/').to_string()))
}

fn find(got: &ServerSettings, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == SCOPE_DATABASE && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} missing: {:#?}", got.settings))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bigquery_emulator() {
    let Some((c, url)) = cfg() else {
        eprintln!("DBINE_TEST_BIGQUERY_URL not set: skipped");
        return;
    };
    let d = dbine_driver_bigquery::drivers().pop().unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&c, None).await.unwrap();
    let _ = admin.drop_database(DATASET).await;
    let http = reqwest::Client::new();
    let r = http
        .post(format!("{url}/bigquery/v2/projects/test/datasets"))
        .json(&json!({
            "datasetReference": { "projectId": "test", "datasetId": DATASET },
            "location": "US",
            "defaultTableExpirationMs": "259200000",
            "maxTimeTravelHours": "72",
            "isCaseInsensitive": true,
        }))
        .send()
        .await
        .unwrap();
    assert!(
        r.status().is_success(),
        "{}",
        r.text().await.unwrap_or_default()
    );

    let (d2, c2) = (d.clone(), c.clone());
    // On its own task, so a failed assertion still reaches the cleanup.
    let result = tokio::spawn(async move {
        let mut s = d2.connect(&c2, None).await.unwrap();
        let got = s.server_settings(Some(DATASET)).await.unwrap();
        eprintln!("{} {:?} {:?}", got.version, got.edition, got.notes);
        assert_eq!(got.version, "bigquery-emulator");
        let expiration = find(&got, "default_table_expiration_days");
        assert_eq!(expiration.value.as_deref(), Some("3"));
        assert_eq!(expiration.unit.as_deref(), Some("d"));
        assert_eq!(expiration.source.as_deref(), Some("dataset"));
        let travel = find(&got, "max_time_travel_hours");
        assert_eq!(travel.value.as_deref(), Some("72"));
        assert_eq!(travel.default.as_deref(), Some("168"));
        assert_eq!(
            find(&got, "is_case_insensitive").value.as_deref(),
            Some("true")
        );
        let billing = find(&got, "storage_billing_model");
        assert_eq!(billing.value.as_deref(), Some("LOGICAL"));
        assert_eq!(billing.source.as_deref(), Some("default"));
        assert!(find(&got, "location").read_only);
        // The emulator has neither view: two notes, never an error.
        assert!(
            got.notes
                .iter()
                .any(|n| n.contains("opciones del proyecto en region-us")),
            "{:?}",
            got.notes
        );
        assert!(
            got.notes.iter().any(|n| n.contains("edición")),
            "{:?}",
            got.notes
        );

        // What would make another dataset like this one.
        let script = d2
            .settings_script(&SettingsChanges {
                database: Some("otro".into()),
                settings: got
                    .settings
                    .iter()
                    .filter(|x| x.scope == SCOPE_DATABASE && !x.read_only)
                    .map(|x| SettingChange {
                        scope: x.scope.clone(),
                        name: x.name.clone(),
                        value: x.value.clone(),
                        unit: x.unit.clone(),
                        restart: x.restart,
                    })
                    .collect(),
                extensions: vec![],
            })
            .unwrap();
        let alter = script.statements.join("\n");
        assert!(
            alter.contains("default_table_expiration_days = 3"),
            "{alter}"
        );
        assert!(alter.contains("max_time_travel_hours = 72"), "{alter}");
        assert!(alter.contains("is_case_insensitive = TRUE"), "{alter}");
    });
    let outcome = result.await;
    admin.drop_database(DATASET).await.unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
