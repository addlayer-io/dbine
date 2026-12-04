//! The cell editor's foreign-key list (`Session::lookup_rows`) against a
//! real server: `FETCH FIRST n ROWS ONLY`, the search bound as `:1`. Reads
//! `DBINE_TEST_ORACLE_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_ORACLE_URL=oracle://dbine:Dbine123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, LookupRow, ObjectRef, ParamValue, QueryOutcome, Session};
use serde_json::Value;

/// A label holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_ORACLE_URL").ok()?;
    let rest = url.strip_prefix("oracle://")?;
    let (cred, addr) = rest.rsplit_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (hostport, service) = addr.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    let mut c = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    c.options.insert("service".into(), service.into());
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

const DROPS: [&str; 3] = [
    "DROP TABLE \"dbine_lk_child\" PURGE",
    "DROP TABLE \"dbine_lk_parent\" PURGE",
    "DROP TABLE \"dbine_lk_region\" PURGE",
];

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_oracle::drivers()
        .into_iter()
        .find(|d| d.info().id == "oracle")
        .unwrap();
    let mut s = d.connect(&c, None).await.unwrap();
    for sql in DROPS {
        let _ = exec(&mut s, sql).await;
    }
    let nasty = d.param_literal(&ParamValue::Text(NASTY.into())).unwrap();
    let setup = [
        "CREATE TABLE \"dbine_lk_parent\" (\"id\" NUMBER(10) PRIMARY KEY, \"nom'bre\" VARCHAR2(100) NOT NULL)".to_string(),
        "INSERT INTO \"dbine_lk_parent\" VALUES (1, 'Argentina')".to_string(),
        format!("INSERT INTO \"dbine_lk_parent\" VALUES (2, {nasty})"),
        "INSERT INTO \"dbine_lk_parent\" VALUES (3, 'Brasil')".to_string(),
        "CREATE TABLE \"dbine_lk_child\" (\"id\" NUMBER(10) PRIMARY KEY, \"parent_id\" NUMBER(10) REFERENCES \"dbine_lk_parent\" (\"id\"))".to_string(),
        "CREATE TABLE \"dbine_lk_region\" (\"region\" VARCHAR2(10), \"num\" NUMBER(10), \"nombre\" VARCHAR2(40), PRIMARY KEY (\"region\", \"num\"))".to_string(),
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
    let owner = c.username.clone().unwrap().to_uppercase();
    let table = |name: &str| ObjectRef {
        kind: "table".into(),
        schema: Some(owner.clone()),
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

/// `currency(code char(3) PRIMARY KEY, rate decimal)`: the key is its own
/// label (the only text column), selected once; a column named twice in
/// the list is ambiguous here (ORA-00960).
#[tokio::test]
#[ignore]
async fn a_text_key_is_its_own_label() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_oracle::drivers()
        .into_iter()
        .find(|d| d.info().id == "oracle")
        .unwrap();
    let mut s = d.connect(&c, None).await.unwrap();
    let drop = "DROP TABLE \"dbine_lk_currency\" PURGE";
    let _ = exec(&mut s, drop).await;
    let mut failed = None;
    for sql in [
        "CREATE TABLE \"dbine_lk_currency\" (\"code\" char(3) PRIMARY KEY, \"rate\" number(10, 4))",
        "INSERT INTO \"dbine_lk_currency\" VALUES ('ARS', 1)",
        "INSERT INTO \"dbine_lk_currency\" VALUES ('BRL', 2)",
        "INSERT INTO \"dbine_lk_currency\" VALUES ('USD', 3)",
    ] {
        if let Err(e) = exec(&mut s, sql).await {
            failed = Some(e);
            break;
        }
    }
    let t = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: "dbine_lk_currency".into(),
    };
    let code = ["code".to_string()];
    let all = s.lookup_rows(&t, &code, Some("code"), "", 50).await;
    let some = s.lookup_rows(&t, &code, Some("code"), "s", 50).await;
    let _ = exec(&mut s, drop).await;
    if let Some(e) = failed {
        panic!("setup: {e}");
    }
    let labels = |r: dbine_driver::Result<Vec<LookupRow>>| -> Vec<Option<String>> {
        r.unwrap().into_iter().map(|r| r.label).collect()
    };
    assert_eq!(
        labels(all),
        [Some("ARS".into()), Some("BRL".into()), Some("USD".into())]
    );
    assert_eq!(labels(some), [Some("ARS".into()), Some("USD".into())]);
}
