//! The cell editor's foreign-key list (`Session::lookup_rows`) on a
//! temporary database file: `LOWER … LIKE … ESCAPE '!'`, the search bound
//! as `?1`.

use dbine_driver::{ConnectionConfig, LookupRow, ObjectRef, ParamValue, QueryOutcome, Session};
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

/// Deletes the test's database file, also when a step panicked.
struct Remove(std::path::PathBuf);

impl Drop for Remove {
    fn drop(&mut self) {
        for end in ["", "-wal", "-shm", "-journal"] {
            let mut p = self.0.clone().into_os_string();
            p.push(end);
            let _ = std::fs::remove_file(p);
        }
    }
}

fn keys(rows: &[LookupRow]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| r.key.iter().map(text).collect())
        .collect()
}

#[tokio::test]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let path = std::env::temp_dir().join(format!("dbine-sqlite-lookup-{}.db", std::process::id()));
    let remove = Remove(path.clone());
    drop(Remove(path.clone()));
    let d = dbine_driver_sqlite::drivers().pop().unwrap();
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: path.display().to_string(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    let nasty = d.param_literal(&ParamValue::Text(NASTY.into())).unwrap();
    run(&mut s, "CREATE TABLE \"dbine_lk_parent\" (\"id\" INTEGER PRIMARY KEY, \"nom'bre\" varchar(100) NOT NULL)").await;
    run(
        &mut s,
        &format!(
            "INSERT INTO \"dbine_lk_parent\" VALUES (1, 'Argentina'), (2, {nasty}), (3, 'Brasil')"
        ),
    )
    .await;
    run(&mut s, "CREATE TABLE \"dbine_lk_child\" (\"id\" INTEGER PRIMARY KEY, \"parent_id\" int REFERENCES \"dbine_lk_parent\" (\"id\"))").await;
    run(&mut s, "CREATE TABLE \"dbine_lk_region\" (\"region\" varchar(10), \"num\" int, \"nombre\" varchar(40), PRIMARY KEY (\"region\", \"num\"))").await;
    run(
        &mut s,
        "INSERT INTO \"dbine_lk_region\" VALUES ('sur', 3, 'Sur 3'), ('norte', 1, 'Norte 1')",
    )
    .await;
    let table = |name: &str| ObjectRef {
        kind: "table".into(),
        schema: None,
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
    drop(remove);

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
