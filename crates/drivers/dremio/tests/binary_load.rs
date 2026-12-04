//! Bytes loaded into a binary column ("Load from file…" puts a whole `0x…`
//! in the cell, the grid's form for bytes): the typed update and insert
//! scripts write it into a `VARBINARY` column as `FROM_HEX('…')`, and
//! against a real Dremio OSS (an Iceberg table in `$scratch`, container and
//! first user as in `integration.rs`) it reads back as those bytes.
//!
//! ```sh
//! DBINE_TEST_DREMIO_URL=http://localhost:25947 \
//!   cargo test -p dbine-driver-dremio --test binary_load -- --include-ignored
//! ```

use dbine_driver::{
    json_bytes, ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const USER: &str = "dbine";
const PASS: &str = "secreto123";

fn driver() -> Arc<dyn Driver> {
    dbine_driver_dremio::drivers().remove(0)
}

fn table() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("$scratch".into()),
        name: "dbine_bin".into(),
    }
}

fn types() -> [ResultColumn; 3] {
    [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "VARBINARY"),
        ResultColumn::new("s", "VARCHAR"),
    ]
}

fn set(id: i64, column: &str, v: Value) -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(id))],
        set: vec![(column.into(), v)],
        ..Default::default()
    }
}

/// The bytes of the script's `FROM_HEX('…')`.
fn literal_bytes(script: &str) -> Vec<u8> {
    let start = script
        .find("FROM_HEX('")
        .unwrap_or_else(|| panic!("no FROM_HEX in {script}"))
        + 10;
    let end = start + script[start..].find('\'').unwrap();
    (start..end)
        .step_by(2)
        .map(|i| u8::from_str_radix(&script[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn whole_hex_writes_a_binary_column() {
    let d = driver();
    assert!(d.writes_binary_hex());
    let bytes: Vec<u8> = (0..=255).collect();
    let cell = json_bytes(&bytes);
    let up = d
        .update_script_typed(&table(), &[set(1, "b", cell.clone())], &types())
        .unwrap();
    assert!(up.contains("\"b\" = FROM_HEX('"), "{up}");
    assert_eq!(literal_bytes(&up), bytes, "{up}");
    let ins = d
        .insert_script_typed(&table(), &types(), &[vec![json!(1), cell, json!("x")]])
        .unwrap();
    assert_eq!(literal_bytes(&ins), bytes, "{ins}");
    assert!(!ins.contains("'0x"), "{ins}");
    // A key that holds bytes finds its row by them too.
    let by_bytes = RowChange {
        key: vec![("b".into(), json!("0x00FF"))],
        set: vec![("s".into(), json!("y"))],
        ..Default::default()
    };
    let up = d
        .update_script_typed(&table(), &[by_bytes], &types())
        .unwrap();
    assert!(up.contains("WHERE \"b\" = FROM_HEX('00FF')"), "{up}");
    // Text that looks like bytes stays text, and a value the grid cut is
    // never written as bytes.
    let up = d
        .update_script_typed(&table(), &[set(1, "s", json!("0x00FF"))], &types())
        .unwrap();
    assert!(up.contains("\"s\" = '0x00FF'"), "{up}");
    let up = d
        .update_script_typed(&table(), &[set(1, "b", json!("0x00…"))], &types())
        .unwrap();
    assert!(up.contains("'0x00…'") && !up.contains("FROM_HEX"), "{up}");
}

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_DREMIO_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "dremio".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(USER.into()),
        password: Some(PASS.into()),
        ..Default::default()
    })
}

/// A fresh Dremio has no users: create the first one (ignored if it exists).
async fn bootstrap(c: &ConnectionConfig) {
    let http = reqwest::Client::new();
    let base = format!("http://{}:{}", c.host, c.port);
    for _ in 0..90 {
        if http
            .get(format!("{base}/apiv2/server_status"))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let _ = http
        .put(format!("{base}/apiv2/bootstrap/firstuser"))
        .header("Authorization", "_dremionull")
        .json(&json!({"userName": USER, "firstName": "DB", "lastName": "Ine", "email": "dbine@example.com", "createdAt": 1700000000000u64, "password": PASS}))
        .send()
        .await;
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    assert!(out.error.is_none(), "{:?}\n---\n{sql}", out.error);
    out
}

#[tokio::test]
#[ignore]
async fn loaded_bytes_read_back() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_DREMIO_URL not set; skipping");
        return;
    };
    bootstrap(&c).await;
    let d = driver();
    let mut s = d.connect(&c, Some("$scratch")).await.unwrap();
    let drop = "DROP TABLE IF EXISTS \"$scratch\".dbine_bin";
    run(&mut s, drop).await;
    run(
        &mut s,
        "CREATE TABLE \"$scratch\".dbine_bin (id INTEGER, b VARBINARY, s VARCHAR)",
    )
    .await;
    let first: Vec<u8> = (0..=255).collect();
    let ins = d
        .insert_script_typed(
            &table(),
            &types(),
            &[vec![json!(1), json_bytes(&first), json!("x")]],
        )
        .unwrap();
    run(&mut s, &ins).await;
    let read = "SELECT b FROM \"$scratch\".dbine_bin WHERE id = 1";
    let out = run(&mut s, read).await;
    assert_eq!(out.results[0].rows[0][0], json_bytes(&first));
    let second = vec![0u8, 0xFF, 0x10];
    let up = d
        .update_script_typed(&table(), &[set(1, "b", json_bytes(&second))], &types())
        .unwrap();
    run(&mut s, &up).await;
    let out = run(&mut s, read).await;
    assert_eq!(out.results[0].rows[0][0], json!("0x00FF10"));
    run(&mut s, drop).await;
}
