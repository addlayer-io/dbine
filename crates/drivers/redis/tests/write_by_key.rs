//! Writes matched by key (`Session::write_rows`: update, upsert, insert only
//! the new keys) against real servers, with the counts each one reports and
//! what it leaves: table rows as hashes on every server, and search index
//! documents (hash and JSON) where the server has search and JSON.
//!
//! `cargo test -p dbine-driver-redis --test write_by_key -- --ignored --test-threads=1`
//!
//! Servers (the `dbine-test-*` containers): `DBINE_TEST_REDIS_URL`
//! (localhost:25400), `DBINE_TEST_VALKEY_URL` (localhost:25401),
//! `DBINE_TEST_DRAGONFLY_URL` (localhost:25407), and with search and JSON
//! `DBINE_TEST_REDIS8_URL` (localhost:27203) and
//! `DBINE_TEST_VALKEY_BUNDLE_URL` (localhost:27204). Each test deletes the
//! keys and indexes it made.

use dbine_driver::transfer::{BatchSource, Cell, RowBatch, TransferColumn};
use dbine_driver::{
    kinds, ConnectionConfig, ObjectRef, QueryOutcome, Session, WriteMode, WriteResult, WriteSpec,
};
use serde_json::Value;

async fn open(driver: &str, env: &str, default: &str) -> Box<dyn Session> {
    let url = std::env::var(env).unwrap_or_else(|_| default.into());
    let rest = url.trim_start_matches("redis://").trim_end_matches('/');
    let (host, port) = rest.rsplit_once(':').unwrap();
    let cfg = ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().unwrap(),
        ..Default::default()
    };
    let d = dbine_driver_redis::drivers()
        .into_iter()
        .find(|d| d.info().id == driver)
        .unwrap();
    assert!(d.write_modes().contains(&WriteMode::InsertNew));
    d.connect(&cfg, None)
        .await
        .unwrap_or_else(|e| panic!("{driver} en {url}: {e}"))
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    if let Err(e) = s.execute(text, 100, &mut out).await {
        panic!("{text}: {e}");
    }
    if let Some(e) = out.error.take() {
        panic!("{text}: {e}");
    }
    out
}

/// The first cell of `text`'s first result, as text (`None` for nil).
async fn one(s: &mut Box<dyn Session>, text: &str) -> Option<String> {
    let out = run(s, text).await;
    let v = out.results.first()?.rows.first()?.first()?.clone();
    match v {
        Value::Null => None,
        Value::String(t) => Some(t),
        other => Some(other.to_string()),
    }
}

struct Rows(Option<RowBatch>);

#[dbine_driver::async_trait]
impl BatchSource for Rows {
    async fn next(&mut self) -> Option<RowBatch> {
        self.0.take()
    }
}

fn text_columns(n: &[&str]) -> Vec<TransferColumn> {
    n.iter()
        .map(|c| TransferColumn {
            name: c.to_string(),
            type_name: "text".into(),
            nullable: true,
        })
        .collect()
}

async fn write(
    s: &mut Box<dyn Session>,
    table: &ObjectRef,
    mode: WriteMode,
    rows: &[(&str, &str)],
) -> dbine_driver::Result<WriteResult> {
    let spec = WriteSpec {
        table: table.clone(),
        columns: vec!["id".into(), "name".into()],
        key: vec!["id".into()],
        mode,
    };
    let batch = RowBatch {
        rows: rows
            .iter()
            .map(|(k, v)| vec![Cell::Text(k.to_string()), Cell::Text(v.to_string())])
            .collect(),
        bytes: 0,
    };
    s.write_rows(
        &spec,
        &text_columns(&["id", "name"]),
        &mut Rows(Some(batch)),
        &|_| {},
    )
    .await
}

fn counts(r: &WriteResult) -> (u64, u64) {
    (r.inserted, r.updated)
}

/// Every mode against keys `<prefix>1` and `<prefix>2` that hold `one` and
/// `two` (and `qty` 1, a field the file doesn't carry); `read` gives a
/// key's `name`, `qty_of` its `qty`.
async fn modes(
    label: &str,
    s: &mut Box<dyn Session>,
    table: &ObjectRef,
    prefix: &str,
    reset: &[String],
    json: bool,
) {
    let read = |k: &str| {
        if json {
            format!("JSON.GET {prefix}{k} $.name")
        } else {
            format!("HGET {prefix}{k} name")
        }
    };
    let qty = |k: &str| {
        if json {
            format!("JSON.GET {prefix}{k} $.qty")
        } else {
            format!("HGET {prefix}{k} qty")
        }
    };
    let name = |v: Option<String>| {
        v.map(|t| {
            t.trim_matches(|c| c == '[' || c == ']' || c == '"')
                .to_string()
        })
    };
    let file = [("1", "ONE"), ("3", "three")];
    for (mode, want, n1, n3) in [
        (WriteMode::Update, (0, 1), Some("ONE"), None),
        (WriteMode::Upsert, (1, 1), Some("ONE"), Some("three")),
        (WriteMode::InsertNew, (1, 0), Some("one"), Some("three")),
    ] {
        run(s, &format!("DEL {prefix}1 {prefix}2 {prefix}3")).await;
        for r in reset {
            run(s, r).await;
        }
        let r = write(s, table, mode, &file)
            .await
            .unwrap_or_else(|e| panic!("{label} {mode:?}: {e}"));
        assert_eq!(counts(&r), want, "{label} {mode:?}");
        assert_eq!(
            name(one(s, &read("1")).await).as_deref(),
            n1,
            "{label} {mode:?}"
        );
        assert_eq!(
            name(one(s, &read("2")).await).as_deref(),
            Some("two"),
            "{label} {mode:?}"
        );
        assert_eq!(
            name(one(s, &read("3")).await).as_deref(),
            n3,
            "{label} {mode:?}"
        );
        // An updated row keeps the fields the file doesn't carry.
        assert_eq!(
            name(one(s, &qty("1")).await).as_deref(),
            Some("1"),
            "{label} {mode:?}"
        );
    }
    // Only the key names a row.
    let spec = WriteSpec {
        table: table.clone(),
        columns: vec!["id".into(), "name".into()],
        key: vec!["name".into()],
        mode: WriteMode::Update,
    };
    let e = s
        .write_rows(
            &spec,
            &text_columns(&["id", "name"]),
            &mut Rows(None),
            &|_| {},
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("solo por su key"), "{label}: {e}");
    run(s, &format!("DEL {prefix}1 {prefix}2 {prefix}3")).await;
    eprintln!("{label}: ok");
}

fn obj(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

/// Table rows as hashes `<table>:<id>`, every key deleted afterwards even
/// when a case fails.
async fn hashes(driver: &'static str, env: &'static str, default: &'static str) {
    let t = format!("dbine_e2e_imk_{}", std::process::id());
    let t2 = t.clone();
    let r = tokio::spawn(async move {
        let t = t2;
        let mut s = open(driver, env, default).await;
        let reset = vec![
            format!("HSET {t}:1 id 1 name one qty 1"),
            format!("HSET {t}:2 id 2 name two qty 2"),
        ];
        modes(
            &format!("{driver} hashes"),
            &mut s,
            &obj(kinds::TABLE, &t),
            &format!("{t}:"),
            &reset,
            false,
        )
        .await;
    })
    .await;
    let mut s = open(driver, env, default).await;
    run(&mut s, &format!("DEL {t}:1 {t}:2 {t}:3")).await;
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// A search index's documents, on hashes and on JSON. The cases run in a
/// task of their own, so the indexes are dropped even when one fails.
async fn index_documents(driver: &'static str, env: &'static str, default: &'static str) {
    let mut s = open(driver, env, default).await;
    let id = std::process::id();
    let (h, j) = (
        format!("dbine_e2e_imkh_{id}"),
        format!("dbine_e2e_imkj_{id}"),
    );
    run(
        &mut s,
        &format!("FT.CREATE {h} ON HASH PREFIX 1 {h}: SCHEMA name TEXT qty NUMERIC"),
    )
    .await;
    run(
        &mut s,
        &format!(
            "FT.CREATE {j} ON JSON PREFIX 1 {j}: SCHEMA $.name AS name TEXT $.qty AS qty NUMERIC"
        ),
    )
    .await;
    let (h2, j2) = (h.clone(), j.clone());
    let r = tokio::spawn(async move {
        let (h, j) = (h2, j2);
        let mut s = open(driver, env, default).await;
        let hash_reset = vec![
            format!("HSET {h}:1 name one qty 1"),
            format!("HSET {h}:2 name two qty 2"),
        ];
        let json_reset = vec![
            format!("JSON.SET {j}:1 $ '{{\"name\":\"one\",\"qty\":1}}'"),
            format!("JSON.SET {j}:2 $ '{{\"name\":\"two\",\"qty\":2}}'"),
        ];
        modes(
            &format!("{driver} index hash"),
            &mut s,
            &obj(kinds::INDEX, &h),
            &format!("{h}:"),
            &hash_reset,
            false,
        )
        .await;
        modes(
            &format!("{driver} index json"),
            &mut s,
            &obj(kinds::INDEX, &j),
            &format!("{j}:"),
            &json_reset,
            true,
        )
        .await;
    })
    .await;
    run(&mut s, &format!("FT.DROPINDEX {h}")).await;
    run(&mut s, &format!("FT.DROPINDEX {j}")).await;
    if let Err(e) = r {
        std::panic::resume_unwind(e.into_panic());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_by_key_redis() {
    hashes("redis", "DBINE_TEST_REDIS_URL", "localhost:25400").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_by_key_valkey() {
    hashes("valkey", "DBINE_TEST_VALKEY_URL", "localhost:25401").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_by_key_dragonfly() {
    hashes("dragonfly", "DBINE_TEST_DRAGONFLY_URL", "localhost:25407").await;
    index_documents("dragonfly", "DBINE_TEST_DRAGONFLY_URL", "localhost:25407").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_by_key_redis8_search() {
    index_documents("redis", "DBINE_TEST_REDIS8_URL", "localhost:27203").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_by_key_valkey_bundle_search() {
    index_documents("valkey", "DBINE_TEST_VALKEY_BUNDLE_URL", "localhost:27204").await;
}
