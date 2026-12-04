//! The value viewer's read of one cell (`Session::cell_value`) on
//! Snowflake (the statement it writes is tested in `ddl.rs`): the bytes "Cargar
//! desde archivo…" writes into a BINARY column, and, against a real account
//! (there's no emulator), a BINARY and a long VARCHAR read whole up to the
//! viewer's limit and cut past it.
//!
//! ```sh
//! DBINE_TEST_SNOWFLAKE_ACCOUNT=miorg-micuenta DBINE_TEST_SNOWFLAKE_USER=JDOE DBINE_TEST_SNOWFLAKE_TOKEN=<PAT> \
//! DBINE_TEST_SNOWFLAKE_WAREHOUSE=COMPUTE_WH DBINE_TEST_SNOWFLAKE_DATABASE=<db with a PUBLIC schema> \
//!   cargo test -p dbine-driver-snowflake --test cell_value -- --ignored --nocapture
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn table(schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some(schema.into()),
        name: name.into(),
    }
}

fn types() -> [ResultColumn; 2] {
    [
        ResultColumn::new("ID", "NUMBER(38,0)"),
        ResultColumn::new("B", "BINARY(8388608)"),
    ]
}

fn load(id: i64, hex: &str) -> RowChange {
    RowChange {
        key: vec![("ID".into(), json!(id))],
        set: vec![("B".into(), json!(format!("0x{hex}")))],
        ..Default::default()
    }
}

#[test]
fn whole_hex_writes_a_binary_column() {
    let d = dbine_driver_snowflake::drivers().remove(0);
    assert!(d.supports_cell_value() && d.writes_binary_hex());
    let up = d
        .update_script_typed(&table("PUBLIC", "T"), &[load(1, "00FF")], &types())
        .unwrap();
    assert!(
        up.contains(r#""B" = TO_BINARY('00FF', 'HEX')"#) && !up.contains("'0x00FF'"),
        "{up}"
    );
    let ins = d
        .insert_script_typed(
            &table("PUBLIC", "T"),
            &types(),
            &[vec![json!(1), json!("0x00FF")]],
        )
        .unwrap();
    assert!(
        ins.contains("TO_BINARY('00FF', 'HEX')") && !ins.contains("'0x00FF'"),
        "{ins}"
    );
}

fn config() -> Option<ConnectionConfig> {
    let var = |k: &str| {
        std::env::var(format!("DBINE_TEST_SNOWFLAKE_{k}"))
            .ok()
            .filter(|v| !v.is_empty())
    };
    let mut options = BTreeMap::from([
        ("account".to_string(), var("ACCOUNT")?),
        ("token".to_string(), var("TOKEN")?),
    ]);
    if let Some(w) = var("WAREHOUSE") {
        options.insert("warehouse".into(), w);
    }
    Some(ConnectionConfig {
        driver: "snowflake".into(),
        username: var("USER"),
        database: var("DATABASE")?,
        options: options.into_iter().collect(),
        ..Default::default()
    })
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
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_SNOWFLAKE_* not set; skipping");
        return;
    };
    let d = dbine_driver_snowflake::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let cleanup = "DROP TABLE IF EXISTS PUBLIC.DBINE_CV";
    run(&mut s, cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE PUBLIC.DBINE_CV (ID NUMBER PRIMARY KEY, B BINARY, T VARCHAR);
             INSERT INTO PUBLIC.DBINE_CV SELECT 1, TO_BINARY('{hex}', 'HEX'), '{text}';
             INSERT INTO PUBLIC.DBINE_CV SELECT 2, NULL, 'corto';"
        ),
    )
    .await;
    let req = |id: i64, column: &str, max_bytes: u64| CellRequest {
        table: table("PUBLIC", "DBINE_CV"),
        key: vec![("ID".into(), json!(id))],
        column: column.into(),
        types: vec![],
        max_bytes,
    };
    let v = s.cell_value(&req(1, "B", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req(1, "B", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s.cell_value(&req(1, "T", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s.cell_value(&req(1, "T", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s.cell_value(&req(99, "B", 1 << 20)).await.unwrap();
    assert!(!v.found);
    let up = d
        .update_script_typed(&table("PUBLIC", "DBINE_CV"), &[load(2, "00FF")], &types())
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req(2, "B", 1 << 20)).await.unwrap();
    assert_eq!(v.value, json!("0x00FF"));
    run(&mut s, cleanup).await;
}
