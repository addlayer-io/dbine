//! "Comparar configuración" against real servers (`DBINE_TEST_CASSANDRA_URL`,
//! `host:port`; `DBINE_TEST_SCYLLADB_URL` for ScyllaDB), skipped without it:
//!
//! ```sh
//! DBINE_TEST_CASSANDRA_URL=localhost:25402 DBINE_TEST_SCYLLADB_URL=localhost:25413 \
//!   cargo test -p dbine-driver-cassandra --test settings -- --ignored --test-threads=1
//! ```
//!
//! Each test creates its own `dbine_settings` keyspace, reads the server's
//! and the keyspace's settings, runs the script that turns its
//! `durable_writes` off (and rewrites its replication) and reads them back.
//! On ScyllaDB it also runs the `UPDATE system.config` of a harmless
//! live-updatable option (`query_tombstone_page_limit`) and the one that
//! puts its value back (its source stays `cql` until the node restarts).
//! The keyspace is dropped and the option restored even when an assertion
//! fails.

use dbine_driver::settings::{SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, ServerSettings, Session};
use std::sync::Arc;

const KS: &str = "dbine_settings";
const OPTION: &str = "query_tombstone_page_limit";

fn config(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let (host, port) = url.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_cassandra::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, cql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(cql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{cql}: {e}"));
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> dbine_driver::Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

fn change(scope: &str, name: &str, value: &str) -> SettingChange {
    SettingChange {
        scope: scope.into(),
        name: name.into(),
        value: Some(value.into()),
        unit: None,
        restart: None,
    }
}

async fn check(id: &'static str, env: &str) {
    let Some(cfg) = config(id, env) else {
        eprintln!("{env} not set: skipped");
        return;
    };
    let d = driver(id);
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut admin = d.connect(&cfg, None).await.unwrap();
    let _ = admin.drop_database(KS).await;
    let dc = admin
        .create_database_choices()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.key == "datacenters")
        .and_then(|c| c.values.first().cloned())
        .expect("the local datacenter");
    run(
        &mut admin,
        &format!("CREATE KEYSPACE {KS} WITH replication = {{'class': 'NetworkTopologyStrategy', '{dc}': 1}}"),
    )
    .await;
    let original = if id == "scylladb" {
        let got = admin.server_settings(None).await.unwrap();
        find(&got, SCOPE_SERVER, OPTION).value
    } else {
        None
    };
    let c = cfg.clone();
    let o = original.clone();
    let outcome = tokio::spawn(async move { body(id, c, dc, o).await }).await;
    let _ = admin.drop_database(KS).await;
    if let Some(v) = original {
        run(
            &mut admin,
            &format!("UPDATE system.config SET value = '{v}' WHERE name = '{OPTION}'"),
        )
        .await;
    }
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}

async fn body(id: &str, cfg: ConnectionConfig, dc: String, original: Option<String>) {
    let d = driver(id);
    let mut s = d.connect(&cfg, Some(KS)).await.unwrap();
    let got = s.server_settings(Some(KS)).await.unwrap();
    assert!(!got.version.is_empty());
    assert!(got.notes.is_empty(), "{:?}", got.notes);
    assert!(got.extensions.is_empty());
    let dirs = find(&got, SCOPE_SERVER, "data_file_directories");
    assert_eq!(dirs.kind.as_deref(), Some("list"));
    assert!(dirs.host_specific);
    if id == "scylladb" {
        assert_eq!(got.edition.as_deref(), Some("ScyllaDB"));
        let opt = find(&got, SCOPE_SERVER, OPTION);
        assert_eq!(opt.kind.as_deref(), Some("integer"));
        assert!(opt.source.is_some());
        let auth = find(&got, SCOPE_SERVER, "authenticator");
        assert_eq!(auth.kind.as_deref(), Some("string"));
        assert!(!auth.value.unwrap_or_default().starts_with('"'));
    } else {
        assert_eq!(got.edition, None);
        assert_eq!(
            find(&got, SCOPE_SERVER, "concurrent_reads").kind.as_deref(),
            Some("integer")
        );
        assert!(find(&got, SCOPE_SERVER, "read_request_timeout")
            .value
            .unwrap()
            .ends_with("ms"));
        let pw = find(
            &got,
            SCOPE_SERVER,
            "client_encryption_options.keystore_password",
        );
        assert_eq!(pw.value, None);
        assert_eq!(pw.hash.as_deref().map(str::len), Some(64));
        assert!(find(&got, SCOPE_SERVER, "java.version").read_only);
        assert!(find(&got, SCOPE_SERVER, "listen_address").host_specific);
    }
    let repl = find(&got, SCOPE_DATABASE, "replication");
    let literal = repl.value.clone().unwrap();
    assert_eq!(
        literal,
        format!("{{'class': 'NetworkTopologyStrategy', '{dc}': '1'}}")
    );
    let durable = find(&got, SCOPE_DATABASE, "durable_writes");
    assert_eq!(durable.value.as_deref(), Some("true"));
    assert_eq!(durable.kind.as_deref(), Some("bool"));

    // The keyspace's script, run as the app's query tab would.
    let script = d
        .settings_script(&SettingsChanges {
            database: Some(KS.into()),
            settings: vec![
                change(SCOPE_DATABASE, "replication", &literal),
                change(SCOPE_DATABASE, "durable_writes", "false"),
            ],
            extensions: vec![],
        })
        .unwrap();
    assert!(!script.statements.is_empty());
    for st in &script.statements {
        run(&mut s, st).await;
    }
    let after = s.server_settings(Some(KS)).await.unwrap();
    assert_eq!(
        find(&after, SCOPE_DATABASE, "durable_writes")
            .value
            .as_deref(),
        Some("false")
    );
    assert_eq!(
        find(&after, SCOPE_DATABASE, "replication").value,
        Some(literal)
    );

    if let Some(orig) = original {
        let n: i64 = orig.parse().unwrap();
        let set = |v: String| SettingsChanges {
            database: None,
            settings: vec![change(SCOPE_SERVER, OPTION, &v)],
            extensions: vec![],
        };
        for st in d
            .settings_script(&set((n + 1).to_string()))
            .unwrap()
            .statements
        {
            run(&mut s, &st).await;
        }
        let after = s.server_settings(None).await.unwrap();
        let opt = find(&after, SCOPE_SERVER, OPTION);
        assert_eq!(opt.value, Some((n + 1).to_string()));
        assert_eq!(opt.source.as_deref(), Some("cql"));
        for st in d.settings_script(&set(orig.clone())).unwrap().statements {
            run(&mut s, &st).await;
        }
        let back = s.server_settings(None).await.unwrap();
        assert_eq!(find(&back, SCOPE_SERVER, OPTION).value, Some(orig));
    }
}

#[tokio::test]
#[ignore]
async fn cassandra() {
    check("cassandra", "DBINE_TEST_CASSANDRA_URL").await;
}

#[tokio::test]
#[ignore]
async fn scylladb() {
    check("scylladb", "DBINE_TEST_SCYLLADB_URL").await;
}
