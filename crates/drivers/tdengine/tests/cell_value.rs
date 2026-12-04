//! The value viewer's read of one cell (`Session::cell_value`) on TDengine,
//! against a real server (taosAdapter's REST port): a VARBINARY read whole
//! up to the viewer's limit and cut past it, by the row's timestamp, a text
//! with quotes and a backslash, and a file's bytes written by the update
//! script. The statement it writes is tested in `ddl.rs`.
//!
//! ```sh
//! docker run -d --name dbine-test-tdengine -p 25641:6041 tdengine/tdengine
//! DBINE_TEST_TDENGINE_URL=http://localhost:25641 cargo test -p dbine-driver-tdengine --test cell_value -- --ignored
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_TDENGINE_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "tdengine".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("root".into()),
        password: Some("taosdata".into()),
        ..Default::default()
    })
}

fn table() -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("dbine_cv".into()),
        name: "t".into(),
    }
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &sql[..sql.len().min(300)]));
    assert!(out.error.is_none(), "{:?}", out.error);
}

#[test]
fn whole_hex_writes_a_binary_column() {
    let d = dbine_driver_tdengine::drivers().remove(0);
    assert!(d.supports_cell_value() && d.writes_binary_hex());
    let up = d
        .update_script(
            &table(),
            &[RowChange {
                key: vec![("ts".into(), json!("2024-01-01 00:00:00.000"))],
                set: vec![("b".into(), json!("0x00FF"))],
                ..Default::default()
            }],
        )
        .unwrap();
    assert!(up.contains(r"'\x00FF'") && !up.contains("'0x00FF'"), "{up}");
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_TDENGINE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_tdengine::drivers().remove(0);
    let mut s = d.connect(&c, None).await.unwrap();
    run(&mut s, "DROP DATABASE IF EXISTS dbine_cv").await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ \\ ' \" ;", "x".repeat(10_000));
    run(
        &mut s,
        &format!(
            "CREATE DATABASE dbine_cv;
             CREATE TABLE dbine_cv.t (ts TIMESTAMP, b VARBINARY(4000), s VARCHAR(16000));
             INSERT INTO dbine_cv.t VALUES ('2024-01-01 00:00:00.000', '\\x{hex}', '{}') ('2024-01-01 00:00:01.000', NULL, 'corto');",
            text.replace('\\', "\\\\").replace('\'', "''")
        ),
    )
    .await;
    let req = |ts: &str, column: &str, max_bytes: u64| CellRequest {
        table: table(),
        key: vec![("ts".into(), json!(ts))],
        column: column.into(),
        types: vec![],
        max_bytes,
    };
    let first = "2024-01-01 00:00:00.000";
    let v = s.cell_value(&req(first, "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req(first, "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s.cell_value(&req(first, "s", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s.cell_value(&req(first, "s", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(
        !s.cell_value(&req("2020-01-01 00:00:00.000", "b", 1 << 20))
            .await
            .unwrap()
            .found
    );

    // A file's bytes loaded into the VARBINARY read back as those bytes.
    let types = [
        ResultColumn::new("ts", "TIMESTAMP"),
        ResultColumn::new("b", "VARBINARY"),
    ];
    let up = d
        .update_script_typed(
            &table(),
            &[RowChange {
                key: vec![("ts".into(), json!("2024-01-01 00:00:01.000"))],
                set: vec![("b".into(), json!(format!("0x{hex}")))],
                ..Default::default()
            }],
            &types,
        )
        .unwrap();
    run(&mut s, &up).await;
    let v = s
        .cell_value(&req("2024-01-01 00:00:01.000", "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));

    run(&mut s, "DROP DATABASE IF EXISTS dbine_cv").await;
}

/// Review of #310: TDengine takes a statement of about 1 MB; a bigger file
/// loaded into a cell is refused before it's sent, naming the limit.
#[test]
fn a_load_past_the_statement_limit_is_refused() {
    let d = dbine_driver_tdengine::drivers().remove(0);
    let change = |n: usize| RowChange {
        key: vec![("ts".into(), json!("2024-01-01 00:00:00.000"))],
        set: vec![("b".into(), json!(format!("0x{}", "AB".repeat(n))))],
        ..Default::default()
    };
    match d.update_script(&table(), &[change(600_000)]) {
        Err(dbine_driver::Error::Unsupported(m)) => assert!(m.contains("1 MB"), "{m}"),
        other => panic!("{:?}", other.map(|s| s.len())),
    }
    let row = vec![
        json!("2024-01-01 00:00:00.000"),
        json!(format!("0x{}", "AB".repeat(600_000))),
    ];
    assert!(d
        .insert_script(&table(), &["ts".into(), "b".into()], &[row])
        .is_err());
    assert!(d.update_script(&table(), &[change(400_000)]).is_ok());
}
