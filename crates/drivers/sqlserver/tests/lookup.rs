//! The cell editor's foreign-key list (`Session::lookup_rows`) against real
//! servers: `TOP n`, the search bound as `@P1` with `[` escaped as a LIKE
//! wildcard. Each test reads `DBINE_TEST_<ENGINE>_URL` and is skipped
//! without it:
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//! DBINE_TEST_BABELFISH_URL='mssql://babelfish_user:12345678@localhost:25714' \
//!   cargo test -p dbine-driver-sqlserver --test lookup -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, Driver, LookupRow, ObjectRef, ParamValue, QueryOutcome, Result, Session,
};
use serde_json::Value;
use std::sync::Arc;

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

const DB: &str = "dbine_lk";

fn cfg(driver: &str, env: &str) -> Option<ConnectionConfig> {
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

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_sqlserver::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

/// Runs `sql`; its error as text.
async fn exec(s: &mut Box<dyn Session>, sql: &str) -> std::result::Result<(), String> {
    let mut out = QueryOutcome::default();
    match s.execute(sql, 10, &mut out).await {
        Err(e) => Err(format!("{sql}: {e}")),
        Ok(()) => match out.error {
            Some(e) => Err(format!("{sql}: {e:?}")),
            None => Ok(()),
        },
    }
}

/// A value as text (an engine may return a number as a string).
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn keys(rows: &[LookupRow]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| r.key.iter().map(text).collect())
        .collect()
}

/// Every read the shared lookup test checks, kept until the tables are gone.
struct Reads {
    arg: Result<Vec<LookupRow>>,
    nasty: Result<Vec<LookupRow>>,
    percent: Result<Vec<LookupRow>>,
    bracket: Result<Vec<LookupRow>>,
    all: Result<Vec<LookupRow>>,
    no_label: Result<Vec<LookupRow>>,
    limited: Result<Vec<LookupRow>>,
    composite: Result<Vec<LookupRow>>,
}

async fn reads(
    s: &mut Box<dyn Session>,
    parent: &ObjectRef,
    region: &ObjectRef,
    label: &str,
) -> Reads {
    let id = ["id".to_string()];
    let rn = ["region".to_string(), "num".to_string()];
    Reads {
        arg: s.lookup_rows(parent, &id, Some(label), "ARG", 50).await,
        nasty: s
            .lookup_rows(parent, &id, Some(label), "b\"c\\d;e%f_g!h[", 50)
            .await,
        percent: s.lookup_rows(parent, &id, Some(label), "%", 50).await,
        bracket: s.lookup_rows(parent, &id, Some(label), "h[", 50).await,
        all: s.lookup_rows(parent, &id, Some(label), "", 50).await,
        no_label: s.lookup_rows(parent, &id, None, "zzz", 50).await,
        limited: s.lookup_rows(parent, &id, Some(label), "", 2).await,
        composite: s.lookup_rows(region, &rn, Some("nombre"), "sur", 50).await,
    }
}

fn check(engine: &str, r: Reads) {
    let arg = r.arg.unwrap_or_else(|e| panic!("{engine} ARG: {e}"));
    assert_eq!(keys(&arg), [["1"]], "{engine}");
    assert_eq!(arg[0].label.as_deref(), Some("Argentina"), "{engine}");
    let nasty = r.nasty.unwrap_or_else(|e| panic!("{engine} nasty: {e}"));
    assert_eq!(keys(&nasty), [["2"]], "{engine}");
    assert_eq!(nasty[0].label.as_deref(), Some(NASTY), "{engine}");
    let percent = r.percent.unwrap_or_else(|e| panic!("{engine} %: {e}"));
    assert_eq!(keys(&percent), [["2"]], "{engine}: % matches itself");
    let bracket = r.bracket.unwrap_or_else(|e| panic!("{engine} [: {e}"));
    assert_eq!(keys(&bracket), [["2"]], "{engine}: [ matches itself");
    let all = r.all.unwrap_or_else(|e| panic!("{engine} all: {e}"));
    assert_eq!(keys(&all), [["1"], ["2"], ["3"]], "{engine}");
    let no_label = r
        .no_label
        .unwrap_or_else(|e| panic!("{engine} no label: {e}"));
    assert_eq!(no_label.len(), 3, "{engine}: no label, no search");
    assert!(no_label.iter().all(|r| r.label.is_none()), "{engine}");
    let limited = r.limited.unwrap_or_else(|e| panic!("{engine} limit: {e}"));
    assert_eq!(keys(&limited), [["1"], ["2"]], "{engine}");
    let composite = r
        .composite
        .unwrap_or_else(|e| panic!("{engine} composite: {e}"));
    assert_eq!(keys(&composite), [["sur", "3"]], "{engine}");
    assert_eq!(composite[0].label.as_deref(), Some("Sur 3"), "{engine}");
}

async fn drop_tables(s: &mut Box<dyn Session>) {
    for t in ["dbine_lk_child", "dbine_lk_parent", "dbine_lk_region"] {
        let _ = exec(s, &format!("DROP TABLE IF EXISTS dbo.{t}")).await;
    }
}

async fn lookup_on(id: &str, env: &str) {
    let Some(c) = cfg(id, env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let d = driver(id);
    let mut admin = d.connect(&c, None).await.unwrap();
    // SQL Server: in tempdb (a new database copies `model`, which another
    // session may hold). Babelfish: a database of its own.
    let own = id != "sqlserver";
    let db = if own { DB } else { "tempdb" };
    if own {
        if admin
            .list_databases()
            .await
            .unwrap()
            .iter()
            .any(|n| n == DB)
        {
            admin.drop_database(DB).await.unwrap();
        }
        admin.create_database(DB).await.unwrap();
    }
    let mut s = d.connect(&c, Some(db)).await.unwrap();
    drop_tables(&mut s).await;
    let nasty = d.param_literal(&ParamValue::Text(NASTY.into())).unwrap();
    let setup = [
        "CREATE TABLE dbo.dbine_lk_parent (id int PRIMARY KEY, [nom'bre] nvarchar(100) NOT NULL)".to_string(),
        format!("INSERT INTO dbo.dbine_lk_parent VALUES (1, N'Argentina'), (2, {nasty}), (3, N'Brasil')"),
        "CREATE TABLE dbo.dbine_lk_child (id int PRIMARY KEY, parent_id int REFERENCES dbo.dbine_lk_parent (id))".to_string(),
        "CREATE TABLE dbo.dbine_lk_region (region nvarchar(10), num int, nombre nvarchar(40), PRIMARY KEY (region, num))".to_string(),
        "INSERT INTO dbo.dbine_lk_region VALUES (N'sur', 3, N'Sur 3'), (N'norte', 1, N'Norte 1')".to_string(),
    ];
    let mut failed = None;
    for sql in &setup {
        if let Err(e) = exec(&mut s, sql).await {
            failed = Some(e);
            break;
        }
    }
    let table = |name: &str| ObjectRef {
        kind: "table".into(),
        schema: Some("dbo".into()),
        name: name.into(),
    };
    let r = reads(
        &mut s,
        &table("dbine_lk_parent"),
        &table("dbine_lk_region"),
        "nom'bre",
    )
    .await;
    drop_tables(&mut s).await;
    drop(s);
    if own {
        admin.drop_database(DB).await.unwrap();
    }
    if let Some(e) = failed {
        panic!("{id} setup: {e}");
    }
    check(id, r);
}

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    lookup_on("sqlserver", "DBINE_TEST_SQLSERVER_URL").await;
    lookup_on("babelfish", "DBINE_TEST_BABELFISH_URL").await;
}

/// `currency(code char(3) PRIMARY KEY, rate decimal)`: the key is its own
/// label (the only text column), selected once; a column named twice in
/// the list is ambiguous here (Msg 209).
#[tokio::test]
#[ignore]
async fn a_text_key_is_its_own_label() {
    let Some(c) = cfg("sqlserver", "DBINE_TEST_SQLSERVER_URL") else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let d = driver("sqlserver");
    let mut s = d.connect(&c, Some("tempdb")).await.unwrap();
    let drop = "DROP TABLE IF EXISTS dbo.dbine_lk_currency";
    let _ = exec(&mut s, drop).await;
    let mut failed = None;
    for sql in [
        "CREATE TABLE dbo.dbine_lk_currency (code char(3) PRIMARY KEY, rate decimal(10, 4))",
        "INSERT INTO dbo.dbine_lk_currency VALUES ('ARS', 1), ('BRL', 2), ('USD', 3)",
    ] {
        if let Err(e) = exec(&mut s, sql).await {
            failed = Some(e);
            break;
        }
    }
    let t = ObjectRef {
        kind: "table".into(),
        schema: Some("dbo".into()),
        name: "dbine_lk_currency".into(),
    };
    let code = ["code".to_string()];
    let all = s.lookup_rows(&t, &code, Some("code"), "", 50).await;
    let some = s.lookup_rows(&t, &code, Some("code"), "s", 50).await;
    let _ = exec(&mut s, drop).await;
    if let Some(e) = failed {
        panic!("setup: {e}");
    }
    let labels = |r: Result<Vec<LookupRow>>| -> Vec<Option<String>> {
        r.unwrap().into_iter().map(|r| r.label).collect()
    };
    assert_eq!(
        labels(all),
        [Some("ARS".into()), Some("BRL".into()), Some("USD".into())]
    );
    assert_eq!(labels(some), [Some("ARS".into()), Some("USD".into())]);
}
