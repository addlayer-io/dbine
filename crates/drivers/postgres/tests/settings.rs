//! "Comparar configuración" against real servers: read the server's
//! settings and a temp database's, then run the script that gives that
//! database other settings and read them back. Each test reads
//! `DBINE_TEST_<ENGINE>_URL` (`postgres://user:pass@host:port/db`) and is
//! skipped without it:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//!   cargo test -p dbine-driver-postgres --test settings -- --ignored --test-threads=1
//! ```
//!
//! `ALTER SYSTEM` is not run: the test servers are shared. Its statements
//! are checked by the unit tests; the database-level ones run here.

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
        for sql in &script.statements {
            run(&mut s, sql).await;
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
    check("yugabyte", "DBINE_TEST_YUGABYTE_URL").await;
}
