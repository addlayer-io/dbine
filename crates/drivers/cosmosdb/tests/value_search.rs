//! Value search ("Buscar en la base" › Datos) against the Linux emulator
//! (ignored by default), as in `tests/integration.rs`:
//!
//! ```sh
//! DBINE_TEST_COSMOSDB_URL=https://localhost:25203 \
//!   cargo test -p dbine-driver-cosmosdb --test value_search -- --ignored
//! ```
//! The key defaults to the emulator's well-known one
//! (`DBINE_TEST_COSMOSDB_KEY` overrides it).

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{candidates, ValueMatch, ValueSearch};
use dbine_driver::{ConnectionConfig, Driver, ObjectRef, Session};
use dbine_driver_cosmosdb::auth_header;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const EMULATOR_KEY: &str =
    "C2y6yDjf5/R+ob0N8A7Cgv30VRDJIWEHLM+4QDU5DE2nQ9nDuVTqobD4b8mGGyPMbIZnqyMsEcaGQy67XIw/Jw==";

fn cfg(url: &str, key: &str, db: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "cosmosdb".into(),
        host: url.into(),
        database: db.into(),
        trust_server_certificate: true,
        ..Default::default()
    };
    c.options.insert("account_key".into(), key.into());
    c
}

/// A raw signed REST call, to create what the (read-only) driver can't.
async fn rest(
    url: &str,
    key: &str,
    (method, rtype, link, path): (&str, &str, &str, &str),
    body: Option<Value>,
    pk: Option<&str>,
) -> u16 {
    let http = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let date = chrono::Utc::now()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let mut rq = http
        .request(method.parse().unwrap(), format!("{url}{path}"))
        .header(
            "Authorization",
            auth_header(key, method, rtype, link, &date).unwrap(),
        )
        .header("x-ms-date", date)
        .header("x-ms-version", "2018-12-31");
    if let Some(pk) = pk {
        rq = rq.header("x-ms-documentdb-partitionkey", json!([pk]).to_string());
    }
    if let Some(b) = body {
        rq = rq
            .header("Content-Type", "application/json")
            .body(b.to_string());
    }
    rq.send().await.unwrap().status().as_u16()
}

fn set(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// (`id`, field) of each hit, searched as the app does: on a read-only
/// session, with the candidates of the container's fields.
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
        key_columns: vec!["id".into()],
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
            let id = h.key.iter().find(|k| k.column == "id");
            let id = id.and_then(|k| k.value.as_str()).unwrap_or("?");
            (id.to_string(), h.column.clone())
        })
        .collect())
}

async fn finds(s: &mut Box<dyn Session>, coll: &ObjectRef) -> Result<(), String> {
    for (value, mode, cs, want) in [
        ("acme", ValueMatch::Contains, false, set(&[("1", "name")])),
        ("ACME", ValueMatch::Contains, true, set(&[])),
        ("a.b*(c", ValueMatch::Contains, false, set(&[("2", "name")])),
        ("1420", ValueMatch::Exact, false, set(&[("1", "qty")])),
        (
            "42",
            ValueMatch::Contains,
            false,
            set(&[("1", "qty"), ("3", "qty")]),
        ),
        ("acme corp", ValueMatch::Exact, false, set(&[("1", "name")])),
        ("AX", ValueMatch::StartsWith, false, set(&[("3", "name")])),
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
    let Ok(url) = std::env::var("DBINE_TEST_COSMOSDB_URL") else {
        return;
    };
    let url = url.trim_end_matches('/').to_string();
    let key = std::env::var("DBINE_TEST_COSMOSDB_KEY").unwrap_or_else(|_| EMULATOR_KEY.into());
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let db = format!("dbine_vs_{n}");
    let db_link = format!("dbs/{db}");
    let db_path = format!("/dbs/{db}");
    let result = async {
        let st = rest(
            &url,
            &key,
            ("POST", "dbs", "", "/dbs"),
            Some(json!({ "id": db })),
            None,
        )
        .await;
        if st != 201 {
            return Err(format!("create database: {st}"));
        }
        let body = json!({ "id": "items", "partitionKey": { "paths": ["/cat"], "kind": "Hash" } });
        let st = rest(
            &url,
            &key,
            ("POST", "colls", &db_link, &format!("{db_path}/colls")),
            Some(body),
            None,
        )
        .await;
        if st != 201 {
            return Err(format!("create container: {st}"));
        }
        for d in [
            json!({ "id": "1", "cat": "a", "name": "Acme Corp", "qty": 1420 }),
            json!({ "id": "2", "cat": "a", "name": "a.b*(c", "qty": 7 }),
            json!({ "id": "3", "cat": "b", "name": "axb*c", "qty": 42 }),
        ] {
            let pk = d["cat"].as_str().unwrap().to_string();
            let st = rest(
                &url,
                &key,
                (
                    "POST",
                    "docs",
                    &format!("{db_link}/colls/items"),
                    &format!("{db_path}/colls/items/docs"),
                ),
                Some(d),
                Some(&pk),
            )
            .await;
            if st != 201 {
                return Err(format!("insert: {st}"));
            }
        }
        let d: std::sync::Arc<dyn Driver> = dbine_driver_cosmosdb::drivers().remove(0);
        let s = d
            .connect(&cfg(&url, &key, &db), None)
            .await
            .map_err(|e| e.to_string())?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        let coll = ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "items".into(),
        };
        finds(&mut ro, &coll).await
    }
    .await;
    rest(
        &url,
        &key,
        ("DELETE", "dbs", &db_link, &db_path),
        None,
        None,
    )
    .await;
    result.unwrap();
}
