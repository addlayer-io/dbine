//! The value viewer's read of one cell (`Session::cell_value`) on the MySQL
//! family: the bytes "Cargar desde archivo…" writes into a binary column,
//! and, against real servers, a LONGBLOB and a LONGTEXT read whole up to
//! the viewer's limit and cut past it, a key with quotes and backslashes,
//! and a key that holds bytes.
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//!   cargo test -p dbine-driver-mysql --test cell_value -- --ignored --nocapture
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowChange,
    Session,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap_or_else(|| panic!("no driver {id}"))
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("dbine_cv".into()),
        name: name.into(),
    }
}

fn blob_change() -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(1))],
        set: vec![("b".into(), json!("0x00FF"))],
        ..Default::default()
    }
}

fn types() -> [ResultColumn; 3] {
    [
        ResultColumn::new("id", "INT"),
        ResultColumn::new("b", "LONGBLOB"),
        ResultColumn::new("t", "LONGTEXT"),
    ]
}

#[test]
fn whole_hex_writes_a_binary_column() {
    for id in ["mysql", "mariadb"] {
        let d = driver(id);
        assert!(d.supports_cell_value() && d.writes_binary_hex(), "{id}");
        let up = d
            .update_script_typed(&table("t"), &[blob_change()], &types())
            .unwrap();
        assert!(
            up.contains("`b` = X'00FF'") && !up.contains("'0x00FF'"),
            "{up}"
        );
        let ins = d
            .insert_script_typed(
                &table("t"),
                &types(),
                &[vec![json!(1), json!("0x00FF"), json!("x")]],
            )
            .unwrap();
        assert!(
            ins.contains("X'00FF'") && !ins.contains("'0x00FF'"),
            "{ins}"
        );
    }
    // Without an UPDATE there's nothing to load a file through.
    let d = driver("greptimedb");
    assert!(d.supports_cell_value() && !d.writes_binary_hex());
}

fn cfg(env: &str) -> Option<ConnectionConfig> {
    let url = std::env::var(env).ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.trim_end_matches('/').rsplit_once(':')?;
    Some(ConnectionConfig {
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn req(t: &str, key: Vec<(String, Value)>, column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: table(t),
        key,
        column: column.into(),
        types: vec![],
        max_bytes,
    }
}

fn id(n: i64) -> Vec<(String, Value)> {
    vec![("id".into(), json!(n))]
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    assert!(out.error.is_none(), "{:?}\n---\n{sql}", out.error);
}

async fn reads_whole_and_cut(driver_id: &str, env: &str) {
    let Some(mut cfg) = cfg(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    cfg.driver = driver_id.into();
    let d = driver(driver_id);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let cleanup = "DROP DATABASE IF EXISTS dbine_cv;";
    run(&mut s, cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE DATABASE dbine_cv;
             CREATE TABLE dbine_cv.t (id INT PRIMARY KEY, b LONGBLOB, t LONGTEXT) DEFAULT CHARSET utf8mb4;
             INSERT INTO dbine_cv.t VALUES (1, X'{hex}', '{text}'), (2, NULL, 'corto');
             CREATE TABLE dbine_cv.k (k VARCHAR(40) PRIMARY KEY, v TEXT);
             INSERT INTO dbine_cv.k VALUES ('a''b\"c\\\\d;e`]', 'hostil');
             CREATE TABLE dbine_cv.bk (id BINARY(2) PRIMARY KEY, v TEXT);
             INSERT INTO dbine_cv.bk VALUES (X'0A0B', 'por bytes');"
        ),
    )
    .await;

    let v = s.cell_value(&req("t", id(1), "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req("t", id(1), "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.found && v.truncated);
    let v = s.cell_value(&req("t", id(1), "t", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(!v.truncated);
    let v = s.cell_value(&req("t", id(1), "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s.cell_value(&req("t", id(99), "b", 1 << 20)).await.unwrap();
    assert!(!v.found && v.value.is_null());

    // Quotes, a backslash and a semicolon in the key's value.
    let hostile = vec![("k".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("k", hostile, "v", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    // A key that holds bytes is matched by them (`X'…'`), not by its hex.
    let mut r = req("bk", vec![("id".into(), json!("0x0A0B"))], "v", 1 << 20);
    r.types = vec![
        ResultColumn::new("id", "BINARY(2)"),
        ResultColumn::new("v", "TEXT"),
    ];
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!((v.value, v.found), (json!("por bytes"), true));

    // A file's bytes loaded into the BLOB read back as those bytes.
    let up = d
        .update_script_typed(&table("t"), &[blob_change()], &types())
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req("t", id(1), "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, json!("0x00FF"));

    run(&mut s, cleanup).await;
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut_on_mysql() {
    reads_whole_and_cut("mysql", "DBINE_TEST_MYSQL_URL").await;
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut_on_mariadb() {
    reads_whole_and_cut("mariadb", "DBINE_TEST_MARIADB_URL").await;
}
