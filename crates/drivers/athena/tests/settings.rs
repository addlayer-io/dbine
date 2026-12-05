//! "Comparar configuración" against a real Amazon Athena (there is no local
//! emulator), skipped without it: read the workgroup, the data catalogs and
//! a temp database, then run the script that gives the database a property
//! and read it back. The workgroup isn't changed (it's shared): its
//! command is unit-tested. The temp database is dropped even when an
//! assertion fails.
//!
//! ```sh
//! DBINE_TEST_ATHENA_DATABASE=dbine_test \
//! DBINE_TEST_ATHENA_LOCATION=s3://my-bucket/dbine-test/ \
//! DBINE_TEST_ATHENA_OUTPUT=s3://my-bucket/athena-results/ \
//! AWS_REGION=us-east-1 \
//!   cargo test -p dbine-driver-athena --test settings -- --ignored --nocapture
//! ```

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome};
use std::collections::BTreeMap;

const DB: &str = "dbine_settings";

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn athena() {
    let (Some(db), Some(location)) = (
        env("DBINE_TEST_ATHENA_DATABASE"),
        env("DBINE_TEST_ATHENA_LOCATION"),
    ) else {
        eprintln!("DBINE_TEST_ATHENA_DATABASE / DBINE_TEST_ATHENA_LOCATION not set: skipped");
        return;
    };
    let mut cfg = ConnectionConfig {
        driver: "athena".into(),
        database: db,
        ..Default::default()
    };
    if let Some(o) = env("DBINE_TEST_ATHENA_OUTPUT") {
        cfg.options.insert("output_location".into(), o);
    }
    if let Some(r) = env("AWS_REGION") {
        cfg.options.insert("region".into(), r);
    }
    let d = dbine_driver_athena::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    let _ = admin.drop_database(DB).await;
    let options: BTreeMap<String, String> = [(
        "location".to_string(),
        format!("{}/{DB}/", location.trim_end_matches('/')),
    )]
    .into();
    admin.create_database_with(DB, &options).await.unwrap();

    let (d2, cfg2) = (d.clone(), cfg.clone());
    // On its own task, so a failed assertion still reaches the cleanup.
    let result = tokio::spawn(async move {
        let mut s = d2.connect(&cfg2, None).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        eprintln!("{} {:?} {:?}", got.version, got.edition, got.notes);
        assert!(!got.version.is_empty());
        assert!(got
            .settings
            .iter()
            .any(|x| x.scope == SCOPE_SERVER && x.name == "workgroup.state"));
        assert!(got.extensions.iter().any(|e| e.name == "AwsDataCatalog"));

        let script = d2
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings: vec![SettingChange {
                    scope: SCOPE_DATABASE.into(),
                    name: "tier".into(),
                    value: Some("gold".into()),
                    unit: None,
                    restart: Some(false),
                }],
                extensions: vec![],
            })
            .unwrap();
        let mut out = QueryOutcome::default();
        for sql in &script.statements {
            s.execute(sql, 10, &mut out)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let after = s.server_settings(Some(DB)).await.unwrap();
        let tier = after
            .settings
            .iter()
            .find(|x| x.scope == SCOPE_DATABASE && x.name == "tier")
            .expect("tier");
        assert_eq!(tier.value.as_deref(), Some("gold"));
    });
    let outcome = result.await;
    admin.drop_database(DB).await.unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
