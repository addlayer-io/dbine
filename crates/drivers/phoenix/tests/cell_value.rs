//! The value viewer's read of one cell (`Session::cell_value`) on Phoenix,
//! against a real Phoenix Query Server: a VARBINARY and a long VARCHAR read
//! whole up to the viewer's limit and cut past it, a key with quotes and a
//! backslash, and a file's bytes written by the typed UPSERT. The statement
//! it writes is tested in `ddl.rs`.
//!
//! ```sh
//! docker run -d --name dbine-test-phoenix -p 25165:8765 boostport/hbase-phoenix-all-in-one:2.0-5.0
//! DBINE_TEST_PHOENIX_URL=http://localhost:25165 cargo test -p dbine-driver-phoenix --test cell_value -- --ignored
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("DBINE".into()),
        name: name.into(),
    }
}

fn types() -> [ResultColumn; 2] {
    [
        ResultColumn::new("ID", "BIGINT"),
        ResultColumn::new("B", "VARBINARY"),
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
    let all = dbine_driver_phoenix::drivers();
    let d = &all[0];
    assert!(d.supports_cell_value() && d.writes_binary_hex());
    // A generic Avatica server's engine varies: no binary literal.
    assert!(all[1].supports_cell_value() && !all[1].writes_binary_hex());
    let up = d
        .update_script_typed(&table("T"), &[load(1, "00FF")], &types())
        .unwrap();
    assert_eq!(
        up,
        r#"UPSERT INTO "DBINE"."T" ("ID", "B") VALUES (1, DECODE('00FF', 'HEX'));"#
    );
    let ins = d
        .insert_script_typed(&table("T"), &types(), &[vec![json!(1), json!("0x00FF")]])
        .unwrap();
    assert_eq!(
        ins,
        r#"UPSERT INTO "DBINE"."T" ("ID", "B") VALUES (1, DECODE('00FF', 'HEX'));"#
    );
}

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_PHOENIX_URL").ok()?).expect("URL");
    let mut c = ConnectionConfig {
        driver: "phoenix".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    };
    if let Ok(s) = std::env::var("DBINE_TEST_PHOENIX_SERIALIZATION") {
        c.options.insert("serialization".into(), s);
    }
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
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_PHOENIX_URL not set; skipping");
        return;
    };
    let d = dbine_driver_phoenix::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    let cleanup = "DROP TABLE IF EXISTS DBINE.CV; DROP TABLE IF EXISTS DBINE.CV_K;";
    run(&mut s, "CREATE SCHEMA IF NOT EXISTS DBINE").await;
    run(&mut s, cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE DBINE.CV (ID BIGINT NOT NULL PRIMARY KEY, B VARBINARY, T VARCHAR);
             CREATE TABLE DBINE.CV_K (K VARCHAR NOT NULL PRIMARY KEY, V VARCHAR);
             UPSERT INTO DBINE.CV VALUES (1, DECODE('{hex}', 'HEX'), '{text}');
             UPSERT INTO DBINE.CV VALUES (2, NULL, 'corto');
             UPSERT INTO DBINE.CV_K VALUES ('a''b\"c\\d;e`]', 'hostil');"
        ),
    )
    .await;
    let req = |t: &str, key: Vec<(String, Value)>, column: &str, max_bytes: u64| CellRequest {
        table: table(t),
        key,
        column: column.into(),
        types: vec![],
        max_bytes,
    };
    let id = |n: i64| vec![("ID".to_string(), json!(n))];
    let v = s.cell_value(&req("CV", id(1), "B", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req("CV", id(1), "B", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s.cell_value(&req("CV", id(1), "T", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s.cell_value(&req("CV", id(1), "T", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(
        !s.cell_value(&req("CV", id(99), "B", 1 << 20))
            .await
            .unwrap()
            .found
    );
    let hostile = vec![("K".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("CV_K", hostile, "V", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));
    let up = d
        .update_script_typed(&table("CV"), &[load(2, &hex)], &types())
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req("CV", id(2), "B", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    run(&mut s, cleanup).await;
}
