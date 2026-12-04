//! The cell editor's foreign-key list (`Session::lookup_rows`) against the
//! BigQuery emulator: GoogleSQL `LOWER(…) LIKE LOWER(…)`, whose LIKE escape
//! is `\`, with the search as one GoogleSQL string literal. Column names
//! can't hold `'`, so the label is `nombre`. The emulator's LIKE has no
//! escape and no `_` wildcard, unlike BigQuery's: here the escaped searches
//! only have to run (one literal, nothing breaks out of it); the exact SQL
//! that makes `%`, `_` and `\` match themselves is checked in the crate's
//! unit tests. Reads `DBINE_TEST_BIGQUERY_URL` and is skipped without it:
//!
//! ```sh
//! docker start dbine-test-bigquery   # -p 25302:9050 --project=test --dataset=ds1
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 \
//!   cargo test -p dbine-driver-bigquery --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, LookupRow, ObjectRef, ParamValue, QueryOutcome, Session};
use serde_json::Value;

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";
/// GoogleSQL's LIKE escape and wildcards, to match as themselves.
const WILD: &str = "a%b_c\\";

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

const DROPS: [&str; 2] = [
    "DROP TABLE IF EXISTS ds1.dbine_lk_parent",
    "DROP TABLE IF EXISTS ds1.dbine_lk_region",
];

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let Ok(url) = std::env::var("DBINE_TEST_BIGQUERY_URL") else {
        eprintln!("DBINE_TEST_BIGQUERY_URL not set; skipping");
        return;
    };
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    let d = dbine_driver_bigquery::drivers().pop().unwrap();
    let mut s = d.connect(&c, Some("ds1")).await.unwrap();
    for sql in DROPS {
        let _ = exec(&mut s, sql).await;
    }
    let lit = |v: &str| d.param_literal(&ParamValue::Text(v.into())).unwrap();
    // The emulator has no foreign keys: no child table.
    let setup = [
        "CREATE TABLE ds1.dbine_lk_parent (id INT64, nombre STRING)".to_string(),
        format!(
            "INSERT INTO ds1.dbine_lk_parent (id, nombre) VALUES (1, 'Argentina'), (2, {}), (3, 'Brasil'), (4, {})",
            lit(NASTY),
            lit(WILD)
        ),
        "CREATE TABLE ds1.dbine_lk_region (region STRING, num INT64, nombre STRING)".to_string(),
        "INSERT INTO ds1.dbine_lk_region (region, num, nombre) VALUES ('sur', 3, 'Sur 3'), ('norte', 1, 'Norte 1')".to_string(),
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
        schema: Some("ds1".into()),
        name: name.into(),
    };
    let (parent, region) = (table("dbine_lk_parent"), table("dbine_lk_region"));
    let id = ["id".to_string()];
    let rn = ["region".to_string(), "num".to_string()];
    let label = Some("nombre");
    let arg = s.lookup_rows(&parent, &id, label, "ARG", 50).await;
    let nasty_rows = s
        .lookup_rows(&parent, &id, label, "b\"c\\d;e%f_g!h[", 50)
        .await;
    let percent = s.lookup_rows(&parent, &id, label, "%", 50).await;
    let wild = s.lookup_rows(&parent, &id, label, WILD, 50).await;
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
    // The emulator can't match these as BigQuery does (see above): they
    // run, and find nothing they shouldn't.
    for (what, r) in [("nasty", nasty_rows), ("%", percent), ("wild", wild)] {
        let r = r.unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(
            keys(&r).iter().all(|k| k == &["2"] || k == &["4"]),
            "{what}: {r:?}"
        );
    }
    assert_eq!(keys(&all.unwrap()), [["1"], ["2"], ["3"], ["4"]]);
    let no_label = no_label.unwrap();
    assert_eq!(no_label.len(), 4);
    assert!(no_label.iter().all(|r| r.label.is_none()));
    assert_eq!(keys(&limited.unwrap()), [["1"], ["2"]]);
    let composite = composite.unwrap();
    assert_eq!(keys(&composite), [["sur", "3"]]);
    assert_eq!(composite[0].label.as_deref(), Some("Sur 3"));
}
