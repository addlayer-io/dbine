//! The value viewer's read of one cell (`Session::cell_value`) on kdb+,
//! against a real process (`dbine-test-kdb`, see `tests/live.rs`): a byte
//! vector read whole up to the viewer's limit and cut past it, by the row's
//! key, and a key no row has. The q it writes is tested in `edit.rs`.
//!
//! ```sh
//! DBINE_TEST_KDB_URL=127.0.0.1:15000:dbine:dbinepass cargo test -p dbine-driver-kdb --test cell_value -- --ignored
//! ```

use dbine_driver::{CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_KDB_URL").ok()?;
    let mut parts = url.splitn(4, ':');
    let host = parts.next().unwrap_or("127.0.0.1").to_string();
    let port = parts.next().and_then(|p| p.parse().ok()).unwrap_or(5000);
    Some(ConnectionConfig {
        driver: "kdb".into(),
        host,
        port,
        username: parts.next().map(str::to_string),
        password: parts.next().map(str::to_string),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, q: &str) {
    let mut out = QueryOutcome::default();
    s.execute(q, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{q}"));
    assert!(out.error.is_none(), "{:?}", out.error);
}

#[test]
fn reads_cells_but_writes_no_bytes() {
    let d = dbine_driver_kdb::drivers().remove(0);
    assert!(d.supports_cell_value() && !d.writes_binary_hex());
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_KDB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_kdb::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    run(
        &mut s,
        "dbinecv:([] id:1 2; b:(`byte$til 3000 mod 251;0x00); s:(\"corto\";\"otro\"))",
    )
    .await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let req = |id: i64, column: &str, max_bytes: u64| CellRequest {
        table: ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "dbinecv".into(),
        },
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
    assert!(!s.cell_value(&req(99, "b", 1 << 20)).await.unwrap().found);
    run(&mut s, "delete dbinecv from `.").await;
}
