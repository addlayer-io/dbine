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

/// The result's columns of `sql`, as the grid passes them back (the wire's
/// types, named from each column's collation).
async fn result_types(s: &mut Box<dyn Session>, sql: &str) -> Vec<ResultColumn> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    out.results
        .into_iter()
        .find(|r| !r.columns.is_empty())
        .expect("a result")
        .columns
}

/// Review of #310: the scripts and the viewer decided bytes from the wire's
/// type, which says BLOB for a LONGTEXT and STRING / VAR_STRING for a
/// BINARY / VARBINARY. With the result's own types, as the app passes
/// them: text that looks like hex stays text in a LONGTEXT, bytes go into a
/// BLOB, a BINARY(16) and a VARBINARY (the UPDATE and the INSERT), and a
/// BINARY(16) key finds its row.
async fn wire_types_round_trip(driver_id: &str, env: &str) {
    let Some(mut cfg) = cfg(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    cfg.driver = driver_id.into();
    let d = driver(driver_id);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let cleanup = "DROP DATABASE IF EXISTS dbine_cv_wire;";
    run(&mut s, cleanup).await;
    run(
        &mut s,
        "CREATE DATABASE dbine_cv_wire;
         CREATE TABLE dbine_cv_wire.w (id INT PRIMARY KEY, lt LONGTEXT, bl BLOB,
           vb VARBINARY(64), b16 BINARY(16)) DEFAULT CHARSET utf8mb4;
         INSERT INTO dbine_cv_wire.w VALUES (1, 'x', NULL, NULL, NULL);
         CREATE TABLE dbine_cv_wire.bk (id BINARY(16) PRIMARY KEY, v TEXT) DEFAULT CHARSET utf8mb4;
         INSERT INTO dbine_cv_wire.bk VALUES (X'00112233445566778899AABBCCDDEEFF', 'por bytes');",
    )
    .await;
    let target = ObjectRef {
        kind: "table".into(),
        schema: Some("dbine_cv_wire".into()),
        name: "w".into(),
    };
    let types = result_types(&mut s, "SELECT * FROM dbine_cv_wire.w").await;
    let names: Vec<&str> = types.iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(
        names[1..],
        ["text", "blob", "varbinary", "binary"],
        "{driver_id}"
    );
    let png = "0x89504E470D0A1A0A0000000D49484452";
    let b16 = "0x0102030405060708090A0B0C0D0E0F10";
    let change = RowChange {
        key: vec![("id".into(), json!(1))],
        set: vec![
            ("lt".into(), json!("0x41")),
            ("bl".into(), json!("0x00FF41")),
            ("vb".into(), json!(png)),
            ("b16".into(), json!(b16)),
        ],
        ..Default::default()
    };
    let up = d.update_script_typed(&target, &[change], &types).unwrap();
    run(&mut s, &up).await;
    let ins = d
        .insert_script_typed(
            &target,
            &types,
            &[vec![
                json!(2),
                json!("0x4142"),
                json!("0x"),
                json!("0x00"),
                json!(b16),
            ]],
        )
        .unwrap();
    run(&mut s, &ins).await;
    for (id, column, want) in [
        (1, "lt", json!("0x41")),
        (1, "bl", json!("0x00FF41")),
        (1, "vb", json!(png)),
        (1, "b16", json!(b16)),
        (2, "lt", json!("0x4142")),
        (2, "bl", json!("0x")),
        (2, "vb", json!("0x00")),
    ] {
        let mut r = req("w", vec![("id".into(), json!(id))], column, 1 << 20);
        r.table = target.clone();
        r.types = types.clone();
        let v = s.cell_value(&r).await.unwrap();
        assert_eq!(
            (v.value, v.found),
            (want, true),
            "{driver_id} {id}.{column}"
        );
    }
    // The server agrees: text in the LONGTEXT, the bytes elsewhere.
    let mut out = QueryOutcome::default();
    s.execute(
        "SELECT CHAR_LENGTH(lt), LENGTH(bl), LENGTH(vb), HEX(b16) FROM dbine_cv_wire.w WHERE id = 1",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let row = &out.results[0].rows[0];
    assert_eq!(
        row[..],
        [json!(4), json!(3), json!(16), json!(&b16[2..])],
        "{driver_id}"
    );

    // A BINARY(16) key, with the types its result gives.
    let key_types = result_types(&mut s, "SELECT * FROM dbine_cv_wire.bk").await;
    let mut r = req(
        "bk",
        vec![("id".into(), json!("0x00112233445566778899AABBCCDDEEFF"))],
        "v",
        1 << 20,
    );
    r.table.schema = Some("dbine_cv_wire".into());
    r.types = key_types;
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!(
        (v.value, v.found),
        (json!("por bytes"), true),
        "{driver_id}"
    );

    run(&mut s, cleanup).await;
}

#[tokio::test]
#[ignore]
async fn wire_types_round_trip_on_mysql() {
    wire_types_round_trip("mysql", "DBINE_TEST_MYSQL_URL").await;
}

#[tokio::test]
#[ignore]
async fn wire_types_round_trip_on_mariadb() {
    wire_types_round_trip("mariadb", "DBINE_TEST_MARIADB_URL").await;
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
