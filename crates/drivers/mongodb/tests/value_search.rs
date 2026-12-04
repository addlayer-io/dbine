//! Value search ("Buscar en la base" › Datos) against a real server, ignored
//! by default. Container as in `tests/integration.rs`:
//!
//! ```sh
//! DBINE_TEST_MONGODB_URL=mongodb://root:secret@localhost:25201/?authSource=admin \
//!   cargo test -p dbine-driver-mongodb --test value_search -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{candidates, ValueMatch, ValueSearch};
use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use std::collections::BTreeSet;

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_MONGODB_URL").ok()?;
    let mut c = ConnectionConfig {
        driver: "mongodb".into(),
        database: "dbine_it".into(),
        ..Default::default()
    };
    c.options.insert("connection_string".into(), url);
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(text, 100, &mut out)
        .await
        .map(|_| out)
        .map_err(|e| e.to_string())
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
            (
                id.map(|k| k.value.to_string()).unwrap_or_default(),
                h.column.clone(),
            )
        })
        .collect())
}

async fn finds(s: &mut Box<dyn Session>, coll: &ObjectRef) -> Result<(), String> {
    for (value, mode, cs, want) in [
        ("acme", ValueMatch::Contains, false, set(&[("1", "name")])),
        ("ACME", ValueMatch::Contains, true, set(&[])),
        ("a.b*(c", ValueMatch::Contains, false, set(&[("2", "name")])),
        ("1420", ValueMatch::Exact, false, set(&[("1", "qty")])),
        ("acme corp", ValueMatch::Exact, false, set(&[("1", "name")])),
        ("ax", ValueMatch::StartsWith, false, set(&[("3", "name")])),
        (
            "2024-01-05",
            ValueMatch::Contains,
            false,
            set(&[("1", "born")]),
        ),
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
    let d: std::sync::Arc<dyn Driver> = dbine_driver_mongodb::drivers()[0].clone();
    let mut rw = d.connect(&c, None).await.expect("connect");
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("dbine_vs_{}_{n}", std::process::id());
    let coll = ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.clone(),
    };
    let result = async {
        run(
            &mut rw,
            &format!(
                r#"db.getCollection("{name}").insertMany([
                     {{ _id: 1, name: "Acme Corp", qty: 1420, born: ISODate("2024-01-05T10:00:00Z") }},
                     {{ _id: 2, name: "a.b*(c", qty: 7 }},
                     {{ _id: 3, name: "axb*c", qty: 42 }},
                   ])"#
            ),
        )
        .await?;
        let s = d.connect(&c, None).await.map_err(|e| e.to_string())?;
        let mut ro: Box<dyn Session> = Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        finds(&mut ro, &coll).await
    }
    .await;
    let _ = run(&mut rw, &format!("db.getCollection(\"{name}\").drop()")).await;
    result.unwrap();
}
