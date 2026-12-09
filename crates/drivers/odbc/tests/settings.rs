//! "Comparar configuración" against a real Db2 LUW, through IBM's CLI /
//! ODBC driver and the "db2" preset: the instance's configuration (DBM
//! CFG), the database's (DB CFG), the registry (db2set), the product and
//! the wrappers, read through `server_settings`; and a database
//! parameter changed through `settings_script`.
//!
//! The change is harmless (`num_freqvalues`, the frequent values RUNSTATS
//! keeps, online) and is put back to the value it had in the same run,
//! also when a step or a check failed: the checks collect their failure,
//! the original value is restored, and only then the test asserts.
//!
//! One variable, with the connection fields as `key=value;…` (as in
//! `tests/db2.rs`):
//!
//! ```sh
//! # Db2 LUW (icr.io/db2_community/db2, amd64)
//! DBINE_TEST_ODBC_DB2='host=127.0.0.1;port=50000;database=testdb;user=db2inst1;password=…;odbc_driver=IBM DB2 ODBC DRIVER' \
//!   cargo test -p dbine-driver-odbc --test settings -- --ignored --nocapture
//! ```

use dbine_driver::settings::{
    ServerSettings, Setting, SettingChange, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

/// The database parameter the test changes and puts back.
const PARAM: &str = "num_freqvalues";

/// The connection from `DBINE_TEST_ODBC_DB2`, or `None` (the test is
/// skipped).
fn cfg() -> Option<ConnectionConfig> {
    let raw = std::env::var("DBINE_TEST_ODBC_DB2").ok()?;
    let mut c = ConnectionConfig {
        driver: "db2".into(),
        ..Default::default()
    };
    for part in raw.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k.trim() {
            "host" => c.host = v.into(),
            "port" => c.port = v.parse().unwrap_or(0),
            "database" => c.database = v.into(),
            "user" => c.username = Some(v.into()),
            "password" => c.password = Some(v.into()),
            key => {
                c.options.insert(key.into(), v.into());
            }
        }
    }
    Some(c)
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_odbc::drivers()
        .into_iter()
        .find(|d| d.info().id == "db2")
        .expect("db2 preset")
}

async fn exec(s: &mut Box<dyn Session>, sql: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 1000, &mut out)
        .await
        .map_err(|e| format!("{e}\n---\n{sql}"))?;
    match out.error.take() {
        Some(e) => Err(format!("{e}\n---\n{sql}")),
        None => Ok(out),
    }
}

fn check(ok: bool, what: impl Into<String>) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(what.into())
    }
}

/// The setting `name` (any case) of `scope`.
fn find<'a>(got: &'a ServerSettings, scope: &str, name: &str) -> Result<&'a Setting, String> {
    got.settings
        .iter()
        .find(|s| s.scope == scope && s.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("no {scope} setting {name}"))
}

/// Runs the script `settings_script` gives for one database parameter.
async fn set_param(
    d: &Arc<dyn Driver>,
    s: &mut Box<dyn Session>,
    db: &str,
    value: &str,
) -> Result<(), String> {
    let script = d
        .settings_script(&SettingsChanges {
            database: Some(db.into()),
            settings: vec![SettingChange {
                scope: SCOPE_DATABASE.into(),
                name: PARAM.into(),
                value: Some(value.into()),
                unit: None,
                restart: Some(false),
            }],
            extensions: vec![],
        })
        .map_err(|e| e.to_string())?;
    check(
        script.statements
            == vec![format!(
                "CALL SYSPROC.ADMIN_CMD('UPDATE DB CFG FOR {db} USING {PARAM} {value}');"
            )],
        format!("script: {:?}", script.statements),
    )?;
    for sql in &tab_units(d.as_ref(), &script) {
        exec(s, sql).await?;
    }
    Ok(())
}

/// What the instance and the database report.
fn check_read(got: &ServerSettings) -> Result<(), String> {
    check(!got.version.is_empty(), "no version")?;
    let mem = find(got, SCOPE_SERVER, "instance_memory")?;
    check(
        mem.unit.as_deref() == Some("4kB"),
        format!("instance_memory: {mem:?}"),
    )?;
    check(mem.value.is_some(), format!("instance_memory: {mem:?}"))?;
    let svc = find(got, SCOPE_SERVER, "svcename")?;
    check(svc.host_specific, format!("svcename: {svc:?}"))?;
    let release = find(got, SCOPE_SERVER, "release")?;
    check(release.read_only, format!("release: {release:?}"))?;
    let comm = find(got, SCOPE_SERVER, "DB2COMM")?;
    check(comm.restart == Some(true), format!("DB2COMM: {comm:?}"))?;
    check(
        comm.category.as_deref() == Some("Registry (db2set)"),
        format!("DB2COMM: {comm:?}"),
    )?;
    let q = find(got, SCOPE_DATABASE, "dft_queryopt")?;
    check(
        q.kind.as_deref() == Some("integer"),
        format!("dft_queryopt: {q:?}"),
    )?;
    let cp = find(got, SCOPE_DATABASE, "codepage")?;
    check(cp.read_only, format!("codepage: {cp:?}"))?;
    // A secret never leaves the driver as text.
    for s in &got.settings {
        if ["tsm_password", "logarchopt1", "logarchopt2", "vendoropt"]
            .contains(&s.name.to_ascii_lowercase().as_str())
        {
            check(
                s.value.is_none(),
                format!("sealed setting with a value: {s:?}"),
            )?;
        }
    }
    // Every setting names its scope.
    check(
        got.settings
            .iter()
            .all(|s| s.scope == SCOPE_SERVER || s.scope == SCOPE_DATABASE),
        "a setting with another scope",
    )
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn db2_settings_read_and_script() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_ODBC_DB2 not set; skipping");
        return;
    };
    let db = c.database.clone();
    let d = driver();
    assert!(d.capabilities().server_settings);
    assert!(d.supports_settings_script());
    let mut s = d.connect(&c, None).await.expect("connect");

    // Without a database: the instance only.
    let server = s.server_settings(None).await.expect("server settings");
    assert!(
        server.settings.iter().all(|s| s.scope == SCOPE_SERVER),
        "database settings without a database"
    );
    assert!(server.settings.iter().any(|s| s.name == "instance_memory"));

    let got = s.server_settings(Some(&db)).await.expect("settings");
    eprintln!(
        "version {:?}, edition {:?}, {} settings, {} extensions, notes {:?}",
        got.version,
        got.edition,
        got.settings.len(),
        got.extensions.len(),
        got.notes
    );
    check_read(&got).unwrap();

    let original = find(&got, SCOPE_DATABASE, PARAM)
        .unwrap()
        .value
        .clone()
        .expect("num_freqvalues value");
    let changed = if original == "12" { "13" } else { "12" };

    let run = async {
        set_param(&d, &mut s, &db, changed).await?;
        let after = s
            .server_settings(Some(&db))
            .await
            .map_err(|e| e.to_string())?;
        let p = find(&after, SCOPE_DATABASE, PARAM)?;
        check(
            p.value.as_deref() == Some(changed),
            format!("after the script: {p:?}"),
        )
    }
    .await;

    // Back to the value it had, whatever happened above.
    let restored = set_param(&d, &mut s, &db, &original).await;
    let back = s.server_settings(Some(&db)).await.expect("settings again");
    let now = find(&back, SCOPE_DATABASE, PARAM)
        .ok()
        .and_then(|p| p.value.clone());

    run.unwrap();
    restored.unwrap();
    assert_eq!(now.as_deref(), Some(original.as_str()), "not restored");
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
