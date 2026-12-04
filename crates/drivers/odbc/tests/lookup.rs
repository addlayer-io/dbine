//! The cell editor's foreign-key list (`Session::lookup_rows`) against a
//! real Db2 through the "db2" preset: the session's own quoting and
//! `FETCH FIRST n ROWS ONLY`, `LOWER … LIKE LOWER(…) ESCAPE '!'`, the search
//! as a standard string literal. The other presets' SQL is unit-tested in
//! the crate. Reads `DBINE_TEST_ODBC_DB2` (as `tests/db2.rs`) and is
//! skipped without it:
//!
//! ```sh
//! DBINE_TEST_ODBC_DB2='host=127.0.0.1;port=25037;database=testdb;user=db2inst1;password=…;odbc_driver=IBM DB2 ODBC DRIVER' \
//!   cargo test -p dbine-driver-odbc --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, LookupRow, ObjectRef, ParamValue, QueryOutcome, Session};
use serde_json::Value;

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

fn config() -> Option<ConnectionConfig> {
    let raw = std::env::var("DBINE_TEST_ODBC_DB2").ok()?;
    let mut c = ConnectionConfig {
        driver: "db2".into(),
        ..Default::default()
    };
    for part in raw.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k.trim() {
            "host" => c.host = v.into(),
            "port" => c.port = v.parse().unwrap_or(0),
            "database" => c.database = v.into(),
            "user" => c.username = Some(v.into()),
            "password" => c.password = Some(v.into()),
            key => {
                c.options.insert(key.into(), v.into());
            }
        }
    }
    Some(c)
}

/// Runs `sql`; its error as text.
async fn exec(s: &mut Box<dyn Session>, sql: &str) -> std::result::Result<(), String> {
    let mut out = QueryOutcome::default();
    match s.execute(sql, 10, &mut out).await {
        Err(e) => Err(format!("{sql}: {e}")),
        Ok(()) => match out.error {
            Some(e) => Err(format!("{sql}: {e:?}")),
            None => Ok(()),
        },
    }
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

const SCHEMA: &str = "DB2INST1";

const DROPS: [&str; 3] = [
    "DROP TABLE \"dbine_lk_child\"",
    "DROP TABLE \"dbine_lk_parent\"",
    "DROP TABLE \"dbine_lk_region\"",
];

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let Some(cfg) = config() else {
        eprintln!("DBINE_TEST_ODBC_DB2 not set; skipping");
        return;
    };
    let d = dbine_driver_odbc::drivers()
        .into_iter()
        .find(|d| d.info().id == "db2")
        .expect("db2 preset");
    let mut s = d.connect(&cfg, None).await.unwrap();
    for sql in DROPS {
        let _ = exec(&mut s, sql).await;
    }
    let nasty = d.param_literal(&ParamValue::Text(NASTY.into())).unwrap();
    let setup = [
        "CREATE TABLE \"dbine_lk_parent\" (\"id\" INTEGER NOT NULL PRIMARY KEY, \"nom'bre\" VARCHAR(100) NOT NULL)".to_string(),
        "INSERT INTO \"dbine_lk_parent\" VALUES (1, 'Argentina')".to_string(),
        format!("INSERT INTO \"dbine_lk_parent\" VALUES (2, {nasty})"),
        "INSERT INTO \"dbine_lk_parent\" VALUES (3, 'Brasil')".to_string(),
        "CREATE TABLE \"dbine_lk_child\" (\"id\" INTEGER NOT NULL PRIMARY KEY, \"parent_id\" INTEGER REFERENCES \"dbine_lk_parent\" (\"id\"))".to_string(),
        "CREATE TABLE \"dbine_lk_region\" (\"region\" VARCHAR(10) NOT NULL, \"num\" INTEGER NOT NULL, \"nombre\" VARCHAR(40), PRIMARY KEY (\"region\", \"num\"))".to_string(),
        "INSERT INTO \"dbine_lk_region\" VALUES ('sur', 3, 'Sur 3')".to_string(),
        "INSERT INTO \"dbine_lk_region\" VALUES ('norte', 1, 'Norte 1')".to_string(),
    ];
    let mut failed = None;
    for sql in &setup {
        if let Err(e) = exec(&mut s, sql).await {
            failed = Some(e);
            break;
        }
    }
    let table = |name: &str| ObjectRef {
        kind: "table".into(),
        schema: Some(SCHEMA.into()),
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
    for sql in DROPS {
        let _ = exec(&mut s, sql).await;
    }
    if let Some(e) = failed {
        panic!("setup: {e}");
    }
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
