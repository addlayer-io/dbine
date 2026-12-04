//! The value viewer's read of one cell (`Session::cell_value`) on
//! Firebird, against a real server: a binary BLOB and a text BLOB read
//! whole up to the viewer's limit and cut past it (the limit reaches the
//! connection's thread), and a key with quotes and a backslash.
//!
//! ```sh
//! DBINE_TEST_FIREBIRD_URL=firebird://dbine:dbine@localhost:25602//var/lib/firebird/data/test.fdb \
//!   cargo test -p dbine-driver-firebird --test cell_value -- --ignored --nocapture
//! ```

use dbine_driver::{CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

fn config(url: &str) -> ConnectionConfig {
    let rest = url
        .strip_prefix("firebird://")
        .expect("firebird://user:pass@host:port/path");
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (hostport, path) = addr.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    ConnectionConfig {
        driver: "firebird".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        database: path.into(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    }
}

fn req(t: &str, key: Vec<(String, Value)>, column: &str, max_bytes: u64) -> CellRequest {
    CellRequest {
        table: ObjectRef {
            kind: "table".into(),
            schema: None,
            name: t.into(),
        },
        key,
        column: column.into(),
        types: vec![],
        max_bytes,
    }
}

fn id(n: i64) -> Vec<(String, Value)> {
    vec![("ID".into(), json!(n))]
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

const DROP: &str = "EXECUTE BLOCK AS BEGIN
  IF (EXISTS (SELECT 1 FROM RDB$RELATIONS WHERE RDB$RELATION_NAME = 'DBINE_CV')) THEN EXECUTE STATEMENT 'DROP TABLE DBINE_CV';
  IF (EXISTS (SELECT 1 FROM RDB$RELATIONS WHERE RDB$RELATION_NAME = 'DBINE_CV_K')) THEN EXECUTE STATEMENT 'DROP TABLE DBINE_CV_K';
END";

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_FIREBIRD_URL") else {
        eprintln!("DBINE_TEST_FIREBIRD_URL not set; skipping");
        return;
    };
    let d = dbine_driver_firebird::drivers().remove(0);
    let mut s = d.connect(&config(&url), None).await.expect("connect");
    run(&mut s, DROP).await;
    run(
        &mut s,
        "CREATE TABLE DBINE_CV (ID INTEGER NOT NULL PRIMARY KEY, B BLOB SUB_TYPE BINARY, T BLOB SUB_TYPE TEXT CHARACTER SET UTF8)",
    )
    .await;
    run(
        &mut s,
        "CREATE TABLE DBINE_CV_K (K VARCHAR(40) NOT NULL PRIMARY KEY, V VARCHAR(20))",
    )
    .await;
    // The values built on the server: a BLOB of 3000 bytes (i % 251) and a
    // text of 70,000 'x' and an 'ñ'.
    run(
        &mut s,
        "EXECUTE BLOCK AS
           DECLARE b BLOB SUB_TYPE BINARY = '';
           DECLARE t BLOB SUB_TYPE TEXT CHARACTER SET UTF8 = '';
           DECLARE i INTEGER = 0;
         BEGIN
           b = CAST('' AS BLOB SUB_TYPE BINARY);
           WHILE (i < 3000) DO BEGIN
             b = b || ASCII_CHAR(MOD(i, 251));
             i = i + 1;
           END
           i = 0;
           WHILE (i < 70) DO BEGIN
             t = t || LPAD('', 1000, 'x');
             i = i + 1;
           END
           t = t || 'ñ';
           INSERT INTO DBINE_CV VALUES (1, :b, :t);
           INSERT INTO DBINE_CV VALUES (2, NULL, 'corto');
         END",
    )
    .await;
    run(
        &mut s,
        "INSERT INTO DBINE_CV_K VALUES ('a''b\"c\\d;e`]', 'hostil')",
    )
    .await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));

    let v = s
        .cell_value(&req("DBINE_CV", id(1), "B", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req("DBINE_CV", id(1), "B", 100))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.found && v.truncated);
    let v = s
        .cell_value(&req("DBINE_CV", id(1), "T", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(!v.truncated);
    let v = s
        .cell_value(&req("DBINE_CV", id(1), "T", 10))
        .await
        .unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req("DBINE_CV", id(99), "B", 1 << 20))
        .await
        .unwrap();
    assert!(!v.found && v.value.is_null());

    // Quotes, a backslash and a semicolon in the key's value.
    let hostile = vec![("K".to_string(), json!("a'b\"c\\d;e`]"))];
    let v = s
        .cell_value(&req("DBINE_CV_K", hostile, "V", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    run(&mut s, DROP).await;
}
