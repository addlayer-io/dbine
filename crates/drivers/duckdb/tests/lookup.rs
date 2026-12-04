//! The cell editor's foreign-key list (`Session::lookup_rows`) and enum
//! values (`ColumnDef::enum_values`) on a temporary file (DuckDB is
//! embedded, so no server or env var is needed): `ILIKE … ESCAPE '!'`, the
//! search as a standard string literal; inline `ENUM(…)` columns and
//! columns of a `CREATE TYPE … AS ENUM`.

use dbine_driver::{
    ConnectionConfig, LookupRow, ObjectRef, ParamValue, QueryOutcome, Session, TableSchema,
};
use serde_json::Value;

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
}

/// A value as text (an engine may return a number as a string).
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn keys(rows: &[LookupRow]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| r.key.iter().map(text).collect())
        .collect()
}

/// A temporary database file, deleted (with its WAL) also when a step
/// panicked.
struct TempDb(std::path::PathBuf);

impl TempDb {
    fn new(name: &str) -> TempDb {
        let path =
            std::env::temp_dir().join(format!("dbine-duck-{name}-{}.duckdb", std::process::id()));
        drop(TempDb(path.clone()));
        TempDb(path)
    }

    async fn connect(&self) -> Box<dyn Session> {
        let d = dbine_driver_duckdb::drivers().remove(0);
        let cfg = ConnectionConfig {
            driver: "duckdb".into(),
            host: self.0.to_string_lossy().into(),
            ..Default::default()
        };
        d.connect(&cfg, None).await.unwrap()
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for end in ["", ".wal"] {
            let mut p = self.0.clone().into_os_string();
            p.push(end);
            let _ = std::fs::remove_file(p);
        }
    }
}

#[tokio::test]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let db = TempDb::new("lookup");
    let mut s = db.connect().await;
    let d = dbine_driver_duckdb::drivers().remove(0);
    let nasty = d.param_literal(&ParamValue::Text(NASTY.into())).unwrap();
    run(&mut s, "CREATE TABLE main.\"dbine_lk_parent\" (\"id\" INTEGER PRIMARY KEY, \"nom'bre\" VARCHAR(100) NOT NULL)").await;
    run(&mut s, &format!("INSERT INTO main.\"dbine_lk_parent\" VALUES (1, 'Argentina'), (2, {nasty}), (3, 'Brasil')")).await;
    run(&mut s, "CREATE TABLE main.\"dbine_lk_child\" (\"id\" INTEGER PRIMARY KEY, \"parent_id\" INTEGER REFERENCES main.\"dbine_lk_parent\" (\"id\"))").await;
    run(&mut s, "CREATE TABLE main.\"dbine_lk_region\" (\"region\" VARCHAR(10), \"num\" INTEGER, \"nombre\" VARCHAR(40), PRIMARY KEY (\"region\", \"num\"))").await;
    run(
        &mut s,
        "INSERT INTO main.\"dbine_lk_region\" VALUES ('sur', 3, 'Sur 3'), ('norte', 1, 'Norte 1')",
    )
    .await;
    let table = |name: &str| ObjectRef {
        kind: "table".into(),
        schema: Some("main".into()),
        name: name.into(),
    };
    let (parent, region) = (table("dbine_lk_parent"), table("dbine_lk_region"));
    let id = ["id".to_string()];
    let rn = ["region".to_string(), "num".to_string()];
    let label = Some("nom'bre");
    let arg = s.lookup_rows(&parent, &id, label, "ARG", 50).await;
    let nasty_rows = s
        .lookup_rows(&parent, &id, label, "b\"c\\d;e%f_g!h[", 50)
        .await;
    let percent = s.lookup_rows(&parent, &id, label, "%", 50).await;
    let all = s.lookup_rows(&parent, &id, label, "", 50).await;
    let no_label = s.lookup_rows(&parent, &id, None, "zzz", 50).await;
    let limited = s.lookup_rows(&parent, &id, label, "", 2).await;
    let composite = s.lookup_rows(&region, &rn, Some("nombre"), "sur", 50).await;
    drop(s);
    drop(db);

    let arg = arg.unwrap();
    assert_eq!(keys(&arg), [["1"]]);
    assert_eq!(arg[0].label.as_deref(), Some("Argentina"));
    let nasty_rows = nasty_rows.unwrap();
    assert_eq!(keys(&nasty_rows), [["2"]]);
    assert_eq!(nasty_rows[0].label.as_deref(), Some(NASTY));
    assert_eq!(keys(&percent.unwrap()), [["2"]], "% matches itself");
    assert_eq!(keys(&all.unwrap()), [["1"], ["2"], ["3"]]);
    let no_label = no_label.unwrap();
    assert_eq!(no_label.len(), 3);
    assert!(no_label.iter().all(|r| r.label.is_none()));
    assert_eq!(keys(&limited.unwrap()), [["1"], ["2"]]);
    let composite = composite.unwrap();
    assert_eq!(keys(&composite), [["sur", "3"]]);
    assert_eq!(composite[0].label.as_deref(), Some("Sur 3"));
}

fn column<'a>(tables: &'a [TableSchema], col: &str) -> &'a dbine_driver::ColumnDef {
    tables
        .iter()
        .find(|t| t.name == "dbine_enum_t")
        .expect("dbine_enum_t")
        .columns
        .iter()
        .find(|c| c.name == col)
        .unwrap_or_else(|| panic!("column {col}"))
}

fn strings(xs: &[&str]) -> Option<Vec<String>> {
    Some(xs.iter().map(|s| s.to_string()).collect())
}

#[tokio::test]
async fn enum_columns_carry_their_values() {
    let db = TempDb::new("enums");
    let mut s = db.connect().await;
    run(&mut s, "CREATE TYPE dbine_mood AS ENUM ('x;y', 'q\"r')").await;
    run(&mut s, "CREATE TABLE dbine_enum_t (e ENUM('ok', 'it''s', 'a,b'), m dbine_mood, l dbine_mood[], n INTEGER)").await;
    let tables = s.database_schema().await.unwrap();
    drop(s);
    drop(db);
    assert_eq!(
        column(&tables, "e").enum_values,
        strings(&["ok", "it's", "a,b"])
    );
    assert_eq!(column(&tables, "m").enum_values, strings(&["x;y", "q\"r"]));
    assert_eq!(column(&tables, "l").enum_values, None, "a list of enums");
    assert_eq!(column(&tables, "n").enum_values, None);
}
