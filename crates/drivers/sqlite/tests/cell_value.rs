//! The value viewer's read of one cell (`Session::cell_value`) on a real
//! SQLite file: a BLOB and a long TEXT read whole up to the viewer's limit
//! and cut past it, a row that's gone, hostile names, and the bytes
//! "Cargar desde archivo…" writes into a BLOB column.

use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
use dbine_driver::sql::Quote;
use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use dbine_driver_sqlite::vector::{scripts::key_literal, Engine};
use serde_json::{json, Value};

/// The injection: every quote and escape character in the table, the
/// column and the key, written as SQLite's update script writes key values.
#[test]
fn cell_sql_is_quoted_and_escaped() {
    let r = hostile_request();
    let (st, pairs) =
        cell_statement(Quote::Double, &table_sql(Quote::Double, &r.table), &r).unwrap();
    assert_eq!(
        st.render(|i| key_literal(Engine::Sqlite, &pairs[i].1)),
        r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
    );
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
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

/// A whole `0x…` value (a loaded file) goes into a BLOB column as its
/// bytes, never as that text.
#[test]
fn whole_hex_writes_a_binary_column() {
    let d = dbine_driver_sqlite::drivers().remove(0);
    assert!(d.writes_binary_hex());
    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "BLOB"),
    ];
    let up = d
        .update_script_typed(&table("dbine_cv"), &[blob_change()], &types)
        .unwrap();
    assert!(
        up.contains("\"b\" = X'00FF'") && !up.contains("'0x00FF'"),
        "{up}"
    );
    let ins = d
        .insert_script_typed(
            &table("dbine_cv"),
            &types,
            &[vec![json!(1), json!("0x00FF")]],
        )
        .unwrap();
    assert!(
        ins.contains("X'00FF'") && !ins.contains("'0x00FF'"),
        "{ins}"
    );
    // A cut value and a TEXT column keep their text.
    let cut = RowChange {
        set: vec![("b".into(), json!("0x00…")), ("t".into(), json!("0x41"))],
        ..blob_change()
    };
    let types = [
        ResultColumn::new("b", "BLOB"),
        ResultColumn::new("t", "TEXT"),
    ];
    let up = d
        .update_script_typed(&table("dbine_cv"), &[cut], &types)
        .unwrap();
    assert!(
        up.contains("\"b\" = '0x00…'") && up.contains("\"t\" = '0x41'"),
        "{up}"
    );
}

fn req(table_name: &str, id: i64, column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: table(table_name),
        key: vec![("id".into(), json!(id))],
        column: column.into(),
        types: vec![],
        max_bytes,
    }
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    assert!(out.error.is_none(), "{:?}\n---\n{sql}", out.error);
}

#[tokio::test]
async fn cell_value_reads_whole_and_cut() {
    let path = std::env::temp_dir().join(format!("dbine-cv-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_sqlite::drivers().remove(0);
    assert!(d.supports_cell_value());
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.to_string_lossy().into(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    let cleanup = r#"DROP TABLE IF EXISTS dbine_cv; DROP TABLE IF EXISTS "t'""x";"#;
    run(&mut s, cleanup).await;
    let bytes: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbine_cv (id INTEGER PRIMARY KEY, b BLOB, t TEXT);
             INSERT INTO dbine_cv VALUES (1, X'{hex}', '{text}'), (2, NULL, 'corto');"
        ),
    )
    .await;

    // Whole: the grid's 1 KiB cut is lifted on the driver's blocking
    // thread (the value scope crossed to it).
    let v = s
        .cell_value(&req("dbine_cv", 1, "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    // Past the limit: cut at its bytes, marked.
    let v = s.cell_value(&req("dbine_cv", 1, "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.found && v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", 1, "t", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert_eq!(text.chars().count(), 70_001);
    assert!(!v.truncated);
    let v = s.cell_value(&req("dbine_cv", 1, "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req("dbine_cv", 2, "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (Value::Null, true));
    // A row that's gone.
    let v = s
        .cell_value(&req("dbine_cv", 99, "b", 1 << 20))
        .await
        .unwrap();
    assert!(!v.found && v.value.is_null());

    // The loaded bytes, written by the typed update script, read back.
    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "BLOB"),
    ];
    let up = d
        .update_script_typed(&table("dbine_cv"), &[blob_change()], &types)
        .unwrap();
    run(&mut s, &up).await;
    let v = s
        .cell_value(&req("dbine_cv", 1, "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, json!("0x00FF"));

    // Hostile names, on the server.
    run(
        &mut s,
        r#"CREATE TABLE "t'""x" ("id" INTEGER PRIMARY KEY, "c""y" TEXT);
           INSERT INTO "t'""x" VALUES (1, 'it''s');"#,
    )
    .await;
    let v = s
        .cell_value(&req("t'\"x", 1, "c\"y", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("it's"), true));
    let r = CellRequest {
        key: vec![("id".into(), json!("1' OR '1'='1"))],
        ..req("t'\"x", 1, "c\"y", 1 << 20)
    };
    assert!(!s.cell_value(&r).await.unwrap().found);

    run(&mut s, cleanup).await;
    drop(s);
    let _ = std::fs::remove_file(&path);
}
