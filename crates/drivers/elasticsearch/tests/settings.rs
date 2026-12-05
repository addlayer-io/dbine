//! "Comparar configuración" against real clusters: read the cluster's and
//! nodes' settings and plugins, then run the script that sets a harmless
//! dynamic setting (`search.max_buckets`) and the one that puts it back,
//! and read it back each time. The setting is reset at the end even when an
//! assertion fails. Each test reads its variable and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_ELASTICSEARCH_URL=http://localhost:25520 \
//! DBINE_TEST_OPENSEARCH_URL=http://localhost:25521 \
//! DBINE_TEST_OPENDISTRO_URL=http://localhost:25524 \
//!   cargo test -p dbine-driver-elasticsearch --test settings -- --ignored --test-threads=1
//! ```

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

const KEY: &str = "search.max_buckets";

async fn open(driver: &str, url: &str) -> Box<dyn Session> {
    let d = dbine_driver_elasticsearch::drivers()
        .into_iter()
        .find(|d| d.info().id == driver)
        .unwrap();
    let (host, login) = split_login(url);
    let cfg = ConnectionConfig {
        driver: driver.into(),
        host,
        username: login.as_ref().map(|l| l.0.clone()),
        password: login.as_ref().map(|l| l.1.clone()),
        ..Default::default()
    };
    d.connect(&cfg, None).await.unwrap()
}

/// `http://u:p@host` → (`http://host`, (u, p)).
fn split_login(url: &str) -> (String, Option<(String, String)>) {
    let Some((scheme, rest)) = url.split_once("://") else {
        return (url.into(), None);
    };
    match rest.split_once('@') {
        Some((login, host)) => {
            let (u, p) = login.split_once(':').unwrap_or((login, ""));
            (format!("{scheme}://{host}"), Some((u.into(), p.into())))
        }
        None => (url.into(), None),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    s.execute(text, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    assert!(out.errors.is_empty(), "{text}: {:?}", out.errors);
}

async fn check(driver: &'static str, env: &str, file: &'static str, edition: &'static str) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    // In its own task, so the setting is put back when an assertion fails.
    let u = url.clone();
    let outcome = tokio::spawn(async move { body(driver, &u, file, edition).await }).await;
    let mut s = open(driver, &url).await;
    let mut out = QueryOutcome::default();
    let _ = s
        .execute(
            &format!("PUT /_cluster/settings\n{{\"persistent\": {{\"{KEY}\": null}}}}"),
            10,
            &mut out,
        )
        .await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn body(driver: &str, url: &str, file: &str, edition: &str) {
    let d = dbine_driver_elasticsearch::drivers()
        .into_iter()
        .find(|d| d.info().id == driver)
        .unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = open(driver, url).await;
    {
        let got = s.server_settings(Some("default")).await.unwrap();
        assert!(!got.version.is_empty());
        assert!(got.version.chars().next().unwrap().is_ascii_digit());
        assert!(
            got.edition.as_deref().is_some_and(|e| e.contains(edition)),
            "{:?}",
            got.edition
        );
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        let find = |name: &str| {
            got.settings
                .iter()
                .find(|x| x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{name} missing"))
        };
        let wm = find("cluster.routing.allocation.disk.watermark.low");
        assert_eq!(wm.scope, SCOPE_SERVER);
        assert_eq!(wm.value.as_deref(), Some("85%"));
        assert_eq!(wm.default.as_deref(), Some("85%"));
        assert_eq!(wm.source.as_deref(), Some("default"));
        assert_eq!(wm.restart, Some(false));
        assert_eq!(wm.category.as_deref(), Some("cluster"));
        let dt = find("discovery.type");
        assert_eq!(dt.value.as_deref(), Some("single-node"));
        assert_eq!(dt.source.as_deref(), Some(file));
        assert_eq!(dt.restart, Some(true));
        assert!(find("path.home").host_specific);
        assert!(find("node.name").host_specific);
        assert!(find("cluster.name").host_specific);
        assert_eq!(find("network.host").kind.as_deref(), Some("list"));
        assert_eq!(find(KEY).kind.as_deref(), Some("integer"));
        if driver != "elasticsearch" {
            assert!(!got.extensions.is_empty());
            assert!(got
                .extensions
                .iter()
                .all(|e| e.kind == "plugin" && e.version.is_some()));
        }

        // The script that sets the setting, run as the app's query tab
        // would, and the one that puts it back.
        let script = |value: Option<&str>| {
            d.settings_script(&SettingsChanges {
                database: None,
                settings: vec![SettingChange {
                    scope: SCOPE_SERVER.into(),
                    name: KEY.into(),
                    value: value.map(str::to_string),
                    unit: None,
                    restart: Some(false),
                }],
                extensions: vec![],
            })
            .unwrap()
        };
        for st in script(Some("12345")).statements {
            run(&mut s, &st).await;
        }
        let after = s.server_settings(None).await.unwrap();
        let set = after.settings.iter().find(|x| x.name == KEY).unwrap();
        assert_eq!(set.value.as_deref(), Some("12345"));
        assert_eq!(set.source.as_deref(), Some("persistent"));
        for st in script(None).statements {
            run(&mut s, &st).await;
        }
        let back = s.server_settings(None).await.unwrap();
        let reset = back.settings.iter().find(|x| x.name == KEY).unwrap();
        assert_eq!(reset.source.as_deref(), Some("default"));
    }
}

#[tokio::test]
#[ignore]
async fn elasticsearch() {
    check(
        "elasticsearch",
        "DBINE_TEST_ELASTICSEARCH_URL",
        "elasticsearch.yml",
        "Basic",
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn opensearch() {
    check(
        "opensearch",
        "DBINE_TEST_OPENSEARCH_URL",
        "opensearch.yml",
        "OpenSearch",
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn opendistro() {
    check(
        "opendistro",
        "DBINE_TEST_OPENDISTRO_URL",
        "elasticsearch.yml",
        "Open Distro",
    )
    .await;
}
