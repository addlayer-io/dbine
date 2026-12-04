//! The value viewer's read of one cell (`Session::cell_value`) on a real
//! SQLite file: a BLOB and a long TEXT read whole up to the viewer's limit
//! and cut past it, a row that's gone, hostile names, and the bytes
//! "Cargar desde archivo…" writes into a BLOB column.

use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
use dbine_driver::sql::Quote;
use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use dbine_driver_sqlite::vector::{scripts::key_literal, Engine};
use serde_json::{json, Value};

/// The injection: every quote and escape character in the table, the
/// column and the key, written as SQLite's update script writes key values.
#[test]
fn cell_sql_is_quoted_and_escaped() {
    let r = hostile_request();
    let (st, pairs) =
        cell_statement(Quote::Double, &table_sql(Quote::Double, &r.table), &r).unwrap();
    assert_eq!(
        st.render(|i| key_literal(Engine::Sqlite, &pairs[i].1)),
        r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
    );
}

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: None,
        name: name.into(),
    }
}

fn blob_change() -> RowChange {
    RowChange {
        key: vec![("id".into(), json!(1))],
        set: vec![("b".into(), json!("0x00FF"))],
        ..Default::default()
    }
}

/// A whole `0x…` value (a loaded file) goes into a BLOB column as its
/// bytes, never as that text.
#[test]
fn whole_hex_writes_a_binary_column() {
    let d = dbine_driver_sqlite::drivers().remove(0);
    assert!(d.writes_binary_hex());
    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "BLOB"),
    ];
    let up = d
        .update_script_typed(&table("dbine_cv"), &[blob_change()], &types)
        .unwrap();
    assert!(
        up.contains("\"b\" = X'00FF'") && !up.contains("'0x00FF'"),
        "{up}"
    );
    let ins = d
        .insert_script_typed(
            &table("dbine_cv"),
            &types,
            &[vec![json!(1), json!("0x00FF")]],
        )
        .unwrap();
    assert!(
        ins.contains("X'00FF'") && !ins.contains("'0x00FF'"),
        "{ins}"
    );
    // A cut value and a TEXT column keep their text.
    let cut = RowChange {
        set: vec![("b".into(), json!("0x00…")), ("t".into(), json!("0x41"))],
        ..blob_change()
    };
    let types = [
        ResultColumn::new("b", "BLOB"),
        ResultColumn::new("t", "TEXT"),
    ];
    let up = d
        .update_script_typed(&table("dbine_cv"), &[cut], &types)
        .unwrap();
    assert!(
        up.contains("\"b\" = '0x00…'") && up.contains("\"t\" = '0x41'"),
        "{up}"
    );
}

fn req(table_name: &str, id: i64, column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: table(table_name),
        key: vec![("id".into(), json!(id))],
        column: column.into(),
        types: vec![],
        max_bytes,
    }
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    assert!(out.error.is_none(), "{:?}\n---\n{sql}", out.error);
}

#[tokio::test]
async fn cell_value_reads_whole_and_cut() {
    let path = std::env::temp_dir().join(format!("dbine-cv-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_sqlite::drivers().remove(0);
    assert!(d.supports_cell_value());
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.to_string_lossy().into(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    let cleanup = r#"DROP TABLE IF EXISTS dbine_cv; DROP TABLE IF EXISTS "t'""x";"#;
    run(&mut s, cleanup).await;
    let bytes: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbine_cv (id INTEGER PRIMARY KEY, b BLOB, t TEXT);
             INSERT INTO dbine_cv VALUES (1, X'{hex}', '{text}'), (2, NULL, 'corto');"
        ),
    )
    .await;

    // Whole: the grid's 1 KiB cut is lifted on the driver's blocking
    // thread (the value scope crossed to it).
    let v = s
        .cell_value(&req("dbine_cv", 1, "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    // Past the limit: cut at its bytes, marked.
    let v = s.cell_value(&req("dbine_cv", 1, "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.found && v.truncated);
    let v = s
        .cell_value(&req("dbine_cv", 1, "t", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert_eq!(text.chars().count(), 70_001);
    assert!(!v.truncated);
    let v = s.cell_value(&req("dbine_cv", 1, "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req("dbine_cv", 2, "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (Value::Null, true));
    // A row that's gone.
    let v = s
        .cell_value(&req("dbine_cv", 99, "b", 1 << 20))
        .await
        .unwrap();
    assert!(!v.found && v.value.is_null());

    // The loaded bytes, written by the typed update script, read back.
    let types = [
        ResultColumn::new("id", "INTEGER"),
        ResultColumn::new("b", "BLOB"),
    ];
    let up = d
        .update_script_typed(&table("dbine_cv"), &[blob_change()], &types)
        .unwrap();
    run(&mut s, &up).await;
    let v = s
        .cell_value(&req("dbine_cv", 1, "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, json!("0x00FF"));

    // Hostile names, on the server.
    run(
        &mut s,
        r#"CREATE TABLE "t'""x" ("id" INTEGER PRIMARY KEY, "c""y" TEXT);
           INSERT INTO "t'""x" VALUES (1, 'it''s');"#,
    )
    .await;
    let v = s
        .cell_value(&req("t'\"x", 1, "c\"y", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("it's"), true));
    let r = CellRequest {
        key: vec![("id".into(), json!("1' OR '1'='1"))],
        ..req("t'\"x", 1, "c\"y", 1 << 20)
    };
    assert!(!s.cell_value(&r).await.unwrap().found);

    run(&mut s, cleanup).await;
    drop(s);
    let _ = std::fs::remove_file(&path);
}

/// Review of #310: `X'…'` only went into a column whose declared type says
/// BLOB, so a file loaded into an untyped or a `BINARY(16)` column was
/// stored as its `'0x…'` text. A whole `0x…` is bytes in any column but a
/// text one (SQLite's TEXT affinity: CHAR, CLOB or TEXT), in the `SET`,
/// the INSERT and the key, and a key that holds bytes finds its row.
#[test]
fn bytes_go_as_blob_literals_unless_the_column_is_text() {
    let d = dbine_driver_sqlite::drivers().remove(0);
    let types = [
        ResultColumn::new("k", "BINARY(16)"),
        ResultColumn::new("u", ""),
        ResultColumn::new("t", "TEXT"),
        ResultColumn::new("vc", "VARCHAR(10)"),
        ResultColumn::new("n", "NUMERIC"),
    ];
    let key = "0x00112233445566778899AABBCCDDEEFF";
    let change = RowChange {
        key: vec![("k".into(), json!(key))],
        set: vec![
            ("u".into(), json!("0x89504E47")),
            ("t".into(), json!("0x41")),
            ("vc".into(), json!("0x42")),
            ("n".into(), json!("0x")),
        ],
        ..Default::default()
    };
    assert_eq!(
        d.update_script_typed(&table("w"), &[change], &types)
            .unwrap(),
        "UPDATE \"w\" SET \"u\" = X'89504E47', \"t\" = '0x41', \"vc\" = '0x42', \"n\" = '0x' \
         WHERE \"k\" = X'00112233445566778899AABBCCDDEEFF';"
    );
    let ins = d
        .insert_script_typed(
            &table("w"),
            &types,
            &[vec![
                json!(key),
                json!("0x89504E47"),
                json!("0x41"),
                json!("0x42"),
                json!("0x"),
            ]],
        )
        .unwrap();
    assert!(
        ins.contains("(X'00112233445566778899AABBCCDDEEFF', X'89504E47', '0x41', '0x42', '0x')"),
        "{ins}"
    );
}

/// Review of #310, second round: a column whose type doesn't say it holds
/// bytes (untyped, NUMERIC) took any `0x…` as bytes, so an Ethereum address
/// stored as text (`0x5aaeb605…`) was written back as a blob when edited
/// and, as a key, matched nothing. There only the grid's own form for bytes
/// counts, as the web writes it (`0x` and uppercase hex pairs, at least
/// one); a BLOB or BINARY column takes any case.
#[test]
fn hex_looking_text_stays_text_outside_binary_columns() {
    let d = dbine_driver_sqlite::drivers().remove(0);
    let types = [
        ResultColumn::new("a", ""),
        ResultColumn::new("m", ""),
        ResultColumn::new("n", "NUMERIC"),
        ResultColumn::new("b", "BLOB"),
        ResultColumn::new("k", "BINARY(16)"),
        ResultColumn::new("f", ""),
    ];
    let address = "0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed";
    let change = RowChange {
        key: vec![("a".into(), json!(address))],
        set: vec![
            (
                "m".into(),
                json!("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"),
            ),
            ("n".into(), json!("0xab")),
            ("b".into(), json!("0xab")),
            ("k".into(), json!("0x00ff")),
            ("f".into(), json!("0x89504E47")),
        ],
        ..Default::default()
    };
    assert_eq!(
        d.update_script_typed(&table("e"), &[change], &types)
            .unwrap(),
        "UPDATE \"e\" SET \"m\" = '0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed', \"n\" = '0xab', \
         \"b\" = X'ab', \"k\" = X'00ff', \"f\" = X'89504E47' \
         WHERE \"a\" = '0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed';"
    );
}

/// The same on a real file: the address in an untyped column stays text,
/// edited and as the key the viewer and the UPDATE find the row by, while
/// a file loaded into an untyped column (the grid's form) is still bytes.
#[tokio::test]
async fn an_ethereum_address_in_an_untyped_column_stays_text() {
    let path = std::env::temp_dir().join(format!("dbine-cv-eth-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_sqlite::drivers().remove(0);
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.to_string_lossy().into(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    let address = "0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed";
    run(
        &mut s,
        &format!(
            "CREATE TABLE e (a PRIMARY KEY, v, w); INSERT INTO e VALUES ('{address}', 'x', NULL);"
        ),
    )
    .await;
    let mut out = QueryOutcome::default();
    s.execute("SELECT * FROM e", 10, &mut out).await.unwrap();
    let types = out.results[0].columns.clone();
    let key = vec![("a".to_string(), json!(address))];
    let read = |column: &str| CellRequest {
        table: table("e"),
        key: key.clone(),
        column: column.into(),
        types: types.clone(),
        max_bytes: 1 << 20,
    };
    let v = s.cell_value(&read("v")).await.unwrap();
    assert_eq!((v.value, v.found), (json!("x"), true));
    let checksummed = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
    let change = RowChange {
        key: key.clone(),
        set: vec![
            ("v".into(), json!("0x89504E47")),
            ("w".into(), json!(checksummed)),
        ],
        ..Default::default()
    };
    let up = d
        .update_script_typed(&table("e"), &[change], &types)
        .unwrap();
    run(&mut s, &up).await;
    let mut out = QueryOutcome::default();
    s.execute(
        "SELECT typeof(a), typeof(v), typeof(w) FROM e",
        10,
        &mut out,
    )
    .await
    .unwrap();
    assert_eq!(
        out.results[0].rows,
        vec![vec![json!("text"), json!("blob"), json!("text")]],
        "{up}"
    );
    let v = s.cell_value(&read("w")).await.unwrap();
    assert_eq!((v.value, v.found), (json!(checksummed), true));
    drop(s);
    let _ = std::fs::remove_file(&path);
}

/// The same on a real file, with the result's own types: the bytes are
/// stored as a blob in the untyped and the BINARY(16) column, the hex text
/// stays text in the TEXT one, and a BINARY(16) key is read by its bytes.
#[tokio::test]
async fn bytes_round_trip_in_untyped_and_binary_columns() {
    let path = std::env::temp_dir().join(format!("dbine-cv-bin-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_sqlite::drivers().remove(0);
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.to_string_lossy().into(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    run(
        &mut s,
        "CREATE TABLE w (k BINARY(16) PRIMARY KEY, u, b16 BINARY(16), t TEXT);
         INSERT INTO w VALUES (X'00112233445566778899AABBCCDDEEFF', NULL, NULL, 'x');",
    )
    .await;
    let mut out = QueryOutcome::default();
    s.execute("SELECT * FROM w", 10, &mut out).await.unwrap();
    let types = out.results[0].columns.clone();
    let key = vec![("k".to_string(), json!("0x00112233445566778899AABBCCDDEEFF"))];
    let png = "0x89504E470D0A1A0A";
    let change = RowChange {
        key: key.clone(),
        set: vec![
            ("u".into(), json!(png)),
            ("b16".into(), json!("0x0102030405060708090A0B0C0D0E0F10")),
            ("t".into(), json!("0x41")),
        ],
        ..Default::default()
    };
    let up = d
        .update_script_typed(&table("w"), &[change], &types)
        .unwrap();
    run(&mut s, &up).await;
    let mut out = QueryOutcome::default();
    s.execute(
        "SELECT typeof(u), typeof(b16), typeof(t) FROM w",
        10,
        &mut out,
    )
    .await
    .unwrap();
    assert_eq!(
        out.results[0].rows,
        vec![vec![json!("blob"), json!("blob"), json!("text")]],
        "{up}"
    );
    for (column, want) in [
        ("u", json!(png)),
        ("b16", json!("0x0102030405060708090A0B0C0D0E0F10")),
        ("t", json!("0x41")),
    ] {
        let r = CellRequest {
            table: table("w"),
            key: key.clone(),
            column: column.into(),
            types: types.clone(),
            max_bytes: 1 << 20,
        };
        let v = s.cell_value(&r).await.unwrap();
        assert_eq!((v.value, v.found), (want, true), "{column}");
    }
    drop(s);
    let _ = std::fs::remove_file(&path);
}
