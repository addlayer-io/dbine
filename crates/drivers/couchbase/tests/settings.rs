//! "Comparar configuración" against a real, provisioned node (see
//! `integration.rs`, which provisions it), skipped without
//! `DBINE_TEST_COUCHBASE_URL`:
//!
//! ```sh
//! DBINE_TEST_COUCHBASE_URL=http://localhost:25893 DBINE_TEST_COUCHBASE_MGMT_PORT=25891 \
//!   cargo test -p dbine-driver-couchbase --test settings -- --ignored
//! ```
//!
//! Reads the cluster's settings and those of a temp bucket it creates and
//! drops (even when an assertion fails). Couchbase has no script: its
//! settings change only through REST.

use dbine_driver::settings::{SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::ConnectionConfig;
use std::collections::BTreeMap;

const USER: &str = "Administrator";
const PASS: &str = "secreto1";
const BUCKET: &str = "dbine_settings";

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_COUCHBASE_URL").ok()?).expect("URL");
    let mut c = ConnectionConfig {
        driver: "couchbase".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(USER.into()),
        password: Some(PASS.into()),
        ..Default::default()
    };
    c.options.insert(
        "mgmt_port".into(),
        std::env::var("DBINE_TEST_COUCHBASE_MGMT_PORT").unwrap_or_else(|_| "8091".into()),
    );
    Some(c)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn couchbase() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_COUCHBASE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_couchbase::drivers()
        .into_iter()
        .next()
        .unwrap();
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let _ = s.drop_database(BUCKET).await;
    let options: BTreeMap<String, String> = [("ram_quota", "100"), ("eviction", "valueOnly")]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    s.create_database_with(BUCKET, &options).await.unwrap();

    let outcome = {
        let (d, cfg) = (d.clone(), cfg.clone());
        tokio::spawn(async move {
            let mut s = d.connect(&cfg, Some(BUCKET)).await.unwrap();
            let got = s.server_settings(Some(BUCKET)).await.unwrap();
            assert!(!got.version.is_empty());
            assert!(got.edition.as_deref().unwrap().ends_with("Edition"));
            assert!(got.notes.is_empty(), "{:?}", got.notes);
            let find = |scope: &str, name: &str| {
                got.settings
                    .iter()
                    .find(|x| x.scope == scope && x.name == name)
                    .cloned()
                    .unwrap_or_else(|| panic!("{scope} {name} missing"))
            };
            let quota = find(SCOPE_SERVER, "memoryQuota");
            assert_eq!(quota.unit.as_deref(), Some("MB"));
            assert_eq!(quota.kind.as_deref(), Some("integer"));
            assert_eq!(
                find(SCOPE_SERVER, "autoFailover.timeout").unit.as_deref(),
                Some("s")
            );
            assert!(find(SCOPE_SERVER, "querySettings.queryTmpSpaceDir").host_specific);
            let pass = find(SCOPE_SERVER, "alerts.emailServer.pass");
            assert_eq!(pass.value, None);
            assert!(pass.hash.is_some());
            assert!(find(SCOPE_SERVER, "indexes.storageMode").value.is_some());
            assert!(got
                .extensions
                .iter()
                .any(|e| e.name == "kv" && e.version.is_some()));
            assert_eq!(
                find(SCOPE_DATABASE, "ramQuota").value.as_deref(),
                Some("100")
            );
            assert_eq!(find(SCOPE_DATABASE, "ramQuota").unit.as_deref(), Some("MB"));
            assert_eq!(
                find(SCOPE_DATABASE, "evictionPolicy").value.as_deref(),
                Some("valueOnly")
            );
            assert_eq!(
                find(SCOPE_DATABASE, "flushEnabled").value.as_deref(),
                Some("false")
            );
            assert!(find(SCOPE_DATABASE, "bucketType").read_only);
        })
        .await
    };
    s.drop_database(BUCKET).await.unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
