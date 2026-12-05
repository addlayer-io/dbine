//! "Comparar configuración" against a real Qdrant: read the server's
//! settings, then run the script that changes its resource quotas and read
//! them back. Reads `DBINE_TEST_QDRANT_URL` and is skipped without it:
//!
//! ```sh
//! docker run -d --name dbine-test-qdrant -p 127.0.0.1:25061:6333 qdrant/qdrant:latest
//! DBINE_TEST_QDRANT_URL=http://127.0.0.1:25061 \
//!   cargo test -p dbine-driver-qdrant --test settings -- --ignored
//! ```
//!
//! The quotas changed stay disabled (`enabled: false`), so nothing the
//! shared server does changes, and the server's own quotas are put back at
//! the end, even when a check fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;

fn cfg(url: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: "qdrant".into(),
        host: url.into(),
        ..Default::default()
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    s.execute(text, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
}

/// The quotas' configuration, as `GET /quotas` gives it.
async fn quotas(s: &mut Box<dyn Session>) -> serde_json::Value {
    let mut out = QueryOutcome::default();
    s.execute("GET /quotas", 100, &mut out).await.unwrap();
    let r = &out.results[0];
    let at = r
        .columns
        .iter()
        .position(|c| c.name == "config")
        .expect("config column");
    match &r.rows[0][at] {
        serde_json::Value::String(t) => serde_json::from_str(t).unwrap(),
        v => v.clone(),
    }
}

#[tokio::test]
#[ignore]
async fn the_server_and_its_quotas() {
    let Ok(url) = std::env::var("DBINE_TEST_QDRANT_URL") else {
        eprintln!("DBINE_TEST_QDRANT_URL not set: skipped");
        return;
    };
    let d = dbine_driver_qdrant::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg(&url), None).await.unwrap();
    let got = s.server_settings(Some("default")).await.unwrap();
    assert!(!got.version.is_empty());
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    assert!(got.settings.iter().all(|x| x.scope == SCOPE_SERVER));
    let gpu = find("features.gpu");
    assert!(gpu.read_only);
    assert_eq!(gpu.kind.as_deref(), Some("bool"));
    let flag = got
        .settings
        .iter()
        .find(|x| x.name.starts_with("feature_flags."))
        .expect("a feature flag");
    assert_eq!(flag.restart, Some(true));
    assert!(!flag.read_only);
    assert_eq!(find("cluster.enabled").kind.as_deref(), Some("bool"));
    assert!(find("system.cores").host_specific);
    assert!(find("commit").read_only);
    let disk = find("quotas.max_disk_usage_percent");
    assert_eq!(disk.unit.as_deref(), Some("%"));
    assert_eq!(disk.restart, Some(false));
    assert!(got.notes.iter().any(|n| n.contains("config.yaml")));

    // The quotas script, run as the app's query tab would: still disabled.
    let before = quotas(&mut s).await;
    let result = async {
        let change = |name: &str, value: Option<&str>| SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: Some("%".into()),
            restart: Some(false),
        };
        let script = d
            .settings_script(&SettingsChanges {
                database: None,
                settings: vec![
                    change("quotas.enabled", Some("false")),
                    change("quotas.max_resident_memory_percent", None),
                    change("quotas.max_disk_usage_percent", Some("97")),
                    change("quotas.release_margin_percent", Some("4")),
                    change("storage.low_memory_mode", Some("enabled")),
                ],
                extensions: vec![],
            })
            .unwrap();
        assert_eq!(script.statements.len(), 1);
        assert!(script
            .warnings
            .iter()
            .any(|w| w.contains("QDRANT__STORAGE__LOW_MEMORY_MODE")));
        for text in &script.statements {
            run(&mut s, text).await;
        }
        let after = s.server_settings(None).await.unwrap();
        let value = |name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(value("quotas.enabled").as_deref(), Some("false"));
        assert_eq!(
            value("quotas.max_disk_usage_percent").as_deref(),
            Some("97")
        );
        assert_eq!(value("quotas.release_margin_percent").as_deref(), Some("4"));
    };
    let outcome = AssertUnwindSafe(result).catch_unwind().await;
    // The server's own quotas back, whatever happened.
    run(&mut s, &format!("PUT /quotas\n{before}")).await;
    assert_eq!(quotas(&mut s).await, before);
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}
