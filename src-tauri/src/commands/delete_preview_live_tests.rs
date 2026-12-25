//! The delete preview (`delete_preview`) against real engines: a parent,
//! child and grandchild schema with `CASCADE`, `SET NULL` and `NO ACTION`
//! keys, the preview read on a read-only session, then the real delete run
//! to check that it did what the preview said.
//!
//! SQLite and DuckDB run always (a file in the temp dir). The rest are
//! ignored by default; the servers are the `dbine-test-*` containers on
//! their usual ports (each URL can be replaced with `DBINE_TEST_<ENGINE>_URL`):
//!
//! ```sh
//! cargo test -p dbine --lib -- --ignored delete_preview_live --test-threads=1 --nocapture
//! ```
//!
//! Each test drops its tables (or its database) at the end, also when a
//! check failed.

use super::{plan, preview_on, DeleteAction, DeletePreview, Stop};
use crate::commands::typed_scripts;
use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session, TableSchema};
use serde_json::Value;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

type Res<T> = Result<T, String>;

fn cfg(engine: &str, env: &str, default_url: &str) -> ConnectionConfig {
    let url = std::env::var(env).unwrap_or_else(|_| default_url.to_string());
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let rest = rest.split(['/', '?']).next().unwrap_or(rest);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "0"));
    ConnectionConfig {
        driver: engine.into(),
        host: host.into(),
        port: port.parse().unwrap_or(0),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        trust_server_certificate: true,
        ..Default::default()
    }
}

async fn exec(s: &mut dyn Session, sql: &str) -> Res<QueryOutcome> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 1000, &mut out)
        .await
        .map_err(|e| format!("{sql}: {e}"))?;
    match out.error.take() {
        Some(e) => Err(format!("{sql}: {e}")),
        None => Ok(out),
    }
}

async fn count(s: &mut dyn Session, sql: &str) -> Res<u64> {
    let out = exec(s, sql).await?;
    let cell = out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())
        .and_then(|r| r.rows.first())
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or(Value::Null);
    match cell {
        Value::Number(n) => n.as_u64().ok_or_else(|| format!("{sql}: {n}")),
        Value::String(t) => t
            .trim()
            .parse::<f64>()
            .map(|f| f as u64)
            .map_err(|e| format!("{sql}: {e}")),
        other => Err(format!("{sql}: {other}")),
    }
}

/// How an engine writes the test schema.
struct Case {
    engine: &'static str,
    cfg: ConnectionConfig,
    /// The database the sessions open (`None`: the connection's).
    db: Option<&'static str>,
    /// Statements run first (a database to create) and last (dropped).
    before: Vec<String>,
    after: Vec<String>,
    /// The engine has `ON DELETE CASCADE` / `SET NULL` (DuckDB doesn't).
    actions: bool,
}

const TABLES: [&str; 6] = [
    "dbine_dp_notes",
    "dbine_dp_locks",
    "dbine_dp_items",
    "dbine_dp_ships",
    "dbine_dp_invoices",
    "dbine_dp_orders",
];

fn ddl(actions: bool) -> Vec<String> {
    let (cascade, set_null) = if actions {
        (" ON DELETE CASCADE", " ON DELETE SET NULL")
    } else {
        ("", "")
    };
    vec![
        "CREATE TABLE dbine_dp_orders (id INT NOT NULL PRIMARY KEY)".into(),
        format!(
            "CREATE TABLE dbine_dp_items (id INT NOT NULL PRIMARY KEY, order_id INT, \
             CONSTRAINT fk_dbine_dp_items FOREIGN KEY (order_id) REFERENCES dbine_dp_orders (id){cascade})"
        ),
        format!(
            "CREATE TABLE dbine_dp_notes (id INT NOT NULL PRIMARY KEY, item_id INT, \
             CONSTRAINT fk_dbine_dp_notes FOREIGN KEY (item_id) REFERENCES dbine_dp_items (id){cascade})"
        ),
        "CREATE TABLE dbine_dp_locks (id INT NOT NULL PRIMARY KEY, item_id INT, \
         CONSTRAINT fk_dbine_dp_locks FOREIGN KEY (item_id) REFERENCES dbine_dp_items (id))"
            .into(),
        format!(
            "CREATE TABLE dbine_dp_ships (id INT NOT NULL PRIMARY KEY, order_id INT, \
             CONSTRAINT fk_dbine_dp_ships FOREIGN KEY (order_id) REFERENCES dbine_dp_orders (id){set_null})"
        ),
        "CREATE TABLE dbine_dp_invoices (id INT NOT NULL PRIMARY KEY, order_id INT, \
         CONSTRAINT fk_dbine_dp_invoices FOREIGN KEY (order_id) REFERENCES dbine_dp_orders (id))"
            .into(),
    ]
}

/// Orders 1–4; 3 items each for 1–3 (9) and 1 for order 4; 2 notes per
/// item of order 1 (6); 1 lock on an item of order 3; a shipment per order;
/// 2 invoices of order 2.
fn rows() -> Vec<String> {
    let mut v = Vec::new();
    for o in 1..=4 {
        v.push(format!("INSERT INTO dbine_dp_orders (id) VALUES ({o})"));
        v.push(format!(
            "INSERT INTO dbine_dp_ships (id, order_id) VALUES ({o}, {o})"
        ));
    }
    let mut item = 0;
    for o in 1..=3 {
        for _ in 0..3 {
            item += 1;
            v.push(format!(
                "INSERT INTO dbine_dp_items (id, order_id) VALUES ({item}, {o})"
            ));
            if o == 1 {
                for k in 0..2 {
                    v.push(format!(
                        "INSERT INTO dbine_dp_notes (id, item_id) VALUES ({}, {item})",
                        item * 10 + k
                    ));
                }
            }
        }
    }
    v.push("INSERT INTO dbine_dp_items (id, order_id) VALUES (100, 4)".into());
    v.push("INSERT INTO dbine_dp_locks (id, item_id) VALUES (1, 9)".into());
    v.push("INSERT INTO dbine_dp_invoices (id, order_id) VALUES (1, 2)".into());
    v.push("INSERT INTO dbine_dp_invoices (id, order_id) VALUES (2, 2)".into());
    v
}

fn find<'a>(tables: &'a [TableSchema], name: &str) -> Res<&'a TableSchema> {
    super::find_table(tables, None, name).ok_or_else(|| format!("no table {name} in the schema"))
}

/// `(table, action, rows)` of every node, depth first, names in lowercase.
fn flat(p: &DeletePreview) -> Vec<(String, DeleteAction, Option<u64>, usize)> {
    fn go(
        n: &[super::ImpactNode],
        depth: usize,
        out: &mut Vec<(String, DeleteAction, Option<u64>, usize)>,
    ) {
        for x in n {
            out.push((x.table.name.to_lowercase(), x.action, x.rows, depth));
            go(&x.children, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    go(&p.items, 1, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

async fn preview(
    d: &dyn Driver,
    s: &mut dyn Session,
    target: &ObjectRef,
    keys: &[Vec<(String, Value)>],
) -> Res<DeletePreview> {
    let tables = s.database_schema().await.map_err(|e| e.to_string())?;
    let p = plan(d, target, keys, &[]).ok_or("no plan")?;
    let (cancel, cancelled) = (Notify::new(), AtomicBool::new(false));
    let stop = Stop {
        cancel: &cancel,
        cancelled: &cancelled,
        interrupter: None,
    };
    preview_on(
        d,
        s,
        target,
        &p,
        &tables,
        &stop,
        Instant::now() + Duration::from_secs(60),
    )
    .await
    .map_err(|e| format!("{e:?}"))
}

async fn body(
    case: &Case,
    d: &dyn Driver,
    setup: &mut dyn Session,
    ro: &mut dyn Session,
) -> Res<()> {
    for st in ddl(case.actions) {
        exec(setup, &st).await?;
    }
    for st in rows() {
        exec(setup, &st).await?;
    }
    let tables = ro.database_schema().await.map_err(|e| e.to_string())?;
    let orders = find(&tables, "dbine_dp_orders")?;
    let target = ObjectRef {
        kind: "table".into(),
        schema: orders.schema.clone(),
        name: orders.name.clone(),
    };
    let id = orders.primary_key.as_ref().ok_or("no primary key")?.columns[0].clone();
    let keys: Vec<Vec<(String, Value)>> = (1..=3)
        .map(|o| vec![(id.clone(), serde_json::json!(o))])
        .collect();

    // 1. Everything in place: the invoices and the lock block the delete.
    let p = preview(d, ro, &target, &keys).await?;
    eprintln!("[{}] {:?}", case.engine, flat(&p));
    if !(p.supported && p.enforced && p.partial.is_none()) {
        return Err(format!("{}: {p:?}", case.engine));
    }
    let (cascade, set_null) = if case.actions {
        (DeleteAction::Cascade, DeleteAction::SetNull)
    } else {
        (DeleteAction::Block, DeleteAction::Block)
    };
    let mut want = vec![
        (
            "dbine_dp_invoices".to_string(),
            DeleteAction::Block,
            Some(2),
            1,
        ),
        ("dbine_dp_items".to_string(), cascade, Some(9), 1),
        ("dbine_dp_ships".to_string(), set_null, Some(3), 1),
    ];
    if case.actions {
        want.push(("dbine_dp_locks".into(), DeleteAction::Block, Some(1), 2));
        want.push(("dbine_dp_notes".into(), DeleteAction::Cascade, Some(6), 2));
    }
    want.sort_by(|a, b| a.0.cmp(&b.0));
    if flat(&p) != want {
        return Err(format!(
            "{}: got {:?}, want {want:?}",
            case.engine,
            flat(&p)
        ));
    }
    let blocking = if case.actions { 3 } else { 2 + 9 + 3 };
    if p.blocking != blocking {
        return Err(format!(
            "{}: blocking {} != {blocking}",
            case.engine, p.blocking
        ));
    }
    // The server agrees: the delete fails.
    let script = typed_scripts::delete(d, &target, &keys[1..2], &[]).map_err(|e| e.to_string())?;
    if exec(setup, script.trim_end_matches(';')).await.is_ok() {
        return Err(format!(
            "{}: the delete went through: {script}",
            case.engine
        ));
    }
    if !case.actions {
        return Ok(());
    }

    // 2. Without what blocks it, the preview is what the delete does.
    exec(setup, "DELETE FROM dbine_dp_invoices").await?;
    exec(setup, "DELETE FROM dbine_dp_locks").await?;
    let p = preview(d, ro, &target, &keys).await?;
    if p.blocking != 0 {
        return Err(format!("{}: still blocking: {p:?}", case.engine));
    }
    for k in &keys {
        let script = typed_scripts::delete(d, &target, std::slice::from_ref(k), &[])
            .map_err(|e| e.to_string())?;
        exec(setup, script.trim_end_matches(';')).await?;
    }
    let items = count(setup, "SELECT COUNT(*) FROM dbine_dp_items").await?;
    let notes = count(setup, "SELECT COUNT(*) FROM dbine_dp_notes").await?;
    let nulls = count(
        setup,
        "SELECT COUNT(*) FROM dbine_dp_ships WHERE order_id IS NULL",
    )
    .await?;
    let ships = count(setup, "SELECT COUNT(*) FROM dbine_dp_ships").await?;
    if (items, notes, nulls, ships) != (1, 0, 3, 4) {
        return Err(format!(
            "{}: after the delete items={items} notes={notes} nulls={nulls} ships={ships}",
            case.engine
        ));
    }
    Ok(())
}

async fn drop_all(setup: &mut dyn Session) {
    for t in TABLES {
        let _ = exec(setup, &format!("DROP TABLE {t}")).await;
    }
}

async fn run(case: Case) {
    let d = dbine_drivers::find(&case.cfg.driver)
        .unwrap_or_else(|| panic!("driver {} not built in", case.cfg.driver))
        .as_ref();
    let mut admin = d
        .connect(&case.cfg, None)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", case.engine));
    for st in &case.before {
        exec(admin.as_mut(), st)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let mut setup = d
        .connect(&case.cfg, case.db)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", case.engine));
    drop_all(setup.as_mut()).await;
    let ro_cfg = ConnectionConfig {
        read_only: true,
        ..case.cfg.clone()
    };
    let mut ro = dbine_drivers::open_session(&ro_cfg, case.db)
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", case.engine));
    let result = body(&case, d, setup.as_mut(), ro.as_mut()).await;
    drop(ro);
    drop_all(setup.as_mut()).await;
    drop(setup);
    for st in &case.after {
        let _ = exec(admin.as_mut(), st).await;
    }
    result.unwrap_or_else(|e| panic!("{e}"));
}

fn temp(name: &str) -> String {
    let path = std::env::temp_dir().join(format!("dbine_dp_{}_{name}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path.to_string_lossy().into()
}

#[tokio::test]
async fn delete_preview_live_sqlite() {
    let path = temp("sqlite.db");
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.clone(),
        ..Default::default()
    };
    run(Case {
        engine: "sqlite",
        cfg: cfg.clone(),
        db: None,
        before: vec![],
        after: vec![],
        actions: true,
    })
    .await;
    // With `PRAGMA foreign_keys = OFF` on the connection, nothing cascades or blocks.
    let d = dbine_drivers::find("sqlite").unwrap().as_ref();
    let mut s = d.connect(&cfg, None).await.unwrap();
    for st in ddl(true) {
        exec(s.as_mut(), &st).await.unwrap();
    }
    exec(s.as_mut(), "PRAGMA foreign_keys = OFF").await.unwrap();
    let target = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: "dbine_dp_orders".into(),
    };
    let keys = vec![vec![("id".to_string(), serde_json::json!(1))]];
    let p = preview(d, s.as_mut(), &target, &keys).await;
    drop(s);
    let _ = std::fs::remove_file(&path);
    let p = p.unwrap();
    assert!(p.supported && !p.enforced && p.items.is_empty(), "{p:?}");
}

#[tokio::test]
async fn delete_preview_live_duckdb() {
    let path = temp("duck.duckdb");
    let cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: path.clone(),
        ..Default::default()
    };
    run(Case {
        engine: "duckdb",
        cfg,
        db: None,
        before: vec![],
        after: vec![],
        actions: false,
    })
    .await;
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{path}.wal"));
}

#[tokio::test]
#[ignore]
async fn delete_preview_live_postgres() {
    run(Case {
        engine: "postgres",
        cfg: cfg(
            "postgres",
            "DBINE_TEST_POSTGRES_URL",
            "postgres://postgres:pw@localhost:25010",
        ),
        db: Some("postgres"),
        before: vec![],
        after: vec![],
        actions: true,
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn delete_preview_live_cockroachdb() {
    let mut c = cfg(
        "cockroachdb",
        "DBINE_TEST_COCKROACHDB_URL",
        "postgres://root@localhost:26014",
    );
    c.options.insert("sslmode".into(), "disable".into());
    run(Case {
        engine: "cockroachdb",
        cfg: c,
        db: Some("defaultdb"),
        before: vec![],
        after: vec![],
        actions: true,
    })
    .await;
}

fn mysql_case(engine: &'static str, env: &str, url: &str) -> Case {
    Case {
        engine,
        cfg: cfg(engine, env, url),
        db: Some("dbine_e2e_dp"),
        before: vec![
            "DROP DATABASE IF EXISTS dbine_e2e_dp".into(),
            "CREATE DATABASE dbine_e2e_dp".into(),
        ],
        after: vec!["DROP DATABASE IF EXISTS dbine_e2e_dp".into()],
        actions: true,
    }
}

#[tokio::test]
#[ignore]
async fn delete_preview_live_mysql() {
    run(mysql_case(
        "mysql",
        "DBINE_TEST_MYSQL_URL",
        "mysql://root:pw@localhost:25011",
    ))
    .await;
}

/// Aurora MySQL and Cloud SQL for MySQL are InnoDB: the same keys and
/// rules as MySQL, run against the MySQL container standing in for them.
#[tokio::test]
#[ignore]
async fn delete_preview_live_managed_mysql() {
    for id in ["aurora-mysql", "cloudsql-mysql"] {
        run(mysql_case(
            id,
            "DBINE_TEST_MYSQL_URL",
            "mysql://root:pw@localhost:25011",
        ))
        .await;
    }
}

#[tokio::test]
#[ignore]
async fn delete_preview_live_mariadb() {
    run(mysql_case(
        "mariadb",
        "DBINE_TEST_MARIADB_URL",
        "mysql://root:pw@localhost:25012",
    ))
    .await;
}

#[tokio::test]
#[ignore]
async fn delete_preview_live_sqlserver() {
    run(Case {
        engine: "sqlserver",
        cfg: cfg(
            "sqlserver",
            "DBINE_TEST_SQLSERVER_URL",
            "mssql://sa:Pw_12345!@localhost:25013",
        ),
        db: Some("tempdb"),
        before: vec![],
        after: vec![],
        actions: true,
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn delete_preview_live_oracle() {
    let mut c = cfg(
        "oracle",
        "DBINE_TEST_ORACLE_URL",
        "oracle://system:Secret123@localhost:25601",
    );
    c.options.insert("service".into(), "FREEPDB1".into());
    run(Case {
        engine: "oracle",
        cfg: c,
        db: None,
        before: vec![],
        after: vec![],
        actions: true,
    })
    .await;
}

/// Db2 through its ODBC preset: `DBINE_TEST_ODBC_DB2` as the driver crate's
/// tests read it (`host=…;port=25037;database=testdb;user=db2inst1;password=…;
/// odbc_driver=IBM DB2 ODBC DRIVER`); skipped without it.
#[tokio::test]
#[ignore]
async fn delete_preview_live_db2() {
    let Ok(raw) = std::env::var("DBINE_TEST_ODBC_DB2") else {
        eprintln!("DBINE_TEST_ODBC_DB2 not set: skipped");
        return;
    };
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
    run(Case {
        engine: "db2",
        cfg: c,
        db: None,
        before: vec![],
        after: vec![],
        actions: true,
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn delete_preview_live_firebird() {
    let mut c = cfg(
        "firebird",
        "DBINE_TEST_FIREBIRD_URL",
        "firebird://dbine:dbine@localhost:25602",
    );
    c.database = "/var/lib/firebird/data/test.fdb".into();
    run(Case {
        engine: "firebird",
        cfg: c,
        db: None,
        before: vec![],
        after: vec![],
        actions: true,
    })
    .await;
}
