//! The data import into an existing table matching rows by key, against
//! real servers: each choice (update the rows that exist, upsert, insert
//! only the new ones) with the counts it reports and the rows it leaves; a
//! unique key other than the primary one; a file that repeats a key
//! (refused before anything is written). Where the engine writes by mode
//! natively, the same cases run again through DBine's own key lookup.
//!
//! Ignored by default; the servers are the `dbine-test-*` containers on
//! their usual ports (SQLite and DuckDB are files of the test's own):
//!
//! ```sh
//! SSL_CERT_FILE=/etc/ssl/cert.pem cargo test -p dbine --lib -- --ignored import_match_live --test-threads=1 --nocapture
//! ```
//!
//! Every case creates its `dbine_e2e_imk` table (collection, index) and
//! drops it at the end, also when an assertion failed.

use super::imports::{import_with, ImportArgs, Mapping};
use super::vector_live_tests::test_state;
use dbine_core::import::{ImportFormat, ImportOptions};
use dbine_driver::{ConnectionConfig, ObjectRef, QueryOutcome, Session, WriteMode};
use serde_json::Value;
use std::sync::Arc;

type Res<T> = Result<T, String>;

macro_rules! check {
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err(format!($($arg)+));
        }
    };
}

/// One engine: how to make the table, put its two rows back, read it and
/// drop it.
struct Case {
    label: &'static str,
    cfg: ConnectionConfig,
    target: ObjectRef,
    setup: Vec<String>,
    /// Empties the table and inserts (1, a, one, 1) and (2, b, two, 2).
    reset: Vec<String>,
    /// `id`, `name` of every row, by `id`.
    read: String,
    teardown: Vec<String>,
    /// Statements run before each read (Elasticsearch's refresh).
    before_read: Vec<String>,
    /// A count polled before each read until it is 0 (ClickHouse's pending
    /// mutations: an update is applied after the statement returns).
    settle: Option<String>,
    /// The engine writes by mode: run every case again through the lookup.
    both_paths: bool,
    /// The table's column names are upper case (Oracle, Firebird): the
    /// mapping and the key name them so, as the dialog does.
    upper: bool,
    /// Rows are found only by their key (Redis): matching by another
    /// column is refused, with the reason.
    only_key: bool,
}

async fn exec(s: &mut dyn Session, text: &str) -> Res<QueryOutcome> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out)
        .await
        .map_err(|e| format!("{e}\n--- {text}"))?;
    if let Some(e) = out.error.take() {
        return Err(format!("{e}\n--- {text}"));
    }
    Ok(out)
}

fn as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        // A document's key (`prefix:1`) counts by what follows its prefix.
        Value::String(s) => s
            .rsplit(':')
            .next()
            .and_then(|t| t.trim().parse::<f64>().ok())
            .map(|f| f as i64),
        _ => None,
    }
}

async fn rows(c: &Case, s: &mut dyn Session) -> Res<Vec<(i64, String)>> {
    for st in &c.before_read {
        exec(s, st).await?;
    }
    if let Some(q) = &c.settle {
        for _ in 0..100 {
            let out = exec(s, q).await?;
            let left = out
                .results
                .iter()
                .find_map(|r| r.rows.first().and_then(|row| row.first()).and_then(as_i64));
            if left == Some(0) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    let out = exec(s, &c.read).await?;
    let r = out
        .results
        .into_iter()
        .find(|r| !r.columns.is_empty())
        .ok_or("no result")?;
    let col = |n: &str| {
        r.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(n))
            .ok_or(format!("no column {n} in {:?}", r.columns))
    };
    let (i, n) = (col("id")?, col("name")?);
    let mut got: Vec<(i64, String)> = r
        .rows
        .iter()
        .map(|row| {
            (
                as_i64(&row[i]).unwrap_or(-1),
                row[n].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    got.sort();
    Ok(got)
}

/// Imports `csv` into the case's table with `mode` matched by `key`.
async fn import(
    c: &Case,
    state: &crate::state::AppState,
    csv: &str,
    mode: WriteMode,
    key: &[&str],
    lookup_only: bool,
) -> Res<super::imports::ImportResult> {
    let dir = std::env::temp_dir().join(format!(
        "dbine-imk-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join("rows.csv");
    let r = async {
        std::fs::write(&file, csv).map_err(|e| e.to_string())?;
        let header = csv.lines().next().unwrap_or_default();
        import_with(
            state,
            ImportArgs {
                import_id: format!("imk-{}", c.label),
                connection_id: "c".into(),
                database: c.cfg.database.clone(),
                path: file.display().to_string(),
                format: ImportFormat::Csv,
                options: ImportOptions::default(),
                target: c.target.clone(),
                create_table: None,
                mapping: header
                    .split(',')
                    .map(|n| Mapping {
                        source: n.into(),
                        target: name(c, n),
                    })
                    .collect(),
                batch: 500,
                existing: mode,
                key: key.iter().map(|k| name(c, k)).collect(),
                lookup_only,
            },
            Arc::new(|_| {}),
        )
        .await
        .map_err(|e| e.to_string())
    }
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    r
}

/// A file column's name in the case's table.
fn name(c: &Case, n: &str) -> String {
    if c.upper {
        n.to_uppercase()
    } else {
        n.to_string()
    }
}

const FILE: &str = "id,code,name,qty\n1,a,ONE,10\n3,c,three,3\n";

fn pairs(v: &[(i64, &str)]) -> Vec<(i64, String)> {
    v.iter().map(|(i, n)| (*i, n.to_string())).collect()
}

async fn cases_on(c: &Case, s: &mut dyn Session, lookup_only: bool) -> Res<()> {
    let tc = test_state(&format!("imk-{}", c.label), &c.cfg)?;
    let state = &tc.state;
    let path = if lookup_only { "lookup" } else { "default" };
    let counts = |r: &super::imports::ImportResult| (r.inserted, r.updated, r.skipped);

    // Update: the existing row changes, the new one is skipped.
    for st in &c.reset {
        exec(s, st).await?;
    }
    let r = import(c, state, FILE, WriteMode::Update, &["id"], lookup_only).await?;
    check!(
        counts(&r) == (0, 1, 1),
        "{} {path} update: {:?}",
        c.label,
        counts(&r)
    );
    check!(
        rows(c, s).await? == pairs(&[(1, "ONE"), (2, "two")]),
        "{} {path} update rows: {:?}",
        c.label,
        rows(c, s).await?
    );
    if lookup_only {
        check!(r.matched_by == Some("lookup"), "{:?}", r.matched_by);
    }

    // Upsert: updated and inserted.
    for st in &c.reset {
        exec(s, st).await?;
    }
    let r = import(c, state, FILE, WriteMode::Upsert, &["id"], lookup_only).await?;
    check!(
        counts(&r) == (1, 1, 0),
        "{} {path} upsert: {:?}",
        c.label,
        counts(&r)
    );
    check!(
        rows(c, s).await? == pairs(&[(1, "ONE"), (2, "two"), (3, "three")]),
        "{} {path} upsert rows: {:?}",
        c.label,
        rows(c, s).await?
    );

    // Insert new: the existing row stays as it was.
    for st in &c.reset {
        exec(s, st).await?;
    }
    let r = import(c, state, FILE, WriteMode::InsertNew, &["id"], lookup_only).await?;
    check!(
        counts(&r) == (1, 0, 1),
        "{} {path} insert new: {:?}",
        c.label,
        counts(&r)
    );
    check!(
        rows(c, s).await? == pairs(&[(1, "one"), (2, "two"), (3, "three")]),
        "{} {path} insert new rows: {:?}",
        c.label,
        rows(c, s).await?
    );

    // Matched by another unique column (text), the file's code a number-like text.
    for st in &c.reset {
        exec(s, st).await?;
    }
    if c.only_key {
        let e = import(
            c,
            state,
            "code,name\nb,BEE\n",
            WriteMode::Update,
            &["code"],
            lookup_only,
        )
        .await
        .err()
        .ok_or(format!("{} {path}: matched by a field", c.label))?;
        check!(e.contains("solo por su key"), "{} {path}: {e}", c.label);
    }
    let r = if c.only_key {
        None
    } else {
        Some(
            import(
                c,
                state,
                "code,name\nb,BEE\nzz,nobody\n",
                WriteMode::Update,
                &["code"],
                lookup_only,
            )
            .await?,
        )
    };
    if let Some(r) = r {
        check!(
            counts(&r) == (0, 1, 1),
            "{} {path} by code: {:?}",
            c.label,
            counts(&r)
        );
        check!(
            rows(c, s).await? == pairs(&[(1, "one"), (2, "BEE")]),
            "{} {path} by code rows: {:?}",
            c.label,
            rows(c, s).await?
        );
    }

    // A key the file repeats: refused, nothing written.
    for st in &c.reset {
        exec(s, st).await?;
    }
    let e = import(
        c,
        state,
        "id,code,name,qty\n1,a,X,1\n5,e,five,5\n1,a,Y,1\n",
        WriteMode::Upsert,
        &["id"],
        lookup_only,
    )
    .await
    .err()
    .ok_or(format!("{} {path}: a repeated key was accepted", c.label))?;
    check!(e.contains("filas 1 y 3"), "{} {path}: {e}", c.label);
    check!(
        rows(c, s).await? == pairs(&[(1, "one"), (2, "two")]),
        "{} {path} after a repeated key: {:?}",
        c.label,
        rows(c, s).await?
    );
    eprintln!("{} {path}: ok", c.label);
    Ok(())
}

async fn run(c: Case) {
    let mut s = match dbine_drivers::open_session(&c.cfg, None).await {
        Ok(s) => s,
        Err(e) => panic!("{}: can't connect: {e}", c.label),
    };
    let body = async {
        for st in &c.setup {
            exec(s.as_mut(), st).await?;
        }
        cases_on(&c, s.as_mut(), false).await?;
        if c.both_paths {
            cases_on(&c, s.as_mut(), true).await?;
        }
        Ok::<(), String>(())
    }
    .await;
    let mut cleanup = Ok(());
    for st in &c.teardown {
        if let Err(e) = exec(s.as_mut(), st).await {
            cleanup = Err(e);
        }
    }
    body.unwrap();
    cleanup.unwrap();
}

fn plain(
    engine: &str,
    port: u16,
    user: Option<&str>,
    pass: Option<&str>,
    db: &str,
) -> ConnectionConfig {
    ConnectionConfig {
        driver: engine.into(),
        host: "localhost".into(),
        port,
        username: user.map(str::to_string),
        password: pass.map(str::to_string),
        database: db.into(),
        trust_server_certificate: engine == "sqlserver",
        ..Default::default()
    }
}

fn obj(kind: &str, schema: Option<&str>, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: schema.map(str::to_string),
        name: name.into(),
    }
}

/// The SQL engines' case: `table` qualified as the engine reads it.
fn sql_case(
    label: &'static str,
    cfg: ConnectionConfig,
    target: ObjectRef,
    table: &str,
    create: &str,
    both_paths: bool,
) -> Case {
    Case {
        label,
        cfg,
        target,
        setup: vec![create.to_string()],
        reset: vec![
            format!("DELETE FROM {table}"),
            format!("INSERT INTO {table} (id, code, name, qty) VALUES (1, 'a', 'one', 1)"),
            format!("INSERT INTO {table} (id, code, name, qty) VALUES (2, 'b', 'two', 2)"),
        ],
        read: format!("SELECT id, name FROM {table} ORDER BY id"),
        teardown: vec![format!("DROP TABLE {table}")],
        before_read: vec![],
        settle: None,
        both_paths,
        upper: false,
        only_key: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_postgres() {
    run(sql_case(
        "PostgreSQL",
        plain("postgres", 25010, Some("postgres"), Some("pw"), "postgres"),
        obj("table", Some("public"), "dbine_e2e_imk"),
        "public.dbine_e2e_imk",
        "CREATE TABLE public.dbine_e2e_imk (id int PRIMARY KEY, code varchar(10) NOT NULL UNIQUE, name varchar(40), qty int)",
        true,
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_mysql() {
    for (label, port) in [("MySQL", 25011u16), ("MariaDB", 25012)] {
        let mut c = sql_case(
            label,
            plain("mysql", port, Some("root"), Some("pw"), ""),
            obj("table", Some("dbine_e2e_imk"), "imk"),
            "dbine_e2e_imk.imk",
            "CREATE TABLE dbine_e2e_imk.imk (id INT PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, name VARCHAR(40), qty INT)",
            true,
        );
        c.setup.insert(0, "CREATE DATABASE dbine_e2e_imk".into());
        c.teardown = vec!["DROP DATABASE IF EXISTS dbine_e2e_imk".into()];
        run(c).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_sqlserver() {
    let mut cfg = plain("sqlserver", 25013, Some("sa"), Some("Pw_12345!"), "tempdb");
    cfg.trust_server_certificate = true;
    run(sql_case(
        "SQL Server",
        cfg,
        obj("table", Some("dbo"), "dbine_e2e_imk"),
        "dbo.dbine_e2e_imk",
        "CREATE TABLE dbo.dbine_e2e_imk (id int PRIMARY KEY, code nvarchar(10) NOT NULL UNIQUE, name nvarchar(40), qty int)",
        true,
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_oracle() {
    let mut cfg = plain("oracle", 25601, Some("dbine"), Some("Dbine123"), "");
    cfg.options.insert("service".into(), "FREEPDB1".into());
    let mut c = sql_case(
        "Oracle",
        cfg,
        obj("table", Some("DBINE"), "DBINE_E2E_IMK"),
        "DBINE_E2E_IMK",
        "CREATE TABLE DBINE_E2E_IMK (ID NUMBER(10) PRIMARY KEY, CODE VARCHAR2(10) NOT NULL UNIQUE, NAME VARCHAR2(40), QTY NUMBER(10))",
        true,
    );
    c.teardown = vec!["DROP TABLE DBINE_E2E_IMK PURGE".into()];
    c.upper = true;
    run(c).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_files() {
    let dir = std::env::temp_dir().join(format!("dbine-imk-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (label, driver, file) in [
        ("SQLite", "sqlite", "t.db"),
        ("DuckDB", "duckdb", "t.duckdb"),
    ] {
        let cfg = ConnectionConfig {
            driver: driver.into(),
            host: dir.join(file).display().to_string(),
            ..Default::default()
        };
        let (schema, table) = if driver == "duckdb" {
            (Some("main"), "main.dbine_e2e_imk")
        } else {
            (None, "dbine_e2e_imk")
        };
        run(sql_case(
            label,
            cfg,
            obj("table", schema, "dbine_e2e_imk"),
            table,
            &format!("CREATE TABLE {table} (id INTEGER PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, name VARCHAR(40), qty INTEGER)"),
            true,
        ))
        .await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// CockroachDB has no bulk load, so no write modes: only the lookup path.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_cockroachdb() {
    run(sql_case(
        "CockroachDB",
        plain("cockroachdb", 26014, Some("root"), None, "defaultdb"),
        obj("table", Some("public"), "dbine_e2e_imk"),
        "public.dbine_e2e_imk",
        "CREATE TABLE public.dbine_e2e_imk (id INT PRIMARY KEY, code VARCHAR(10) NOT NULL UNIQUE, name VARCHAR(40), qty INT)",
        false,
    ))
    .await;
}

/// Firebird: the lookup path (its names are upper case).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_firebird() {
    let mut c = sql_case(
        "Firebird",
        plain(
            "firebird",
            25602,
            Some("dbine"),
            Some("dbine"),
            "/var/lib/firebird/data/test.fdb",
        ),
        obj("table", None, "DBINE_E2E_IMK"),
        "DBINE_E2E_IMK",
        "CREATE TABLE DBINE_E2E_IMK (ID INTEGER NOT NULL PRIMARY KEY, CODE VARCHAR(10) NOT NULL UNIQUE, NAME VARCHAR(40), QTY INTEGER)",
        false,
    );
    c.upper = true;
    run(c).await;
}

/// ClickHouse has no transactions and no unique keys: only the lookup path,
/// its updates mutations.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_clickhouse() {
    let mut c = sql_case(
        "ClickHouse",
        plain("clickhouse", 25123, Some("dbine"), Some("dbine"), "default"),
        obj("table", Some("default"), "dbine_e2e_imk"),
        "default.dbine_e2e_imk",
        "CREATE TABLE default.dbine_e2e_imk (id Int32, code String, name String, qty Int32) ENGINE = MergeTree ORDER BY id",
        false,
    );
    c.reset[0] = "TRUNCATE TABLE default.dbine_e2e_imk".into();
    c.settle = Some(
        "SELECT count() FROM system.mutations WHERE database = 'default' AND table = 'dbine_e2e_imk' AND NOT is_done".into(),
    );
    run(c).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_mongodb() {
    let mut cfg = plain(
        "mongodb",
        25201,
        Some("root"),
        Some("secret"),
        "dbine_e2e_imk",
    );
    cfg.options.insert("authSource".into(), "admin".into());
    run(Case {
        label: "MongoDB",
        cfg,
        target: obj("collection", None, "imk"),
        setup: vec!["db.createCollection(\"imk\")".into()],
        reset: vec![
            "db.imk.deleteMany({})".into(),
            "db.imk.insertMany([{id: 1, code: \"a\", name: \"one\", qty: 1}, {id: 2, code: \"b\", name: \"two\", qty: 2}])".into(),
        ],
        read: "db.imk.find({}, {_id: 0, id: 1, name: 1})".into(),
        teardown: vec!["db.dropDatabase()".into()],
        before_read: vec![],
        settle: None,
        both_paths: true,
        upper: false,
        only_key: false,
    })
    .await;
}

/// Elasticsearch: the lookup path, the index refreshed before each read.
/// `DBINE_TEST_ELASTICSEARCH_URL` (default `http://localhost:25520`).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_elasticsearch() {
    let url = std::env::var("DBINE_TEST_ELASTICSEARCH_URL")
        .unwrap_or_else(|_| "http://localhost:25520".into());
    let port = url
        .rsplit(':')
        .next()
        .and_then(|p| p.trim_end_matches('/').parse().ok())
        .unwrap_or(25520);
    run(Case {
        label: "Elasticsearch",
        cfg: plain("elasticsearch", port, None, None, ""),
        target: obj("index", None, "dbine_e2e_imk"),
        setup: vec![
            "PUT /dbine_e2e_imk\n{\"mappings\": {\"properties\": {\"id\": {\"type\": \"integer\"}, \"code\": {\"type\": \"keyword\"}, \"name\": {\"type\": \"keyword\"}, \"qty\": {\"type\": \"integer\"}}}}".into(),
        ],
        reset: vec![
            "POST /dbine_e2e_imk/_delete_by_query?refresh=true\n{\"query\": {\"match_all\": {}}}".into(),
            "POST /dbine_e2e_imk/_doc?refresh=true\n{\"id\": 1, \"code\": \"a\", \"name\": \"one\", \"qty\": 1}".into(),
            "POST /dbine_e2e_imk/_doc?refresh=true\n{\"id\": 2, \"code\": \"b\", \"name\": \"two\", \"qty\": 2}".into(),
        ],
        read: "GET /dbine_e2e_imk/_search\n{\"size\": 100, \"_source\": [\"id\", \"name\"]}".into(),
        teardown: vec!["DELETE /dbine_e2e_imk".into()],
        before_read: vec!["POST /dbine_e2e_imk/_refresh".into()],
        settle: None,
        both_paths: false,
        upper: false,
        only_key: false,
    })
    .await;
}

/// Redis 8 with search: a search index's hash documents, written by key
/// (`EVAL` per row checking `EXISTS`). `DBINE_TEST_REDIS8_URL` (default
/// `localhost:27203`).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn import_match_live_redis() {
    let url = std::env::var("DBINE_TEST_REDIS8_URL").unwrap_or_else(|_| "localhost:27203".into());
    let port = url
        .rsplit(':')
        .next()
        .and_then(|p| p.trim_end_matches('/').parse().ok())
        .unwrap_or(27203);
    let ix = "dbine_e2e_imk";
    run(Case {
        label: "Redis",
        cfg: plain("redis", port, None, None, ""),
        target: obj("index", None, ix),
        setup: vec![format!(
            "FT.CREATE {ix} ON HASH PREFIX 1 {ix}: SCHEMA code TAG name TEXT SORTABLE qty NUMERIC"
        )],
        reset: vec![
            format!("DEL {ix}:1 {ix}:2 {ix}:3 {ix}:5"),
            format!("HSET {ix}:1 code a name one qty 1"),
            format!("HSET {ix}:2 code b name two qty 2"),
        ],
        read: format!("FT.SEARCH {ix} * RETURN 1 name LIMIT 0 100"),
        teardown: vec![
            format!("FT.DROPINDEX {ix}"),
            format!("DEL {ix}:1 {ix}:2 {ix}:3 {ix}:5"),
        ],
        before_read: vec![],
        settle: None,
        both_paths: false,
        upper: false,
        only_key: true,
    })
    .await;
}
