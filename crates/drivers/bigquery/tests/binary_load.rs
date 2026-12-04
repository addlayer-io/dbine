//! Bytes loaded into a binary column ("Load from file…" puts a whole `0x…`
//! in the cell, the grid's form for bytes): the typed update and insert
//! scripts write it into a `BYTES` column as `FROM_HEX('…')`, and against
//! the emulator it reads back as those bytes.
//!
//! ```sh
//! docker run -d --name dbine-test-bigquery -p 25302:9050 ghcr.io/goccy/bigquery-emulator --project=test --dataset=ds1
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 \
//!   cargo test -p dbine-driver-bigquery --test binary_load -- --include-ignored
//! ```

use dbine_driver::{
    json_bytes, ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_bigquery::drivers().pop().unwrap()
}

fn table() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("ds1".into()),
        name: "dbine_bin".into(),
    }
}

fn types() -> [ResultColumn; 3] {
    [
        ResultColumn::new("id", "INT64"),
        ResultColumn::new("b", "BYTES"),
        ResultColumn::new("s", "STRING"),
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
    assert!(up.contains("`b` = FROM_HEX('"), "{up}");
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
    assert!(up.contains("WHERE `b` = FROM_HEX('00FF')"), "{up}");
    // Text that looks like bytes stays text, and a value the grid cut is
    // never written as bytes.
    let up = d
        .update_script_typed(&table(), &[set(1, "s", json!("0x00FF"))], &types())
        .unwrap();
    assert!(up.contains("`s` = '0x00FF'"), "{up}");
    let up = d
        .update_script_typed(&table(), &[set(1, "b", json!("0x00…"))], &types())
        .unwrap();
    assert!(up.contains("'0x00…'") && !up.contains("FROM_HEX"), "{up}");
}

async fn open() -> Option<Box<dyn Session>> {
    let url = std::env::var("DBINE_TEST_BIGQUERY_URL").ok()?;
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    Some(driver().connect(&c, Some("ds1")).await.unwrap())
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
    let Some(mut s) = open().await else {
        eprintln!("DBINE_TEST_BIGQUERY_URL not set; skipping");
        return;
    };
    let d = driver();
    let drop = "DROP TABLE IF EXISTS ds1.dbine_bin";
    // Leftovers of an interrupted run.
    let _ = s.execute(drop, 10, &mut QueryOutcome::default()).await;
    run(
        &mut s,
        "CREATE TABLE ds1.dbine_bin (id INT64, b BYTES, s STRING)",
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
    let read = "SELECT b FROM ds1.dbine_bin WHERE id = 1";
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

/// Review of #310: BigQuery takes a query of about 1 MB; a bigger file
/// loaded into a cell is refused before it's sent, naming the limit.
#[test]
fn a_load_past_the_query_limit_is_refused() {
    let d = driver();
    let big = json!(format!("0x{}", "AB".repeat(600_000)));
    for r in [
        d.update_script_typed(&table(), &[set(1, "b", big.clone())], &types()),
        d.insert_script_typed(&table(), &types(), &[vec![json!(1), big, json!("x")]]),
    ] {
        match r {
            Err(dbine_driver::Error::Unsupported(m)) => assert!(m.contains("1 MB"), "{m}"),
            other => panic!("{:?}", other.map(|s| s.len())),
        }
    }
    let small = json!(format!("0x{}", "AB".repeat(400_000)));
    assert!(d
        .update_script_typed(&table(), &[set(1, "b", small)], &types())
        .is_ok());
}
