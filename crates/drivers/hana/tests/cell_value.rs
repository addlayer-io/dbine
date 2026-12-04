//! The value viewer's read of one cell (`Session::cell_value`) on SAP HANA,
//! against a real server (there's no practical Docker image): a BLOB and an
//! NCLOB read whole up to the viewer's limit and cut past it (the 70,001
//! characters prove the 64 Ki LOB cap lifted), and a file's bytes written
//! into the BLOB by the typed update. The statement it writes is tested in
//! `lib.rs`.
//!
//! ```sh
//! DBINE_TEST_HANA_URL=hana://USER:PASSWORD@host:39041 cargo test -p dbine-driver-hana --test cell_value -- --ignored
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn config(url: &str) -> ConnectionConfig {
    let rest = url
        .strip_prefix("hana://")
        .expect("hana://user:pass@host:port");
    let (rest, tls) = match rest.split_once('?') {
        Some((r, q)) => (r, q.contains("tls")),
        None => (rest, false),
    };
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (host, port) = addr.split_once(':').unwrap();
    ConnectionConfig {
        driver: "hana".into(),
        host: host.into(),
        port: port.trim_end_matches('/').parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        encrypt: tls,
        ..Default::default()
    }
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
    let Ok(url) = std::env::var("DBINE_TEST_HANA_URL") else {
        eprintln!("DBINE_TEST_HANA_URL not set; skipping");
        return;
    };
    let cfg = config(&url);
    let owner = cfg.username.clone().unwrap().to_uppercase();
    let d = dbine_driver_hana::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();
    let mut out = QueryOutcome::default();
    let _ = s.execute("DROP TABLE DBINE_CV", 10, &mut out).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    run(
        &mut s,
        "CREATE COLUMN TABLE DBINE_CV (ID INTEGER PRIMARY KEY, B BLOB, T NCLOB)",
    )
    .await;
    run(
        &mut s,
        &format!("INSERT INTO DBINE_CV VALUES (1, X'{hex}', LPAD('', 70000, 'x') || 'ñ')"),
    )
    .await;
    run(&mut s, "INSERT INTO DBINE_CV VALUES (2, NULL, 'corto')").await;
    let text = format!("{}ñ", "x".repeat(70_000));
    let table = ObjectRef {
        kind: "table".into(),
        schema: Some(owner),
        name: "DBINE_CV".into(),
    };
    let req = |id: i64, column: &str, max_bytes: u64| CellRequest {
        table: table.clone(),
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
    let v = s.cell_value(&req(1, "T", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text));
    let v = s.cell_value(&req(1, "T", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(!s.cell_value(&req(99, "B", 1 << 20)).await.unwrap().found);
    let types = [
        ResultColumn::new("ID", "INTEGER"),
        ResultColumn::new("B", "BLOB"),
    ];
    let up = d
        .update_script_typed(
            &table,
            &[RowChange {
                key: vec![("ID".into(), json!(2))],
                set: vec![("B".into(), json!("0x00FF"))],
                ..Default::default()
            }],
            &types,
        )
        .unwrap();
    run(&mut s, &up).await;
    assert_eq!(
        s.cell_value(&req(2, "B", 1 << 20)).await.unwrap().value,
        json!("0x00FF")
    );
    run(&mut s, "DROP TABLE DBINE_CV").await;
}
