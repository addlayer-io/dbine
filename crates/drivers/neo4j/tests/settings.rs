//! "Comparar configuración" against real servers, each skipped without its
//! variable (`user:pass@host:port`, or `host:port` for Memgraph):
//!
//! ```sh
//! DBINE_TEST_NEO4J_URL=neo4j:dbine-test-pass@localhost:17687 \
//! DBINE_TEST_NEO4J_EE_URL=neo4j:dbine-test-pass@localhost:17688 \
//! DBINE_TEST_MEMGRAPH_URL=localhost:27687 \
//!   cargo test -p dbine-driver-neo4j --test settings -- --ignored --test-threads=1
//! ```
//!
//! Neo4j: the script of a harmless dynamic setting (`db.transaction.timeout`)
//! and the one that puts it back. Neo4j Enterprise: a database of its own
//! (`dbinesettings`) set read-only by the script, then dropped. Memgraph:
//! the script of a runtime setting (`query.timeout`) and back. Everything
//! is put back or dropped also when an assertion fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, ServerSettings, Session, Setting};
use std::sync::Arc;

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let (auth, hp) = url
        .rsplit_once('@')
        .map_or((None, url.as_str()), |(a, h)| (Some(a), h));
    let (host, port) = hp.rsplit_once(':')?;
    let (user, pass) = auth
        .and_then(|a| a.split_once(':'))
        .map_or((None, None), |(u, p)| {
            (Some(u.to_string()), Some(p.to_string()))
        });
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: user,
        password: pass,
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_neo4j::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, q: &str) {
    let mut out = QueryOutcome::default();
    s.execute(q, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    assert!(out.errors.is_empty(), "{q}: {:?}", out.errors);
}

async fn quiet(s: &mut Box<dyn Session>, q: &str) {
    let mut out = QueryOutcome::default();
    let _ = s.execute(q, 10, &mut out).await;
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

fn one(scope: &str, name: &str, value: Option<&str>) -> SettingsChanges {
    SettingsChanges {
        database: None,
        settings: vec![SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }],
        extensions: vec![],
    }
}

const TIMEOUT: &str = "db.transaction.timeout";

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn neo4j() {
    neo4j_server("DBINE_TEST_NEO4J_URL").await;
}

/// The server's settings; on Enterprise (the only edition with
/// `dbms.setConfigValue`) the script runs too.
async fn neo4j_server(env: &str) {
    let Some(c) = cfg("neo4j", env) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let outcome = tokio::spawn(neo4j_body(c.clone())).await;
    let mut s = driver("neo4j").connect(&c, None).await.unwrap();
    quiet(
        &mut s,
        &format!("CALL dbms.setConfigValue('{TIMEOUT}', '')"),
    )
    .await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn neo4j_body(c: ConnectionConfig) {
    let d = driver("neo4j");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&c, Some("neo4j")).await.unwrap();
    let got = s.server_settings(Some("neo4j")).await.unwrap();
    assert!(got.version.starts_with(|c: char| c.is_ascii_digit()));
    assert!(matches!(
        got.edition.as_deref(),
        Some("Community" | "Enterprise")
    ));
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let t = find(&got, SCOPE_SERVER, TIMEOUT);
    assert_eq!(t.restart, Some(false));
    assert_eq!(t.default.as_deref(), Some("0s"));
    assert!(t.description.is_some());
    assert_eq!(t.category.as_deref(), Some("db"));
    let auth = find(&got, SCOPE_SERVER, "dbms.security.auth_enabled");
    assert_eq!(auth.kind.as_deref(), Some("bool"));
    assert_eq!(auth.restart, Some(true));
    assert!(find(&got, SCOPE_SERVER, "server.directories.data").host_specific);
    assert!(find(&got, SCOPE_SERVER, "server.bolt.listen_address").host_specific);
    assert_eq!(
        find(&got, SCOPE_SERVER, "db.logs.query.enabled")
            .kind
            .as_deref(),
        Some("enum")
    );
    let access = find(&got, SCOPE_DATABASE, "access");
    assert_eq!(access.value.as_deref(), Some("read-write"));
    assert!(find(&got, SCOPE_DATABASE, "store").read_only);

    let set = d
        .settings_script(&one(SCOPE_SERVER, TIMEOUT, Some("42s")))
        .unwrap();
    assert_eq!(
        set.statements,
        [format!("CALL dbms.setConfigValue('{TIMEOUT}', '42s');")]
    );
    if got.edition.as_deref() != Some("Enterprise") {
        return;
    }
    for st in tab_units(d.as_ref(), &set) {
        run(&mut s, &st).await;
    }
    let after = s.server_settings(None).await.unwrap();
    let t = find(&after, SCOPE_SERVER, TIMEOUT);
    assert_eq!(t.value.as_deref(), Some("42s"));
    assert_eq!(t.source.as_deref(), Some("dbms.setConfigValue"));
    for st in tab_units(
        d.as_ref(),
        &d.settings_script(&one(SCOPE_SERVER, TIMEOUT, None))
            .unwrap(),
    ) {
        run(&mut s, &st).await;
    }
    let back = s.server_settings(None).await.unwrap();
    assert_eq!(
        find(&back, SCOPE_SERVER, TIMEOUT).value.as_deref(),
        Some("0s")
    );
}

const DB: &str = "dbinesettings";

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn neo4j_enterprise_database() {
    neo4j_server("DBINE_TEST_NEO4J_EE_URL").await;
    let Some(c) = cfg("neo4j", "DBINE_TEST_NEO4J_EE_URL") else {
        eprintln!("DBINE_TEST_NEO4J_EE_URL not set: skipped");
        return;
    };
    let mut admin = driver("neo4j").connect(&c, Some("system")).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE {DB} IF EXISTS WAIT")).await;
    run(&mut admin, &format!("CREATE DATABASE {DB} WAIT")).await;
    let outcome = tokio::spawn(enterprise_body(c.clone())).await;
    quiet(&mut admin, &format!("DROP DATABASE {DB} IF EXISTS WAIT")).await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn enterprise_body(c: ConnectionConfig) {
    let d = driver("neo4j");
    let mut s = d.connect(&c, Some(DB)).await.unwrap();
    let got = s.server_settings(Some(DB)).await.unwrap();
    assert_eq!(got.edition.as_deref(), Some("Enterprise"));
    assert_eq!(
        find(&got, SCOPE_DATABASE, "access").value.as_deref(),
        Some("read-write")
    );
    let mut changes = one(SCOPE_DATABASE, "access", Some("read-only"));
    changes.database = Some(DB.into());
    let script = d.settings_script(&changes).unwrap();
    let mut sys = d.connect(&c, Some("system")).await.unwrap();
    for st in &tab_units(d.as_ref(), &script) {
        run(&mut sys, st).await;
    }
    let after = s.server_settings(Some(DB)).await.unwrap();
    assert_eq!(
        find(&after, SCOPE_DATABASE, "access").value.as_deref(),
        Some("read-only")
    );
}

const QUERY_TIMEOUT: &str = "query.timeout";

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn memgraph() {
    let Some(c) = cfg("memgraph", "DBINE_TEST_MEMGRAPH_URL") else {
        eprintln!("DBINE_TEST_MEMGRAPH_URL not set: skipped");
        return;
    };
    let mut s = driver("memgraph").connect(&c, None).await.unwrap();
    let got = s.server_settings(None).await.unwrap();
    let original = find(&got, SCOPE_SERVER, QUERY_TIMEOUT).value.unwrap();
    let o = original.clone();
    let outcome = tokio::spawn(memgraph_body(c.clone(), got, o)).await;
    quiet(
        &mut s,
        &format!("SET DATABASE SETTING '{QUERY_TIMEOUT}' TO '{original}'"),
    )
    .await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn memgraph_body(c: ConnectionConfig, got: ServerSettings, original: String) {
    let d = driver("memgraph");
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    assert!(got.version.starts_with(|c: char| c.is_ascii_digit()));
    assert!(got.edition.is_some());
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    let port = find(&got, SCOPE_SERVER, "bolt_port");
    assert_eq!(port.restart, Some(true));
    assert!(port.host_specific);
    assert_eq!(port.kind.as_deref(), Some("integer"));
    assert!(port.description.is_some());
    assert!(port.default.is_some());
    let qt = find(&got, SCOPE_SERVER, QUERY_TIMEOUT);
    assert_eq!(qt.restart, Some(false));
    assert!(find(&got, SCOPE_SERVER, "aws.secret_key").hash.is_some());
    assert!(find(&got, SCOPE_SERVER, "global_storage_mode")
        .value
        .is_some());
    assert!(got
        .extensions
        .iter()
        .any(|e| e.kind == "query module" && e.name == "date"));

    let mut s = d.connect(&c, None).await.unwrap();
    let n: i64 = original.parse().unwrap();
    for st in tab_units(
        d.as_ref(),
        &d.settings_script(&one(
            SCOPE_SERVER,
            QUERY_TIMEOUT,
            Some(&(n + 1).to_string()),
        ))
        .unwrap(),
    ) {
        run(&mut s, &st).await;
    }
    let after = s.server_settings(None).await.unwrap();
    assert_eq!(
        find(&after, SCOPE_SERVER, QUERY_TIMEOUT).value,
        Some((n + 1).to_string())
    );
    for st in tab_units(
        d.as_ref(),
        &d.settings_script(&one(SCOPE_SERVER, QUERY_TIMEOUT, Some(&original)))
            .unwrap(),
    ) {
        run(&mut s, &st).await;
    }
    let back = s.server_settings(None).await.unwrap();
    assert_eq!(
        find(&back, SCOPE_SERVER, QUERY_TIMEOUT).value,
        Some(original)
    );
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
