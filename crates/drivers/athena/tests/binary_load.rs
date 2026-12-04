//! Bytes loaded into a binary column ("Load from file…" puts a whole `0x…`
//! in the cell, the grid's form for bytes): Athena, whose DML runs on
//! Trino, writes it as `X'…'` in the typed update and insert scripts, and
//! those are the bytes the grid gave.

use dbine_driver::{json_bytes, ObjectRef, ResultColumn, RowChange};
use serde_json::{json, Value};

fn table() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("s".into()),
        name: "t".into(),
    }
}

fn types() -> [ResultColumn; 2] {
    [
        ResultColumn::new("id", "integer"),
        ResultColumn::new("b", "varbinary"),
    ]
}

fn set(v: Value) -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(1))],
        set: vec![("b".into(), v)],
        ..Default::default()
    }
}

/// The bytes of the script's `X'…'` literal.
fn literal_bytes(script: &str) -> Vec<u8> {
    let start = script
        .find("X'")
        .unwrap_or_else(|| panic!("no X'' in {script}"))
        + 2;
    let end = start + script[start..].find('\'').unwrap();
    (start..end)
        .step_by(2)
        .map(|i| u8::from_str_radix(&script[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn whole_hex_writes_a_binary_column() {
    let bytes: Vec<u8> = (0..=255).collect();
    let cell = json_bytes(&bytes);
    for d in dbine_driver_athena::drivers() {
        let id = d.info().id;
        assert!(d.writes_binary_hex(), "{id}");
        let up = d
            .update_script_typed(&table(), &[set(cell.clone())], &types())
            .unwrap();
        assert_eq!(literal_bytes(&up), bytes, "{id}: {up}");
        assert!(!up.contains("'0x"), "{id}: {up}");
        let ins = d
            .insert_script_typed(&table(), &types(), &[vec![json!(1), cell.clone()]])
            .unwrap();
        assert_eq!(literal_bytes(&ins), bytes, "{id}: {ins}");
        // A value the grid cut is never written as bytes.
        let up = d
            .update_script_typed(&table(), &[set(json!("0x00…"))], &types())
            .unwrap();
        assert!(up.contains("'0x00…'"), "{id}: {up}");
    }
}
