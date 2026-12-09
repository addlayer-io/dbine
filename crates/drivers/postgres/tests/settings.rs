//! "Comparar configuración" against real servers: read the server's
//! settings and a temp database's, then run the script that gives that
//! database other settings and read them back. Each test reads
//! `DBINE_TEST_<ENGINE>_URL` (`postgres://user:pass@host:port/db`) and is
//! skipped without it:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//! DBINE_TEST_COCKROACH_URL=postgres://root@localhost:26014/defaultdb \
//! DBINE_TEST_CRATEDB_URL=postgres://crate@localhost:25021/doc \
//! DBINE_TEST_RISINGWAVE_URL=postgres://root@localhost:25023/dev \
//! DBINE_TEST_MATERIALIZE_URL=postgres://materialize@localhost:25024/materialize \
//! DBINE_TEST_H2_URL=postgres://sa:sa@localhost:25025/test \
//!   cargo test -p dbine-driver-postgres --test settings -- --ignored --test-threads=1
//! ```
//!
//! `ALTER SYSTEM` is not run: the test servers are shared. Its statements
//! are checked by the unit tests; the database-level ones run here. On
//! CockroachDB, CrateDB and RisingWave one harmless server-wide setting
//! (the OIDC button's text, how often table statistics refresh, after how
//! long a slow DDL is reported) goes through the script and back to its
//! default, restored even when an assertion fails, and only when it was at
//! its default to begin with. Materialize's `ALTER SYSTEM` needs its
//! internal superuser, which the test server doesn't expose.

use dbine_driver::settings::{
    ExtensionChange, SettingChange, SettingsChanges, EXTENSION_INSTALL, SCOPE_DATABASE,
    SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

const DB: &str = "dbine_settings";

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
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
    let _ = s.execute(sql, 10, &mut out).await;
}

async fn check(id: &str, env: &str) {
    let Some(admin_cfg) = cfg(id, env) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let d = driver(id);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&admin_cfg, None).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(&mut admin, &format!("CREATE DATABASE {DB}")).await;

    let result = async {
        let mut s = d.connect(&admin_cfg, Some(DB)).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(!got.version.is_empty());
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("{scope} {name} missing"))
        };
        let work_mem = find(SCOPE_SERVER, "work_mem");
        assert_eq!(work_mem.unit.as_deref(), Some("kB"));
        assert_eq!(work_mem.kind.as_deref(), Some("integer"));
        assert_eq!(work_mem.restart, Some(false));
        assert!(work_mem.description.is_some());
        assert_eq!(find(SCOPE_SERVER, "shared_buffers").restart, Some(true));
        assert!(find(SCOPE_SERVER, "server_version").read_only);
        assert!(find(SCOPE_SERVER, "port").host_specific);
        // Set by this connection, not by the server's configuration.
        assert!(find(SCOPE_SERVER, "application_name").host_specific);
        let conninfo = find(SCOPE_SERVER, "primary_conninfo");
        assert_eq!(conninfo.value, None);
        assert_eq!(conninfo.hash.as_deref().map(str::len), Some(64));
        assert!(find(SCOPE_DATABASE, "encoding").read_only);
        assert!(got
            .extensions
            .iter()
            .any(|e| e.name == "plpgsql" && e.scope == SCOPE_DATABASE && e.version.is_some()));
        drop(s);

        // The script that gives the database other settings and an
        // extension, run as the app's query tab would.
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
                    change("work_mem", Some("8MB")),
                    change("search_path", Some("\"$user\", public")),
                    change("connection_limit", Some("7")),
                ],
                extensions: vec![ExtensionChange {
                    scope: SCOPE_DATABASE.into(),
                    name: "pg_trgm".into(),
                    kind: "extension".into(),
                    version: None,
                    action: EXTENSION_INSTALL.into(),
                }],
            })
            .unwrap();
        let mut s = d.connect(&admin_cfg, Some(DB)).await.unwrap();
        for sql in tab_units(d.as_ref(), &script) {
            run(&mut s, &sql).await;
        }
        drop(s);
        let mut s = d.connect(&admin_cfg, Some(DB)).await.unwrap();
        let after = s.server_settings(Some(DB)).await.unwrap();
        let db = |name: &str| {
            after
                .settings
                .iter()
                .find(|x| x.scope == SCOPE_DATABASE && x.name == name)
                .and_then(|x| x.value.clone())
        };
        assert_eq!(db("work_mem").as_deref(), Some("8MB"));
        assert_eq!(db("search_path").as_deref(), Some("\"$user\", public"));
        assert_eq!(db("connection_limit").as_deref(), Some("7"));
        assert!(after.extensions.iter().any(|e| e.name == "pg_trgm"));
        drop(s);
    };
    // Clean up even when an assertion fails.
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test]
#[ignore]
async fn postgres() {
    check("postgres", "DBINE_TEST_POSTGRES_URL").await;
}

#[tokio::test]
#[ignore]
async fn timescaledb() {
    check("timescaledb", "DBINE_TEST_TIMESCALEDB_URL").await;
}

#[tokio::test]
#[ignore]
async fn yugabyte() {
    check("yugabytedb", "DBINE_TEST_YUGABYTE_URL").await;
}

/// The setting named `name` of `scope` in `got`.
fn find(got: &dbine_driver::ServerSettings, scope: &str, name: &str) -> dbine_driver::Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

/// What the app's query tab runs of `script`: its statements joined as the
/// tab opens them (a blank line), cut by the driver's splitter, one unit
/// per statement.
fn tab_units(d: &dyn Driver, script: &dbine_driver::SyncScript) -> Vec<String> {
    let text = script.statements.join("\n\n");
    let units = d.split_script(&text);
    assert_eq!(units.len(), script.statements.len(), "{text}");
    units.into_iter().map(|u| u.text).collect()
}

/// Runs the script `d` writes for `changes` as the app's query tab does.
async fn run_script(d: &Arc<dyn Driver>, s: &mut Box<dyn Session>, changes: SettingsChanges) {
    let script = d.settings_script(&changes).unwrap();
    assert!(!script.statements.is_empty(), "{script:?}");
    for sql in tab_units(d.as_ref(), &script) {
        run(s, &sql).await;
    }
}

fn server_change(name: &str, value: Option<&str>) -> SettingChange {
    SettingChange {
        scope: SCOPE_SERVER.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart: Some(false),
    }
}

#[tokio::test]
#[ignore]
async fn cockroachdb() {
    const BUTTON: &str = "server.oidc_authentication.button_text";
    let Some(admin_cfg) = cfg("cockroachdb", "DBINE_TEST_COCKROACH_URL") else {
        eprintln!("DBINE_TEST_COCKROACH_URL not set: skipped");
        return;
    };
    let d = driver("cockroachdb");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&admin_cfg, None).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB} CASCADE")).await;
    run(&mut admin, &format!("CREATE DATABASE {DB}")).await;

    let result = async {
        let mut s = d.connect(&admin_cfg, Some(DB)).await.unwrap();
        let got = s.server_settings(Some(DB)).await.unwrap();
        assert!(!got.version.is_empty() && !got.version.contains("Cockroach"));
        assert!(got.edition.as_deref().unwrap().starts_with("CockroachDB"));
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        let rangefeed = find(&got, SCOPE_SERVER, "kv.rangefeed.enabled");
        assert_eq!(rangefeed.kind.as_deref(), Some("bool"));
        assert_eq!(rangefeed.restart, Some(false));
        assert_eq!(rangefeed.category.as_deref(), Some("kv"));
        assert!(rangefeed.description.is_some() && rangefeed.default.is_some());
        assert!(find(&got, SCOPE_SERVER, "version").read_only);
        let secret = find(&got, SCOPE_SERVER, "cluster.secret");
        assert_eq!(secret.value, None);
        assert_eq!(secret.hash.as_deref().map(str::len), Some(64));
        assert!(secret.host_specific);
        let replicas = find(&got, SCOPE_SERVER, "num_replicas");
        assert_eq!(replicas.kind.as_deref(), Some("integer"));
        assert_eq!(replicas.source.as_deref(), Some("RANGE default"));
        // The new database inherits its zone configuration.
        let ttl = find(&got, SCOPE_DATABASE, "gc.ttlseconds");
        assert_eq!(ttl.source.as_deref(), Some("RANGE default"));
        let _ = find(&got, SCOPE_DATABASE, "survival_goal");
        assert!(got.extensions.is_empty());
        let button_default = find(&got, SCOPE_SERVER, BUTTON);
        drop(s);

        let db_change = |name: &str, value: Option<&str>| SettingChange {
            scope: SCOPE_DATABASE.into(),
            ..server_change(name, value)
        };
        let mut s = d.connect(&admin_cfg, Some(DB)).await.unwrap();
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    db_change("statement_timeout", Some("10s")),
                    db_change("search_path", Some("public, x")),
                    db_change("gc.ttlseconds", Some("600")),
                    db_change("constraints", Some("[]")),
                ],
                extensions: vec![],
            },
        )
        .await;
        // The harmless server-wide one, only when nobody changed it.
        let server = button_default.source.as_deref() == Some("default");
        if server {
            run_script(
                &d,
                &mut s,
                SettingsChanges {
                    settings: vec![server_change(BUTTON, Some("Entrar con DBine's IdP"))],
                    ..Default::default()
                },
            )
            .await;
        }
        let after = s.server_settings(Some(DB)).await.unwrap();
        let db = |name: &str| find(&after, SCOPE_DATABASE, name);
        assert_eq!(db("statement_timeout").value.as_deref(), Some("10s"));
        assert_eq!(db("search_path").kind.as_deref(), Some("list"));
        assert_eq!(db("gc.ttlseconds").value.as_deref(), Some("600"));
        assert_eq!(
            db("gc.ttlseconds").source.as_deref(),
            Some(format!("DATABASE {DB}").as_str())
        );
        if server {
            let b = find(&after, SCOPE_SERVER, BUTTON);
            assert_eq!(b.value.as_deref(), Some("Entrar con DBine's IdP"));
            run_script(
                &d,
                &mut s,
                SettingsChanges {
                    settings: vec![server_change(BUTTON, None)],
                    ..Default::default()
                },
            )
            .await;
            let back = s.server_settings(None).await.unwrap();
            assert_eq!(
                find(&back, SCOPE_SERVER, BUTTON).value,
                button_default.value
            );
        }
        // Back to inheriting the zone and the session defaults.
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                database: Some(DB.into()),
                settings: vec![
                    db_change("statement_timeout", None),
                    db_change("gc.ttlseconds", None),
                ],
                extensions: vec![],
            },
        )
        .await;
        let reset = s.server_settings(Some(DB)).await.unwrap();
        assert!(!reset
            .settings
            .iter()
            .any(|x| x.scope == SCOPE_DATABASE && x.name == "statement_timeout"));
        assert_eq!(
            find(&reset, SCOPE_DATABASE, "gc.ttlseconds").value,
            find(&reset, SCOPE_SERVER, "gc.ttlseconds").value
        );
        drop(s);
    };
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB} CASCADE")).await;
    let back = admin.server_settings(None).await.unwrap();
    if find(&back, SCOPE_SERVER, BUTTON).source.as_deref() != Some("default") {
        run(&mut admin, &format!("RESET CLUSTER SETTING {BUTTON}")).await;
    }
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test]
#[ignore]
async fn cratedb() {
    const INTERVAL: &str = "stats.service.interval";
    let Some(cfg) = cfg("cratedb", "DBINE_TEST_CRATEDB_URL") else {
        eprintln!("DBINE_TEST_CRATEDB_URL not set: skipped");
        return;
    };
    let d = driver("cratedb");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(!got.version.is_empty() && !got.version.contains("CrateDB"));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let stats = find(&got, SCOPE_SERVER, "stats.enabled");
    assert_eq!(stats.kind.as_deref(), Some("bool"));
    assert_eq!(stats.restart, Some(false));
    assert_eq!(
        find(&got, SCOPE_SERVER, "stats.jobs_log_size")
            .kind
            .as_deref(),
        Some("integer")
    );
    assert_eq!(
        find(&got, SCOPE_SERVER, "gateway.expected_data_nodes").restart,
        Some(true)
    );
    assert!(find(&got, SCOPE_SERVER, "cluster.routing.allocation.include._ip").host_specific);
    let before = find(&got, SCOPE_SERVER, INTERVAL).value;
    // Only from its default: the test can't tell a persistent value apart.
    if before.as_deref() != Some("24h") {
        eprintln!("{INTERVAL} is {before:?}: the script isn't run");
        return;
    }
    let result = async {
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                settings: vec![server_change(INTERVAL, Some("12h"))],
                ..Default::default()
            },
        )
        .await;
        let after = s.server_settings(None).await.unwrap();
        assert_eq!(
            find(&after, SCOPE_SERVER, INTERVAL).value.as_deref(),
            Some("12h")
        );
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                settings: vec![server_change(INTERVAL, None)],
                ..Default::default()
            },
        )
        .await;
        let back = s.server_settings(None).await.unwrap();
        assert_eq!(find(&back, SCOPE_SERVER, INTERVAL).value, before);
    };
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    quiet(&mut s, &format!("RESET GLOBAL \"{INTERVAL}\"")).await;
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test]
#[ignore]
async fn risingwave() {
    const SLOW: &str = "slow_ddl_notification_secs";
    let Some(cfg) = cfg("risingwave", "DBINE_TEST_RISINGWAVE_URL") else {
        eprintln!("DBINE_TEST_RISINGWAVE_URL not set: skipped");
        return;
    };
    let d = driver("risingwave");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(Some(&cfg.database)).await.unwrap();
    assert!(!got.version.is_empty() && !got.version.contains("RisingWave"));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let barrier = find(&got, SCOPE_SERVER, "barrier_interval_ms");
    assert_eq!(barrier.unit.as_deref(), Some("ms"));
    assert_eq!(barrier.kind.as_deref(), Some("integer"));
    assert_eq!(barrier.restart, Some(false));
    assert!(barrier.description.is_some());
    assert!(find(&got, SCOPE_SERVER, "sstable_size_mb").read_only);
    let license = find(&got, SCOPE_SERVER, "license_key");
    assert_eq!(license.value, None);
    assert!(license.hash.is_some());
    assert!(find(&got, SCOPE_SERVER, "state_store").host_specific);
    assert!(find(&got, SCOPE_SERVER, "application_name").host_specific);
    assert!(find(&got, SCOPE_SERVER, "server_version").read_only);
    assert_eq!(
        find(&got, SCOPE_DATABASE, "barrier_interval_ms")
            .unit
            .as_deref(),
        Some("ms")
    );
    // A database's own values need an Enterprise license; going back to the
    // system's doesn't.
    quiet(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(&mut s, &format!("CREATE DATABASE {DB}")).await;
    let reset = SettingsChanges {
        database: Some(DB.into()),
        settings: ["barrier_interval_ms", "checkpoint_frequency"]
            .into_iter()
            .map(|n| SettingChange {
                scope: SCOPE_DATABASE.into(),
                ..server_change(n, None)
            })
            .collect(),
        extensions: vec![],
    };
    let ran = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(run_script(
        &d, &mut s, reset,
    )))
    .await;
    run(&mut s, &format!("DROP DATABASE {DB}")).await;
    if let Err(p) = ran {
        std::panic::resume_unwind(p);
    }
    let before = find(&got, SCOPE_SERVER, SLOW).value;
    if before.as_deref() != Some("30") {
        eprintln!("{SLOW} is {before:?}: the script isn't run");
        return;
    }
    let result = async {
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                settings: vec![server_change(SLOW, Some("31"))],
                ..Default::default()
            },
        )
        .await;
        let mut fresh = d.connect(&cfg, None).await.unwrap();
        let after = fresh.server_settings(None).await.unwrap();
        assert_eq!(
            find(&after, SCOPE_SERVER, SLOW).value.as_deref(),
            Some("31")
        );
        run_script(
            &d,
            &mut s,
            SettingsChanges {
                settings: vec![server_change(SLOW, None)],
                ..Default::default()
            },
        )
        .await;
        let mut fresh = d.connect(&cfg, None).await.unwrap();
        let back = fresh.server_settings(None).await.unwrap();
        assert_eq!(find(&back, SCOPE_SERVER, SLOW).value, before);
    };
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(result)).await;
    quiet(&mut s, &format!("ALTER SYSTEM SET {SLOW} TO DEFAULT")).await;
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test]
#[ignore]
async fn materialize() {
    let Some(cfg) = cfg("materialize", "DBINE_TEST_MATERIALIZE_URL") else {
        eprintln!("DBINE_TEST_MATERIALIZE_URL not set: skipped");
        return;
    };
    let d = driver("materialize");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(Some(&cfg.database)).await.unwrap();
    assert!(!got.version.is_empty() && !got.version.starts_with('v'));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let tables = find(&got, SCOPE_SERVER, "max_tables");
    assert_eq!(tables.kind.as_deref(), Some("integer"));
    assert_eq!(tables.restart, Some(false));
    assert!(tables.description.is_some());
    assert!(find(&got, SCOPE_SERVER, "mz_version").read_only);
    assert!(find(&got, SCOPE_SERVER, "cluster").host_specific);
    assert_eq!(
        find(&got, SCOPE_SERVER, "search_path").kind.as_deref(),
        Some("list")
    );
    assert!(!got.settings.iter().any(|x| x.scope == SCOPE_DATABASE));
}

#[tokio::test]
#[ignore]
async fn h2() {
    let Some(cfg) = cfg("h2", "DBINE_TEST_H2_URL") else {
        eprintln!("DBINE_TEST_H2_URL not set: skipped");
        return;
    };
    let d = driver("h2");
    assert!(d.capabilities().server_settings);
    assert!(!d.supports_settings_script());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    assert!(got.version.starts_with('2'), "{}", got.version);
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    assert!(find(&got, SCOPE_SERVER, "MODE").host_specific);
    let jvm = find(&got, SCOPE_SERVER, "property.java.vm.name");
    assert!(jvm.read_only && jvm.host_specific);
    assert_eq!(find(&got, SCOPE_SERVER, "ANALYZE_AUTO").restart, Some(true));
    assert_eq!(
        find(&got, SCOPE_SERVER, "ANALYZE_AUTO").kind.as_deref(),
        Some("integer")
    );
    assert!(!got.settings.iter().any(|x| x.name.starts_with("info.")));
}
