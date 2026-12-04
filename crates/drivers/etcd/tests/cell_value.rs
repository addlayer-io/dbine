//! The value viewer's read of one key (`Session::cell_value`) on etcd,
//! against a real server: a long value read whole up to the viewer's limit
//! and cut past it, a key with a space, quotes and a backslash, and a
//! missing key. The command it writes is tested in `lib.rs`.
//!
//! ```sh
//! docker run -d --name dbine-test-etcd -p 25379:2379 quay.io/coreos/etcd:v3.5.17 etcd \
//!   --advertise-client-urls http://0.0.0.0:2379 --listen-client-urls http://0.0.0.0:2379
//! DBINE_TEST_ETCD_URL=http://localhost:25379 cargo test -p dbine-driver-etcd --test cell_value -- --ignored
//! ```

use dbine_driver::{kinds, CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_ETCD_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "etcd".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, text: &str) {
    let mut out = QueryOutcome::default();
    s.execute(text, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &text[..text.len().min(300)]));
    assert!(out.error.is_none(), "{:?}", out.error);
}

fn req(key: &str, column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: ObjectRef {
            kind: kinds::KEY.into(),
            schema: None,
            name: "/dbine_cv/".into(),
        },
        key: vec![("key".into(), json!(key))],
        column: column.into(),
        types: vec![],
        max_bytes,
    }
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_ETCD_URL not set; skipping");
        return;
    };
    let d = dbine_driver_etcd::drivers().remove(0);
    assert!(d.supports_cell_value() && !d.writes_binary_hex());
    let mut s = d.connect(&c, None).await.unwrap();
    run(&mut s, "del /dbine_cv/ --prefix").await;
    let text = format!("{}ñ", "x".repeat(70_000));
    run(&mut s, &format!("put /dbine_cv/t {text}")).await;
    run(&mut s, "put \"/dbine_cv/a b\\\"c\\\\d;e\" hostil").await;

    let v = s
        .cell_value(&req("/dbine_cv/t", "value", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req("/dbine_cv/t", "value", 10))
        .await
        .unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req("/dbine_cv/a b\"c\\d;e", "value", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));
    assert!(
        !s.cell_value(&req("/dbine_cv/none", "value", 1 << 20))
            .await
            .unwrap()
            .found
    );

    run(&mut s, "del /dbine_cv/ --prefix").await;
}
