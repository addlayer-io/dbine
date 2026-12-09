//! "Comparar configuración" against real servers: read the server's
//! configuration and a temp database's, then run the script that gives
//! that database other options and read them back. Each test reads
//! `DBINE_TEST_<ENGINE>_URL` (`mysql://user:pass@host:port`, see
//! tests/integration.rs) and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MYSQL9_URL=mysql://root:pw@localhost:27201 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//! DBINE_TEST_TIDB8_URL=mysql://root@localhost:25044 \
//! DBINE_TEST_STARROCKS_URL=mysql://root@localhost:25030 \
//! DBINE_TEST_DORIS_URL=mysql://root@localhost:25031 \
//! DBINE_TEST_OCEANBASE_URL=mysql://root@test:pw@localhost:25035 \
//! DBINE_TEST_MANTICORE_URL=mysql://localhost:25036 \
//! DBINE_TEST_GREPTIMEDB_URL=mysql://localhost:25017 \
//! DBINE_TEST_DATABEND_URL=mysql://root:pw@localhost:3307 \
//! DBINE_TEST_SINGLESTORE_URL=mysql://root:pw@localhost:3306 \
//!   cargo test -p dbine-driver-mysql --test settings -- --ignored --test-threads=1
//! ```
//!
//! Server-wide changes run only where they are harmless and only when the
//! setting is at its default to begin with: MySQL's `long_query_time`
//! (`SET PERSIST`, then `RESET PERSIST` and `SET GLOBAL … = DEFAULT`) and
//! `ft_query_expansion_limit` (`SET PERSIST_ONLY`, waits for a restart,
//! then `RESET PERSIST`), MariaDB's `long_query_time`, TiDB's
//! `tidb_slow_log_threshold`, StarRocks' and Doris' `query_timeout`; FE and
//! BE configuration only to the value it already has. Each is put back
//! even when an assertion fails. Everything else a test creates is named
//! `dbine_test_settings` and dropped at the end.

use dbine_driver::settings::{
    ServerSettings, Setting, SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session, SyncScript};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

const DB: &str = "dbine_test_settings";

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.trim_end_matches('/').rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

/// The driver and connection of `env`, or `None` (skipped) without it.
fn setup(id: &str, env: &str) -> Option<(Arc<dyn Driver>, ConnectionConfig)> {
    let Some(c) = cfg(id, env) else {
        eprintln!("{env} not set: skipped");
        return None;
    };
    let d = driver(id);
    assert!(d.capabilities().server_settings, "{id}");
    assert!(d.supports_settings_script(), "{id}");
    Some((d, c))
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

/// What the session reads, for `database` (the session is opened on it).
async fn read(d: &Arc<dyn Driver>, c: &ConnectionConfig, database: Option<&str>) -> ServerSettings {
    let mut s = d.connect(c, database).await.unwrap();
    let got = s.server_settings(database).await.unwrap();
    assert!(!got.version.is_empty(), "no version");
    eprintln!(
        "{} {:?}: {} settings, {} extensions, notes {:?}",
        got.version,
        got.edition,
        got.settings.len(),
        got.extensions.len(),
        got.notes
    );
    got
}

fn find(got: &ServerSettings, scope: &str, name: &str) -> Setting {
    got.settings
        .iter()
        .find(|x| x.scope == scope && x.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("{scope} {name} missing"))
}

fn server(got: &ServerSettings, name: &str) -> Setting {
    find(got, SCOPE_SERVER, name)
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

fn script(d: &Arc<dyn Driver>, database: Option<&str>, settings: Vec<SettingChange>) -> SyncScript {
    d.settings_script(&SettingsChanges {
        database: database.map(str::to_string),
        settings,
        extensions: vec![],
    })
    .unwrap()
}

/// Run `script` as the app's query tab would.
async fn apply(
    d: &Arc<dyn Driver>,
    c: &ConnectionConfig,
    database: Option<&str>,
    script: &SyncScript,
) {
    // Joined as the tab opens them (a blank line), cut by the driver's
    // splitter, each unit on its own.
    let text = script.statements.join("\n\n");
    let units = d.split_script(&text);
    assert_eq!(units.len(), script.statements.len(), "{text}");
    let mut s = d.connect(c, database).await.unwrap();
    for u in &units {
        run(&mut s, &u.text).await;
    }
}

/// A sealed secret: only its hash leaves the driver.
fn sealed(s: &Setting) {
    assert_eq!(s.value, None, "{}", s.name);
    assert_eq!(s.hash.as_deref().map(str::len), Some(64), "{}", s.name);
}

/// Runs `body`, then `cleanup` even when `body` panicked.
async fn guarded<B, C>(body: B, cleanup: C)
where
    B: std::future::Future<Output = ()>,
    C: std::future::Future<Output = ()>,
{
    let outcome = AssertUnwindSafe(body).catch_unwind().await;
    cleanup.await;
    if let Err(p) = outcome {
        std::panic::resume_unwind(p);
    }
}

async fn mysql(id: &str, env: &str) {
    let Some((d, c)) = setup(id, env) else { return };
    let mut admin = d.connect(&c, None).await.unwrap();
    quiet(&mut admin, &format!("ALTER DATABASE {DB} READ ONLY = 0")).await;
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(
        &mut admin,
        &format!("CREATE DATABASE {DB} CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci"),
    )
    .await;
    let before = read(&d, &c, None).await;
    let lqt = server(&before, "long_query_time");
    let expansion = server(&before, "ft_query_expansion_limit");
    // At its default (10 s), not persisted: a `SET GLOBAL … = DEFAULT`
    // leaves the source `DYNAMIC`.
    let lqt_default = lqt.value.as_deref() == Some("10.000000")
        && matches!(lqt.source.as_deref(), Some("COMPILED" | "DYNAMIC"));
    let body = async {
        let got = read(&d, &c, Some(DB)).await;
        assert!(got.edition.as_deref().is_some_and(|e| e.contains("MySQL")));
        let max = server(&got, "max_connections");
        assert_eq!(max.restart, Some(false));
        assert!(max.source.is_some());
        assert!(!max.read_only && !max.host_specific);
        assert_eq!(
            server(&got, "innodb_buffer_pool_instances").restart,
            Some(true)
        );
        let version = server(&got, "version");
        assert!(version.read_only);
        assert!(server(&got, "datadir").host_specific);
        assert!(server(&got, "port").host_specific);
        sealed(&server(&got, "report_password"));
        if got.version.starts_with('9') {
            // variables_metadata: type and description.
            assert_eq!(max.kind.as_deref(), Some("integer"));
            assert!(max.description.is_some());
        }
        assert!(got.extensions.iter().any(|e| e.name == "InnoDB"
            && e.kind == "plugin"
            && e.status.as_deref() == Some("ACTIVE")));
        let charset = find(&got, SCOPE_DATABASE, "CHARACTER SET");
        assert_eq!(charset.value.as_deref(), Some("utf8mb4"));
        assert_eq!(
            find(&got, SCOPE_DATABASE, "COLLATE").value.as_deref(),
            Some("utf8mb4_general_ci")
        );
        assert_eq!(
            find(&got, SCOPE_DATABASE, "READ ONLY").value.as_deref(),
            Some("OFF")
        );
        assert!(got.notes.is_empty(), "{:?}", got.notes);

        // The database's options, through the script.
        let db = |name: &str, value: &str| change(SCOPE_DATABASE, name, Some(value), None);
        let sc = script(
            &d,
            Some(DB),
            vec![db("COLLATE", "utf8mb4_bin"), db("READ ONLY", "ON")],
        );
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, Some(DB)).await;
        assert_eq!(
            find(&after, SCOPE_DATABASE, "COLLATE").value.as_deref(),
            Some("utf8mb4_bin")
        );
        assert_eq!(
            find(&after, SCOPE_DATABASE, "READ ONLY").value.as_deref(),
            Some("ON")
        );
        apply(
            &d,
            &c,
            None,
            &script(&d, Some(DB), vec![db("READ ONLY", "OFF")]),
        )
        .await;

        // Server-wide, only from the default and put back below.
        if lqt_default {
            let sc = script(
                &d,
                None,
                vec![change(
                    SCOPE_SERVER,
                    "long_query_time",
                    Some("7"),
                    lqt.restart,
                )],
            );
            assert_eq!(sc.statements, vec!["SET PERSIST long_query_time = 7;"]);
            apply(&d, &c, None, &sc).await;
            let after = read(&d, &c, None).await;
            let set = server(&after, "long_query_time");
            assert_eq!(set.value.as_deref(), Some("7.000000"));
            let sc = script(
                &d,
                None,
                vec![change(SCOPE_SERVER, "long_query_time", None, lqt.restart)],
            );
            apply(&d, &c, None, &sc).await;
            let back = read(&d, &c, None).await;
            assert_eq!(server(&back, "long_query_time").value, lqt.value);
        } else {
            eprintln!("long_query_time isn't at its default: SET PERSIST not tried");
        }
        if expansion.source.as_deref() == Some("COMPILED") {
            let sc = script(
                &d,
                None,
                vec![change(
                    SCOPE_SERVER,
                    "ft_query_expansion_limit",
                    Some("21"),
                    expansion.restart,
                )],
            );
            assert_eq!(
                sc.statements,
                vec!["SET PERSIST_ONLY ft_query_expansion_limit = 21;"]
            );
            apply(&d, &c, None, &sc).await;
            let after = read(&d, &c, None).await;
            let waiting = server(&after, "ft_query_expansion_limit");
            assert!(waiting.pending_restart);
            assert_eq!(waiting.value, expansion.value);
        }
    };
    let cleanup = async {
        let mut s = d.connect(&c, None).await.unwrap();
        if lqt_default {
            quiet(&mut s, "RESET PERSIST IF EXISTS long_query_time").await;
            quiet(&mut s, "SET GLOBAL long_query_time = DEFAULT").await;
        }
        if expansion.source.as_deref() == Some("COMPILED") {
            quiet(&mut s, "RESET PERSIST IF EXISTS ft_query_expansion_limit").await;
        }
        quiet(&mut s, &format!("ALTER DATABASE {DB} READ ONLY = 0")).await;
        run(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    };
    guarded(body, cleanup).await;
}

#[tokio::test]
#[ignore]
async fn mysql8() {
    mysql("mysql", "DBINE_TEST_MYSQL_URL").await;
}

#[tokio::test]
#[ignore]
async fn mysql9() {
    mysql("mysql", "DBINE_TEST_MYSQL9_URL").await;
}

#[tokio::test]
#[ignore]
async fn mariadb() {
    let Some((d, c)) = setup("mariadb", "DBINE_TEST_MARIADB_URL") else {
        return;
    };
    let mut admin = d.connect(&c, None).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(
        &mut admin,
        &format!("CREATE DATABASE {DB} CHARACTER SET utf8mb4"),
    )
    .await;
    let before = read(&d, &c, None).await;
    let lqt = server(&before, "long_query_time");
    let body = async {
        let got = read(&d, &c, Some(DB)).await;
        assert!(got.edition.is_some());
        let max = server(&got, "max_connections");
        assert_eq!(max.restart, Some(false));
        assert_eq!(max.kind.as_deref(), Some("integer"));
        assert!(max.default.is_some() && max.description.is_some());
        let datadir = server(&got, "datadir");
        assert_eq!(datadir.restart, Some(true));
        assert!(datadir.host_specific);
        assert!(server(&got, "version").read_only);
        assert_eq!(server(&got, "sql_mode").kind.as_deref(), Some("list"));
        assert!(got.extensions.iter().any(|e| e.name == "InnoDB"));
        assert_eq!(
            find(&got, SCOPE_DATABASE, "CHARACTER SET").value.as_deref(),
            Some("utf8mb4")
        );
        assert!(got.notes.is_empty(), "{:?}", got.notes);

        let sc = script(
            &d,
            Some(DB),
            vec![change(SCOPE_DATABASE, "COMMENT", Some("comparada"), None)],
        );
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, Some(DB)).await;
        assert_eq!(
            find(&after, SCOPE_DATABASE, "COMMENT").value.as_deref(),
            Some("comparada")
        );

        if lqt.value.is_some() && lqt.value == lqt.default {
            let sc = script(
                &d,
                None,
                vec![change(
                    SCOPE_SERVER,
                    "long_query_time",
                    Some("7"),
                    lqt.restart,
                )],
            );
            assert_eq!(sc.statements, vec!["SET GLOBAL long_query_time = 7;"]);
            apply(&d, &c, None, &sc).await;
            let after = read(&d, &c, None).await;
            assert_eq!(
                server(&after, "long_query_time").value.as_deref(),
                Some("7.000000")
            );
            let sc = script(
                &d,
                None,
                vec![change(SCOPE_SERVER, "long_query_time", None, lqt.restart)],
            );
            apply(&d, &c, None, &sc).await;
        }
    };
    let cleanup = async {
        let mut s = d.connect(&c, None).await.unwrap();
        if lqt.value.is_some() && lqt.value == lqt.default {
            quiet(&mut s, "SET GLOBAL long_query_time = DEFAULT").await;
        }
        run(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    };
    guarded(body, cleanup).await;
}

#[tokio::test]
#[ignore]
async fn tidb() {
    let Some((d, c)) = setup("tidb", "DBINE_TEST_TIDB8_URL") else {
        return;
    };
    let mut admin = d.connect(&c, None).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(
        &mut admin,
        &format!("CREATE DATABASE {DB} CHARACTER SET utf8mb4"),
    )
    .await;
    let before = read(&d, &c, None).await;
    let threshold = server(&before, "tidb_slow_log_threshold");
    let body = async {
        let got = read(&d, &c, Some(DB)).await;
        assert!(got.version.starts_with('v'), "{}", got.version);
        assert!(got.edition.is_some());
        let mode = server(&got, "tidb_txn_mode");
        assert_eq!(mode.kind.as_deref(), Some("enum"));
        assert!(mode.default.is_some());
        assert_eq!(mode.restart, Some(false));
        assert!(server(&got, "version").read_only);
        assert!(!got.settings.iter().any(|s| s.name == "tidb_config"));
        let level = server(&got, "tidb.log.level");
        assert_eq!(level.restart, Some(true));
        assert!(server(&got, "tidb.port").host_specific);
        assert_eq!(
            find(&got, SCOPE_DATABASE, "CHARACTER SET").value.as_deref(),
            Some("utf8mb4")
        );

        let sc = script(
            &d,
            Some(DB),
            vec![change(
                SCOPE_DATABASE,
                "COLLATE",
                Some("utf8mb4_general_ci"),
                None,
            )],
        );
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, Some(DB)).await;
        assert_eq!(
            find(&after, SCOPE_DATABASE, "COLLATE").value.as_deref(),
            Some("utf8mb4_general_ci")
        );

        // An instance variable: the connected TiDB only, not kept.
        let sc = script(
            &d,
            None,
            vec![change(
                SCOPE_SERVER,
                "tidb_slow_log_threshold",
                Some("333"),
                Some(false),
            )],
        );
        assert!(sc
            .warnings
            .iter()
            .any(|w| w.contains("Variables de la instancia")));
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, None).await;
        assert_eq!(
            server(&after, "tidb_slow_log_threshold").value.as_deref(),
            Some("333")
        );
    };
    let cleanup = async {
        let mut s = d.connect(&c, None).await.unwrap();
        if let Some(v) = &threshold.value {
            quiet(&mut s, &format!("SET GLOBAL tidb_slow_log_threshold = {v}")).await;
        }
        run(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    };
    guarded(body, cleanup).await;
}

/// StarRocks and Doris: FE and BE configuration, variables, plugins, a
/// database's quotas.
async fn olap(id: &str, env: &str) {
    let Some((d, c)) = setup(id, env) else { return };
    let mut admin = d.connect(&c, None).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(&mut admin, &format!("CREATE DATABASE {DB}")).await;
    let before = read(&d, &c, None).await;
    let timeout = server(&before, "query_timeout");
    let body = async {
        let got = read(&d, &c, Some(DB)).await;
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        let fe: Vec<&Setting> = got
            .settings
            .iter()
            .filter(|s| s.name.starts_with("fe."))
            .collect();
        let be: Vec<&Setting> = got
            .settings
            .iter()
            .filter(|s| s.name.starts_with("be."))
            .collect();
        assert!(fe.len() > 100 && be.len() > 100);
        assert!(fe.iter().any(|s| s.restart == Some(true)));
        assert!(fe
            .iter()
            .any(|s| s.restart == Some(false) && s.kind.is_some()));
        assert!(server(&got, "fe.http_port").host_specific);
        assert!(server(&got, "be.be_port").host_specific);
        assert_eq!(timeout.restart, Some(false));
        assert!(timeout.default.is_some(), "query_timeout's default");
        if id == "starrocks" {
            sealed(&server(&got, "fe.aws_s3_secret_key"));
            assert!(fe.iter().any(|s| s.description.is_some()));
        }
        assert!(got.extensions.iter().any(|e| e.kind == "plugin"));
        assert!(find(&got, SCOPE_DATABASE, "DATA QUOTA").value.is_some());

        let sc = script(
            &d,
            Some(DB),
            vec![change(SCOPE_DATABASE, "REPLICA QUOTA", Some("12345"), None)],
        );
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, Some(DB)).await;
        assert_eq!(
            find(&after, SCOPE_DATABASE, "REPLICA QUOTA")
                .value
                .as_deref(),
            Some("12345")
        );

        // A runtime FE and BE item, to the value it already has: the
        // statements' syntax, nothing changes.
        let same = |s: &&&Setting| {
            s.restart == Some(false)
                && s.value
                    .as_deref()
                    .is_some_and(|v| !v.is_empty() && !v.contains(['\'', '\\']))
        };
        let fe_item = fe.iter().find(same).unwrap();
        let mut items = vec![change(
            SCOPE_SERVER,
            &fe_item.name,
            fe_item.value.as_deref(),
            Some(false),
        )];
        if id == "starrocks" {
            let be_item = be.iter().find(same).unwrap();
            items.push(change(
                SCOPE_SERVER,
                &be_item.name,
                be_item.value.as_deref(),
                Some(false),
            ));
        }
        let new_timeout = if timeout.value.as_deref() == Some("301") {
            "302"
        } else {
            "301"
        };
        items.push(change(
            SCOPE_SERVER,
            "query_timeout",
            Some(new_timeout),
            Some(false),
        ));
        let sc = script(&d, None, items);
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, None).await;
        assert_eq!(
            server(&after, "query_timeout").value.as_deref(),
            Some(new_timeout)
        );
        assert_eq!(server(&after, &fe_item.name).value, fe_item.value);
    };
    let cleanup = async {
        let mut s = d.connect(&c, None).await.unwrap();
        if let Some(v) = &timeout.value {
            quiet(&mut s, &format!("SET GLOBAL query_timeout = {v}")).await;
        }
        run(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    };
    guarded(body, cleanup).await;
}

#[tokio::test]
#[ignore]
async fn starrocks() {
    olap("starrocks", "DBINE_TEST_STARROCKS_URL").await;
}

#[tokio::test]
#[ignore]
async fn doris() {
    olap("doris", "DBINE_TEST_DORIS_URL").await;
}

#[tokio::test]
#[ignore]
async fn oceanbase() {
    let Some((d, c)) = setup("oceanbase", "DBINE_TEST_OCEANBASE_URL") else {
        return;
    };
    let mut admin = d.connect(&c, None).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(
        &mut admin,
        &format!("CREATE DATABASE {DB} CHARACTER SET utf8mb4"),
    )
    .await;
    let body = async {
        let got = read(&d, &c, Some(DB)).await;
        assert_eq!(got.edition.as_deref(), Some("Community Edition"));
        let params: Vec<&Setting> = got
            .settings
            .iter()
            .filter(|s| s.name.starts_with("observer."))
            .collect();
        assert!(params.len() > 50);
        assert!(params
            .iter()
            .any(|s| s.restart == Some(false) && s.description.is_some()));
        assert!(server(&got, "ob_query_timeout").value.is_some());
        let sc = script(
            &d,
            Some(DB),
            vec![change(SCOPE_DATABASE, "READ ONLY", Some("ON"), None)],
        );
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, Some(DB)).await;
        assert_eq!(
            find(&after, SCOPE_DATABASE, "READ ONLY").value.as_deref(),
            Some("ON")
        );
    };
    let cleanup = async {
        let mut s = d.connect(&c, None).await.unwrap();
        quiet(&mut s, &format!("ALTER DATABASE {DB} READ WRITE")).await;
        run(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    };
    guarded(body, cleanup).await;
}

#[tokio::test]
#[ignore]
async fn manticore() {
    let Some((d, c)) = setup("manticore", "DBINE_TEST_MANTICORE_URL") else {
        return;
    };
    let got = read(&d, &c, None).await;
    let level = server(&got, "log_level");
    assert!(level.value.is_some());
    assert!(server(&got, "character_set_client").host_specific);
    let listen = server(&got, "searchd.listen");
    assert!(listen.host_specific && listen.restart == Some(true));
    assert!(got.extensions.iter().any(|e| e.kind == "library"));
    assert!(got
        .extensions
        .iter()
        .any(|e| e.kind == "buddy plugin" && e.version.is_some()));
    // To the value it already has: the statement's syntax only.
    let sc = script(
        &d,
        None,
        vec![change(
            SCOPE_SERVER,
            "log_level",
            level.value.as_deref(),
            None,
        )],
    );
    apply(&d, &c, None, &sc).await;
}

#[tokio::test]
#[ignore]
async fn greptimedb() {
    let Some((d, c)) = setup("greptimedb", "DBINE_TEST_GREPTIMEDB_URL") else {
        return;
    };
    let mut admin = d.connect(&c, None).await.unwrap();
    quiet(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(&mut admin, &format!("CREATE DATABASE {DB}")).await;
    let body = async {
        let got = read(&d, &c, Some(DB)).await;
        assert!(got
            .extensions
            .iter()
            .any(|e| e.name == "mito" && e.kind == "engine"));
        assert!(got.notes.iter().any(|n| n.contains("/config")));
        let sc = script(
            &d,
            Some(DB),
            vec![change(SCOPE_DATABASE, "ttl", Some("7d"), None)],
        );
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, Some(DB)).await;
        assert_eq!(
            find(&after, SCOPE_DATABASE, "ttl").value.as_deref(),
            Some("7days")
        );
        let sc = script(
            &d,
            Some(DB),
            vec![change(SCOPE_DATABASE, "ttl", None, None)],
        );
        apply(&d, &c, None, &sc).await;
        let after = read(&d, &c, Some(DB)).await;
        assert!(find(&after, SCOPE_DATABASE, "ttl")
            .value
            .as_deref()
            .unwrap_or("")
            .is_empty());
    };
    let cleanup = async {
        let mut s = d.connect(&c, None).await.unwrap();
        run(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    };
    guarded(body, cleanup).await;
}

#[tokio::test]
#[ignore]
async fn databend() {
    let Some((d, c)) = setup("databend", "DBINE_TEST_DATABEND_URL") else {
        return;
    };
    let got = read(&d, &c, None).await;
    let threads = server(&got, "max_threads");
    assert!(threads.default.is_some() && threads.description.is_some());
    assert!(got
        .settings
        .iter()
        .any(|s| s.name.starts_with("query.") && s.restart == Some(true)));
}

#[tokio::test]
#[ignore]
async fn singlestore() {
    let Some((d, c)) = setup("singlestore", "DBINE_TEST_SINGLESTORE_URL") else {
        return;
    };
    let got = read(&d, &c, None).await;
    assert!(server(&got, "max_connections").value.is_some());
}
