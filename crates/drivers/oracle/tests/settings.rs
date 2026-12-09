//! "Comparar configuración" against a real server: the instance's
//! parameters, the PDB's own ones and its defaults, the options and
//! components; then the script that gives the PDB another
//! `open_cursors` and another default tablespace type, run as the app's
//! query tab would, read back, and both put back as they were (also when
//! an assertion fails). Connected to a PDB as a user with the V$ views
//! (SYSTEM on the test container), skipped without the URL:
//!
//! ```sh
//! DBINE_TEST_ORACLE_ADMIN_URL=oracle://system:Secret123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test settings -- --ignored --nocapture
//! ```
//!
//! Server-wide parameters aren't changed: the test server is shared. Their
//! statements are checked by the unit tests.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, QueryOutcome, ServerSettings, Session, Setting};

fn config() -> Option<ConnectionConfig> {
    config_from(&std::env::var("DBINE_TEST_ORACLE_ADMIN_URL").ok()?)
}

fn config_from(url: &str) -> Option<ConnectionConfig> {
    let rest = url.strip_prefix("oracle://")?;
    let (cred, addr) = rest.rsplit_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (hostport, service) = addr.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    Some(cfg)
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
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORACLE_ADMIN_URL not set; skipping");
        return;
    };
    let d = dbine_driver_oracle::drivers().remove(0);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let schema = cfg.username.clone().unwrap().to_ascii_uppercase();
    let mut admin = d.connect(&cfg, None).await.unwrap();

    // What the script changes, to put it back.
    let before = admin.server_settings(Some(&schema)).await.unwrap();
    let tbs_type = find(&before, SCOPE_DATABASE, "default_tbs_type")
        .value
        .unwrap();
    let cursors = find(&before, SCOPE_DATABASE, "open_cursors");
    let cursors_value: u32 = cursors.value.as_deref().unwrap().parse().unwrap();
    // Set in the PDB itself: put back with SET; else (inherited from the
    // root, or the default) with RESET.
    let own = matches!(
        cursors.source.as_deref(),
        Some("ALTER SYSTEM" | "SPFILE" | "PDB")
    );

    let body = {
        let (d, cfg, schema, tbs_type) = (d.clone(), cfg.clone(), schema.clone(), tbs_type.clone());
        tokio::spawn(async move {
            let mut s = d.connect(&cfg, None).await.unwrap();
            let got = s.server_settings(Some(&schema)).await.unwrap();
            eprintln!(
                "{} {:?}: {} settings, {} extensions, notes {:?}",
                got.version,
                got.edition,
                got.settings.len(),
                got.extensions.len(),
                got.notes
            );
            let pending: Vec<&str> = got
                .settings
                .iter()
                .filter(|x| x.pending_restart)
                .map(|x| x.name.as_str())
                .collect();
            eprintln!("pending restart: {pending:?}");
            assert!(!got.version.is_empty());
            assert!(got.edition.is_some());
            assert!(got.notes.is_empty(), "{:?}", got.notes);
            assert!(got.settings.len() > 300);

            // A PDB's own parameter, from the database scope.
            let c = find(&got, SCOPE_DATABASE, "open_cursors");
            assert_eq!(c.kind.as_deref(), Some("integer"));
            assert_eq!(c.restart, Some(false));
            assert!(c.description.is_some() && c.category.is_some() && c.source.is_some());
            let p = find(&got, SCOPE_SERVER, "processes");
            // Dynamic since 23ai.
            assert!(p.restart.is_some());
            assert_eq!(p.kind.as_deref(), Some("integer"));
            let b = find(&got, SCOPE_SERVER, "db_block_size");
            assert!(b.read_only);
            assert_eq!(b.unit.as_deref(), Some("B"));
            let sga = got
                .settings
                .iter()
                .find(|x| x.name == "sga_target")
                .unwrap();
            assert_eq!(sga.unit.as_deref(), Some("B"));
            let cf = find(&got, SCOPE_SERVER, "control_files");
            assert_eq!(cf.kind.as_deref(), Some("list"));
            assert!(cf.host_specific);
            assert_eq!(cf.restart, Some(true));
            // From the root's SPFILE (inherited, in a PDB).
            assert!(matches!(cf.source.as_deref(), Some("CDB$ROOT" | "SPFILE")));
            let om = got
                .settings
                .iter()
                .find(|x| x.name == "optimizer_mode")
                .unwrap();
            assert_eq!(om.kind.as_deref(), Some("enum"));
            // As the engine writes it (`all_rows` in 23ai).
            assert!(om
                .default
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case("ALL_ROWS")));
            // A secret never comes in the clear.
            let proxy = find(&got, SCOPE_SERVER, "http_proxy");
            assert_eq!(proxy.value, None);
            // The database's defaults and the server's modes.
            assert!(find(&got, SCOPE_DATABASE, "nls_characterset").read_only);
            assert!(find(&got, SCOPE_DATABASE, "default_permanent_tablespace")
                .value
                .is_some());
            let log = find(&got, SCOPE_SERVER, "log_mode");
            assert!(matches!(
                log.value.as_deref(),
                Some("ARCHIVELOG" | "NOARCHIVELOG")
            ));
            // Options and components.
            assert!(got
                .extensions
                .iter()
                .any(|e| e.kind == "option" && e.name == "Partitioning" && e.status.is_some()));
            assert!(got.extensions.iter().any(|e| e.kind == "component"
                && e.name == "CATALOG"
                && e.scope == SCOPE_DATABASE
                && e.version.is_some()));

            // Without a database, everything is the server's.
            let server = s.server_settings(None).await.unwrap();
            assert_eq!(find(&server, SCOPE_SERVER, "open_cursors").value, c.value);
            assert!(!server.settings.iter().any(|x| x.scope == SCOPE_DATABASE));

            // The script that gives the PDB other values, run as the app's
            // query tab would.
            let other_type = if tbs_type == "BIGFILE" {
                "SMALLFILE"
            } else {
                "BIGFILE"
            };
            let change = |name: &str, value: String| SettingChange {
                scope: SCOPE_DATABASE.into(),
                name: name.into(),
                value: Some(value),
                unit: None,
                restart: Some(false),
            };
            let script = d
                .settings_script(&SettingsChanges {
                    database: Some(schema.clone()),
                    settings: vec![
                        change("open_cursors", (cursors_value + 1).to_string()),
                        change("default_tbs_type", other_type.into()),
                    ],
                    extensions: vec![],
                })
                .unwrap();
            eprintln!("{:#?}", script);
            // As the app's query tab runs it: the statements joined with
            // blank lines, cut by SQL*Plus's rules, each unit on its own (a
            // statement sent with its `;` fails with ORA-00933/ORA-00922).
            let text = script.statements.join("\n\n");
            let units = d.split_script(&text);
            assert_eq!(units.len(), script.statements.len(), "{text}");
            for u in &units {
                run(&mut s, &u.text).await;
            }
            let after = s.server_settings(Some(&schema)).await.unwrap();
            let c = find(&after, SCOPE_DATABASE, "open_cursors");
            assert_eq!(c.value, Some((cursors_value + 1).to_string()));
            assert_eq!(c.source.as_deref(), Some("ALTER SYSTEM"));
            assert_eq!(
                find(&after, SCOPE_DATABASE, "default_tbs_type")
                    .value
                    .as_deref(),
                Some(other_type)
            );
        })
    };
    let outcome = body.await;

    // Put back what the script changed, whatever happened.
    run(
        &mut admin,
        &format!("ALTER DATABASE SET DEFAULT {tbs_type} TABLESPACE"),
    )
    .await;
    if own {
        run(
            &mut admin,
            &format!("ALTER SYSTEM SET open_cursors = {cursors_value} SCOPE=BOTH"),
        )
        .await;
    } else {
        run(&mut admin, "ALTER SYSTEM RESET open_cursors SCOPE=BOTH").await;
    }
    let restored = admin.server_settings(Some(&schema)).await.unwrap();
    assert_eq!(
        find(&restored, SCOPE_DATABASE, "default_tbs_type").value,
        Some(tbs_type)
    );
    let c = find(&restored, SCOPE_DATABASE, "open_cursors");
    assert_eq!(c.value, cursors.value);
    // A SET leaves it marked as changed by ALTER SYSTEM until a restart.
    if !own {
        assert_eq!(c.source, cursors.source);
    }
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// A user with only CREATE SESSION (made here and dropped at the end,
/// also when an assertion fails): what it can't read comes as notes,
/// never as an error.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn server_settings_without_grants() {
    const USER: &str = "DBINE_TEST_SETTINGS_USER";
    const PASSWORD: &str = "DbineSettings_2026";
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ORACLE_ADMIN_URL not set; skipping");
        return;
    };
    let d = dbine_driver_oracle::drivers().remove(0);
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let drop_user = format!(
        "BEGIN EXECUTE IMMEDIATE 'DROP USER {USER} CASCADE'; \
         EXCEPTION WHEN OTHERS THEN IF SQLCODE != -1918 THEN RAISE; END IF; END;"
    );
    run(&mut admin, &drop_user).await;
    run(
        &mut admin,
        &format!("CREATE USER {USER} IDENTIFIED BY \"{PASSWORD}\""),
    )
    .await;
    run(&mut admin, &format!("GRANT CREATE SESSION TO {USER}")).await;

    let body = {
        let (d, mut cfg) = (d.clone(), cfg.clone());
        cfg.username = Some(USER.into());
        cfg.password = Some(PASSWORD.into());
        tokio::spawn(async move {
            let mut s = d.connect(&cfg, None).await.unwrap();
            let got = s.server_settings(Some(USER)).await.unwrap();
            eprintln!(
                "{} {:?}: {} settings, {} extensions, notes {:#?}",
                got.version,
                got.edition,
                got.settings.len(),
                got.extensions.len(),
                got.notes
            );
            assert!(!got.version.is_empty());
            assert!(got.edition.is_some());
            // DATABASE_PROPERTIES is everyone's.
            assert!(find(&got, SCOPE_DATABASE, "nls_characterset")
                .value
                .is_some());
            // Neither V$SYSTEM_PARAMETER nor V$PARAMETER, nor DBA_REGISTRY.
            assert!(got.notes.iter().any(|n| n.contains("SELECT_CATALOG_ROLE")));
            assert!(got.notes.iter().any(|n| n.contains("DBA_REGISTRY")));
        })
    };
    let outcome = body.await;
    run(&mut admin, &drop_user).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
