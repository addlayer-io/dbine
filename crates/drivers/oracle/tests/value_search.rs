//! Value search ("Buscar en la base" › Datos) against a real Oracle: the
//! generic SQL statement (`value_search::sql`) on a session wrapped in the
//! read-only guard as the app wraps it. Reads `DBINE_TEST_ORACLE_URL` and is
//! skipped without it:
//!
//! ```sh
//! DBINE_TEST_ORACLE_URL=oracle://dbine:Dbine123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test value_search -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{
    candidates, sql, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ColumnInfo, ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use serde_json::Value;
use std::collections::BTreeSet;

fn config(url: &str) -> ConnectionConfig {
    let rest = url
        .strip_prefix("oracle://")
        .expect("oracle://user:pass@host:port/service");
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (hostport, service) = addr.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    cfg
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

/// The hostile column's name (Oracle refuses `"` in a name, even quoted).
const HOSTILE: &str = "a'b;\\";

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

/// Lowercase quoted names, as the other engines' tests use them.
async fn create_sample(s: &mut Box<dyn Session>, name: &str) -> Result<(), String> {
    let hostile = HOSTILE.replace('"', "\"\"");
    exec(
        s,
        &format!(
            "CREATE TABLE \"{name}\" (\"id\" NUMBER PRIMARY KEY, \"name\" VARCHAR2(80), \"note\" CLOB, \"code\" CHAR(8), \"qty\" NUMBER(10), \"born\" TIMESTAMP, \"doc\" JSON, \"pic\" BLOB, \"{hostile}\" VARCHAR2(100))"
        ),
    )
    .await?;
    let nasty = NASTY.replace('\'', "''");
    for row in [
        "1, 'Acme Corp', 1420, TIMESTAMP '2024-01-05 10:00:00', NULL, HEXTORAW('ACACAC')"
            .to_string(),
        format!("2, '{nasty}', 7, TIMESTAMP '2023-12-31 23:59:59', NULL, NULL"),
        "3, '50xxoff', 42, NULL, 'hostile acme', NULL".to_string(),
        "4, 'ACME corp', 9, NULL, NULL, NULL".to_string(),
    ] {
        exec(
            s,
            &format!(
                "INSERT INTO \"{name}\" (\"id\", \"name\", \"qty\", \"born\", \"{hostile}\", \"pic\") VALUES ({row})"
            ),
        )
        .await?;
    }
    exec(s, "COMMIT").await?;
    Ok(())
}

#[tokio::test]
#[ignore]
async fn finds_values_literally() {
    let Ok(url) = std::env::var("DBINE_TEST_ORACLE_URL") else {
        return;
    };
    let c = config(&url);
    let d = dbine_driver_oracle::drivers()
        .into_iter()
        .find(|d| d.info().id == "oracle")
        .unwrap();
    let mut rw = d.connect(&c, None).await.unwrap();
    let name = unique("dbine_vs");
    let t = ObjectRef {
        kind: "table".into(),
        schema: c.username.as_deref().map(str::to_uppercase),
        name: name.clone(),
    };
    let result = async {
        create_sample(&mut rw, &name).await?;
        let mut ro = read_only(d.as_ref(), &c).await;
        finds(d.as_ref(), &mut ro, &t).await
    }
    .await;
    let _ = exec(&mut rw, &format!("DROP TABLE \"{name}\" PURGE")).await;
    result.unwrap();
}
