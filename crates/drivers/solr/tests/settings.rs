//! "Comparar configuración" against real servers (ignored by default), the
//! same containers as `integration.rs`:
//!
//! ```sh
//! DBINE_TEST_SOLR_URL=http://localhost:25522 DBINE_TEST_SOLRCLOUD_URL=http://localhost:25523 \
//!   cargo test -p dbine-driver-solr --test settings -- --ignored --test-threads=1
//! ```
//!
//! Standalone is only read: a core's overlay may live in a configset other
//! cores share. On SolrCloud the test creates its own `dbine_settings`
//! collection (with its own copy of `_default`) and a cluster property,
//! runs the script that changes them and the one that puts them back, and
//! drops what it created, also when an assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

const COLL: &str = "dbine_settings";
const PROP: &str = "ext.dbine_settings";

fn driver() -> Arc<dyn Driver> {
    dbine_driver_solr::drivers().remove(0)
}

async fn session(url: &str) -> Box<dyn Session> {
    let cfg = ConnectionConfig {
        driver: "solr".into(),
        host: url.into(),
        ..Default::default()
    };
    driver().connect(&cfg, None).await.expect("connect")
}

async fn run(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    s.execute(text, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert!(out.errors.is_empty(), "{text}: {:?}", out.errors);
}

async fn quiet(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    let _ = s.execute(text, 100, &mut out).await;
}

fn change(name: &str, value: Option<&str>) -> SettingChange {
    SettingChange {
        scope: SCOPE_SERVER.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart: Some(false),
    }
}

fn value_of(got: &dbine_driver::ServerSettings, name: &str) -> Option<String> {
    got.settings
        .iter()
        .find(|x| x.name == name)
        .and_then(|x| x.value.clone())
}

#[tokio::test]
#[ignore]
async fn standalone_reads() {
    let Ok(url) = std::env::var("DBINE_TEST_SOLR_URL") else {
        eprintln!("DBINE_TEST_SOLR_URL not set: skipped");
        return;
    };
    assert!(driver().capabilities().server_settings);
    let mut s = session(&url).await;
    let got = s.server_settings(Some("default")).await.unwrap();
    assert!(got.version.starts_with(|c: char| c.is_ascii_digit()));
    assert_eq!(got.edition.as_deref(), Some("Standalone"));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing"))
    };
    let xmx = find("-Xmx");
    assert_eq!(xmx.restart, Some(true));
    assert_eq!(xmx.category.as_deref(), Some("jvm"));
    assert!(find("solr.solr.home").host_specific);
    assert!(find("java.version").read_only);
    // Jetty's stop key is a secret.
    if let Some(k) = got.settings.iter().find(|x| x.name == "STOP.KEY") {
        assert_eq!(k.value, None);
        assert_eq!(k.hash.as_deref().map(str::len), Some(64));
    }
    // Each core's configuration, from its solrconfig.xml.
    let commit = got
        .settings
        .iter()
        .find(|x| x.name.ends_with("/updateHandler.autoCommit.maxTime"))
        .expect("a core's autoCommit");
    assert_eq!(commit.restart, Some(false));
    assert_eq!(commit.kind.as_deref(), Some("integer"));
    assert!(commit.source.is_some());
}

#[tokio::test]
#[ignore]
async fn solrcloud_script_round_trip() {
    let Ok(url) = std::env::var("DBINE_TEST_SOLRCLOUD_URL") else {
        eprintln!("DBINE_TEST_SOLRCLOUD_URL not set: skipped");
        return;
    };
    let mut admin = session(&url).await;
    quiet(&mut admin, &format!("DELETE /solr/{COLL}?if_exists=true")).await;
    run(&mut admin, &format!("PUT /solr/{COLL}")).await;
    let u = url.clone();
    let outcome = tokio::spawn(async move { round_trip(&u).await }).await;
    quiet(&mut admin, &format!("DELETE /solr/{COLL}?if_exists=true")).await;
    quiet(
        &mut admin,
        &format!("GET /solr/admin/configs?action=DELETE&name={COLL}.AUTOCREATED"),
    )
    .await;
    quiet(
        &mut admin,
        &format!("GET /solr/admin/collections?action=CLUSTERPROP&name={PROP}"),
    )
    .await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn round_trip(url: &str) {
    let d = driver();
    assert!(d.supports_settings_script());
    let mut s = session(url).await;
    let got = s.server_settings(None).await.unwrap();
    assert_eq!(got.edition.as_deref(), Some("SolrCloud"));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let max_time = format!("{COLL}/updateHandler.autoCommit.maxTime");
    let before = got.settings.iter().find(|x| x.name == max_time).unwrap();
    assert_eq!(before.source.as_deref(), Some("solrconfig.xml"));
    assert_eq!(before.category.as_deref(), Some(COLL));
    assert!(got
        .settings
        .iter()
        .any(|x| x.name == "zkHost" && x.host_specific));
    assert!(got
        .extensions
        .iter()
        .all(|e| e.kind != "module" || e.version.as_deref() == Some(got.version.as_str())));

    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![
                change(&max_time, Some("23456")),
                change(&format!("{COLL}/userProps.dbine.x"), Some("y")),
                change(PROP, Some("on")),
            ],
            extensions: vec![],
        })
        .unwrap();
    for st in &script.statements {
        run(&mut s, st).await;
    }
    let after = s.server_settings(None).await.unwrap();
    let set = after.settings.iter().find(|x| x.name == max_time).unwrap();
    assert_eq!(set.value.as_deref(), Some("23456"));
    assert_eq!(set.source.as_deref(), Some("configoverlay.json"));
    assert_eq!(
        value_of(&after, &format!("{COLL}/userProps.dbine.x")).as_deref(),
        Some("y")
    );
    let prop = after.settings.iter().find(|x| x.name == PROP).unwrap();
    assert_eq!(prop.value.as_deref(), Some("on"));
    assert_eq!(prop.source.as_deref(), Some("clusterprops.json"));

    // Back to what solrconfig.xml says, and no cluster property.
    let back = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![
                change(&max_time, None),
                change(&format!("{COLL}/userProps.dbine.x"), None),
                change(PROP, None),
            ],
            extensions: vec![],
        })
        .unwrap();
    for st in &back.statements {
        run(&mut s, st).await;
    }
    let reset = s.server_settings(None).await.unwrap();
    let again = reset.settings.iter().find(|x| x.name == max_time).unwrap();
    assert_eq!(again.value, before.value);
    assert_eq!(again.source.as_deref(), Some("solrconfig.xml"));
    assert!(!reset.settings.iter().any(|x| x.name == PROP));
    assert!(value_of(&reset, &format!("{COLL}/userProps.dbine.x")).is_none());
}
