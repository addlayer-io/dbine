//! "Comparar configuración" against a real Apache Drill: read the options,
//! boot options and storage plugins, then run the script that changes one
//! harmless system option (`planner.width.max_per_node`) and the one that
//! resets it, reading it back each time. The option is reset at the end
//! even when an assertion fails.
//!
//! ```sh
//! DBINE_TEST_DRILL_URL=http://localhost:25847 \
//!   cargo test -p dbine-driver-drill --test settings -- --ignored
//! ```

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Session, Setting};

const OPTION: &str = "planner.width.max_per_node";

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_DRILL_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "drill".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    })
}

fn find(got: &ServerSettings, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == SCOPE_SERVER && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} missing"))
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

#[tokio::test]
#[ignore]
async fn drill() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_DRILL_URL not set: skipped");
        return;
    };
    let d = dbine_driver_drill::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let (d2, c2) = (d.clone(), c.clone());
    // On its own task, so a failed assertion still reaches the reset below.
    let result = tokio::spawn(async move {
        let (d, c) = (d2, c2);
        let mut s = d.connect(&c, None).await.unwrap();
        let got = s.server_settings(None).await.unwrap();
        assert!(!got.version.is_empty());
        let width = find(&got, OPTION);
        assert_eq!(width.kind.as_deref(), Some("integer"));
        assert_eq!(width.default, width.value);
        assert_eq!(width.source.as_deref(), Some("default"));
        assert_eq!(width.restart, Some(false));
        assert!(!width.read_only);
        assert!(width.description.is_some());
        assert_eq!(
            find(&got, "exec.enable_union_type").kind.as_deref(),
            Some("bool")
        );
        // DBine's own request option.
        assert!(find(&got, "drill.exec.http.rest.errors.verbose").host_specific);
        // Boot options.
        let port = find(&got, "boot.drill.exec.http.port");
        assert_eq!(port.value.as_deref(), Some("8047"));
        assert_eq!(port.restart, Some(true));
        assert!(port.host_specific);
        let password = find(&got, "boot.drill.exec.net_proxy.http.password");
        assert_eq!(password.value, None);
        assert!(password.hash.is_some());
        assert!(got
            .settings
            .iter()
            .all(|x| !x.name.starts_with("boot.drill.exec.options.")
                && !x.name.starts_with("boot.java")));
        // Storage plugins.
        let dfs = got
            .extensions
            .iter()
            .find(|e| e.name == "dfs")
            .expect("dfs plugin");
        assert_eq!(dfs.kind, "storage plugin");
        assert_eq!(dfs.status.as_deref(), Some("file"));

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
        let after = find(&s.server_settings(None).await.unwrap(), OPTION);
        assert_eq!(after.value.as_deref(), Some("3"));
        assert_eq!(after.source.as_deref(), Some("ALTER SYSTEM"));
        for sql in tab_units(d.as_ref(), &d.settings_script(&set(None)).unwrap()) {
            run(&mut s, &sql).await;
        }
        let back = find(&s.server_settings(None).await.unwrap(), OPTION);
        assert_eq!(back.value, width.value);
        assert_eq!(back.source.as_deref(), Some("default"));
    });
    let outcome = result.await;
    let mut s = d.connect(&c, None).await.unwrap();
    run(&mut s, &format!("ALTER SYSTEM RESET `{OPTION}`")).await;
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
