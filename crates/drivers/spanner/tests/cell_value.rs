//! The value viewer's read of one cell (`Session::cell_value`) on Cloud
//! Spanner, against the emulator's REST gateway: a BYTES and a long STRING
//! read whole up to the viewer's limit and cut past it, a key with quotes
//! and a backslash, and a file's bytes loaded into the BYTES column.
//!
//! ```sh
//! docker run -d --name dbine-test-spanner -p 25303:9020 gcr.io/cloud-spanner-emulator/emulator
//! DBINE_TEST_SPANNER_URL=http://localhost:25303 cargo test -p dbine-driver-spanner --test cell_value -- --ignored
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: name.into(),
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
    let Ok(url) = std::env::var("DBINE_TEST_SPANNER_URL") else {
        eprintln!("DBINE_TEST_SPANNER_URL not set; skipping");
        return;
    };
    let http = reqwest::Client::new();
    let _ = http
        .post(format!("{url}/v1/projects/test/instances"))
        .json(&json!({ "instanceId": "i1", "instance": { "config": "projects/test/instanceConfigs/emulator-config", "displayName": "i1", "nodeCount": 1 } }))
        .send()
        .await;
    let _ = http
        .post(format!("{url}/v1/projects/test/instances/i1/databases"))
        .json(&json!({ "createStatement": "CREATE DATABASE `db1`" }))
        .send()
        .await;
    let mut cfg = ConnectionConfig {
        driver: "spanner".into(),
        database: "db1".into(),
        ..Default::default()
    };
    for (k, v) in [
        ("project_id", "test"),
        ("instance", "i1"),
        ("endpoint_url", url.as_str()),
    ] {
        cfg.options.insert(k.into(), v.into());
    }
    let d = dbine_driver_spanner::drivers().pop().unwrap();
    let mut s = d.connect(&cfg, None).await.unwrap();
    let mut out = QueryOutcome::default();
    let _ = s
        .execute("DROP TABLE dbine_cv; DROP TABLE dbine_cv_k", 10, &mut out)
        .await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbine_cv (id INT64 NOT NULL, b BYTES(MAX), t STRING(MAX)) PRIMARY KEY (id);
             CREATE TABLE dbine_cv_k (k STRING(40) NOT NULL, v STRING(20)) PRIMARY KEY (k);
             INSERT INTO dbine_cv (id, b, t) VALUES (1, FROM_HEX('{hex}'), '{text}'), (2, NULL, 'corto');
             INSERT INTO dbine_cv_k (k, v) VALUES ('a\\'b\"c\\\\d;e`]', 'hostil')"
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
    let id = |n: i64| vec![("id".to_string(), json!(n))];
    let v = s
        .cell_value(&req("dbine_cv", id(1), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "b", 100))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "t", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(!v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "t", 10))
        .await
        .unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(
        !s.cell_value(&req("dbine_cv", id(99), "b", 1 << 20))
            .await
            .unwrap()
            .found
    );

    let hostile = vec![("k".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("dbine_cv_k", hostile, "v", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    let types = [
        ResultColumn::new("id", "INT64"),
        ResultColumn::new("b", "BYTES(MAX)"),
    ];
    let up = d
        .update_script_typed(
            &table("dbine_cv"),
            &[RowChange {
                key: id(2),
                set: vec![("b".into(), json!(format!("0x{hex}")))],
                ..Default::default()
            }],
            &types,
        )
        .unwrap();
    run(&mut s, &up).await;
    let v = s
        .cell_value(&req("dbine_cv", id(2), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));

    let mut out = QueryOutcome::default();
    let _ = s
        .execute("DROP TABLE dbine_cv; DROP TABLE dbine_cv_k", 10, &mut out)
        .await;
}
