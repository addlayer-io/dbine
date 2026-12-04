//! The value viewer's read of one cell (`Session::cell_value`) on the CQL
//! engines: a null key part refused before running, the bytes "Cargar
//! desde archivo…" writes into a blob column, and, against a real server, a
//! blob and a long text read whole up to the viewer's limit and cut past
//! it, a uuid key (its typed literal) and a key with quotes and a
//! backslash. The statement it writes is tested in `ddl.rs`.
//!
//! ```sh
//! DBINE_TEST_SCYLLADB_URL=localhost:25413 cargo test -p dbine-driver-cassandra --test cell_value -- --ignored
//! DBINE_TEST_CASSANDRA_URL=localhost:25402 …   # the same on Cassandra
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowChange,
    Session,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_cassandra::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("dbine_cv".into()),
        name: name.into(),
    }
}

fn types() -> [ResultColumn; 2] {
    [
        ResultColumn::new("id", "int"),
        ResultColumn::new("b", "blob"),
    ]
}

fn load(id: i64, hex: &str) -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(id))],
        set: vec![("b".into(), json!(format!("0x{hex}")))],
        ..Default::default()
    }
}

#[test]
fn whole_hex_writes_a_binary_column() {
    for d in dbine_driver_cassandra::drivers() {
        assert!(
            d.supports_cell_value() && d.writes_binary_hex(),
            "{}",
            d.info().id
        );
    }
    let d = driver("cassandra");
    let up = d
        .update_script_typed(&table("t"), &[load(1, "00FF")], &types())
        .unwrap();
    assert_eq!(
        up.trim(),
        r#"UPDATE dbine_cv.t SET b = fromJson('"0x00FF"') WHERE id = fromJson('1');"#
    );
}

fn cfg(driver: &str, url: &str) -> ConnectionConfig {
    let (host, port) = url.rsplit_once(':').unwrap();
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().unwrap(),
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

async fn check(id: &str, url: &str) {
    let d = driver(id);
    let mut s = d.connect(&cfg(id, url), None).await.unwrap();
    run(&mut s, "DROP KEYSPACE IF EXISTS dbine_cv").await;
    run(
        &mut s,
        "CREATE KEYSPACE dbine_cv WITH replication = {'class': 'NetworkTopologyStrategy', 'replication_factor': 1}",
    )
    .await;
    let hex: String = (0..3000u32).map(|i| format!("{:02x}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        "CREATE TABLE dbine_cv.t (id int PRIMARY KEY, b blob, t text)",
    )
    .await;
    run(
        &mut s,
        "CREATE TABLE dbine_cv.u (id uuid PRIMARY KEY, v text)",
    )
    .await;
    run(
        &mut s,
        "CREATE TABLE dbine_cv.k (k text PRIMARY KEY, v text)",
    )
    .await;
    run(
        &mut s,
        &format!("INSERT INTO dbine_cv.t (id, b, t) VALUES (1, 0x{hex}, '{text}')"),
    )
    .await;
    run(&mut s, "INSERT INTO dbine_cv.t (id, t) VALUES (2, 'corto')").await;
    run(
        &mut s,
        "INSERT INTO dbine_cv.u (id, v) VALUES (5b6962dd-3f90-4c93-8f61-eabfa4a803e2, 'por uuid')",
    )
    .await;
    run(
        &mut s,
        "INSERT INTO dbine_cv.k (k, v) VALUES ('a''b\"c\\d;e`]', 'hostil')",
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
    let upper = hex.to_ascii_uppercase();
    let v = s.cell_value(&req("t", id(1), "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{upper}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req("t", id(1), "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &upper[..200])));
    assert!(v.truncated);
    let v = s.cell_value(&req("t", id(1), "t", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s.cell_value(&req("t", id(1), "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(
        !s.cell_value(&req("t", id(99), "b", 1 << 20))
            .await
            .unwrap()
            .found
    );

    // A uuid key through its typed literal.
    let mut r = req(
        "u",
        vec![("id".into(), json!("5b6962dd-3f90-4c93-8f61-eabfa4a803e2"))],
        "v",
        1 << 20,
    );
    r.types = vec![
        ResultColumn::new("id", "uuid"),
        ResultColumn::new("v", "text"),
    ];
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!((v.value, v.found), (json!("por uuid"), true));

    let hostile = vec![("k".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("k", hostile, "v", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    // A null key part reads nothing (CQL has no IS NULL on a key).
    let null = vec![("id".to_string(), Value::Null)];
    assert!(s.cell_value(&req("t", null, "b", 1 << 20)).await.is_err());

    // A file's bytes loaded into the blob read back as those bytes.
    let up = d
        .update_script_typed(&table("t"), &[load(2, &hex)], &types())
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req("t", id(2), "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{upper}")));

    run(&mut s, "DROP KEYSPACE IF EXISTS dbine_cv").await;
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut_on_scylladb() {
    let Ok(url) = std::env::var("DBINE_TEST_SCYLLADB_URL") else {
        eprintln!("DBINE_TEST_SCYLLADB_URL not set; skipping");
        return;
    };
    check("scylladb", &url).await;
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut_on_cassandra() {
    let Ok(url) = std::env::var("DBINE_TEST_CASSANDRA_URL") else {
        eprintln!("DBINE_TEST_CASSANDRA_URL not set; skipping");
        return;
    };
    check("cassandra", &url).await;
}

/// Review of #310: Cassandra 4's native protocol takes a frame of 16 MiB;
/// a bigger file loaded into a cell is refused before it's sent, naming
/// the limit. ScyllaDB's frames are bigger: it isn't refused there.
#[test]
fn a_load_past_the_frame_is_refused_on_cassandra() {
    let hex = "AB".repeat(9 << 20);
    let d = driver("cassandra");
    for r in [
        d.update_script_typed(&table("t"), &[load(1, &hex)], &types()),
        d.insert_script_typed(
            &table("t"),
            &types(),
            &[vec![json!(1), json!(format!("0x{hex}"))]],
        ),
    ] {
        match r {
            Err(dbine_driver::Error::Unsupported(m)) => assert!(m.contains("16 MiB"), "{m}"),
            other => panic!("{:?}", other.map(|s| s.len())),
        }
    }
    let small = "AB".repeat(4 << 20);
    assert!(d
        .update_script_typed(&table("t"), &[load(1, &small)], &types())
        .is_ok());
    assert!(driver("scylladb")
        .update_script_typed(&table("t"), &[load(1, &hex)], &types())
        .is_ok());
}
