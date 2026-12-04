//! "Cargar desde archivo…" as bytes into a column whose type doesn't say
//! it holds bytes (SQLite's untyped columns): the grid marks the value
//! (`RowChange::binary`, the insert's marks), so the script writes a blob
//! whatever the text, an empty file too; text typed there (`0x`, an
//! Ethereum address) stays text. Against a real SQLite file, read back with
//! `typeof()`.

use dbine_driver::{
    ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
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

/// Every write the grid makes into the untyped column `b`, with the types
/// the result gives (`id` typed or not), then what SQLite stored.
async fn check(d: &dyn Driver, s: &mut Box<dyn Session>, id_type: &str) {
    run(s, "DROP TABLE IF EXISTS dbine_bytes;").await;
    let decl = if id_type.is_empty() {
        "id PRIMARY KEY"
    } else {
        "id INTEGER PRIMARY KEY"
    };
    run(
        s,
        &format!("CREATE TABLE dbine_bytes ({decl}, b); INSERT INTO dbine_bytes (id) VALUES (1), (2), (3), (4);"),
    )
    .await;
    let t = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: "dbine_bytes".into(),
    };
    let types = [ResultColumn::new("id", id_type), ResultColumn::new("b", "")];
    let changes = [
        change(1, "0x", true),
        change(2, "0x", false),
        change(3, ETH, false),
        change(4, "0x00FF", true),
    ];
    // As the app calls it: typed when a type is known, else untyped.
    let up = if id_type.is_empty() {
        d.update_script(&t, &changes).unwrap()
    } else {
        d.update_script_typed(&t, &changes, &types).unwrap()
    };
    run(s, &up).await;
    let rows = vec![vec![json!(5), json!("0x")], vec![json!(6), json!("0x")]];
    let ins = d
        .insert_script_binary(&t, &types, &rows, &[vec!["b".into()], Vec::new()])
        .unwrap();
    run(s, &ins).await;
    let out = run(
        s,
        "SELECT id, typeof(b), length(b) FROM dbine_bytes ORDER BY id;",
    )
    .await;
    let got: Vec<Vec<Value>> = out.results[0].rows.clone();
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
        "id typed {id_type:?}\n{up}\n{ins}"
    );
    run(s, "DROP TABLE dbine_bytes;").await;
}

#[tokio::test]
async fn a_loaded_file_is_a_blob_in_an_untyped_column() {
    let path = std::env::temp_dir().join(format!("dbine-bytes-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_sqlite::drivers().remove(0);
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.to_string_lossy().into(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    for id_type in ["INTEGER", ""] {
        check(d.as_ref(), &mut s, id_type).await;
    }
    drop(s);
    let _ = std::fs::remove_file(&path);
}
