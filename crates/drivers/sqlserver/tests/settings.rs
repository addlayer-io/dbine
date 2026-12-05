//! "Comparar configuración" against real servers: read the server's
//! configuration and a temp database's, run the script that gives that
//! database other settings (and the server a harmless other value of one
//! option and a trace flag), read them back, and put everything back even
//! when an assertion fails. Each test reads its URL
//! (`mssql://user:pass@host:port`) and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//! DBINE_TEST_SQLSERVER2025_URL='mssql://sa:Pw_12345!@localhost:27202' \
//! DBINE_TEST_BABELFISH_URL='mssql://babelfish_user:12345678@localhost:25714' \
//!   cargo test -p dbine-driver-sqlserver --test settings -- --ignored --test-threads=1
//! ```
//!
//! The server-wide change is `cost threshold for parallelism` one above
//! its value and trace flag 3226 (no success messages for backups in the
//! error log), both restored by the driver's own script before the test
//! ends. Babelfish's script isn't run: `sp_babelfish_configure … 'server'`
//! leaves an `ALTER DATABASE` setting behind that only PostgreSQL's port
//! removes; the unit tests check its text.

use dbine_driver::settings::{
    ExtensionChange, ServerSettings, Setting, SettingChange, SettingsChanges, EXTENSION_INSTALL,
    EXTENSION_REMOVE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

const DB: &str = "dbine_settings";
const COST: &str = "cost threshold for parallelism";
const SHOW: &str = "show advanced options";
const FLAG: &str = "3226";

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        trust_server_certificate: true,
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_sqlserver::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn quiet(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    if let Err(e) = s.execute(sql, 10, &mut out).await {
        eprintln!("cleanup: {sql}: {e}");
    }
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} «{name}» missing; notes: {:?}", got.notes))
}

fn value(got: &ServerSettings, scope: &str, name: &str) -> Option<String> {
    find(got, scope, name).value
}

fn flag_on(got: &ServerSettings) -> bool {
    got.extensions
        .iter()
        .any(|e| e.kind == "trace flag" && e.name == FLAG && e.scope == SCOPE_SERVER)
}

fn change(scope: &str, name: &str, value: Option<&str>, restart: Option<bool>) -> SettingChange {
    SettingChange {
        scope: scope.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart,
    }
}

fn trace_flag(action: &str) -> ExtensionChange {
    ExtensionChange {
        scope: SCOPE_SERVER.into(),
        name: FLAG.into(),
        kind: "trace flag".into(),
        version: None,
        action: action.into(),
    }
}

/// What the server had before: `cost threshold for parallelism`, `show
/// advanced options` and whether the flag was on.
struct Before {
    cost: String,
    show: String,
    flag: bool,
}

/// The driver's script that puts the server back as it was.
fn restore(d: &Arc<dyn Driver>, before: &Before) -> Vec<String> {
    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![
                change(SCOPE_SERVER, COST, Some(&before.cost), Some(false)),
                change(SCOPE_SERVER, SHOW, Some(&before.show), Some(false)),
            ],
            extensions: if before.flag {
                vec![]
            } else {
                vec![trace_flag(EXTENSION_REMOVE)]
            },
        })
        .unwrap();
    script.statements
}

async fn check(id: &str, env: &str) {
    let Some(cfg) = cfg(id, env) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let d = driver(id);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, Some("master")).await.unwrap();
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.unwrap();
    let server = admin.server_settings(None).await.unwrap();
    let before = Before {
        cost: value(&server, SCOPE_SERVER, COST).unwrap(),
        show: value(&server, SCOPE_SERVER, SHOW).unwrap(),
        flag: flag_on(&server),
    };

    let result = async {
        // Without a database: the server's only.
        assert!(server.settings.iter().all(|x| x.scope == SCOPE_SERVER));
        let mut s = d.connect(&cfg, Some(DB)).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        assert!(!got.version.is_empty());
        assert!(got
            .edition
            .as_deref()
            .is_some_and(|e| e.contains("Edition")));

        let memory = find(&got, SCOPE_SERVER, "max server memory (MB)");
        assert_eq!(memory.unit.as_deref(), Some("MB"));
        assert_eq!(memory.kind.as_deref(), Some("integer"));
        assert_eq!(memory.restart, Some(false));
        assert_eq!(memory.category.as_deref(), Some("sp_configure (advanced)"));
        assert_eq!(memory.default.as_deref(), Some("2147483647"));
        assert!(memory.description.is_some());
        assert!(!memory.read_only && !memory.host_specific);
        // Configured 0, runs as 16: not waiting for anything.
        assert!(!find(&got, SCOPE_SERVER, "min server memory (MB)").pending_restart);
        assert_eq!(
            find(&got, SCOPE_SERVER, "user connections").restart,
            Some(true)
        );
        let remote = find(&got, SCOPE_SERVER, "remote access");
        assert_eq!(remote.kind.as_deref(), Some("bool"));
        assert_eq!(remote.category.as_deref(), Some("sp_configure"));
        assert_eq!(
            find(&got, SCOPE_SERVER, "network packet size (B)")
                .unit
                .as_deref(),
            Some("B")
        );
        let collation = find(&got, SCOPE_SERVER, "Collation");
        assert!(collation.read_only);
        assert_eq!(collation.category.as_deref(), Some("SERVERPROPERTY"));
        assert!(find(&got, SCOPE_SERVER, "ServerName").host_specific);
        assert_eq!(
            value(&got, SCOPE_SERVER, "ProductVersion").as_deref(),
            Some(got.version.as_str())
        );

        let maxdop = find(&got, SCOPE_DATABASE, "MAXDOP");
        assert_eq!(maxdop.kind.as_deref(), Some("integer"));
        assert_eq!(maxdop.default.as_deref(), Some("0"));
        assert_eq!(
            value(&got, SCOPE_DATABASE, "MAXDOP (FOR SECONDARY)").as_deref(),
            Some("PRIMARY")
        );
        let legacy = find(&got, SCOPE_DATABASE, "LEGACY_CARDINALITY_ESTIMATION");
        assert_eq!(legacy.kind.as_deref(), Some("bool"));
        assert_eq!(legacy.value.as_deref(), Some("OFF"));
        let recovery = find(&got, SCOPE_DATABASE, "RECOVERY");
        assert_eq!(recovery.kind.as_deref(), Some("enum"));
        assert_eq!(recovery.value.as_deref(), Some("FULL"));
        assert_eq!(
            find(&got, SCOPE_DATABASE, "COMPATIBILITY_LEVEL")
                .kind
                .as_deref(),
            Some("integer")
        );
        assert_eq!(
            find(&got, SCOPE_DATABASE, "TARGET_RECOVERY_TIME")
                .unit
                .as_deref(),
            Some("s")
        );
        assert!(find(&got, SCOPE_DATABASE, "CATALOG_COLLATION").read_only);
        assert_eq!(
            find(&got, SCOPE_DATABASE, "QUERY_STORE.MAX_STORAGE_SIZE_MB")
                .unit
                .as_deref(),
            Some("MB")
        );
        drop(s);

        // The script, run as the app's query tab would, on a connection
        // to master (its USE goes to the database).
        let cost: i64 = before.cost.parse().unwrap();
        let other_cost = (cost + 1).to_string();
        let script = d
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    change(SCOPE_SERVER, COST, Some(&other_cost), Some(false)),
                    change(SCOPE_DATABASE, "MAXDOP", Some("2"), Some(false)),
                    change(
                        SCOPE_DATABASE,
                        "MAXDOP (FOR SECONDARY)",
                        Some("1"),
                        Some(false),
                    ),
                    change(
                        SCOPE_DATABASE,
                        "LEGACY_CARDINALITY_ESTIMATION",
                        Some("ON"),
                        None,
                    ),
                    change(SCOPE_DATABASE, "RECOVERY", Some("SIMPLE"), None),
                    change(SCOPE_DATABASE, "ALLOW_SNAPSHOT_ISOLATION", Some("ON"), None),
                    change(SCOPE_DATABASE, "READ_COMMITTED_SNAPSHOT", Some("ON"), None),
                    change(SCOPE_DATABASE, "PARAMETERIZATION", Some("FORCED"), None),
                    change(SCOPE_DATABASE, "TARGET_RECOVERY_TIME", Some("30"), None),
                    change(
                        SCOPE_DATABASE,
                        "QUERY_STORE.MAX_STORAGE_SIZE_MB",
                        Some("200"),
                        None,
                    ),
                    change(
                        SCOPE_DATABASE,
                        "QUERY_STORE.STALE_QUERY_THRESHOLD_DAYS",
                        Some("10"),
                        None,
                    ),
                ],
                extensions: if before.flag {
                    vec![]
                } else {
                    vec![trace_flag(EXTENSION_INSTALL)]
                },
            })
            .unwrap();
        eprintln!("{}", script.statements.join("\n"));
        let mut tab = d.connect(&cfg, Some("master")).await.unwrap();
        for sql in &script.statements {
            run(&mut tab, sql).await;
        }
        drop(tab);

        let mut s = d.connect(&cfg, Some(DB)).await.unwrap();
        let after = s.server_settings(Some(DB)).await.unwrap();
        for (scope, name, want) in [
            (SCOPE_SERVER, COST, other_cost.as_str()),
            (SCOPE_DATABASE, "MAXDOP", "2"),
            (SCOPE_DATABASE, "MAXDOP (FOR SECONDARY)", "1"),
            (SCOPE_DATABASE, "LEGACY_CARDINALITY_ESTIMATION", "ON"),
            (SCOPE_DATABASE, "RECOVERY", "SIMPLE"),
            (SCOPE_DATABASE, "ALLOW_SNAPSHOT_ISOLATION", "ON"),
            (SCOPE_DATABASE, "READ_COMMITTED_SNAPSHOT", "ON"),
            (SCOPE_DATABASE, "PARAMETERIZATION", "FORCED"),
            (SCOPE_DATABASE, "TARGET_RECOVERY_TIME", "30"),
            (SCOPE_DATABASE, "QUERY_STORE.MAX_STORAGE_SIZE_MB", "200"),
            (
                SCOPE_DATABASE,
                "QUERY_STORE.STALE_QUERY_THRESHOLD_DAYS",
                "10",
            ),
        ] {
            assert_eq!(value(&after, scope, name).as_deref(), Some(want), "{name}");
        }
        assert!(flag_on(&after), "trace flag {FLAG} on");
        drop(s);

        // Back to the defaults the driver knows: MAXDOP 0, the secondary's
        // the primary's.
        let script = d
            .settings_script(&SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    change(SCOPE_DATABASE, "MAXDOP", None, Some(false)),
                    change(SCOPE_DATABASE, "MAXDOP (FOR SECONDARY)", None, Some(false)),
                ],
                extensions: vec![],
            })
            .unwrap();
        let mut tab = d.connect(&cfg, Some(DB)).await.unwrap();
        for sql in &script.statements {
            run(&mut tab, sql).await;
        }
        let back = tab.server_settings(Some(DB)).await.unwrap();
        assert_eq!(value(&back, SCOPE_DATABASE, "MAXDOP").as_deref(), Some("0"));
        assert_eq!(
            value(&back, SCOPE_DATABASE, "MAXDOP (FOR SECONDARY)").as_deref(),
            Some("PRIMARY")
        );
        drop(tab);
    };
    // Put the server back and drop the database even when an assertion
    // fails.
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    for sql in restore(&d, &before) {
        quiet(&mut admin, &sql).await;
    }
    let _ = admin.drop_database(DB).await;
    let now = admin.server_settings(None).await.unwrap();
    assert_eq!(value(&now, SCOPE_SERVER, COST), Some(before.cost.clone()));
    assert_eq!(value(&now, SCOPE_SERVER, SHOW), Some(before.show.clone()));
    assert_eq!(flag_on(&now), before.flag);
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sqlserver() {
    check("sqlserver", "DBINE_TEST_SQLSERVER_URL").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sqlserver2025() {
    check("sqlserver", "DBINE_TEST_SQLSERVER2025_URL").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn babelfish() {
    let Some(cfg) = cfg("babelfish", "DBINE_TEST_BABELFISH_URL") else {
        eprintln!("DBINE_TEST_BABELFISH_URL not set: skipped");
        return;
    };
    let d = driver("babelfish");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(Some("master")).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(got
        .edition
        .as_deref()
        .is_some_and(|e| e.starts_with("Babelfish for PostgreSQL (PostgreSQL ")));
    let work_mem = find(&got, SCOPE_SERVER, "work_mem");
    assert_eq!(work_mem.unit.as_deref(), Some("kB"));
    assert_eq!(work_mem.kind.as_deref(), Some("integer"));
    assert_eq!(work_mem.restart, Some(false));
    assert!(work_mem.description.is_some());
    assert_eq!(
        find(&got, SCOPE_SERVER, "shared_buffers").restart,
        Some(true)
    );
    assert!(find(&got, SCOPE_SERVER, "server_version").read_only);
    assert!(find(&got, SCOPE_SERVER, "babelfishpg_tds.port").host_specific);
    // Set by this connection, not by the server's configuration.
    assert!(find(&got, SCOPE_SERVER, "application_name").host_specific);
    let hatch = find(
        &got,
        SCOPE_SERVER,
        "babelfishpg_tsql.escape_hatch_storage_options",
    );
    assert_eq!(hatch.kind.as_deref(), Some("enum"));
    // May hold a password: only its hash leaves the driver.
    let archive = find(&got, SCOPE_SERVER, "archive_command");
    assert_eq!(archive.value, None);
    assert_eq!(archive.hash.as_deref().map(str::len), Some(64));
    assert!(got
        .extensions
        .iter()
        .any(|e| e.name == "babelfishpg_tsql" && e.scope == SCOPE_SERVER && e.version.is_some()));
    assert!(got
        .notes
        .iter()
        .any(|n| n.contains("Babelfish no tiene configuración propia por base")));
    assert!(got.settings.iter().all(|x| x.scope == SCOPE_SERVER));

    let script = d
        .settings_script(&SettingsChanges {
            database: None,
            settings: vec![
                change(
                    SCOPE_SERVER,
                    "babelfishpg_tsql.escape_hatch_storage_options",
                    Some("strict"),
                    Some(false),
                ),
                change(SCOPE_SERVER, "work_mem", Some("8192"), Some(false)),
            ],
            extensions: vec![],
        })
        .unwrap();
    assert_eq!(
        script.statements,
        vec![
            "EXEC sys.sp_babelfish_configure N'babelfishpg_tsql.escape_hatch_storage_options', N'strict', N'server'"
        ]
    );
    assert!(script
        .warnings
        .iter()
        .any(|w| w.contains("ALTER SYSTEM SET \"work_mem\" = '8192';")));
}
