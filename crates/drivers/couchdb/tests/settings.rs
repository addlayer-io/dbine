//! "Comparar configuración" against a real server
//! (`DBINE_TEST_COUCHDB_URL`, `http://user:pass@host:port`, a server
//! admin), skipped without it:
//!
//! ```sh
//! DBINE_TEST_COUCHDB_URL=http://admin:secret@localhost:25202 \
//!   cargo test -p dbine-driver-couchdb --test settings -- --ignored
//! ```
//!
//! Reads the node's configuration and a temp database's limits, then runs
//! the script that sets the database's `_revs_limit` and a key of a section
//! of its own (`[dbine_settings] probe`, which CouchDB ignores) and the one
//! that deletes that key. The database and the key go away even when an
//! assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, ServerSettings, Session};
use std::sync::Arc;

const DB: &str = "dbine_settings";
const PROBE: &str = "dbine_settings/probe";

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_COUCHDB_URL").ok()?;
    let rest = url.strip_prefix("http://")?;
    let (auth, host) = rest.split_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (h, p) = host.trim_end_matches('/').split_once(':')?;
    Some(ConnectionConfig {
        driver: "couchdb".into(),
        host: h.into(),
        port: p.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    })
}

fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
    SettingChange {
        scope: scope.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart: None,
    }
}

async fn run_script(d: &Arc<dyn Driver>, s: &mut Box<dyn Session>, settings: Vec<SettingChange>) {
    let script = d
        .settings_script(&SettingsChanges {
            database: Some(DB.into()),
            settings,
            extensions: vec![],
        })
        .unwrap();
    for sql in &script.statements {
        let mut out = QueryOutcome::default();
        s.execute(sql, 10, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Option<dbine_driver::Setting> {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
}

#[tokio::test]
#[ignore]
async fn couchdb() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_COUCHDB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_couchdb::drivers().into_iter().next().unwrap();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let _ = s.drop_database(DB).await;
    s.create_database(DB).await.unwrap();

    let outcome = {
        let (d, cfg) = (d.clone(), cfg.clone());
        tokio::spawn(async move {
            let mut s = d.connect(&cfg, Some(DB)).await.unwrap();
            let got = s.server_settings(Some(DB)).await.unwrap();
            assert!(!got.version.is_empty());
            let get = |scope: &str, name: &str| {
                find(&got, scope, name).unwrap_or_else(|| panic!("{scope} {name} missing"))
            };
            let port = get(SCOPE_SERVER, "chttpd/port");
            assert!(port.host_specific);
            assert_eq!(port.kind.as_deref(), Some("integer"));
            assert_eq!(port.category.as_deref(), Some("chttpd"));
            assert!(get(SCOPE_SERVER, "couchdb/database_dir").host_specific);
            // The admin's password hash and the cookie secret are sealed.
            let admin = get(SCOPE_SERVER, "admins/admin");
            assert_eq!(admin.value, None);
            assert_eq!(admin.hash.as_deref().map(str::len), Some(64));
            assert_eq!(get(SCOPE_SERVER, "chttpd_auth/secret").value, None);
            let revs = get(SCOPE_DATABASE, "revs_limit");
            assert_eq!(revs.value.as_deref(), Some("1000"));
            assert!(!revs.read_only);
            assert!(get(SCOPE_DATABASE, "q").read_only);
            assert_eq!(
                get(SCOPE_DATABASE, "partitioned").value.as_deref(),
                Some("false")
            );
            assert!(got.extensions.iter().any(|e| e.name == "partitioned"));

            run_script(
                &d,
                &mut s,
                vec![
                    change(SCOPE_DATABASE, "revs_limit", Some("500")),
                    change(SCOPE_SERVER, PROBE, Some("on it's way")),
                ],
            )
            .await;
            let after = s.server_settings(Some(DB)).await.unwrap();
            assert_eq!(
                find(&after, SCOPE_DATABASE, "revs_limit").and_then(|x| x.value),
                Some("500".into())
            );
            assert_eq!(
                find(&after, SCOPE_SERVER, PROBE).and_then(|x| x.value),
                Some("on it's way".into())
            );
            run_script(&d, &mut s, vec![change(SCOPE_SERVER, PROBE, None)]).await;
            let after = s.server_settings(None).await.unwrap();
            assert!(find(&after, SCOPE_SERVER, PROBE).is_none());
        })
        .await
    };
    // The key and the database go even when an assertion failed.
    if outcome.is_err() {
        let mut out = QueryOutcome::default();
        let _ = s
            .execute(
                "DELETE /_node/_local/_config/dbine_settings/probe",
                10,
                &mut out,
            )
            .await;
    }
    s.drop_database(DB).await.unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
