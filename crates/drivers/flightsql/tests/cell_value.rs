//! The value viewer's read of one cell (`Session::cell_value`) on Flight
//! SQL: the statement it writes (no bound values: the key goes as the
//! default update script's standard literals) and, against a real server
//! (GizmoSQL, DuckDB behind), a BLOB and a long VARCHAR read whole up to the
//! viewer's limit and cut past it, and a key with quotes and a backslash.
//!
//! ```sh
//! docker run -d --name dbine-test-flightsql -p 25337:31337 -e TLS_ENABLED=0 \
//!   -e GIZMOSQL_PASSWORD=secreto1 gizmodata/gizmosql
//! DBINE_TEST_FLIGHTSQL_URL=http://localhost:25337 cargo test -p dbine-driver-flightsql --test cell_value -- --ignored
//! ```

use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
use dbine_driver::ddl::{sql_literal, SqlFlavor};
use dbine_driver::sql::Quote;
use dbine_driver::{CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

#[test]
fn cell_sql_is_quoted_and_escaped() {
    let r = hostile_request();
    let (st, pairs) =
        cell_statement(Quote::Double, &table_sql(Quote::Double, &r.table), &r).unwrap();
    assert_eq!(
        st.render(|i| sql_literal(&SqlFlavor::ansi(), &pairs[i].1)),
        r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
    );
    let d = dbine_driver_flightsql::drivers().remove(0);
    assert!(d.supports_cell_value() && !d.writes_binary_hex());
}

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_FLIGHTSQL_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "flightsql".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_USER").unwrap_or_else(|_| "gizmosql_user".into()),
        ),
        password: Some(
            std::env::var("DBINE_TEST_FLIGHTSQL_PASSWORD").unwrap_or_else(|_| "secreto1".into()),
        ),
        ..Default::default()
    })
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
    let Some(cfg) = cfg() else {
        eprintln!("DBINE_TEST_FLIGHTSQL_URL not set; skipping");
        return;
    };
    let d = dbine_driver_flightsql::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.expect("connect");
    let cleanup = "DROP TABLE IF EXISTS dbine_cv; DROP TABLE IF EXISTS dbine_cv_k;";
    run(&mut s, cleanup).await;
    let hex: String = (0..3000u32).map(|i| format!("{:02X}", i % 251)).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "CREATE TABLE dbine_cv (id INTEGER PRIMARY KEY, b BLOB, t VARCHAR);
             INSERT INTO dbine_cv VALUES (1, from_hex('{hex}'), '{text}'), (2, NULL, 'corto');
             CREATE TABLE dbine_cv_k (k VARCHAR PRIMARY KEY, v VARCHAR);
             INSERT INTO dbine_cv_k VALUES ('a''b\"c\\d;e`]', 'hostil');"
        ),
    )
    .await;
    let req = |t: &str, key: Vec<(String, Value)>, column: &str, max_bytes: u64| CellRequest {
        table: ObjectRef {
            kind: "table".into(),
            schema: None,
            name: t.into(),
        },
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
    run(&mut s, cleanup).await;
}
