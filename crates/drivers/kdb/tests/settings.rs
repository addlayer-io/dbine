//! "Comparar configuración" against a real kdb+ (`dbine-test-kdb`, see
//! `tests/live.rs` for building it with a license), skipped without
//! `DBINE_TEST_KDB_URL`:
//!
//! ```sh
//! DBINE_TEST_KDB_URL=127.0.0.1:15000:dbine:dbinepass \
//!   cargo test -p dbine-driver-kdb --test settings -- --ignored
//! ```
//!
//! The process is shared: the script changes only `\W` (the week offset,
//! which only `week$` reads) and puts it back in the same run, even when an
//! assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

/// `host:port[:user:password]` from `DBINE_TEST_KDB_URL`.
fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_KDB_URL").ok()?;
    let mut parts = url.splitn(4, ':');
    let host = parts.next().unwrap_or("127.0.0.1").to_string();
    let port = parts.next().and_then(|p| p.parse().ok()).unwrap_or(5000);
    Some(ConnectionConfig {
        host,
        port,
        username: parts.next().map(str::to_string),
        password: parts.next().map(str::to_string),
        options: [("tcps".to_string(), "false".to_string())].into(),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, q: &str) {
    let mut out = QueryOutcome::default();
    s.execute(q, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{q}: {e}"));
}

#[tokio::test]
#[ignore]
async fn kdb_settings() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_KDB_URL not set: skipped");
        return;
    };
    let d = dbine_driver_kdb::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&c, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(
        got.version
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit()),
        "{}",
        got.version
    );
    let find = |name: &str| {
        got.settings
            .iter()
            .find(|x| x.scope == SCOPE_SERVER && x.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} missing: {:?}", got.settings))
    };
    let gc = find("\\g");
    assert_eq!(gc.kind.as_deref(), Some("enum"));
    assert_eq!(gc.restart, Some(false));
    assert_eq!(find("\\T").unit.as_deref(), Some("s"));
    assert_eq!(find("\\t").unit.as_deref(), Some("ms"));
    assert!(find("\\p").host_specific);
    assert!(find("\\E").read_only);
    assert_eq!(find("\\c").kind.as_deref(), Some("list"));
    let before = find("\\W").value.unwrap();
    let other = if before == "3" { "4" } else { "3" };

    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![SettingChange {
                scope: SCOPE_SERVER.into(),
                name: "\\W".into(),
                value: Some(other.into()),
                unit: None,
                restart: Some(false),
            }],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(script.statements, vec![format!("\\W {other}")]);
    let expected = other.to_string();
    let result = async move {
        for q in &script.statements {
            run(&mut s, q).await;
        }
        let after = s.server_settings(None).await.unwrap();
        let w = after
            .settings
            .iter()
            .find(|x| x.name == "\\W")
            .and_then(|x| x.value.clone());
        assert_eq!(w.as_deref(), Some(expected.as_str()));
    };
    let outcome = tokio::spawn(result).await;
    let mut s = d.connect(&c, None).await.unwrap();
    run(&mut s, &format!("\\W {before}")).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
