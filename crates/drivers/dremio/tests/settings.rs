//! "Comparar configuración" against a real Dremio OSS: read the options,
//! boot options, a temp NAS source's policies and the sources, then run the
//! script that changes one harmless system option
//! (`planner.width.max_per_node`) and the one that resets it, reading it
//! back each time. The option is reset and the source dropped at the end
//! even when an assertion fails. The test creates the first user if needed.
//!
//! ```sh
//! DBINE_TEST_DREMIO_URL=http://localhost:25947 \
//!   cargo test -p dbine-driver-dremio --test settings -- --ignored
//! ```

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Session, Setting};
use serde_json::{json, Value};
use std::time::Duration;

const USER: &str = "dbine";
const PASS: &str = "secreto123";
const SOURCE: &str = "dbine_settings_src";
const OPTION: &str = "planner.width.max_per_node";

fn cfg() -> Option<(ConnectionConfig, String)> {
    let raw = std::env::var("DBINE_TEST_DREMIO_URL").ok()?;
    let url = reqwest::Url::parse(&raw).expect("URL");
    let c = ConnectionConfig {
        driver: "dremio".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(USER.into()),
        password: Some(PASS.into()),
        ..Default::default()
    };
    Some((c, raw.trim_end_matches('/').to_string()))
}

/// A fresh Dremio has no users: create the first one (ignored if it exists)
/// and log in.
async fn token(http: &reqwest::Client, base: &str) -> String {
    for _ in 0..60 {
        if http
            .get(format!("{base}/apiv2/server_status"))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let _ = http
        .put(format!("{base}/apiv2/bootstrap/firstuser"))
        .header("Authorization", "_dremionull")
        .json(&json!({"userName": USER, "firstName": "DB", "lastName": "Ine", "email": "dbine@example.com", "createdAt": 1700000000000u64, "password": PASS}))
        .send()
        .await;
    let login: Value = http
        .post(format!("{base}/apiv2/login"))
        .json(&json!({"userName": USER, "password": PASS}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    format!("_dremio{}", login["token"].as_str().unwrap())
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn dremio() {
    let Some((c, base)) = cfg() else {
        eprintln!("DBINE_TEST_DREMIO_URL not set: skipped");
        return;
    };
    let http = reqwest::Client::new();
    let auth = token(&http, &base).await;
    let d = dbine_driver_dremio::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&c, None).await.unwrap();
    let _ = admin.drop_database(SOURCE).await;
    let r = http
        .post(format!("{base}/api/v3/catalog"))
        .header("Authorization", &auth)
        .json(&json!({"entityType": "source", "name": SOURCE, "type": "NAS", "config": {"path": "/tmp"}}))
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
        let (d, c) = (d2, c2);
        let mut s = d.connect(&c, None).await.unwrap();
        let got = s.server_settings(Some(SOURCE)).await.unwrap();
        assert!(!got.version.is_empty());
        assert!(!got.version.contains('-'), "{}", got.version);
        let width = find(&got, SCOPE_SERVER, OPTION);
        assert_eq!(width.kind.as_deref(), Some("integer"));
        assert_eq!(width.source.as_deref(), Some("default"));
        assert_eq!(width.restart, Some(false));
        assert_eq!(
            find(&got, SCOPE_SERVER, "planner.enable_join_optimization")
                .kind
                .as_deref(),
            Some("bool")
        );
        // One row per option: the job's own rows are left out.
        let mut names: Vec<(&str, &str)> = got
            .settings
            .iter()
            .map(|x| (x.scope.as_str(), x.name.as_str()))
            .collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);
        let port = find(&got, SCOPE_SERVER, "boot.dremio.exec.http.port");
        assert_eq!(port.restart, Some(true));
        assert!(port.host_specific);
        // The source's.
        assert_eq!(
            find(&got, SCOPE_DATABASE, "type").value.as_deref(),
            Some("NAS")
        );
        let names_refresh = find(&got, SCOPE_DATABASE, "names_refresh_hours");
        assert_eq!(names_refresh.unit.as_deref(), Some("h"));
        assert!(names_refresh.value.is_some());
        assert_eq!(
            find(&got, SCOPE_DATABASE, "auto_promote").kind.as_deref(),
            Some("bool")
        );
        let src = got
            .extensions
            .iter()
            .find(|e| e.name == SOURCE)
            .expect("the source");
        assert_eq!(src.kind, "source");
        assert_eq!(src.status.as_deref(), Some("NAS"));

        let set = |value: Option<&str>| SettingsChanges {
            database: None,
            settings: vec![SettingChange {
                scope: SCOPE_SERVER.into(),
                name: OPTION.into(),
                value: value.map(str::to_string),
                unit: None,
                restart: Some(false),
            }],
            extensions: vec![],
        };
        for sql in tab_units(d.as_ref(), &d.settings_script(&set(Some("3"))).unwrap()) {
            run(&mut s, &sql).await;
        }
        let after = find(
            &s.server_settings(None).await.unwrap(),
            SCOPE_SERVER,
            OPTION,
        );
        assert_eq!(after.value.as_deref(), Some("3"));
        assert_eq!(after.source.as_deref(), Some("ALTER SYSTEM"));
        for sql in tab_units(d.as_ref(), &d.settings_script(&set(None)).unwrap()) {
            run(&mut s, &sql).await;
        }
        let back = find(
            &s.server_settings(None).await.unwrap(),
            SCOPE_SERVER,
            OPTION,
        );
        assert_eq!(back.value, width.value);
        assert_eq!(back.source.as_deref(), Some("default"));
    });
    let outcome = result.await;
    run(&mut admin, &format!("ALTER SYSTEM RESET \"{OPTION}\"")).await;
    admin.drop_database(SOURCE).await.unwrap();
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
