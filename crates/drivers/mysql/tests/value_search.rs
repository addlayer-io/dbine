//! Value search ("Buscar en la base" › Datos) against real MySQL and
//! MariaDB servers: the generic SQL statement (`value_search::sql`) on a
//! session wrapped in the read-only guard as the app wraps it, and a search
//! interrupted at its time limit. Each test reads `DBINE_TEST_<ENGINE>_URL`
//! and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//!   cargo test -p dbine-driver-mysql --test value_search -- --ignored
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
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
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

fn table(db: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some(db.into()),
        name: name.into(),
    }
}

/// The hostile column's name.
const HOSTILE: &str = "a`b;\\";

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

async fn create_sample(s: &mut Box<dyn Session>, db: &str, name: &str) -> Result<(), String> {
    let hostile = HOSTILE.replace('`', "``");
    exec(
        s,
        &format!(
            "CREATE TABLE `{db}`.`{name}` (id int PRIMARY KEY, name varchar(80), note text, code char(8), qty int, born datetime, doc json, pic blob, `{hostile}` text)"
        ),
    )
    .await?;
    let nasty = NASTY.replace('\\', "\\\\").replace('\'', "''");
    exec(
        s,
        &format!(
            "INSERT INTO `{db}`.`{name}` (id, name, qty, born, `{hostile}`, pic) VALUES \
             (1, 'Acme Corp', 1420, '2024-01-05 10:00:00', NULL, x'acacac'), \
             (2, '{nasty}', 7, '2023-12-31 23:59:59', NULL, NULL), \
             (3, '50xxoff', 42, NULL, 'hostile acme', NULL), \
             (4, 'ACME corp', 9, NULL, NULL, NULL)"
        ),
    )
    .await?;
    Ok(())
}

async fn finds_on(id: &str, env: &str) {
    let Some(c) = cfg(env, id) else {
        return;
    };
    let d = driver(id);
    let mut rw = d.connect(&c, None).await.unwrap();
    let db = unique("dbine_vs");
    exec(&mut rw, &format!("CREATE DATABASE `{db}`"))
        .await
        .unwrap();
    let result = async {
        create_sample(&mut rw, &db, "t").await?;
        let mut ro = read_only(d.as_ref(), &c).await;
        finds(d.as_ref(), &mut ro, &table(&db, "t")).await
    }
    .await;
    let _ = exec(&mut rw, &format!("DROP DATABASE IF EXISTS `{db}`")).await;
    result.unwrap_or_else(|e| panic!("{id}: {e}"));
}

/// A session with `NO_BACKSLASH_ESCAPES` (a server's or a user's mode):
/// the value is bound, so a `\` in it is found either way.
async fn finds_backslashes_on(id: &str, env: &str) {
    let Some(c) = cfg(env, id) else {
        return;
    };
    let d = driver(id);
    let mut rw = d.connect(&c, None).await.unwrap();
    let db = unique("dbine_vs");
    exec(&mut rw, &format!("CREATE DATABASE `{db}`"))
        .await
        .unwrap();
    let result = async {
        create_sample(&mut rw, &db, "t").await?;
        let mut s = d.connect(&c, None).await.map_err(|e| e.to_string())?;
        exec(
            &mut s,
            "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
        )
        .await?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        let t = table(&db, "t");
        let cols = ro.columns(&t).await.map_err(|e| e.to_string())?;
        let sv = search(&t, &cols, NASTY, ValueMatch::Contains, false, &[]);
        let r = sql::run(ro.as_mut(), d.as_ref(), &sv)
            .await
            .map_err(|e| e.to_string())?;
        check(hits(&r) == set(&[("2", "name")]), format!("{:?}", hits(&r)))
    }
    .await;
    let _ = exec(&mut rw, &format!("DROP DATABASE IF EXISTS `{db}`")).await;
    result.unwrap_or_else(|e| panic!("{id}: {e}"));
}

#[tokio::test]
#[ignore]
async fn finds_backslashes_without_backslash_escapes() {
    finds_backslashes_on("mysql", "DBINE_TEST_MYSQL_URL").await;
    finds_backslashes_on("mariadb", "DBINE_TEST_MARIADB_URL").await;
}

#[tokio::test]
#[ignore]
async fn finds_values_literally() {
    finds_on("mysql", "DBINE_TEST_MYSQL_URL").await;
    finds_on("mariadb", "DBINE_TEST_MARIADB_URL").await;
}

#[tokio::test]
#[ignore]
async fn an_interrupted_search_leaves_the_session_usable() {
    let Some(c) = cfg("DBINE_TEST_MYSQL_URL", "mysql") else {
        return;
    };
    let d = driver("mysql");
    let mut rw = d.connect(&c, None).await.unwrap();
    let db = unique("dbine_vs");
    exec(&mut rw, &format!("CREATE DATABASE `{db}`"))
        .await
        .unwrap();
    let result = async {
        create_sample(&mut rw, &db, "t").await?;
        exec(
            &mut rw,
            &format!("CREATE TABLE `{db}`.big (id int PRIMARY KEY, a char(32), b char(32), c char(32))"),
        )
        .await?;
        // 2 × 1,000 × 1,000 rows from a recursive CTE (within the
        // default recursion depth of 1,000).
        exec(
            &mut rw,
            &format!(
                "INSERT INTO `{db}`.big \
                 WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 999) \
                 SELECT z.i * 1000000 + x.i * 1000 + y.i, MD5(x.i * 1000 + y.i), MD5(x.i), MD5(y.i) \
                 FROM n x CROSS JOIN n y CROSS JOIN (SELECT 0 AS i UNION ALL SELECT 1) z"
            ),
        )
        .await?;
        let mut ro = read_only(d.as_ref(), &c).await;
        let stop = ro.interrupter().ok_or("no interrupter")?;
        let big = table(&db, "big");
        let cols = ro.columns(&big).await.map_err(|e| e.to_string())?;
        let sv = search(&big, &cols, "zzz-not-there", ValueMatch::Contains, false, &[]);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop();
        });
        let r = sql::run(ro.as_mut(), d.as_ref(), &sv).await;
        timer.await.unwrap();
        check(r.is_err(), format!("not interrupted: {r:?}"))?;
        finds(d.as_ref(), &mut ro, &table(&db, "t")).await
    }
    .await;
    let _ = exec(&mut rw, &format!("DROP DATABASE IF EXISTS `{db}`")).await;
    result.unwrap();
}
