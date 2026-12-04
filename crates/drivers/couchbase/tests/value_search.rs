//! Value search ("Buscar en la base" › Datos) against a real server
//! (ignored by default), on the node of `integration.rs` once initialized.
//! It uses a collection of its own in the `dbine_script0` bucket, creating
//! the bucket (and dropping it after) when it isn't there:
//!
//! ```sh
//! DBINE_TEST_COUCHBASE_URL=http://localhost:25893 DBINE_TEST_COUCHBASE_MGMT_PORT=25891 \
//!   cargo test -p dbine-driver-couchbase --test value_search -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{candidates, ValueMatch, ValueSearch};
use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

const BUCKET: &str = "dbine_script0";

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_COUCHBASE_URL").ok()?).expect("URL");
    let mut c = ConnectionConfig {
        driver: "couchbase".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some("Administrator".into()),
        password: Some("secreto1".into()),
        ..Default::default()
    };
    c.options.insert(
        "mgmt_port".into(),
        std::env::var("DBINE_TEST_COUCHBASE_MGMT_PORT").unwrap_or_else(|_| "8091".into()),
    );
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, q: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(q, 100, &mut out)
        .await
        .map(|_| out)
        .map_err(|e| format!("{e}\n{q}"))
}

/// Retries `q` for a minute: a new bucket or collection takes a moment
/// to accept statements.
async fn run_soon(s: &mut Box<dyn Session>, q: &str) -> Result<(), String> {
    let start = Instant::now();
    loop {
        match run(s, q).await {
            Ok(_) => return Ok(()),
            Err(e) if start.elapsed() < Duration::from_secs(60) => {
                eprintln!("waiting: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

fn set(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// (`_id`, field) of each hit, searched as the app does: on a read-only
/// session, with the candidates of the collection's fields.
async fn hits(
    s: &mut Box<dyn Session>,
    coll: &ObjectRef,
    value: &str,
    mode: ValueMatch,
    case_sensitive: bool,
) -> Result<BTreeSet<(String, String)>, String> {
    let cols = s.columns(coll).await.map_err(|e| e.to_string())?;
    let search = ValueSearch {
        table: Some(coll.clone()),
        columns: candidates(
            cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())),
            value,
            mode,
            &[],
        ),
        key_columns: vec!["_id".into()],
        value: value.into(),
        mode,
        case_sensitive,
        ..Default::default()
    };
    let report = s
        .search_values(&search)
        .await
        .map_err(|e| format!("{value}: {e}"))?
        .ok_or("no native search")?;
    Ok(report
        .hits
        .iter()
        .map(|h| {
            let id = h.key.iter().find(|k| k.column == "_id");
            let id = id.and_then(|k| k.value.as_str()).unwrap_or("?");
            (id.to_string(), h.column.clone())
        })
        .collect())
}

const HOSTILE: &str = "a\"b\\";

async fn finds(s: &mut Box<dyn Session>, coll: &ObjectRef) -> Result<(), String> {
    for (value, mode, cs, want) in [
        (
            "acme",
            ValueMatch::Contains,
            false,
            set(&[("d1", "name"), ("d3", HOSTILE)]),
        ),
        ("Acme", ValueMatch::Contains, true, set(&[("d1", "name")])),
        (
            "a.b*(c",
            ValueMatch::Contains,
            false,
            set(&[("d2", "name")]),
        ),
        ("50%_", ValueMatch::Contains, false, set(&[("d4", "name")])),
        ("1420", ValueMatch::Exact, false, set(&[("d1", "qty")])),
        (
            "42",
            ValueMatch::Contains,
            false,
            set(&[("d1", "qty"), ("d3", "qty")]),
        ),
        (
            "acme corp",
            ValueMatch::Exact,
            false,
            set(&[("d1", "name")]),
        ),
        // The document key is searched too.
        ("d2", ValueMatch::Exact, false, set(&[("d2", "_id")])),
        // A hostile value is data: no hit, no error.
        ("x'\"\\;--.*(", ValueMatch::Contains, false, set(&[])),
    ] {
        let got = hits(s, coll, value, mode, cs).await?;
        if got != want {
            return Err(format!("{value} {mode:?} {cs}: {got:?}"));
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore]
async fn finds_values() {
    let Some(c) = cfg() else { return };
    let d: std::sync::Arc<dyn Driver> = dbine_driver_couchbase::drivers().remove(0);
    let mut rw = d.connect(&c, None).await.expect("connect");
    let made_bucket = !rw
        .list_databases()
        .await
        .unwrap()
        .contains(&BUCKET.to_string());
    if made_bucket {
        rw.create_database(BUCKET).await.expect("bucket");
    }
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let name = format!("dbine_vs_{n}");
    let path = format!("{BUCKET}._default.{name}");
    let coll = ObjectRef {
        kind: "collection".into(),
        schema: Some(format!("{BUCKET}._default")),
        name: name.clone(),
    };
    let result = async {
        run_soon(&mut rw, &format!("CREATE COLLECTION {path}")).await?;
        run_soon(&mut rw, &format!("CREATE PRIMARY INDEX ON {path}")).await?;
        run(
            &mut rw,
            &format!(
                r#"INSERT INTO {path} (KEY, VALUE) VALUES
  ("d1", {{ "name": "Acme Corp", "qty": 1420 }}),
  ("d2", {{ "name": "a.b*(c", "qty": 7 }}),
  ("d3", {{ "name": "axb*c", "qty": 42, "a\"b\\": "hostile acme" }}),
  ("d4", {{ "name": "50%_off", "qty": 1 }})"#
            ),
        )
        .await?;
        let s = d.connect(&c, None).await.map_err(|e| e.to_string())?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        finds(&mut ro, &coll).await
    }
    .await;
    let _ = run(&mut rw, &format!("DROP COLLECTION {path}")).await;
    if made_bucket {
        let _ = rw.drop_database(BUCKET).await;
    }
    result.unwrap();
}
