//! The value viewer's read of one cell (`Session::cell_value`) on DuckDB,
//! in memory: a BLOB and a long VARCHAR read whole up to the viewer's limit
//! and cut past it (the limit reaches the connection's thread), names and
//! a key with quotes and a backslash, a BLOB key, and a file's bytes
//! loaded into the BLOB by the typed update and insert.

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("main".into()),
        name: name.into(),
    }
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
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &sql[..sql.len().min(300)]));
    assert!(
        out.error.is_none(),
        "{:?}\n---\n{}",
        out.error,
        &sql[..sql.len().min(300)]
    );
}

#[test]
fn whole_hex_writes_a_binary_column() {
    let all = dbine_driver_duckdb::drivers();
    assert!(all[0].supports_cell_value() && all[0].writes_binary_hex());
    // The files preset: views over files, with no key and nothing written.
    assert!(!all[1].supports_cell_value() && !all[1].writes_binary_hex());
    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "BLOB"),
    ];
    let change = RowChange {
        key: id(1),
        set: vec![("b".into(), json!("0x00FF"))],
        ..Default::default()
    };
    let up = all[0]
        .update_script_typed(&table("dbine_cv"), &[change], &types)
        .unwrap();
    assert_eq!(
        up,
        r#"UPDATE "main"."dbine_cv" SET "b" = from_hex('00FF') WHERE "id" = 1;"#
    );
    let ins = all[0]
        .insert_script_typed(
            &table("dbine_cv"),
            &types,
            &[vec![json!(1), json!("0x00FF")]],
        )
        .unwrap();
    assert!(ins.contains("(1, from_hex('00FF'))"), "{ins}");
}

#[tokio::test]
async fn cell_value_reads_whole_and_cut() {
    let cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: ":memory:".into(),
        ..Default::default()
    };
    let d = dbine_driver_duckdb::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbine_cv (id INTEGER PRIMARY KEY, b BLOB, t VARCHAR);
             INSERT INTO dbine_cv VALUES (1, from_hex('{hex}'), '{text}'), (2, NULL, 'corto');
             CREATE TABLE \"t'\"\"x\" (k VARCHAR PRIMARY KEY, \"c\"\"y\" VARCHAR);
             INSERT INTO \"t'\"\"x\" VALUES ('a''b\"c\\d;e`]', 'hostil');
             CREATE TABLE dbine_cv_bk (id BLOB PRIMARY KEY, v VARCHAR);
             INSERT INTO dbine_cv_bk VALUES (from_hex('0A0B'), 'por bytes');"
        ),
    )
    .await;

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
    assert!(v.found && v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "t", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(!v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "t", 10))
        .await
        .unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req("dbine_cv", id(99), "b", 1 << 20))
        .await
        .unwrap();
    assert!(!v.found && v.value.is_null());

    // Quotes, a backslash and a semicolon in the table, the column and the
    // key's value.
    let hostile = vec![("k".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("t'\"x", hostile, "c\"y", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    // A BLOB key, as the grid gives it (`0x…`), matched by its bytes.
    let mut r = req(
        "dbine_cv_bk",
        vec![("id".into(), json!("0x0A0B"))],
        "v",
        1 << 20,
    );
    r.types = vec![
        ResultColumn::new("id", "BLOB"),
        ResultColumn::new("v", "VARCHAR"),
    ];
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!((v.value, v.found), (json!("por bytes"), true));

    // A file's bytes loaded into the BLOB read back as those bytes.
    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "BLOB"),
    ];
    let up = d
        .update_script_typed(
            &table("dbine_cv"),
            &[RowChange {
                key: id(2),
                set: vec![("b".into(), json!(format!("0x{hex}")))],
                ..Default::default()
            }],
            &types,
        )
        .unwrap();
    run(&mut s, &up).await;
    let v = s
        .cell_value(&req("dbine_cv", id(2), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
}
