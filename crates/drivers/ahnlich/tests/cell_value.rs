//! The value viewer's read of one entry's value (`Session::cell_value`) on
//! Ahnlich DB, against a real server: an image metadata value read whole up
//! to the viewer's limit and cut past it (`GETKEY` by the entry's vector), a
//! vector no entry has, and a file's bytes written into the image field.
//! The command it writes is tested in `edit.rs` (and the AI store's in
//! `ai/edit.rs`).
//!
//! ```sh
//! DBINE_TEST_AHNLICH_URL=127.0.0.1:25080 cargo test -p dbine-driver-ahnlich --test cell_value -- --ignored
//! ```

use dbine_driver::{
    kinds, CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich".into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

fn store() -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: Some("public".into()),
        name: "dbine_cv".into(),
    }
}

fn types() -> [ResultColumn; 3] {
    [
        ResultColumn::new("key", "vector(2)"),
        ResultColumn::new("img", "image"),
        ResultColumn::new("t", "string"),
    ]
}

fn load() -> RowChange {
    RowChange {
        key: vec![("key".into(), json!([0.1, 0.2]))],
        set: vec![("img".into(), json!("0x00FF"))],
        row: vec![
            ("key".into(), json!([0.1, 0.2])),
            ("img".into(), json!("0x01")),
            ("t".into(), json!("corto")),
        ],
        ..Default::default()
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<(), String> {
    let mut out = QueryOutcome::default();
    s.execute(text, 10, &mut out)
        .await
        .map_err(|e| e.to_string())?;
    match out.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[test]
fn whole_hex_writes_a_binary_column() {
    for d in dbine_driver_ahnlich::drivers() {
        assert!(
            d.supports_cell_value() && d.writes_binary_hex(),
            "{}",
            d.info().id
        );
    }
    let d = dbine_driver_ahnlich::drivers().remove(0);
    let up = d
        .update_script_typed(&store(), &[load()], &types())
        .unwrap();
    assert!(up.contains("img: /x00ff"), "{up}");
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_URL not set; skipping");
        return;
    };
    let d = dbine_driver_ahnlich::drivers().remove(0);
    let mut s = d.connect(&cfg(&url), None).await.unwrap();
    let _ = run(&mut s, "DROPSTORE dbine_cv").await;
    let hex: String = (0..3000u32).map(|i| format!("{:02x}", i % 251)).collect();
    run(&mut s, "CREATESTORE dbine_cv DIMENSION 2")
        .await
        .unwrap();
    run(
        &mut s,
        &format!("SET (([0.1, 0.2], {{img: /x{hex}, t: corto}})) IN dbine_cv"),
    )
    .await
    .unwrap();
    let req = |key: Value, column: &str, max_bytes: u64| CellRequest {
        table: store(),
        key: vec![("key".into(), key)],
        column: column.into(),
        types: vec![],
        max_bytes,
    };
    let upper = hex.to_ascii_uppercase();
    let v = s
        .cell_value(&req(json!([0.1, 0.2]), "img", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{upper}")));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req(json!([0.1, 0.2]), "img", 100))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &upper[..200])));
    assert!(v.truncated);
    let v = s.cell_value(&req(json!([0.1, 0.2]), "t", 3)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("cor"), true));
    let v = s
        .cell_value(&req(json!([0.9, 0.9]), "img", 1 << 20))
        .await
        .unwrap();
    assert!(!v.found);

    // A file's bytes loaded into the image field read back as those bytes.
    let up = d
        .update_script_typed(&store(), &[load()], &types())
        .unwrap();
    run(&mut s, &up).await.unwrap();
    let v = s
        .cell_value(&req(json!([0.1, 0.2]), "img", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, json!("0x00FF"));

    let _ = run(&mut s, "DROPSTORE dbine_cv").await;
}
