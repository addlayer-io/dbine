//! The value viewer's read of one cell (`Session::cell_value`) on LanceDB,
//! in a temp directory: the statement it writes (no bound values: the key
//! goes as the update script's literals), a binary and a long string read
//! whole up to the viewer's limit and cut past it, a key with quotes and a
//! backslash, a binary key, and a file's bytes loaded by the typed update.

use dbine_driver::cell::{cell_statement, hostile_request};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{
    CellRequest, ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowChange,
    Session,
};
use dbine_driver_lancedb::edit::key_literal;
use serde_json::{json, Value};
use std::sync::Arc;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_lancedb::drivers().remove(0)
}

#[test]
fn cell_sql_is_quoted_and_escaped() {
    let r = hostile_request();
    let table = quote_ident(Quote::Double, &r.table.name);
    let (st, pairs) = cell_statement(Quote::Double, &table, &r).unwrap();
    assert_eq!(
        st.render(|i| key_literal(&r.types, &pairs[i].0, &pairs[i].1)),
        r#"SELECT "c"";--" FROM "t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
    );
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: name.into(),
    }
}

fn types() -> [ResultColumn; 2] {
    [
        ResultColumn::new("id", "Int64"),
        ResultColumn::new("b", "Binary"),
    ]
}

fn load(id: i64, hex: &str) -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(id))],
        set: vec![("b".into(), json!(format!("0x{hex}")))],
        ..Default::default()
    }
}

#[test]
fn whole_hex_writes_a_binary_column() {
    let d = driver();
    assert!(d.supports_cell_value() && d.writes_binary_hex());
    let up = d
        .update_script_typed(&table("t"), &[load(1, "00FF")], &types())
        .unwrap();
    assert_eq!(up, r#"UPDATE "t" SET "b" = X'00FF' WHERE "id" = 1;"#);
    let ins = d
        .insert_script_typed(&table("t"), &types(), &[vec![json!(1), json!("0x00FF")]])
        .unwrap();
    assert!(
        ins.contains("X'00FF'") && !ins.contains("'0x00FF'"),
        "{ins}"
    );
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &sql[..sql.len().min(300)]));
    assert!(out.error.is_none(), "{:?}", out.error);
}

#[tokio::test]
async fn cell_value_reads_whole_and_cut() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let d = driver();
    let mut s = d.connect(&cfg, None).await.unwrap();
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        "CREATE TABLE dbine_cv (id BIGINT NOT NULL, b BINARY, t VARCHAR, PRIMARY KEY (id))",
    )
    .await;
    run(
        &mut s,
        &format!("INSERT INTO dbine_cv VALUES (1, X'{hex}', '{text}'), (2, NULL, 'corto')"),
    )
    .await;
    run(
        &mut s,
        "CREATE TABLE dbine_cv_k (k VARCHAR NOT NULL, bk BINARY, v VARCHAR, PRIMARY KEY (k))",
    )
    .await;
    run(
        &mut s,
        "INSERT INTO dbine_cv_k VALUES ('a''b\"c\\d;e`]', X'0A0B', 'hostil')",
    )
    .await;
    let req = |t: &str, key: Vec<(String, Value)>, column: &str, max_bytes: u64| CellRequest {
        table: table(t),
        key,
        column: column.into(),
        types: vec![],
        max_bytes,
    };
    let id = |n: i64| vec![("id".to_string(), json!(n))];
    let v = s
        .cell_value(&req("dbine_cv", id(1), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "b", 100))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "t", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s
        .cell_value(&req("dbine_cv", id(1), "t", 10))
        .await
        .unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(
        !s.cell_value(&req("dbine_cv", id(99), "b", 1 << 20))
            .await
            .unwrap()
            .found
    );

    let hostile = vec![("k".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("dbine_cv_k", hostile, "v", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));
    // A binary key, as the grid gives it (`0x…`), matched by its bytes.
    let mut r = req(
        "dbine_cv_k",
        vec![("bk".into(), json!("0x0A0B"))],
        "v",
        1 << 20,
    );
    r.types = vec![ResultColumn::new("bk", "Binary")];
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    let up = d
        .update_script_typed(&table("dbine_cv"), &[load(2, &hex)], &types())
        .unwrap();
    run(&mut s, &up).await;
    let v = s
        .cell_value(&req("dbine_cv", id(2), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
}
