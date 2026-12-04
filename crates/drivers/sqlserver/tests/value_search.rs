//! Value search ("Buscar en la base" › Datos) against a real SQL Server:
//! the generic SQL statement (`value_search::sql`) on a session wrapped in
//! the read-only guard as the app wraps it, and a search interrupted at its
//! time limit. Reads `DBINE_TEST_SQLSERVER_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver --test value_search -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{
    candidates, sql, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ColumnInfo, ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

fn cfg(env: &str, driver: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().ok()?,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        trust_server_certificate: true,
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_sqlserver::drivers()
        .into_iter()
        .find(|d| d.info().id == "sqlserver")
        .unwrap()
}

async fn exec(s: &mut Box<dyn Session>, sql: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .map_err(|e| format!("{sql}: {e}"))?;
    match out.error.take() {
        Some(e) => Err(format!("{sql}: {e}")),
        None => Ok(out),
    }
}

fn unique(prefix: &str) -> String {
    // The tests run in parallel, and two can read the same instant (the
    // clock has microseconds on macOS): the counter keeps their names apart.
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{prefix}_{}_{nanos}_{n}", std::process::id())
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("dbo".into()),
        name: name.into(),
    }
}

/// The hostile column's name.
const HOSTILE: &str = "a]b;\\'";

/// A value with every character that could leave a literal or a pattern.
const NASTY: &str = "50%_off!'\"\\;--";

/// (id, column) of each hit.
fn hits(r: &ValueSearchReport) -> BTreeSet<(String, String)> {
    r.hits
        .iter()
        .map(|h| {
            let id = h
                .key
                .iter()
                .find(|k| k.column == "id")
                .map(|k| match &k.value {
                    Value::String(s) => s.clone(),
                    v => v.to_string(),
                })
                .unwrap_or_default();
            (id, h.column.clone())
        })
        .collect()
}

fn set(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn search(
    t: &ObjectRef,
    cols: &[ColumnInfo],
    value: &str,
    mode: ValueMatch,
    case_sensitive: bool,
    kinds: &[ValueKind],
) -> ValueSearch {
    ValueSearch {
        table: Some(t.clone()),
        columns: candidates(
            cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())),
            value,
            mode,
            kinds,
        ),
        key_columns: vec!["id".into()],
        value: value.into(),
        mode,
        case_sensitive,
        ..Default::default()
    }
}

fn check(ok: bool, what: impl std::fmt::Display) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(what.to_string())
    }
}

/// The read-only session the app searches on.
async fn read_only(d: &dyn Driver, c: &ConnectionConfig) -> Box<dyn Session> {
    let s = d.connect(c, None).await.unwrap();
    Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()))
}

async fn finds(d: &dyn Driver, s: &mut Box<dyn Session>, t: &ObjectRef) -> Result<(), String> {
    let cols = s.columns(t).await.map_err(|e| e.to_string())?;
    for (value, mode, cs, want) in [
        (
            "acme",
            ValueMatch::Contains,
            false,
            set(&[("1", "name"), ("4", "name"), ("3", HOSTILE)]),
        ),
        ("ACME", ValueMatch::Contains, true, set(&[("4", "name")])),
        (NASTY, ValueMatch::Contains, false, set(&[("2", "name")])),
        ("1420", ValueMatch::Exact, false, set(&[("1", "qty")])),
        (
            "42",
            ValueMatch::Contains,
            false,
            set(&[("1", "qty"), ("3", "qty")]),
        ),
        (
            "2024-01-05",
            ValueMatch::Contains,
            false,
            set(&[("1", "born")]),
        ),
    ] {
        let sv = search(t, &cols, value, mode, cs, &[]);
        check(
            !sv.columns.iter().any(|c| c.name == "pic"),
            "pic is a candidate",
        )?;
        let r = sql::run(s.as_mut(), d, &sv)
            .await
            .map_err(|e| format!("{value}: {e}"))?;
        check(
            hits(&r) == want,
            format!("{value} {mode:?} {cs}: {:?}", hits(&r)),
        )?;
    }
    Ok(())
}

async fn create_sample(s: &mut Box<dyn Session>, name: &str) -> Result<(), String> {
    let hostile = HOSTILE.replace(']', "]]");
    exec(
        s,
        &format!(
            "CREATE TABLE dbo.[{name}] (id int PRIMARY KEY, name nvarchar(80), note ntext, code char(8), qty int, born datetime2, uid uniqueidentifier, pic varbinary(max), [{hostile}] nvarchar(100))"
        ),
    )
    .await?;
    let nasty = NASTY.replace('\'', "''");
    exec(
        s,
        &format!(
            "INSERT INTO dbo.[{name}] (id, name, qty, born, [{hostile}], pic) VALUES \
             (1, N'Acme Corp', 1420, '2024-01-05T10:00:00', NULL, 0xACACAC), \
             (2, N'{nasty}', 7, '2023-12-31T23:59:59', NULL, NULL), \
             (3, N'50xxoff', 42, NULL, N'hostile acme', NULL), \
             (4, N'ACME corp', 9, NULL, NULL, NULL)"
        ),
    )
    .await?;
    Ok(())
}

/// Tables in `tempdb`: a database of their own would need `model`'s
/// exclusive lock, which other sessions on a shared server may hold.
fn in_tempdb(c: &ConnectionConfig) -> ConnectionConfig {
    let mut c = c.clone();
    c.database = "tempdb".into();
    c
}

#[tokio::test]
#[ignore]
async fn finds_values_literally() {
    let Some(c) = cfg("DBINE_TEST_SQLSERVER_URL", "sqlserver") else {
        return;
    };
    let c = in_tempdb(&c);
    let d = driver();
    let mut rw = d.connect(&c, None).await.unwrap();
    let name = unique("dbine_vs");
    let result = async {
        create_sample(&mut rw, &name).await?;
        let mut ro = read_only(d.as_ref(), &c).await;
        finds(d.as_ref(), &mut ro, &table(&name)).await
    }
    .await;
    let _ = exec(&mut rw, &format!("DROP TABLE IF EXISTS dbo.[{name}]")).await;
    result.unwrap();
}

#[tokio::test]
#[ignore]
async fn an_interrupted_search_leaves_the_session_usable() {
    let Some(c) = cfg("DBINE_TEST_SQLSERVER_URL", "sqlserver") else {
        return;
    };
    let c = in_tempdb(&c);
    let d = driver();
    let mut rw = d.connect(&c, None).await.unwrap();
    let (small, big) = (unique("dbine_vs"), unique("dbine_vs_big"));
    let result = async {
        create_sample(&mut rw, &small).await?;
        exec(
            &mut rw,
            &format!(
                "SELECT TOP 2000000 ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS id, \
                 CONVERT(varchar(36), NEWID()) AS a, CONVERT(varchar(36), NEWID()) AS b, \
                 CONVERT(varchar(36), NEWID()) AS c \
                 INTO dbo.[{big}] FROM sys.all_objects x CROSS JOIN sys.all_objects y"
            ),
        )
        .await?;
        let mut ro = read_only(d.as_ref(), &c).await;
        let stop = ro.interrupter().ok_or("no interrupter")?;
        let cols = ro.columns(&table(&big)).await.map_err(|e| e.to_string())?;
        let sv = search(
            &table(&big),
            &cols,
            "zzz-not-there",
            ValueMatch::Contains,
            false,
            &[],
        );
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop();
        });
        let r = sql::run(ro.as_mut(), d.as_ref(), &sv).await;
        timer.await.unwrap();
        check(r.is_err(), format!("not interrupted: {r:?}"))?;
        finds(d.as_ref(), &mut ro, &table(&small)).await
    }
    .await;
    let _ = exec(&mut rw, &format!("DROP TABLE IF EXISTS dbo.[{small}]")).await;
    let _ = exec(&mut rw, &format!("DROP TABLE IF EXISTS dbo.[{big}]")).await;
    result.unwrap();
}
