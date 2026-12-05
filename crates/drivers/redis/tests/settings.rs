//! "Comparar configuración" against real servers: read `INFO server`,
//! `CONFIG GET *` and `MODULE LIST`, then run the script that changes one
//! setting and read it back. Skipped without their env vars
//! (`DBINE_TEST_REDIS_URL`, `DBINE_TEST_VALKEY_URL`,
//! `DBINE_TEST_DRAGONFLY_URL`, as `redis://host:port`):
//!
//! ```sh
//! DBINE_TEST_REDIS_URL=redis://localhost:25400 \
//! DBINE_TEST_VALKEY_URL=redis://localhost:25401 \
//! DBINE_TEST_DRAGONFLY_URL=redis://localhost:25407 \
//!   cargo test -p dbine-driver-redis --test settings -- --ignored --test-threads=1
//! ```
//!
//! The change (`slowlog-log-slower-than`, the slow log's threshold) is
//! harmless and set back in the same run, even when an assertion fails. The
//! test servers run without a configuration file, so `CONFIG REWRITE` is
//! expected to fail there.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, ServerSettings, Session};
use std::sync::Arc;

fn cfg(driver: &str, url: &str) -> ConnectionConfig {
    let rest = url.trim_start_matches("redis://");
    let (host, port) = rest.split_once(':').unwrap_or((rest, "6379"));
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().unwrap(),
        ..Default::default()
    }
}

fn value(got: &ServerSettings, name: &str) -> Option<String> {
    got.settings
        .iter()
        .find(|x| x.name == name)
        .and_then(|x| x.value.clone())
}

/// Runs the script that sets `name` to `to`; `CONFIG REWRITE` may fail
/// only for the missing configuration file.
async fn set(d: &Arc<dyn Driver>, s: &mut Box<dyn Session>, name: &str, to: &str) {
    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![SettingChange {
                scope: SCOPE_SERVER.into(),
                name: name.into(),
                value: Some(to.into()),
                unit: None,
                restart: Some(false),
            }],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(script.statements.last().unwrap(), "CONFIG REWRITE");
    for sql in &script.statements {
        let mut out = QueryOutcome::default();
        match s.execute(sql, 10, &mut out).await {
            Ok(()) => {}
            Err(e) if sql == "CONFIG REWRITE" && e.to_string().contains("config file") => {}
            Err(e) => panic!("{sql}: {e}"),
        }
    }
}

async fn check(id: &str, env: &str, edition: &str) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let d = dbine_driver_redis::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let dragonfly = id == "dragonfly";
    let slowlog = if dragonfly {
        "slowlog_log_slower_than"
    } else {
        "slowlog-log-slower-than"
    };
    let mut s = d.connect(&cfg(id, &url), None).await.unwrap();
    let got = s.server_settings(Some("db0")).await.unwrap();
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    assert!(!got.version.is_empty());
    assert!(
        got.edition.as_deref().unwrap().starts_with(edition),
        "{:?}",
        got.edition
    );
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    let maxmemory = find("maxmemory");
    assert_eq!(maxmemory.unit.as_deref(), Some("B"));
    assert_eq!(maxmemory.kind.as_deref(), Some("integer"));
    let pass = find("requirepass");
    assert_eq!(pass.value, None);
    assert_eq!(pass.hash.as_deref().map(str::len), Some(64));
    assert!(find("dir").host_specific);
    assert!(find("config_file").read_only);
    let threshold = find(slowlog);
    assert_eq!(threshold.unit.as_deref(), Some("us"));
    if dragonfly {
        assert_eq!(threshold.restart, None);
        assert!(got.extensions.iter().any(|e| e.name == "search"));
    } else {
        assert_eq!(threshold.restart, Some(false));
        assert_eq!(find("databases").restart, Some(true));
        assert!(find("port").host_specific);
        assert_eq!(find("appendonly").kind.as_deref(), Some("bool"));
    }
    let original = threshold.value.unwrap();

    let bumped = (original.parse::<i64>().unwrap() + 1).to_string();
    // On its own task, so the value is set back even when an assertion
    // fails.
    let outcome = {
        let (d, url, id, slowlog) = (d.clone(), url.clone(), id.to_string(), slowlog.to_string());
        tokio::spawn(async move {
            let mut s = d.connect(&cfg(&id, &url), None).await.unwrap();
            set(&d, &mut s, &slowlog, &bumped).await;
            let after = s.server_settings(None).await.unwrap();
            assert_eq!(value(&after, &slowlog), Some(bumped));
        })
        .await
    };
    set(&d, &mut s, slowlog, &original).await;
    let restored = s.server_settings(None).await.unwrap();
    assert_eq!(value(&restored, slowlog), Some(original));
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test]
#[ignore]
async fn redis() {
    check("redis", "DBINE_TEST_REDIS_URL", "Redis").await;
}

#[tokio::test]
#[ignore]
async fn valkey() {
    check("valkey", "DBINE_TEST_VALKEY_URL", "Valkey").await;
}

#[tokio::test]
#[ignore]
async fn dragonfly() {
    check("dragonfly", "DBINE_TEST_DRAGONFLY_URL", "Dragonfly").await;
}
