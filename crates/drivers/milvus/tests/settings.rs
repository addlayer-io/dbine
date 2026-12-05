//! "Comparar configuración" against a real Milvus: the server's parameters
//! from the management port, a temp database's properties, and the script
//! that gives that database other properties, run and read back. Reads
//! `DBINE_TEST_MILVUS_URL` and `DBINE_TEST_MILVUS_ADMIN` (the management
//! port, 9091 inside the container); skipped without the URL.
//!
//! ```sh
//! DBINE_TEST_MILVUS_URL=http://127.0.0.1:25065 DBINE_TEST_MILVUS_ADMIN=http://127.0.0.1:25066 \
//!   cargo test -p dbine-driver-milvus --test settings -- --ignored
//! ```
//!
//! The server's parameters are only read (the test server is shared);
//! their warning is checked by the unit tests. The database `dbine_op_settings`
//! is dropped at the end, even when a check fails.

mod support;

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use support::*;

const DB: &str = "dbine_op_settings";

fn admin() -> Option<String> {
    std::env::var("DBINE_TEST_MILVUS_ADMIN").ok()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_server_and_a_database() {
    let Some(url) = url() else { return };
    let d = dbine_driver_milvus::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin_cfg = cfg(&url, false);
    if let Some(a) = admin() {
        admin_cfg.options.insert("management".into(), a);
    }
    let mut s = connect(&admin_cfg, None).await.unwrap();
    let _ = run(
        &mut s,
        &format!("POST /v2/vectordb/databases/drop\n{{\"dbName\":\"{DB}\"}}"),
    )
    .await;
    run(
        &mut s,
        &format!(
            "POST /v2/vectordb/databases/create\n{{\"dbName\":\"{DB}\",\"properties\":{{\"database.max.collections\":\"9\"}}}}"
        ),
    )
    .await
    .unwrap();
    let test = async {
        let mut s = connect(&admin_cfg, Some(DB)).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(!got.version.is_empty());
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{scope} {name} missing"))
        };
        let max = find(SCOPE_DATABASE, "database.max.collections");
        assert_eq!(max.value.as_deref(), Some("9"));
        assert_eq!(max.kind.as_deref(), Some("integer"));
        if admin().is_some() {
            assert!(got.edition.is_some());
            let len = find(SCOPE_SERVER, "proxy.maxnamelength");
            assert!(len
                .value
                .as_deref()
                .is_some_and(|v| v.parse::<u32>().is_ok()));
            assert_eq!(len.source.as_deref(), Some("FileSource"));
            assert_eq!(len.category.as_deref(), Some("proxy"));
            assert!(find(SCOPE_SERVER, "localstorage.path").host_specific);
            assert!(find(SCOPE_SERVER, "system_info.build_version").read_only);
            // Milvus hides credentials and addresses: never shown.
            assert!(!got
                .settings
                .iter()
                .any(|x| x.name == "minio.secretaccesskey"));
            assert!(got.notes.iter().any(|n| n.contains("oculta")));
            assert!(got
                .settings
                .iter()
                .all(|x| x.value.as_deref() != Some("*****")));
        } else {
            assert!(got.notes.iter().any(|n| n.contains("9091")));
        }
        drop(s);

        // The script, run as the app's query tab would.
        let change = |name: &str, value: Option<&str>| SettingChange {
            scope: SCOPE_DATABASE.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        };
        let script = d
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    change("database.max.collections", None),
                    change("timezone", Some("America/Argentina/Buenos_Aires")),
                    change("database.force.deny.reading", Some("false")),
                ],
                extensions: vec![],
            })
            .unwrap();
        assert_eq!(script.statements.len(), 2);
        let mut s = connect(&admin_cfg, Some(DB)).await.unwrap();
        for text in &script.statements {
            run(&mut s, text)
                .await
                .unwrap_or_else(|e| panic!("{text}: {e}"));
        }
        let after = s.server_settings(Some(DB)).await.unwrap();
        let db = |name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.scope == SCOPE_DATABASE && x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(db("database.max.collections"), None);
        assert_eq!(
            db("timezone").as_deref(),
            Some("America/Argentina/Buenos_Aires")
        );
        assert_eq!(db("database.force.deny.reading").as_deref(), Some("false"));
    };
    let cleanup = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        run(
            &mut s,
            &format!("POST /v2/vectordb/databases/drop\n{{\"dbName\":\"{DB}\"}}"),
        )
        .await
        .unwrap();
    };
    guarded(test, cleanup).await;
}
