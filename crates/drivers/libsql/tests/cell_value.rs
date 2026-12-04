//! The value viewer's read of one cell (`Session::cell_value`) on libSQL:
//! the statement it writes (libSQL takes no bound values, so the key goes
//! as SQLite's literals), the bytes "Cargar desde archivo…" writes into a
//! BLOB column, and, against a real server, a BLOB and a long TEXT read
//! whole up to the viewer's limit and cut past it.
//!
//! ```sh
//! DBINE_TEST_LIBSQL_URL=http://localhost:25880 cargo test -p dbine-driver-libsql --test cell_value -- --ignored
//! ```

use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
use dbine_driver::sql::Quote;
use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use dbine_driver_sqlite::vector::{scripts::key_literal, Engine};
use serde_json::{json, Value};

#[test]
fn cell_sql_is_quoted_and_escaped() {
    let r = hostile_request();
    let (st, pairs) =
        cell_statement(Quote::Double, &table_sql(Quote::Double, &r.table), &r).unwrap();
    assert_eq!(
        st.render(|i| key_literal(Engine::Libsql, &pairs[i].1)),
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

#[test]
fn whole_hex_writes_a_binary_column() {
    let d = dbine_driver_libsql::drivers().remove(0);
    assert!(d.supports_cell_value() && d.writes_binary_hex());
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
}

fn req(id: i64, column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: table("dbine_cv"),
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
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_LIBSQL_URL") else {
        eprintln!("DBINE_TEST_LIBSQL_URL not set; skipping");
        return;
    };
    let mut cfg = ConnectionConfig {
        driver: "libsql".into(),
        host: url,
        ..Default::default()
    };
    if let Ok(t) = std::env::var("DBINE_TEST_LIBSQL_TOKEN") {
        cfg.options.insert("auth_token".into(), t);
    }
    let d = dbine_driver_libsql::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let cleanup = "DROP TABLE IF EXISTS dbine_cv;";
    run(&mut s, cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbine_cv (id INTEGER PRIMARY KEY, b BLOB, t TEXT);
             INSERT INTO dbine_cv VALUES (1, X'{hex}', '{text}'), (2, NULL, 'corto');"
        ),
    )
    .await;

    let v = s.cell_value(&req(1, "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req(1, "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.found && v.truncated);
    let v = s.cell_value(&req(1, "t", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(!v.truncated);
    let v = s.cell_value(&req(1, "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s.cell_value(&req(99, "b", 1 << 20)).await.unwrap();
    assert!(!v.found && v.value.is_null());

    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "BLOB"),
    ];
    let up = d
        .update_script_typed(&table("dbine_cv"), &[blob_change()], &types)
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req(1, "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, json!("0x00FF"));

    run(&mut s, cleanup).await;
}
