//! Value search ("Buscar en la base" › Datos) against a real ClickHouse:
//! the generic SQL statement (`value_search::sql`, `ILIKE` and backslash
//! escapes) on a session wrapped in the read-only guard as the app wraps it.
//! Reads `DBINE_TEST_CLICKHOUSE_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//!   cargo test -p dbine-driver-clickhouse --test value_search -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{
    candidates, sql, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ColumnInfo, ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use serde_json::Value;
use std::collections::BTreeSet;

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_CLICKHOUSE_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "clickhouse".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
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
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{prefix}_{}_{nanos}", std::process::id())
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

async fn create_sample(s: &mut Box<dyn Session>, db: &str) -> Result<(), String> {
    // ClickHouse reads backslash escapes in quoted names too.
    let hostile = HOSTILE.replace('\\', "\\\\").replace('`', "``");
    exec(
        s,
        &format!(
            "CREATE TABLE `{db}`.t (id Int32, name String, note Nullable(String), code Nullable(FixedString(8)), qty Nullable(Int32), born Nullable(DateTime), uid Nullable(UUID), `{hostile}` Nullable(String)) ENGINE = MergeTree ORDER BY id"
        ),
    )
    .await?;
    let nasty = NASTY.replace('\\', "\\\\").replace('\'', "\\'");
    exec(
        s,
        &format!(
            "INSERT INTO `{db}`.t (id, name, qty, born, `{hostile}`) VALUES \
             (1, 'Acme Corp', 1420, '2024-01-05 10:00:00', NULL), \
             (2, '{nasty}', 7, '2023-12-31 23:59:59', NULL), \
             (3, '50xxoff', 42, NULL, 'hostile acme'), \
             (4, 'ACME corp', 9, NULL, NULL)"
        ),
    )
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn finds_values_literally() {
    let Some(c) = cfg() else {
        return;
    };
    let d = dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == "clickhouse")
        .unwrap();
    let mut rw = d.connect(&c, None).await.unwrap();
    let db = unique("dbine_vs");
    exec(&mut rw, &format!("CREATE DATABASE `{db}`"))
        .await
        .unwrap();
    let result = async {
        create_sample(&mut rw, &db).await?;
        let mut ro = read_only(d.as_ref(), &c).await;
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some(db.clone()),
            name: "t".into(),
        };
        finds(d.as_ref(), &mut ro, &t).await
    }
    .await;
    let _ = exec(&mut rw, &format!("DROP DATABASE IF EXISTS `{db}`")).await;
    result.unwrap();
}
