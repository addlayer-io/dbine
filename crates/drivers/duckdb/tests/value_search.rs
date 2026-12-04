//! Value search ("Buscar en la base" › Datos) on a DuckDB file: the
//! generic SQL statement (`value_search::sql`) on a session wrapped in the
//! read-only guard as the app wraps it. No server needed, so it runs by
//! default.

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{
    candidates, sql, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ColumnInfo, ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use serde_json::Value;
use std::collections::BTreeSet;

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
const HOSTILE: &str = "a\"b;\\";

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

#[tokio::test]
async fn finds_values_literally() {
    let path = std::env::temp_dir().join(format!("{}.db", unique("dbine-vs")));
    let c = ConnectionConfig {
        driver: "duckdb".into(),
        host: path.display().to_string(),
        ..Default::default()
    };
    let d = dbine_driver_duckdb::drivers()
        .into_iter()
        .find(|d| d.info().id == "duckdb")
        .unwrap();
    let result = async {
        let mut rw = d.connect(&c, None).await.map_err(|e| e.to_string())?;
        let hostile = HOSTILE.replace('"', "\"\"");
        exec(
            &mut rw,
            &format!(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, name VARCHAR(80), note TEXT, code CHAR(8), qty INTEGER, born TIMESTAMP, uid UUID, doc JSON, pic BLOB, \"{hostile}\" TEXT)"
            ),
        )
        .await?;
        let nasty = NASTY.replace('\'', "''");
        exec(
            &mut rw,
            &format!(
                "INSERT INTO t (id, name, qty, born, \"{hostile}\") VALUES \
                 (1, 'Acme Corp', 1420, '2024-01-05 10:00:00', NULL), \
                 (2, '{nasty}', 7, '2023-12-31 23:59:59', NULL), \
                 (3, '50xxoff', 42, NULL, 'hostile acme'), \
                 (4, 'ACME corp', 9, NULL, NULL)"
            ),
        )
        .await?;
        drop(rw);
        let mut ro = read_only(d.as_ref(), &c).await;
        let tables = ro.list_objects().await.map_err(|e| e.to_string())?;
        let t = tables
            .iter()
            .find(|o| o.name == "t")
            .map(|o| ObjectRef {
                kind: o.kind.clone(),
                schema: o.schema.clone(),
                name: o.name.clone(),
            })
            .ok_or("no table t")?;
        finds(d.as_ref(), &mut ro, &t).await
    }
    .await;
    for suffix in ["", "-wal", "-shm", ".wal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    result.unwrap();
}
