//! The cell editor's foreign-key list (`Session::lookup_rows`) and the
//! values of `ENUM` and `SET` columns (`ColumnDef::enum_values`) against
//! real servers. Each test reads `DBINE_TEST_<ENGINE>_URL` and is skipped
//! without it:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//! DBINE_TEST_TIDB_URL=mysql://root@localhost:25014 \
//! DBINE_TEST_OCEANBASE_URL=mysql://root@test:pw@localhost:25035 \
//!   cargo test -p dbine-driver-mysql --test lookup -- --ignored
//! ```

use dbine_driver::{
    ConnectionConfig, Driver, LookupRow, ObjectRef, ParamValue, QueryOutcome, Result, Session,
    TableSchema,
};
use serde_json::Value;
use std::sync::Arc;

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

/// The databases each test makes (tests run at the same time).
const DB: &str = "dbine_lk";
const ENUM_DB: &str = "dbine_lk_enum";

const ENGINES: [(&str, &str); 4] = [
    ("mysql", "DBINE_TEST_MYSQL_URL"),
    ("mariadb", "DBINE_TEST_MARIADB_URL"),
    ("tidb", "DBINE_TEST_TIDB_URL"),
    ("oceanbase", "DBINE_TEST_OCEANBASE_URL"),
];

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
        ..Default::default()
    })
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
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

/// Runs `setup` in a fresh database `db`, stopping at the first error.
async fn in_fresh_db(
    d: &Arc<dyn Driver>,
    c: &ConnectionConfig,
    db: &str,
    setup: &[String],
) -> (Box<dyn Session>, Option<String>) {
    let mut admin = d.connect(c, None).await.unwrap();
    let _ = exec(&mut admin, &format!("DROP DATABASE IF EXISTS {db}")).await;
    if let Err(e) = exec(&mut admin, &format!("CREATE DATABASE {db}")).await {
        return (admin, Some(e));
    }
    let mut c = c.clone();
    c.database = db.into();
    let mut s = d.connect(&c, None).await.unwrap();
    for sql in setup {
        if let Err(e) = exec(&mut s, sql).await {
            return (s, Some(e));
        }
    }
    (s, None)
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

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    for (id, env) in ENGINES {
        let Some(c) = cfg(id, env) else {
            eprintln!("{env} not set; skipping");
            continue;
        };
        let d = driver(id);
        let nasty = d.param_literal(&ParamValue::Text(NASTY.into())).unwrap();
        let setup = [
            "CREATE TABLE dbine_lk_parent (id int PRIMARY KEY, `nom'bre` varchar(100) NOT NULL)".to_string(),
            format!("INSERT INTO dbine_lk_parent VALUES (1, 'Argentina'), (2, {nasty}), (3, 'Brasil')"),
            "CREATE TABLE dbine_lk_child (id int PRIMARY KEY, parent_id int, FOREIGN KEY (parent_id) REFERENCES dbine_lk_parent (id))".to_string(),
            "CREATE TABLE dbine_lk_region (region varchar(10), num int, nombre varchar(40), PRIMARY KEY (region, num))".to_string(),
            "INSERT INTO dbine_lk_region VALUES ('sur', 3, 'Sur 3'), ('norte', 1, 'Norte 1')".to_string(),
        ];
        let (mut s, failed) = in_fresh_db(&d, &c, DB, &setup).await;
        let table = |name: &str| ObjectRef {
            kind: "table".into(),
            schema: Some(DB.into()),
            name: name.into(),
        };
        let r = reads(
            &mut s,
            &table("dbine_lk_parent"),
            &table("dbine_lk_region"),
            "nom'bre",
        )
        .await;
        let _ = exec(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
        if let Some(e) = failed {
            panic!("{id} setup: {e}");
        }
        check(id, r);
    }
}

fn column<'a>(tables: &'a [TableSchema], table: &str, col: &str) -> &'a dbine_driver::ColumnDef {
    tables
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(table))
        .unwrap_or_else(|| panic!("table {table}"))
        .columns
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(col))
        .unwrap_or_else(|| panic!("column {col}"))
}

fn strings(xs: &[&str]) -> Option<Vec<String>> {
    Some(xs.iter().map(|s| s.to_string()).collect())
}

#[tokio::test]
#[ignore]
async fn enum_and_set_columns_carry_their_values() {
    for (id, env) in ENGINES {
        let Some(c) = cfg(id, env) else {
            eprintln!("{env} not set; skipping");
            continue;
        };
        let d = driver(id);
        let setup = ["CREATE TABLE dbine_enum_t (e ENUM('ok','it''s','a,b','c\\\\d','x;y','q\"r'), s SET('r','w','x'), n int)".to_string()];
        let (mut s, failed) = in_fresh_db(&d, &c, ENUM_DB, &setup).await;
        let tables = s.database_schema().await;
        let _ = exec(&mut s, &format!("DROP DATABASE IF EXISTS {ENUM_DB}")).await;
        if let Some(e) = failed {
            panic!("{id} setup: {e}");
        }
        let tables = tables.unwrap_or_else(|e| panic!("{id} schema: {e}"));
        assert_eq!(
            column(&tables, "dbine_enum_t", "e").enum_values,
            strings(&["ok", "it's", "a,b", "c\\d", "x;y", "q\"r"]),
            "{id}"
        );
        assert_eq!(
            column(&tables, "dbine_enum_t", "s").enum_values,
            strings(&["r", "w", "x"]),
            "{id}"
        );
        assert!(
            column(&tables, "dbine_enum_t", "s")
                .data_type
                .to_ascii_lowercase()
                .starts_with("set("),
            "{id}"
        );
        assert_eq!(
            column(&tables, "dbine_enum_t", "n").enum_values,
            None,
            "{id}"
        );
    }
}
