//! The value viewer's read of one cell (`Session::cell_value`) on SQL
//! Server: the bytes "Cargar desde archivo…" writes into a binary column,
//! and, against a real server, a `varbinary(max)` and an `nvarchar(max)`
//! read whole up to the viewer's limit and cut past it, a key with quotes
//! and backslashes, and a key that holds bytes.
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver --test cell_value -- --ignored --nocapture
//! ```

use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn table(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "table".into(),
        schema: Some("dbo".into()),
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

fn types() -> [ResultColumn; 3] {
    [
        ResultColumn::new("id", "int"),
        ResultColumn::new("b", "varbinary(max)"),
        ResultColumn::new("t", "nvarchar(max)"),
    ]
}

#[test]
fn whole_hex_writes_a_binary_column() {
    for d in dbine_driver_sqlserver::drivers() {
        assert!(d.supports_cell_value() && d.writes_binary_hex());
    }
    let d = dbine_driver_sqlserver::drivers().remove(0);
    let up = d
        .update_script_typed(&table("dbine_cv"), &[blob_change()], &types())
        .unwrap();
    assert!(
        up.contains("[b] = 0x00FF") && !up.contains("'0x00FF'"),
        "{up}"
    );
    let ins = d
        .insert_script_typed(
            &table("dbine_cv"),
            &types(),
            &[vec![json!(1), json!("0x00FF"), json!("x")]],
        )
        .unwrap();
    assert!(ins.contains("0x00FF") && !ins.contains("'0x00FF'"), "{ins}");
}

fn parse_url(url: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport
        .trim_end_matches('/')
        .rsplit_once(':')
        .map_or((hostport, 0), |(h, p)| (h, p.parse().unwrap()));
    ConnectionConfig {
        driver: "sqlserver".into(),
        host: host.into(),
        port,
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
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
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    assert!(out.error.is_none(), "{:?}\n---\n{sql}", out.error);
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_SQLSERVER_URL") else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let cfg = parse_url(&url);
    let d = dbine_driver_sqlserver::drivers().remove(0);
    // In tempdb: a CREATE DATABASE waits for `model`, which other
    // sessions may hold.
    let mut s = d.connect(&cfg, Some("tempdb")).await.expect("connect");
    let cleanup = "DROP TABLE IF EXISTS dbo.dbine_cv_t, dbo.dbine_cv_k, dbo.dbine_cv_bk";
    run(&mut s, cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbo.dbine_cv_t (id int PRIMARY KEY, b varbinary(max), t nvarchar(max));
             INSERT INTO dbo.dbine_cv_t VALUES (1, 0x{hex}, REPLICATE(CAST(N'x' AS nvarchar(max)), 70000) + N'ñ'), (2, NULL, N'corto');
             CREATE TABLE dbo.dbine_cv_k (k nvarchar(40) PRIMARY KEY, v nvarchar(20));
             INSERT INTO dbo.dbine_cv_k VALUES (N'a''b\"c\\d;e`]', N'hostil');
             CREATE TABLE dbo.dbine_cv_bk (id binary(2) PRIMARY KEY, v nvarchar(20));
             INSERT INTO dbo.dbine_cv_bk VALUES (0x0A0B, N'por bytes');"
        ),
    )
    .await;

    let v = s
        .cell_value(&req("dbine_cv_t", id(1), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s
        .cell_value(&req("dbine_cv_t", id(1), "b", 100))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.found && v.truncated);
    let v = s
        .cell_value(&req("dbine_cv_t", id(1), "t", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    assert!(!v.truncated);
    let v = s
        .cell_value(&req("dbine_cv_t", id(1), "t", 10))
        .await
        .unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req("dbine_cv_t", id(99), "b", 1 << 20))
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

    // A key that holds bytes is matched by them (`0x…`), not by its hex.
    let mut r = req(
        "dbine_cv_bk",
        vec![("id".into(), json!("0x0A0B"))],
        "v",
        1 << 20,
    );
    r.types = vec![
        ResultColumn::new("id", "binary(2)"),
        ResultColumn::new("v", "nvarchar(20)"),
    ];
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!((v.value, v.found), (json!("por bytes"), true));

    // A file's bytes loaded into the varbinary read back as those bytes.
    let up = d
        .update_script_typed(&table("dbine_cv_t"), &[blob_change()], &types())
        .unwrap();
    run(&mut s, &up).await;
    let v = s
        .cell_value(&req("dbine_cv_t", id(1), "b", 1 << 20))
        .await
        .unwrap();
    assert_eq!(v.value, json!("0x00FF"));

    run(&mut s, cleanup).await;
}

/// The result's types as the client names them (`BigVarBin`, `BigBinary`,
/// `Image`, `BigVarChar`, `NVarchar`), which the app passes back.
fn wire_types() -> [ResultColumn; 6] {
    [
        ResultColumn::new("id", "BigBinary"),
        ResultColumn::new("vb", "BigVarBin"),
        ResultColumn::new("img", "Image"),
        ResultColumn::new("bb", "BigBinary"),
        ResultColumn::new("vc", "BigVarChar"),
        ResultColumn::new("nv", "NVarchar"),
    ]
}

/// Review of #310: the scripts only knew a describe's spellings
/// (`varbinary`, `binary`, `image`): with a result's `BigVarBin`, an empty
/// file went as `N'0x'` and any file as its hex text, and a `binary(16)`
/// key was looked for as text.
#[test]
fn the_results_binary_types_take_bytes() {
    let d = dbine_driver_sqlserver::drivers().remove(0);
    let key = "0x00112233445566778899AABBCCDDEEFF";
    let change = RowChange {
        key: vec![("id".into(), json!(key))],
        set: vec![
            ("vb".into(), json!("0x")),
            ("img".into(), json!("0x89504E47")),
            ("bb".into(), json!("0x0A0B")),
            ("vc".into(), json!("0x41")),
            ("nv".into(), json!("0x42")),
        ],
        ..Default::default()
    };
    assert_eq!(
        d.update_script_typed(&table("w"), &[change], &wire_types())
            .unwrap(),
        "UPDATE [dbo].[w] SET [vb] = 0x, [img] = 0x89504E47, [bb] = 0x0A0B, [vc] = N'0x41', \
         [nv] = N'0x42' WHERE [id] = 0x00112233445566778899AABBCCDDEEFF;"
    );
    let ins = d
        .insert_script_typed(
            &table("w"),
            &wire_types(),
            &[vec![
                json!(key),
                json!("0x"),
                json!("0x89504E47"),
                json!("0x0A0B"),
                json!("0x41"),
                json!("0x42"),
            ]],
        )
        .unwrap();
    assert!(
        ins.contains(
            "(0x00112233445566778899AABBCCDDEEFF, 0x, 0x89504E47, 0x0A0B, N'0x41', N'0x42')"
        ),
        "{ins}"
    );
}

/// The same against a real server, with the types its result gives: an
/// empty file and a PNG's bytes go into `varbinary(max)` and `image`, hex
/// text stays text, and a `binary(16)` key finds its row.
#[tokio::test]
#[ignore]
async fn the_results_binary_types_round_trip() {
    let Ok(url) = std::env::var("DBINE_TEST_SQLSERVER_URL") else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let cfg = parse_url(&url);
    let d = dbine_driver_sqlserver::drivers().remove(0);
    let mut s = d.connect(&cfg, Some("tempdb")).await.expect("connect");
    let cleanup = "DROP TABLE IF EXISTS dbo.dbine_cv_w";
    run(&mut s, cleanup).await;
    run(
        &mut s,
        "CREATE TABLE dbo.dbine_cv_w (id binary(16) PRIMARY KEY, vb varbinary(max),
           img image, vc varchar(10), nv nvarchar(10));
         INSERT INTO dbo.dbine_cv_w (id, vb) VALUES (0x00112233445566778899AABBCCDDEEFF, 0x01);",
    )
    .await;
    let mut out = QueryOutcome::default();
    s.execute("SELECT * FROM dbo.dbine_cv_w", 10, &mut out)
        .await
        .unwrap();
    let types = out.results[0].columns.clone();
    let key = vec![(
        "id".to_string(),
        json!("0x00112233445566778899AABBCCDDEEFF"),
    )];
    let png = "0x89504E470D0A1A0A";
    let change = RowChange {
        key: key.clone(),
        set: vec![
            ("vb".into(), json!("0x")),
            ("img".into(), json!(png)),
            ("vc".into(), json!("0x41")),
            ("nv".into(), json!("0x42")),
        ],
        ..Default::default()
    };
    let up = d
        .update_script_typed(&table("dbine_cv_w"), &[change], &types)
        .unwrap();
    run(&mut s, &up).await;
    for (column, want) in [
        ("vb", json!("0x")),
        ("img", json!(png)),
        ("vc", json!("0x41")),
        ("nv", json!("0x42")),
    ] {
        let mut r = req("dbine_cv_w", key.clone(), column, 1 << 20);
        r.types = types.clone();
        let v = s.cell_value(&r).await.unwrap();
        assert_eq!((v.value, v.found), (want, true), "{column}: {up}");
    }
    let mut out = QueryOutcome::default();
    s.execute(
        "SELECT DATALENGTH(vb), DATALENGTH(img) FROM dbo.dbine_cv_w",
        10,
        &mut out,
    )
    .await
    .unwrap();
    assert_eq!(out.results[0].rows, vec![vec![json!(0), json!(8)]]);
    run(&mut s, cleanup).await;
}
