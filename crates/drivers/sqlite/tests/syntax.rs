//! "Verificar sintaxis" on a temporary file (no server needed, so it runs
//! by default): each query and DML statement is prepared and never
//! stepped; DDL and PRAGMAs (some act while they're prepared) are never
//! prepared.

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

/// Unit 0 holds `'`, `"`, `\`, `;` and a DELETE inside a string; 1 is the
/// only syntax error; 2–5 write; 7 is DDL and 8 a PRAGMA that would act
/// if it were prepared, never sent; 9 names a missing table, which isn't
/// syntax.
const CHECKED: &str = "SELECT 'it''s \\ ; \"q\"; DELETE FROM dbine_chk_rows; --' AS v;\n\
    select a, from t;\n\
    insert into dbine_chk_rows values (2);\n\
    update dbine_chk_rows set x = 9;\n\
    delete from dbine_chk_rows;\n\
    replace into dbine_chk_rows values (3);\n\
    SELECT 1; CREATE TABLE dbine_chk_t (x int);\n\
    PRAGMA recursive_triggers = ON;\n\
    select * from dbine_chk_missing";

#[tokio::test]
async fn check_syntax_runs_nothing() {
    let path = std::env::temp_dir().join(format!("dbine-sqlite-syntax-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let d = dbine_driver_sqlite::drivers().pop().unwrap();
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.display().to_string(),
        ..Default::default()
    };
    let mut admin = d.connect(&cfg, None).await.unwrap();
    run(&mut admin, "CREATE TABLE dbine_chk_rows (x int)").await;
    run(&mut admin, "INSERT INTO dbine_chk_rows VALUES (1)").await;

    let mut s = d.connect(&cfg, None).await.unwrap();
    let report = s.check_syntax(CHECKED).await.unwrap();
    let issues = &report.issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!((issues[0].statement_index, issues[0].offset), (1, Some(10)));
    assert!(issues[0].message.contains("syntax error"), "{issues:?}");
    assert_eq!(report.checked, [0, 1, 2, 3, 4, 5, 6, 9]);
    // Nothing ran: the row is there, alone and unchanged; no table was
    // made; the PRAGMA's flag is still off on the checking connection.
    assert_eq!(
        scalar(
            &mut admin,
            "SELECT COUNT(*) || ':' || MIN(x) || ':' || MAX(x) FROM dbine_chk_rows"
        )
        .await,
        "1:1:1"
    );
    assert_eq!(
        scalar(
            &mut admin,
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'dbine_chk_t'"
        )
        .await,
        "0"
    );
    assert_eq!(scalar(&mut s, "PRAGMA recursive_triggers").await, "0");
    drop((admin, s));
    let _ = std::fs::remove_file(&path);
}
