//! The ER diagram's changes as scripts (docs/er-diagram.md, "Script and run"):
//! names quoted on every engine, and the order of a script on real servers. A
//! diagram's draft hands `schema_sync_script` its `TableChange`s in
//! `draftChanges` order (drops, creates, alters, each by `schema.name`); the
//! driver's `sync_script` must make that run: a relation to a table created in
//! the same script, and a dropped column, in one go.
//!
//! The live round trips are ignored by default; the servers are the
//! `dbine-test-*` containers on their usual ports (`DBINE_TEST_POSTGRES_URL`,
//! `DBINE_TEST_MYSQL_URL`, `DBINE_TEST_SQLSERVER_URL` replace them):
//!
//! ```sh
//! SSL_CERT_FILE=/etc/ssl/cert.pem cargo test -p dbine --lib -- --ignored diagram_script_live --test-threads=1
//! ```
//!
//! Each one creates `dbine_e2e_diag` (a schema on PostgreSQL and SQL Server's
//! tempdb, a database on MySQL) and drops it at the end, also when a check
//! failed.

use dbine_driver::{
    ColumnDef, ConnectionConfig, ForeignKeyDef, KeyDef, QueryOutcome, Session, TableChange,
    TableSchema,
};

type Res<T> = Result<T, String>;

fn col(name: &str, data_type: &str, nullable: bool) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: data_type.into(),
        nullable,
        ..Default::default()
    }
}

fn table(schema: Option<&str>, name: &str, columns: Vec<ColumnDef>, pk: &[&str]) -> TableSchema {
    TableSchema {
        kind: "table".into(),
        schema: schema.map(str::to_string),
        name: name.into(),
        columns,
        primary_key: (!pk.is_empty()).then(|| KeyDef {
            name: None,
            columns: pk.iter().map(|c| c.to_string()).collect(),
        }),
        ..Default::default()
    }
}

fn fk(
    name: &str,
    columns: &[&str],
    schema: Option<&str>,
    ref_table: &str,
    refs: &[&str],
    on_delete: Option<&str>,
) -> ForeignKeyDef {
    ForeignKeyDef {
        name: Some(name.into()),
        columns: columns.iter().map(|c| c.to_string()).collect(),
        ref_schema: schema.map(str::to_string),
        ref_table: ref_table.into(),
        ref_columns: refs.iter().map(|c| c.to_string()).collect(),
        on_delete: on_delete.map(str::to_string),
        on_update: None,
    }
}

#[test]
fn diagram_script_quotes_names() {
    // Every engine's own quote character, a backslash, a semicolon and a line break.
    let (t, f) = ("t'\"\\;`]\ny", "fk'\"\\;`]\ny");
    for (driver, schema, qt, qf) in [
        (
            "postgres",
            Some("public"),
            "\"t'\"\"\\;`]\ny\"",
            "\"fk'\"\"\\;`]\ny\"",
        ),
        ("mysql", None, "`t'\"\\;``]\ny`", "`fk'\"\\;``]\ny`"),
        (
            "sqlserver",
            Some("dbo"),
            "[t'\"\\;`]]\ny]",
            "[fk'\"\\;`]]\ny]",
        ),
        ("sqlite", None, "\"t'\"\"\\;`]\ny\"", "\"fk'\"\"\\;`]\ny\""),
    ] {
        let parent = table(schema, "parent", vec![col("id", "int", false)], &["id"]);
        let mut child = table(
            schema,
            t,
            vec![col("id", "int", false), col("parent_id", "int", true)],
            &["id"],
        );
        child.foreign_keys.push(fk(
            f,
            &["parent_id"],
            schema,
            "parent",
            &["id"],
            Some("CASCADE"),
        ));
        let s = dbine_drivers::find(driver)
            .unwrap()
            .sync_script(&[
                TableChange::Create { table: parent },
                TableChange::Create { table: child },
            ])
            .unwrap();
        let all = s.statements.join("\n");
        assert!(all.contains(qt) && all.contains(qf), "{driver}: {all}");
    }
}

/// The engines that read a backslash inside a backtick name as an escape
/// (ClickHouse, BigQuery, Cloud Spanner): a diagram's new table whose name
/// holds a backtick or ends in a backslash keeps its whole name.
#[test]
fn diagram_script_quotes_backslash_backtick_names() {
    let t = "t\\`x\\";
    for driver in ["clickhouse", "bigquery", "spanner"] {
        let new = table(
            None,
            t,
            vec![col("id", "INT64", false), col("b", "STRING", true)],
            &["id"],
        );
        let s = dbine_drivers::find(driver)
            .unwrap()
            .sync_script(&[TableChange::Create { table: new }])
            .unwrap();
        let all = s.statements.join("\n");
        assert!(all.contains("`t\\\\\\`x\\\\`"), "{driver}: {all}");
    }
}

// -- live round trips --------------------------------------------------------------------------

/// `user:pass@host:port` out of a URL (after an optional scheme).
fn parse(url: &str) -> (Option<String>, Option<String>, String, u16) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split(['/', '?']).next().unwrap_or(rest);
    let (auth, hostport) = rest.rsplit_once('@').map_or(("", rest), |(a, h)| (a, h));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport
        .rsplit_once(':')
        .map_or((hostport, "0"), |(h, p)| (h, p));
    (
        (!user.is_empty()).then(|| user.to_string()),
        pass.map(str::to_string),
        host.to_string(),
        port.parse().unwrap_or(0),
    )
}

fn cfg(engine: &str, env: &str, default_url: &str, database: &str) -> ConnectionConfig {
    let url = std::env::var(env).unwrap_or_else(|_| default_url.to_string());
    let (username, password, host, port) = parse(&url);
    ConnectionConfig {
        driver: engine.into(),
        host,
        port,
        username,
        password,
        database: database.into(),
        trust_server_certificate: engine == "sqlserver",
        ..Default::default()
    }
}

async fn open(cfg: &ConnectionConfig, database: &str) -> Box<dyn Session> {
    let d = dbine_drivers::find(&cfg.driver)
        .unwrap_or_else(|| panic!("no driver {}", cfg.driver))
        .clone();
    let db = (!database.is_empty()).then_some(database);
    d.connect(cfg, db)
        .await
        .unwrap_or_else(|e| panic!("connect {}: {e}", cfg.driver))
}

/// One `execute`, an error recorded in the outcome counting as an error.
async fn exec(s: &mut dyn Session, text: &str) -> Res<()> {
    let mut out = QueryOutcome::default();
    s.execute(text, 10, &mut out)
        .await
        .map_err(|e| format!("{e}\n--- {text}"))?;
    if let Some(e) = out.error.take() {
        return Err(format!("{e}\n--- {text}"));
    }
    Ok(())
}

fn ensure(ok: bool, what: impl FnOnce() -> String) -> Res<()> {
    if ok {
        Ok(())
    } else {
        Err(what())
    }
}

/// `parent` and `child` as the database has them, in `schema` (MySQL: whatever schema its
/// reader gives the database's tables).
async fn read(s: &mut dyn Session, schema: Option<&str>) -> Res<Vec<TableSchema>> {
    let all = s.database_schema().await.map_err(|e| e.to_string())?;
    Ok(all
        .into_iter()
        .filter(|t| schema.is_none() || t.schema.as_deref() == schema)
        .filter(|t| ["parent", "child", "kind", "extra"].contains(&t.name.as_str()))
        .collect())
}

/// The diagram's changes on `parent` and `child`, in `draftChanges` order: `extra` and `kind`
/// created (extra pointing to child), then `child` altered: a column pointing to the new
/// `kind`, a relation to `parent` with ON DELETE CASCADE, and `note` dropped.
fn changes(before: &[TableSchema]) -> Res<Vec<TableChange>> {
    let child = before
        .iter()
        .find(|t| t.name == "child")
        .ok_or("no child")?
        .clone();
    let schema = child.schema.clone();
    let s = schema.as_deref();
    let int = child
        .columns
        .iter()
        .find(|c| c.name == "id")
        .ok_or("no child.id")?
        .data_type
        .clone();
    let mut extra = table(
        s,
        "extra",
        vec![col("id", &int, false), col("child_id", &int, true)],
        &["id"],
    );
    extra.foreign_keys.push(fk(
        "fk_extra_child",
        &["child_id"],
        s,
        "child",
        &["id"],
        None,
    ));
    let kind = table(s, "kind", vec![col("id", &int, false)], &["id"]);
    let mut new = child.clone();
    new.columns.retain(|c| c.name != "note");
    new.columns.push(col("kind_id", &int, true));
    new.foreign_keys
        .push(fk("fk_child_kind", &["kind_id"], s, "kind", &["id"], None));
    new.foreign_keys.push(fk(
        "fk_child_parent",
        &["parent_id"],
        s,
        "parent",
        &["id"],
        Some("CASCADE"),
    ));
    Ok(vec![
        TableChange::Create { table: extra },
        TableChange::Create { table: kind },
        TableChange::Alter { old: child, new },
    ])
}

/// What the database must have after the run.
fn check(after: &[TableSchema]) -> Res<()> {
    let get = |n: &str| {
        after
            .iter()
            .find(|t| t.name == n)
            .ok_or_else(|| format!("no {n} after the run"))
    };
    let (child, extra) = (get("child")?, get("extra")?);
    get("kind")?;
    let to = |t: &TableSchema, target: &str| {
        t.foreign_keys
            .iter()
            .find(|f| f.ref_table.eq_ignore_ascii_case(target))
            .cloned()
    };
    ensure(to(extra, "child").is_some(), || {
        format!("extra has no relation to child: {:?}", extra.foreign_keys)
    })?;
    ensure(to(child, "kind").is_some(), || {
        format!("child has no relation to kind: {:?}", child.foreign_keys)
    })?;
    let parent = to(child, "parent")
        .ok_or_else(|| format!("child has no relation to parent: {:?}", child.foreign_keys))?;
    ensure(
        parent
            .on_delete
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("CASCADE")),
        || format!("child → parent is not ON DELETE CASCADE: {parent:?}"),
    )?;
    ensure(!child.columns.iter().any(|c| c.name == "note"), || {
        "child still has note".into()
    })?;
    ensure(child.columns.iter().any(|c| c.name == "kind_id"), || {
        "child has no kind_id".into()
    })
}

/// The diagram's changes when `parent`, which `child` references, is deleted: the table goes
/// and so does the relation that points to it (`dropTable` takes its dependents).
fn drop_changes(before: &[TableSchema]) -> Res<Vec<TableChange>> {
    let get = |n: &str| {
        before
            .iter()
            .find(|t| t.name == n)
            .cloned()
            .ok_or_else(|| format!("no {n}"))
    };
    let (parent, child) = (get("parent")?, get("child")?);
    ensure(!child.foreign_keys.is_empty(), || {
        "child has no relation to drop".into()
    })?;
    let mut new = child.clone();
    new.foreign_keys
        .retain(|f| !f.ref_table.eq_ignore_ascii_case("parent"));
    Ok(vec![
        TableChange::Drop { table: parent },
        TableChange::Alter { old: child, new },
    ])
}

/// After `drop_changes`: no `parent`, and `child` without its relation.
fn check_dropped(after: &[TableSchema]) -> Res<()> {
    ensure(!after.iter().any(|t| t.name == "parent"), || {
        "parent is still there".into()
    })?;
    let child = after
        .iter()
        .find(|t| t.name == "child")
        .ok_or("no child after the run")?;
    ensure(child.foreign_keys.is_empty(), || {
        format!("child keeps a relation: {:?}", child.foreign_keys)
    })
}

type Plan = fn(&[TableSchema]) -> Res<Vec<TableChange>>;
type Check = fn(&[TableSchema]) -> Res<()>;

/// Creates the two tables, runs the diagram's script statement by statement, checks a fresh
/// read, and always runs `teardown` (on `admin`) at the end.
async fn round_trip(
    label: &str,
    cfg: ConnectionConfig,
    admin_db: &str,
    work_db: &str,
    schema: Option<&str>,
    setup: &[&str],
    teardown: &[&str],
) {
    round_trip_with(
        label, cfg, admin_db, work_db, schema, setup, teardown, changes, check,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn round_trip_with(
    label: &str,
    cfg: ConnectionConfig,
    admin_db: &str,
    work_db: &str,
    schema: Option<&str>,
    setup: &[&str],
    teardown: &[&str],
    plan: Plan,
    verify: Check,
) {
    let mut admin = open(&cfg, admin_db).await;
    for sql in teardown {
        let _ = exec(admin.as_mut(), sql).await;
    }
    let result = async {
        for sql in setup {
            exec(admin.as_mut(), sql).await?;
        }
        let mut s = open(&cfg, work_db).await;
        let before = read(s.as_mut(), schema).await?;
        let script = dbine_drivers::find(&cfg.driver)
            .unwrap()
            .sync_script(&plan(&before)?)
            .map_err(|e| e.to_string())?;
        for sql in &script.statements {
            exec(s.as_mut(), sql).await?;
        }
        drop(s);
        let mut fresh = open(&cfg, work_db).await;
        verify(&read(fresh.as_mut(), schema).await?)
    }
    .await;
    for sql in teardown {
        if let Err(e) = exec(admin.as_mut(), sql).await {
            eprintln!("{label}: cleanup: {e}");
        }
    }
    if let Err(e) = result {
        panic!("{label}: {e}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn diagram_script_live_postgres() {
    round_trip(
        "PostgreSQL",
        cfg(
            "postgres",
            "DBINE_TEST_POSTGRES_URL",
            "postgres://postgres:pw@localhost:25010",
            "postgres",
        ),
        "postgres",
        "postgres",
        Some("dbine_e2e_diag"),
        &[
            "CREATE SCHEMA dbine_e2e_diag",
            "CREATE TABLE dbine_e2e_diag.parent (id int PRIMARY KEY)",
            "CREATE TABLE dbine_e2e_diag.child (id int PRIMARY KEY, parent_id int, note varchar(50))",
        ],
        &["DROP SCHEMA IF EXISTS dbine_e2e_diag CASCADE"],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn diagram_script_live_mysql() {
    round_trip(
        "MySQL",
        cfg(
            "mysql",
            "DBINE_TEST_MYSQL_URL",
            "mysql://root:pw@localhost:25011",
            "",
        ),
        "",
        "dbine_e2e_diag",
        None,
        &[
            "CREATE DATABASE dbine_e2e_diag",
            "CREATE TABLE dbine_e2e_diag.parent (id int PRIMARY KEY)",
            "CREATE TABLE dbine_e2e_diag.child (id int PRIMARY KEY, parent_id int, note varchar(50))",
        ],
        &["DROP DATABASE IF EXISTS dbine_e2e_diag"],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn diagram_script_live_sqlserver() {
    round_trip(
        "SQL Server",
        cfg(
            "sqlserver",
            "DBINE_TEST_SQLSERVER_URL",
            "mssql://sa:Pw_12345!@localhost:25013",
            "tempdb",
        ),
        "tempdb",
        "tempdb",
        Some("dbine_e2e_diag"),
        &[
            "CREATE SCHEMA dbine_e2e_diag",
            "CREATE TABLE dbine_e2e_diag.parent (id int PRIMARY KEY)",
            "CREATE TABLE dbine_e2e_diag.child (id int PRIMARY KEY, parent_id int, note varchar(50))",
        ],
        &[
            "IF OBJECT_ID('dbine_e2e_diag.extra') IS NOT NULL DROP TABLE dbine_e2e_diag.extra",
            "IF OBJECT_ID('dbine_e2e_diag.child') IS NOT NULL DROP TABLE dbine_e2e_diag.child",
            "IF OBJECT_ID('dbine_e2e_diag.kind') IS NOT NULL DROP TABLE dbine_e2e_diag.kind",
            "IF OBJECT_ID('dbine_e2e_diag.parent') IS NOT NULL DROP TABLE dbine_e2e_diag.parent",
            "IF SCHEMA_ID('dbine_e2e_diag') IS NOT NULL DROP SCHEMA dbine_e2e_diag",
        ],
    )
    .await;
}

// Deleting a table that another table references: the script drops the relation first.

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn diagram_script_live_drop_postgres() {
    round_trip_with(
        "PostgreSQL, drop",
        cfg(
            "postgres",
            "DBINE_TEST_POSTGRES_URL",
            "postgres://postgres:pw@localhost:25010",
            "postgres",
        ),
        "postgres",
        "postgres",
        Some("dbine_e2e_diag"),
        &[
            "CREATE SCHEMA dbine_e2e_diag",
            "CREATE TABLE dbine_e2e_diag.parent (id int PRIMARY KEY)",
            "CREATE TABLE dbine_e2e_diag.child (id int PRIMARY KEY, parent_id int REFERENCES dbine_e2e_diag.parent (id))",
        ],
        &["DROP SCHEMA IF EXISTS dbine_e2e_diag CASCADE"],
        drop_changes,
        check_dropped,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn diagram_script_live_drop_mysql() {
    round_trip_with(
        "MySQL, drop",
        cfg(
            "mysql",
            "DBINE_TEST_MYSQL_URL",
            "mysql://root:pw@localhost:25011",
            "",
        ),
        "",
        "dbine_e2e_diag",
        None,
        &[
            "CREATE DATABASE dbine_e2e_diag",
            "CREATE TABLE dbine_e2e_diag.parent (id int PRIMARY KEY)",
            "CREATE TABLE dbine_e2e_diag.child (id int PRIMARY KEY, parent_id int, FOREIGN KEY (parent_id) REFERENCES dbine_e2e_diag.parent (id))",
        ],
        &["DROP DATABASE IF EXISTS dbine_e2e_diag"],
        drop_changes,
        check_dropped,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn diagram_script_live_drop_sqlserver() {
    round_trip_with(
        "SQL Server, drop",
        cfg(
            "sqlserver",
            "DBINE_TEST_SQLSERVER_URL",
            "mssql://sa:Pw_12345!@localhost:25013",
            "tempdb",
        ),
        "tempdb",
        "tempdb",
        Some("dbine_e2e_diag"),
        &[
            "CREATE SCHEMA dbine_e2e_diag",
            "CREATE TABLE dbine_e2e_diag.parent (id int PRIMARY KEY)",
            "CREATE TABLE dbine_e2e_diag.child (id int PRIMARY KEY, parent_id int REFERENCES dbine_e2e_diag.parent (id))",
        ],
        &[
            "IF OBJECT_ID('dbine_e2e_diag.child') IS NOT NULL DROP TABLE dbine_e2e_diag.child",
            "IF OBJECT_ID('dbine_e2e_diag.parent') IS NOT NULL DROP TABLE dbine_e2e_diag.parent",
            "IF SCHEMA_ID('dbine_e2e_diag') IS NOT NULL DROP SCHEMA dbine_e2e_diag",
        ],
        drop_changes,
        check_dropped,
    )
    .await;
}
