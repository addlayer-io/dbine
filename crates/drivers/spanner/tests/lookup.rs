//! The cell editor's foreign-key list (`Session::lookup_rows`) against the
//! Spanner emulator: GoogleSQL `LOWER(…) LIKE LOWER(…)`, whose LIKE escape
//! is `\`, with the search as one GoogleSQL string literal. Column names
//! can't hold `'`, so the label is `nombre`; a row holding `a%b_c\` checks
//! that `%`, `_` and `\` match themselves. Reads `DBINE_TEST_SPANNER_URL`
//! and is skipped without it:
//!
//! ```sh
//! docker start dbine-test-spanner   # -p 25303:9020
//! DBINE_TEST_SPANNER_URL=http://localhost:25303 \
//!   cargo test -p dbine-driver-spanner --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, LookupRow, ObjectRef, ParamValue, QueryOutcome, Session};
use serde_json::{json, Value};

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";
/// GoogleSQL's LIKE escape and wildcards, to match as themselves.
const WILD: &str = "a%b_c\\";

const DB: &str = "dbine_lookup";

async fn drop_db(url: &str) {
    let _ = reqwest::Client::new()
        .delete(format!(
            "{url}/v1/projects/test/instances/i1/databases/{DB}"
        ))
        .send()
        .await;
}

async fn connect(url: &str) -> Box<dyn Session> {
    let http = reqwest::Client::new();
    let _ = http
        .post(format!("{url}/v1/projects/test/instances"))
        .json(&json!({ "instanceId": "i1", "instance": { "config": "projects/test/instanceConfigs/emulator-config", "displayName": "i1", "nodeCount": 1 } }))
        .send()
        .await;
    drop_db(url).await;
    http.post(format!("{url}/v1/projects/test/instances/i1/databases"))
        .json(&json!({ "createStatement": format!("CREATE DATABASE `{DB}`") }))
        .send()
        .await
        .unwrap();
    let mut cfg = ConnectionConfig {
        driver: "spanner".into(),
        database: DB.into(),
        ..Default::default()
    };
    for (k, v) in [
        ("project_id", "test"),
        ("instance", "i1"),
        ("endpoint_url", url),
    ] {
        cfg.options.insert(k.into(), v.into());
    }
    let d = dbine_driver_spanner::drivers().pop().unwrap();
    d.connect(&cfg, None).await.unwrap()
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

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let Ok(url) = std::env::var("DBINE_TEST_SPANNER_URL") else {
        eprintln!("DBINE_TEST_SPANNER_URL not set; skipping");
        return;
    };
    let mut s = connect(&url).await;
    let d = dbine_driver_spanner::drivers().pop().unwrap();
    let lit = |v: &str| d.param_literal(&ParamValue::Text(v.into())).unwrap();
    let setup = [
        "CREATE TABLE dbine_lk_parent (id INT64 NOT NULL, nombre STRING(100) NOT NULL) PRIMARY KEY (id)".to_string(),
        format!(
            "INSERT INTO dbine_lk_parent (id, nombre) VALUES (1, 'Argentina'), (2, {}), (3, 'Brasil'), (4, {})",
            lit(NASTY),
            lit(WILD)
        ),
        "CREATE TABLE dbine_lk_child (id INT64 NOT NULL, parent_id INT64, CONSTRAINT fk_lk_parent FOREIGN KEY (parent_id) REFERENCES dbine_lk_parent (id)) PRIMARY KEY (id)".to_string(),
        "CREATE TABLE dbine_lk_region (region STRING(10) NOT NULL, num INT64 NOT NULL, nombre STRING(40)) PRIMARY KEY (region, num)".to_string(),
        "INSERT INTO dbine_lk_region (region, num, nombre) VALUES ('sur', 3, 'Sur 3'), ('norte', 1, 'Norte 1')".to_string(),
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
        schema: None,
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
    drop(s);
    drop_db(&url).await;
    if let Some(e) = failed {
        panic!("setup: {e}");
    }
    let arg = arg.unwrap();
    assert_eq!(keys(&arg), [["1"]]);
    assert_eq!(arg[0].label.as_deref(), Some("Argentina"));
    let nasty_rows = nasty_rows.unwrap();
    assert_eq!(keys(&nasty_rows), [["2"]]);
    assert_eq!(nasty_rows[0].label.as_deref(), Some(NASTY));
    assert_eq!(keys(&percent.unwrap()), [["2"], ["4"]], "% matches itself");
    let wild = wild.unwrap();
    assert_eq!(keys(&wild), [["4"]], "%, _ and \\ match themselves");
    assert_eq!(wild[0].label.as_deref(), Some(WILD));
    assert_eq!(keys(&all.unwrap()), [["1"], ["2"], ["3"], ["4"]]);
    let no_label = no_label.unwrap();
    assert_eq!(no_label.len(), 4);
    assert!(no_label.iter().all(|r| r.label.is_none()));
    assert_eq!(keys(&limited.unwrap()), [["1"], ["2"]]);
    let composite = composite.unwrap();
    assert_eq!(keys(&composite), [["sur", "3"]]);
    assert_eq!(composite[0].label.as_deref(), Some("Sur 3"));
}
