//! The value viewer's read of one value (`Session::cell_value`) on Redis,
//! against a real server: a hash field's binary value and a long text read
//! whole up to the viewer's limit and cut past it, a stream entry's field by
//! its id, a field name with quotes and a backslash, a missing field, a
//! list's row (no key of its own: the message names the list's type) and a
//! key that's gone.
//! The command it writes is tested in `ddl.rs`.
//!
//! ```sh
//! DBINE_TEST_REDIS_URL=redis://localhost:25400 cargo test -p dbine-driver-redis --test cell_value -- --ignored
//! ```

use dbine_driver::{kinds, CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

fn cfg(url: &str) -> ConnectionConfig {
    let rest = url.trim_start_matches("redis://");
    let (host, port) = rest.split_once(':').unwrap_or((rest, "6379"));
    ConnectionConfig {
        driver: "redis".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().unwrap(),
        ..Default::default()
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    s.execute(text, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &text[..text.len().min(300)]));
    assert!(out.error.is_none(), "{:?}", out.error);
}

fn req(key: &str, row_key: (&str, &str), column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: ObjectRef {
            kind: kinds::KEY.into(),
            schema: None,
            name: key.into(),
        },
        key: vec![(row_key.0.into(), json!(row_key.1))],
        column: column.into(),
        types: vec![],
        max_bytes,
    }
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_REDIS_URL") else {
        eprintln!("DBINE_TEST_REDIS_URL not set; skipping");
        return;
    };
    let d = dbine_driver_redis::drivers().remove(0);
    let mut s = d.connect(&cfg(&url), None).await.unwrap();
    run(&mut s, "DEL dbine:cv dbine:cvs dbine:cvl").await;
    // 3000 bytes that aren't UTF-8 (0xFF first), written as escapes.
    let bytes: Vec<u8> = (0..3000u32)
        .map(|i| if i == 0 { 0xFF } else { (i % 251) as u8 })
        .collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    let escaped: String = bytes.iter().map(|b| format!("\\x{b:02x}")).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    let field = "a b\"c\\d;e";
    run(
        &mut s,
        &format!("HSET dbine:cv bin \"{escaped}\" t {text} \"a b\\\"c\\\\d;e\" hostil"),
    )
    .await;
    run(&mut s, &format!("XADD dbine:cvs 1-1 b \"{escaped}\"")).await;

    let v = s
        .cell_value(&req("dbine:cv", ("field", "bin"), "value", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req("dbine:cv", ("field", "bin"), "value", 100))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s
        .cell_value(&req("dbine:cv", ("field", "t"), "value", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s
        .cell_value(&req("dbine:cv", ("field", "t"), "value", 10))
        .await
        .unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req("dbine:cv", ("field", field), "value", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));
    let v = s
        .cell_value(&req("dbine:cv", ("field", "no está"), "value", 1 << 20))
        .await
        .unwrap();
    assert!(!v.found && v.value.is_null());

    let v = s
        .cell_value(&req("dbine:cvs", ("id", "1-1"), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(
        !s.cell_value(&req("dbine:cvs", ("id", "9-9"), "b", 1 << 20))
            .await
            .unwrap()
            .found
    );

    // A list's rows have no key of their own: the message names the type as
    // the server does; a key that's gone is not found.
    run(&mut s, "RPUSH dbine:cvl x").await;
    match s
        .cell_value(&req("dbine:cvl", ("value", "x"), "value", 1 << 20))
        .await
    {
        Err(dbine_driver::Error::Unsupported(m)) => {
            assert!(m.starts_with("en un list de Redis"), "{m}")
        }
        other => panic!("{other:?}"),
    }
    assert!(
        !s.cell_value(&req("dbine:cv-gone", ("value", "x"), "value", 1 << 20))
            .await
            .unwrap()
            .found
    );

    run(&mut s, "DEL dbine:cv dbine:cvs dbine:cvl").await;
}
