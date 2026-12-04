//! "Cargar desde archivo…" as bytes into an untyped column on a libSQL
//! server (sqld): the grid marks the value, so the script writes a blob
//! whatever the text, an empty file too; typed text (`0x`, an Ethereum
//! address) stays text. Read back with `typeof()`.
//!
//! ```sh
//! DBINE_TEST_LIBSQL_URL=http://localhost:25880 cargo test -p dbine-driver-libsql --test binary_marks -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session};
use serde_json::{json, Value};

const ETH: &str = "0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed";

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    assert!(out.error.is_none(), "{:?}\n---\n{sql}", out.error);
    out
}

fn change(id: i64, v: &str, marked: bool) -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(id))],
        set: vec![("b".into(), json!(v))],
        binary: if marked { vec!["b".into()] } else { Vec::new() },
        ..Default::default()
    }
}

#[tokio::test]
#[ignore]
async fn a_loaded_file_is_a_blob_in_an_untyped_column() {
    let Ok(url) = std::env::var("DBINE_TEST_LIBSQL_URL") else {
        eprintln!("DBINE_TEST_LIBSQL_URL not set; skipping");
        return;
    };
    let mut cfg = ConnectionConfig {
        driver: "libsql".into(),
        host: url,
        ..Default::default()
    };
    if let Ok(t) = std::env::var("DBINE_TEST_LIBSQL_TOKEN") {
        cfg.options.insert("auth_token".into(), t);
    }
    let d = dbine_driver_libsql::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    run(&mut s, "DROP TABLE IF EXISTS dbine_bytes;").await;
    run(
        &mut s,
        "CREATE TABLE dbine_bytes (id INTEGER PRIMARY KEY, b); INSERT INTO dbine_bytes (id) VALUES (1), (2), (3), (4);",
    )
    .await;
    let t = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: "dbine_bytes".into(),
    };
    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", ""),
    ];
    let changes = [
        change(1, "0x", true),
        change(2, "0x", false),
        change(3, ETH, false),
        change(4, "0x00FF", true),
    ];
    let up = d.update_script_typed(&t, &changes, &types).unwrap();
    run(&mut s, &up).await;
    let rows = vec![vec![json!(5), json!("0x")], vec![json!(6), json!("0x")]];
    let ins = d
        .insert_script_binary(&t, &types, &rows, &[vec!["b".into()], Vec::new()])
        .unwrap();
    run(&mut s, &ins).await;
    let out = run(
        &mut s,
        "SELECT id, typeof(b), length(b) FROM dbine_bytes ORDER BY id;",
    )
    .await;
    let got: Vec<Vec<Value>> = out.results[0].rows.clone();
    run(&mut s, "DROP TABLE dbine_bytes;").await;
    assert_eq!(
        got,
        [
            vec![json!(1), json!("blob"), json!(0)],
            vec![json!(2), json!("text"), json!(2)],
            vec![json!(3), json!("text"), json!(42)],
            vec![json!(4), json!("blob"), json!(2)],
            vec![json!(5), json!("blob"), json!(0)],
            vec![json!(6), json!("text"), json!(2)],
        ],
        "{up}\n{ins}"
    );
}
