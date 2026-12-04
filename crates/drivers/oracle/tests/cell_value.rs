//! The value viewer's read of one cell (`Session::cell_value`) on Oracle,
//! against a real server: a BLOB and a CLOB read whole up to the viewer's
//! limit and cut past it (the 70,001-character CLOB proves the 64 Ki text
//! cap lifted), a key with quotes and a backslash, a RAW key, and a file's
//! bytes written into the BLOB by the typed update, past a literal's 4000
//! bytes too.
//!
//! ```sh
//! DBINE_TEST_ORACLE_URL=oracle://dbine:Dbine123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test cell_value -- --ignored --nocapture
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn config_from(url: &str) -> ConnectionConfig {
    let rest = url
        .strip_prefix("oracle://")
        .expect("oracle://user:pass@host:port/service");
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (hostport, service) = addr.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    cfg
}

fn table(schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some(schema.into()),
        name: name.into(),
    }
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

const DROP: &str = "BEGIN
  FOR t IN (SELECT table_name FROM user_tables WHERE table_name IN ('DBINE_CV', 'DBINE_CV_K', 'DBINE_CV_BK')) LOOP
    EXECUTE IMMEDIATE 'DROP TABLE \"' || t.table_name || '\" PURGE';
  END LOOP;
END;
/";

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_ORACLE_URL") else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return;
    };
    let cfg = config_from(&url);
    let owner = cfg.username.clone().unwrap().to_uppercase();
    let d = dbine_driver_oracle::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    run(&mut s, DROP).await;
    run(
        &mut s,
        "CREATE TABLE DBINE_CV (ID NUMBER PRIMARY KEY, B BLOB, T CLOB);
         CREATE TABLE DBINE_CV_K (K VARCHAR2(40) PRIMARY KEY, V VARCHAR2(20));
         INSERT INTO DBINE_CV_K VALUES ('a''b\"c\\d;e`]', 'hostil');
         CREATE TABLE DBINE_CV_BK (ID RAW(2) PRIMARY KEY, V VARCHAR2(20));
         INSERT INTO DBINE_CV_BK VALUES (HEXTORAW('0A0B'), 'por bytes');",
    )
    .await;
    let cv = table(&owner, "DBINE_CV");
    let types = [
        ResultColumn::new("ID", "NUMBER"),
        ResultColumn::new("B", "BLOB"),
        ResultColumn::new("T", "CLOB"),
    ];
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    let ins = d
        .insert_script_typed(
            &cv,
            &types,
            &[
                vec![json!(1), json!(format!("0x{hex}")), json!(text)],
                vec![json!(2), Value::Null, json!("corto")],
            ],
        )
        .unwrap();
    run(&mut s, &ins).await;

    let req = |id: i64, column: &str, max_bytes: u64| CellRequest {
        table: cv.clone(),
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
    assert!(v.found && v.truncated);
    let v = s.cell_value(&req(1, "T", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(!v.truncated);
    let v = s.cell_value(&req(1, "T", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s.cell_value(&req(99, "B", 1 << 20)).await.unwrap();
    assert!(!v.found && v.value.is_null());

    // Quotes, a backslash and a semicolon in the key's value.
    let v = s
        .cell_value(&CellRequest {
            table: table(&owner, "DBINE_CV_K"),
            key: vec![("K".into(), json!("a'b\"c\\d;e`]"))],
            column: "V".into(),
            types: vec![],
            max_bytes: 1 << 20,
        })
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));

    // A RAW key is matched by its bytes, not by its hex as text.
    let v = s
        .cell_value(&CellRequest {
            table: table(&owner, "DBINE_CV_BK"),
            key: vec![("ID".into(), json!("0x0A0B"))],
            column: "V".into(),
            types: vec![
                ResultColumn::new("ID", "RAW(2)"),
                ResultColumn::new("V", "VARCHAR2(20)"),
            ],
            max_bytes: 1 << 20,
        })
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("por bytes"), true));

    // A file's bytes loaded into the BLOB read back as those bytes: a
    // small one as a literal, a big one through PL/SQL.
    let load = |b: String| RowChange {
        key: vec![("ID".into(), json!(2))],
        set: vec![("B".into(), json!(b))],
        ..Default::default()
    };
    let up = d
        .update_script_typed(&cv, &[load("0x00FF".into())], &types)
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req(2, "B", 1 << 20)).await.unwrap();
    assert_eq!(v.value, json!("0x00FF"));
    let up = d
        .update_script_typed(&cv, &[load(format!("0x{hex}"))], &types)
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req(2, "B", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));

    run(&mut s, DROP).await;
}

/// Review of #310: the scripts recognised a BLOB only by a describe's
/// `BLOB`, but a result types it as the client fetches it, `LONG RAW`, so a
/// loaded file past a literal's 2,000 bytes failed with ORA-01704. With the
/// result's own types, as the app passes them: a 40,000-byte file (past a
/// PL/SQL literal's 32 KB too) goes through the chunked PL/SQL block, in
/// the UPDATE and in the INSERT, and reads back whole.
#[tokio::test]
#[ignore]
async fn a_big_file_loads_with_the_results_types() {
    let Ok(url) = std::env::var("DBINE_TEST_ORACLE_URL") else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return;
    };
    let cfg = config_from(&url);
    let owner = cfg.username.clone().unwrap().to_uppercase();
    let d = dbine_driver_oracle::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let drop = "BEGIN
  FOR t IN (SELECT table_name FROM user_tables WHERE table_name = 'DBINE_CV_BIG') LOOP
    EXECUTE IMMEDIATE 'DROP TABLE \"' || t.table_name || '\" PURGE';
  END LOOP;
END;
/";
    run(&mut s, drop).await;
    run(
        &mut s,
        "CREATE TABLE DBINE_CV_BIG (ID NUMBER PRIMARY KEY, B BLOB, R RAW(16));
         INSERT INTO DBINE_CV_BIG (ID) VALUES (1);",
    )
    .await;
    let target = table(&owner, "DBINE_CV_BIG");
    let mut out = QueryOutcome::default();
    s.execute("SELECT ID, B, R FROM DBINE_CV_BIG", 10, &mut out)
        .await
        .unwrap();
    let types = out.results[0].columns.clone();
    let hex: String = (0..40_000u32)
        .map(|i| format!("{:02X}", (i * 7) % 256))
        .collect();
    let up = d
        .update_script_typed(
            &target,
            &[RowChange {
                key: vec![("ID".into(), json!(1))],
                set: vec![
                    ("B".into(), json!(format!("0x{hex}"))),
                    ("R".into(), json!("0x00FF")),
                ],
                ..Default::default()
            }],
            &types,
        )
        .unwrap();
    run(&mut s, &up).await;
    let ins = d
        .insert_script_typed(
            &target,
            &types,
            &[vec![json!(2), json!(format!("0x{hex}")), json!("0x0A")]],
        )
        .unwrap();
    run(&mut s, &ins).await;
    for id in [1, 2] {
        let v = s
            .cell_value(&CellRequest {
                table: target.clone(),
                key: vec![("ID".into(), json!(id))],
                column: "B".into(),
                types: types.clone(),
                max_bytes: 1 << 20,
            })
            .await
            .unwrap();
        assert_eq!(v.value, Value::String(format!("0x{hex}")), "{id}");
        assert!(v.found && !v.truncated);
    }
    let mut out = QueryOutcome::default();
    s.execute(
        "SELECT DBMS_LOB.GETLENGTH(B), RAWTOHEX(R) FROM DBINE_CV_BIG ORDER BY ID",
        10,
        &mut out,
    )
    .await
    .unwrap();
    assert_eq!(
        out.results[0].rows,
        vec![
            vec![json!(40_000), json!("00FF")],
            vec![json!(40_000), json!("0A")]
        ]
    );
    run(&mut s, drop).await;
}
