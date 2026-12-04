//! The cell editor's foreign-key list (`Session::lookup_rows`) against a
//! real server, in OrientDB SQL: the label lowercased and searched with
//! `indexOf` (LIKE has no escape for its wildcards), the search one JSON
//! string. Keys by a field and by `@rid`, the record id a LINK points to.
//!
//! ```sh
//! docker start dbine-test-orientdb   # -p 22480:2480, ORIENTDB_ROOT_PASSWORD=dbine-test-pass
//! DBINE_TEST_ORIENTDB_URL=root:dbine-test-pass@localhost:22480 \
//!   cargo test -p dbine-driver-orientdb --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, LookupRow, ObjectRef, QueryOutcome, Session};
use serde_json::Value;

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

const DB: &str = "dbine_lookup";

fn cfg(url: &str) -> ConnectionConfig {
    let (auth, hp) = url.rsplit_once('@').unwrap();
    let (user, pass) = auth.split_once(':').unwrap();
    let (host, port) = hp.rsplit_once(':').unwrap();
    ConnectionConfig {
        driver: "orientdb".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    }
}

/// Runs one statement; its error as text.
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
    let Ok(url) = std::env::var("DBINE_TEST_ORIENTDB_URL") else {
        eprintln!("DBINE_TEST_ORIENTDB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_orientdb::drivers().remove(0);
    let c = cfg(&url);
    let mut admin = d.connect(&c, None).await.expect("connect");
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.expect("create database");
    let mut s = d.connect(&c, Some(DB)).await.unwrap();
    let nasty = serde_json::to_string(NASTY).unwrap();
    let setup = [
        "CREATE CLASS dbine_lk_parent".to_string(),
        "INSERT INTO dbine_lk_parent SET id = 1, `nom'bre` = \"Argentina\"".to_string(),
        format!("INSERT INTO dbine_lk_parent SET id = 2, `nom'bre` = {nasty}"),
        "INSERT INTO dbine_lk_parent SET id = 3, `nom'bre` = \"Brasil\"".to_string(),
        "CREATE CLASS dbine_lk_child".to_string(),
        "CREATE PROPERTY dbine_lk_child.parent LINK dbine_lk_parent".to_string(),
        "CREATE CLASS dbine_lk_region".to_string(),
        "INSERT INTO dbine_lk_region SET region = \"sur\", num = 3, nombre = \"Sur 3\"".to_string(),
        "INSERT INTO dbine_lk_region SET region = \"norte\", num = 1, nombre = \"Norte 1\""
            .to_string(),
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
    let rid = ["@rid".to_string()];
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
    let by_rid = s.lookup_rows(&parent, &rid, label, "bras", 50).await;
    drop(s);
    let _ = admin.drop_database(DB).await;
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
    let by_rid = by_rid.unwrap();
    assert_eq!(by_rid.len(), 1, "{by_rid:?}");
    assert!(text(&by_rid[0].key[0]).starts_with('#'), "{by_rid:?}");
    assert_eq!(by_rid[0].label.as_deref(), Some("Brasil"));
}
