//! The value viewer's read of one cell (`Session::cell_value`) on Aurora
//! DSQL's wire and catalog code, against a plain PostgreSQL (DSQL has no
//! emulator; see tests/integration.rs): a bytea and a long text read whole
//! up to the viewer's limit and cut past it, a key with quotes and a
//! backslash, a bytea key, and a file's bytes loaded into the bytea.
//!
//! ```sh
//! docker run -d --name dbine-test-dsqlpg -e POSTGRES_PASSWORD=dbine -p 25301:5432 postgres:16
//! DBINE_TEST_DSQL_URL=localhost:25301 cargo test -p dbine-driver-dsql --test cell_value -- --ignored
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("public".into()),
        name: name.into(),
    }
}

fn req(t: &str, key: Vec<(String, Value)>, column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: table(t),
        key,
        column: column.into(),
        types: vec![],
        max_bytes,
    }
}

fn id(n: i64) -> Vec<(String, Value)> {
    vec![("id".into(), json!(n))]
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &sql[..sql.len().min(300)]));
    assert!(
        out.error.is_none(),
        "{:?}\n---\n{}",
        out.error,
        &sql[..sql.len().min(300)]
    );
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_DSQL_URL") else {
        eprintln!("DBINE_TEST_DSQL_URL not set; skipping");
        return;
    };
    let (host, port) = url.split_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: "dsql".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some("postgres".into()),
        ..Default::default()
    };
    let mut s = dbine_driver_dsql::connect_with_password(&cfg, "dbine")
        .await
        .unwrap();
    let cleanup = "DROP TABLE IF EXISTS dbine_cv; DROP TABLE IF EXISTS dbine_cv_k; DROP TABLE IF EXISTS dbine_cv_bk;";
    run(&mut s, cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02x}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbine_cv (id int PRIMARY KEY, b bytea, t text);
             INSERT INTO dbine_cv VALUES (1, '\\x{hex}', '{text}'), (2, NULL, 'corto');
             CREATE TABLE dbine_cv_k (k text PRIMARY KEY, v text);
             INSERT INTO dbine_cv_k VALUES ('a''b\"c\\d;e`]', 'hostil');
             CREATE TABLE dbine_cv_bk (id bytea PRIMARY KEY, v text);
             INSERT INTO dbine_cv_bk VALUES ('\\x0a0b', 'por bytes');"
        ),
    )
    .await;
    let upper = hex.to_ascii_uppercase();

    let v = s
        .cell_value(&req("dbine_cv", id(1), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{upper}")));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", id(1), "b", 100))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &upper[..200])));
    assert!(v.found && v.truncated);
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
    let v = s
        .cell_value(&req("dbine_cv", id(99), "b", 1 << 20))
        .await
        .unwrap();
    assert!(!v.found && v.value.is_null());

    // Quotes, a backslash and a semicolon in the key's value.
    let hostile = vec![("k".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("dbine_cv_k", hostile, "v", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    // A bytea key, as the grid gives it (`0x…`), matched by its bytes.
    let mut r = req(
        "dbine_cv_bk",
        vec![("id".into(), json!("0x0A0B"))],
        "v",
        1 << 20,
    );
    r.types = vec![
        ResultColumn::new("id", "bytea"),
        ResultColumn::new("v", "text"),
    ];
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!((v.value, v.found), (json!("por bytes"), true));

    // A file's bytes loaded into the bytea read back as those bytes.
    let d = dbine_driver_dsql::drivers().remove(0);
    let types = [
        ResultColumn::new("id", "int4"),
        ResultColumn::new("b", "bytea"),
    ];
    let up = d
        .update_script_typed(
            &table("dbine_cv"),
            &[RowChange {
                key: id(2),
                set: vec![("b".into(), json!(format!("0x{upper}")))],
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
    assert_eq!(v.value, Value::String(format!("0x{upper}")));

    run(&mut s, cleanup).await;
}
