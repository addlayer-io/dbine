//! "Comparar configuración" against the Power BI test tenant (spec §9.2;
//! there is no Power BI image), skipped without it: the sample model on the
//! shared-capacity workspace and on the Fabric one, read through read-only
//! connections. Nothing is changed (the driver has no settings script).
//!
//! ```text
//! DBINE_TEST_POWERBI_TENANT=… DBINE_TEST_POWERBI_CLIENT_ID=… DBINE_TEST_POWERBI_CLIENT_SECRET=…
//! DBINE_TEST_POWERBI_WORKSPACE_PRO=… DBINE_TEST_POWERBI_WORKSPACE_FABRIC=… DBINE_TEST_POWERBI_MODEL=…
//! cargo test -p dbine-driver-powerbi --test settings -- --ignored --nocapture
//! ```

use dbine_driver::settings::{SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, ServerSettings};

fn env(k: &str) -> Option<String> {
    std::env::var(format!("DBINE_TEST_POWERBI_{k}"))
        .ok()
        .filter(|v| !v.is_empty())
}

/// A read-only service-principal connection to `workspace`.
fn sp(workspace: &str) -> Option<ConnectionConfig> {
    let mut c = ConnectionConfig {
        driver: "powerbi".into(),
        read_only: true,
        ..Default::default()
    };
    for (k, v) in [
        ("auth_mode", "entra_sp".to_string()),
        ("tenant", env("TENANT")?),
        ("client_id", env("CLIENT_ID")?),
        ("client_secret", env("CLIENT_SECRET")?),
        ("workspace", workspace.to_string()),
    ] {
        c.options.insert(k.into(), v);
    }
    Some(c)
}

fn value<'a>(got: &'a ServerSettings, scope: &str, name: &str) -> Option<&'a str> {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .and_then(|x| x.value.as_deref())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn powerbi() {
    let (Some(pro), Some(fabric), Some(model)) =
        (env("WORKSPACE_PRO"), env("WORKSPACE_FABRIC"), env("MODEL"))
    else {
        eprintln!("DBINE_TEST_POWERBI_* not set: skipped");
        return;
    };
    let d = dbine_driver_powerbi::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    for (workspace, dedicated) in [(pro, false), (fabric, true)] {
        let Some(cfg) = sp(&workspace) else {
            eprintln!("DBINE_TEST_POWERBI_TENANT / CLIENT_* not set: skipped");
            return;
        };
        let mut s = d.connect(&cfg, Some(&model)).await.expect("connect");
        let got = s.server_settings(Some(&model)).await.unwrap();
        eprintln!("{workspace}: {:?} {:?}", got.edition, got.notes);
        assert_eq!(got.version, "Power BI");
        assert_eq!(
            value(&got, SCOPE_SERVER, "workspace.on_dedicated_capacity"),
            Some(if dedicated { "true" } else { "false" })
        );
        if dedicated {
            assert!(value(&got, SCOPE_SERVER, "capacity.sku").is_some());
            assert!(got
                .edition
                .as_deref()
                .is_some_and(|e| e.starts_with("Fabric")));
        } else {
            assert_eq!(got.edition.as_deref(), Some("Pro (capacidad compartida)"));
        }
        assert!(value(&got, SCOPE_DATABASE, "is_refreshable").is_some());
        assert!(got.notes.iter().any(|n| n.contains("tenantsettings")));
    }
}
