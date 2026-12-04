//! The value viewer's read of one cell (`Session::cell_value`) on
//! Databricks (the statement it writes is tested in `ddl.rs`): the bytes
//! "Cargar desde archivo…" writes into a BINARY column, and, against a real
//! workspace (there's no emulator), a BINARY and a long STRING read whole up
//! to the viewer's limit and cut past it.
//!
//! ```sh
//! DBINE_TEST_DATABRICKS_HOST=dbc-….cloud.databricks.com \
//! DBINE_TEST_DATABRICKS_WAREHOUSE=abcdef1234567890 \
//! DBINE_TEST_DATABRICKS_TOKEN=dapi… DBINE_TEST_DATABRICKS_CATALOG=main \
//!   cargo test -p dbine-driver-databricks --test cell_value -- --ignored --nocapture
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn table(schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some(schema.into()),
        name: name.into(),
    }
}

fn types() -> [ResultColumn; 2] {
    [
        ResultColumn::new("id", "INT"),
        ResultColumn::new("b", "BINARY"),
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
    let d = dbine_driver_databricks::drivers().remove(0);
    assert!(d.supports_cell_value() && d.writes_binary_hex());
    let up = d
        .update_script_typed(&table("s", "t"), &[load(1, "00FF")], &types())
        .unwrap();
    assert_eq!(up, "UPDATE `s`.`t` SET `b` = X'00FF' WHERE `id` = 1;");
    let ins = d
        .insert_script_typed(
            &table("s", "t"),
            &types(),
            &[vec![json!(1), json!("0x00FF")]],
        )
        .unwrap();
    assert_eq!(
        ins,
        "INSERT INTO `s`.`t` (`id`, `b`) VALUES\n  (1, X'00FF');"
    );
}

fn env(k: &str) -> Option<String> {
    std::env::var(format!("DBINE_TEST_DATABRICKS_{k}"))
        .ok()
        .filter(|v| !v.is_empty())
}

fn cfg() -> Option<ConnectionConfig> {
    let mut c = ConnectionConfig {
        driver: "databricks".into(),
        host: env("HOST")?,
        database: env("CATALOG")?,
        ..Default::default()
    };
    c.options.insert("warehouse".into(), env("WAREHOUSE")?);
    c.options.insert("token".into(), env("TOKEN")?);
    c.options.insert(
        "schema".into(),
        env("SCHEMA").unwrap_or_else(|| "default".into()),
    );
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &sql[..sql.len().min(300)]));
    assert!(out.error.is_none(), "{:?}", out.error);
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_DATABRICKS_* not set; skipping");
        return;
    };
    let schema = env("SCHEMA").unwrap_or_else(|| "default".into());
    let d = dbine_driver_databricks::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let cleanup = format!("DROP TABLE IF EXISTS `{schema}`.dbine_cv");
    run(&mut s, &cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    run(
        &mut s,
        &format!(
            "CREATE TABLE `{schema}`.dbine_cv (id INT, b BINARY, t STRING);
             INSERT INTO `{schema}`.dbine_cv VALUES (1, unhex('{hex}'), repeat('x', 70000) || 'ñ'), (2, NULL, 'corto');"
        ),
    )
    .await;
    let text = format!("{}ñ", "x".repeat(70_000));
    let req = |id: i64, column: &str, max_bytes: u64| CellRequest {
        table: table(&schema, "dbine_cv"),
        key: vec![("id".into(), json!(id))],
        column: column.into(),
        types: vec![],
        max_bytes,
    };
    let v = s.cell_value(&req(1, "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req(1, "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    let v = s.cell_value(&req(1, "t", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text));
    let v = s.cell_value(&req(1, "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(!s.cell_value(&req(99, "b", 1 << 20)).await.unwrap().found);
    let up = d
        .update_script_typed(&table(&schema, "dbine_cv"), &[load(2, "00FF")], &types())
        .unwrap();
    run(&mut s, &up).await;
    assert_eq!(
        s.cell_value(&req(2, "b", 1 << 20)).await.unwrap().value,
        json!("0x00FF")
    );
    run(&mut s, &cleanup).await;
}
