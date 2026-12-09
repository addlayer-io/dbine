//! "Comparar configuración" against a real server
//! (`DBINE_TEST_FIREBIRD_URL`), skipped without it. It creates a database
//! file next to the connected one, reads the server's `RDB$CONFIG` and the
//! new database's properties and modules, runs the script that gives it
//! another character set, linger and SQL SECURITY (as the app's query tab
//! would), reads them back and drops the file, also when an assertion
//! fails:
//!
//! ```sh
//! DBINE_TEST_FIREBIRD_URL=firebird://dbine:dbine@localhost:25602//var/lib/firebird/data/test.fdb \
//!   cargo test -p dbine-driver-firebird --test settings -- --ignored --nocapture
//! ```
//!
//! `firebird.conf` isn't touched: Firebird changes it only by editing the
//! file, which the unit tests' warnings cover.

use dbine_driver::settings::{
    SettingChange, SettingsChanges, EXTENSION_INSTALL, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Session, Setting};

fn config() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_FIREBIRD_URL").ok()?;
    let rest = url.strip_prefix("firebird://")?;
    let (cred, addr) = rest.split_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (hostport, path) = addr.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    Some(ConnectionConfig {
        driver: "firebird".into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: path.into(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    if let Err(e) = s.execute(sql, 10, &mut out).await {
        panic!("{sql}\n→ {e}");
    }
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn server_settings() {
    let Some(base) = config() else {
        eprintln!("DBINE_TEST_FIREBIRD_URL not set; skipping");
        return;
    };
    let d = dbine_driver_firebird::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&base, None).await.unwrap();
    let folder = base
        .database
        .rsplit_once('/')
        .map(|(dir, _)| dir.to_string())
        .unwrap();
    let file = format!("{folder}/dbine_settings.fdb");
    let _ = admin.drop_database(&file).await;
    admin.create_database(&file).await.unwrap();

    let body = {
        let (d, mut cfg, file) = (d.clone(), base.clone(), file.clone());
        cfg.database = file.clone();
        tokio::spawn(async move {
            let mut s = d.connect(&cfg, None).await.unwrap();
            // A UDR function: its module is an extension of the database.
            run(
                &mut s,
                "CREATE FUNCTION DBINE_FRAC (X DOUBLE PRECISION) RETURNS DOUBLE PRECISION \
                 EXTERNAL NAME 'udf_compat!UC_frac' ENGINE UDR",
            )
            .await;
            let got = s.server_settings(Some(&file)).await.unwrap();
            eprintln!(
                "{} {:?}: {} settings, extensions {:?}, notes {:?}",
                got.version,
                got.edition,
                got.settings.len(),
                got.extensions,
                got.notes
            );
            assert!(!got.version.is_empty());
            assert!(got.notes.is_empty(), "{:?}", got.notes);

            // firebird.conf through RDB$CONFIG.
            let pages = find(&got, SCOPE_SERVER, "DefaultDbCachePages");
            assert_eq!(pages.kind.as_deref(), Some("integer"));
            assert_eq!(pages.restart, Some(true));
            assert!(pages.default.is_some() && pages.source.is_some());
            assert_eq!(
                find(&got, SCOPE_SERVER, "TempCacheLimit").unit.as_deref(),
                Some("B")
            );
            assert_eq!(
                find(&got, SCOPE_SERVER, "Providers").kind.as_deref(),
                Some("list")
            );
            assert_eq!(
                find(&got, SCOPE_SERVER, "ServerMode").kind.as_deref(),
                Some("enum")
            );
            assert_eq!(
                find(&got, SCOPE_SERVER, "TcpNoNagle").kind.as_deref(),
                Some("bool")
            );
            assert!(find(&got, SCOPE_SERVER, "RemoteServicePort").host_specific);
            assert!(find(&got, SCOPE_SERVER, "SecurityDatabase").host_specific);

            // The database's own.
            let page = find(&got, SCOPE_DATABASE, "page_size");
            assert!(page.read_only);
            assert_eq!(page.unit.as_deref(), Some("B"));
            assert_eq!(
                find(&got, SCOPE_DATABASE, "sql_dialect").value.as_deref(),
                Some("3")
            );
            assert_eq!(
                find(&got, SCOPE_DATABASE, "default_character_set")
                    .value
                    .as_deref(),
                Some("NONE")
            );
            assert_eq!(
                find(&got, SCOPE_DATABASE, "linger").value.as_deref(),
                Some("0")
            );
            assert!(find(&got, SCOPE_DATABASE, "forced_writes").value.is_some());
            assert!(got.extensions.iter().any(|e| e.name == "udf_compat"
                && e.kind == "module"
                && e.scope == SCOPE_DATABASE));

            // Without a database, only the server's.
            let server = s.server_settings(None).await.unwrap();
            assert!(!server.settings.is_empty());
            assert!(!server.settings.iter().any(|x| x.scope == SCOPE_DATABASE));
            assert!(server.extensions.is_empty());

            // The script, run as the app's query tab would.
            let change = |name: &str, value: &str| SettingChange {
                scope: SCOPE_DATABASE.into(),
                name: name.into(),
                value: Some(value.into()),
                unit: None,
                restart: Some(false),
            };
            let script = d
                .settings_script(&SettingsChanges {
                    database: Some(file.clone()),
                    settings: vec![
                        change("default_character_set", "UTF8"),
                        change("linger", "30"),
                        change("default_sql_security", "DEFINER"),
                        change("page_buffers", "4096"),
                    ],
                    extensions: vec![dbine_driver::settings::ExtensionChange {
                        scope: SCOPE_DATABASE.into(),
                        name: "udf_compat".into(),
                        kind: "module".into(),
                        version: None,
                        action: EXTENSION_INSTALL.into(),
                    }],
                })
                .unwrap();
            eprintln!("{script:#?}");
            assert!(script
                .warnings
                .iter()
                .any(|w| w.contains("gfix -buffers 4096")));
            // As the app's query tab runs it: the statements joined with
            // blank lines, split on `;`, each unit on its own.
            let text = script.statements.join("\n\n");
            let units = d.split_script(&text);
            assert_eq!(units.len(), script.statements.len(), "{text}");
            for u in &units {
                run(&mut s, &u.text).await;
            }
            run(&mut s, "COMMIT").await;
            drop(s);
            let mut s = d.connect(&cfg, None).await.unwrap();
            let after = s.server_settings(Some(&file)).await.unwrap();
            for (name, value) in [
                ("default_character_set", "UTF8"),
                ("linger", "30"),
                ("default_sql_security", "DEFINER"),
            ] {
                assert_eq!(
                    find(&after, SCOPE_DATABASE, name).value.as_deref(),
                    Some(value),
                    "{name}"
                );
            }
        })
    };
    let outcome = body.await;
    admin.drop_database(&file).await.unwrap();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
