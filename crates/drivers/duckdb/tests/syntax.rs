//! "Verificar sintaxis" on a temporary file (DuckDB is embedded, so it runs
//! by default): each query and DML statement is prepared alone and never
//! executed; DDL is never prepared.

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
    out
}

async fn scalar(s: &mut Box<dyn Session>, sql: &str) -> String {
    let out = run(s, sql).await;
    match &out.results[0].rows[0][0] {
        serde_json::Value::String(v) => v.clone(),
        v => v.to_string(),
    }
}

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; DuckDB
/// takes a trailing comma in a select list, so the syntax error (1) is an
/// unclosed parenthesis; 2–4 write; 6 is DDL, never sent; 7 names a
/// missing table, which isn't syntax.
const CHECKED: &str = "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v;\n\
    select (1 from range(3);\n\
    insert into dbine_chk_rows values (2);\n\
    update dbine_chk_rows set x = 9;\n\
    delete from dbine_chk_rows;\n\
    SELECT 1; CREATE TABLE dbine_chk_t (x int);\n\
    select * from dbine_chk_missing";

#[tokio::test]
async fn check_syntax_runs_nothing() {
    let path =
        std::env::temp_dir().join(format!("dbine-duckdb-syntax-{}.duckdb", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_duckdb::drivers().remove(0);
    let cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: path.to_string_lossy().into(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    run(&mut s, "CREATE TABLE dbine_chk_rows (x INTEGER)").await;
    run(&mut s, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    let report = s.check_syntax(CHECKED).await.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].statement_index, 1);
    assert!(issues[0].offset.is_some(), "{issues:?}");
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 7]);
    // Nothing ran: the row is there, alone and unchanged; no table was made.
    assert_eq!(
        scalar(
            &mut s,
            "SELECT COUNT(*) || ':' || MIN(x) || ':' || MAX(x) FROM dbine_chk_rows"
        )
        .await,
        "1:1:1"
    );
    assert_eq!(
        scalar(
            &mut s,
            "SELECT COUNT(*) FROM duckdb_tables() WHERE table_name = 'dbine_chk_t'"
        )
        .await,
        "0"
    );
    drop(s);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("duckdb.wal"));
}
