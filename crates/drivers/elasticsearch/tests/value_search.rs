//! Value search ("Buscar en la base" › Datos) against real servers, ignored
//! by default. Containers as in `tests/integration.rs`:
//!
//! ```sh
//! DBINE_TEST_ELASTICSEARCH_URL=http://localhost:25520 DBINE_TEST_OPENSEARCH_URL=http://localhost:25521 \
//!   DBINE_TEST_OPENDISTRO_URL=http://localhost:25524 \
//!   cargo test -p dbine-driver-elasticsearch --test value_search -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{candidates, ValueMatch, ValueSearch};
use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use std::collections::BTreeSet;

fn driver(id: &str) -> std::sync::Arc<dyn Driver> {
    dbine_driver_elasticsearch::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
}

fn config(id: &str, url: &str) -> ConnectionConfig {
    ConnectionConfig {
        driver: id.into(),
        host: url.into(),
        ..Default::default()
    }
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

/// (`_id`, column) of each hit, searched as the app does: on a read-only
/// session, with the candidates of the index's fields.
async fn hits(
    s: &mut Box<dyn Session>,
    index: &ObjectRef,
    value: &str,
    mode: ValueMatch,
    case_sensitive: bool,
) -> Result<BTreeSet<(String, String)>, String> {
    let cols = s.columns(index).await.map_err(|e| e.to_string())?;
    let search = ValueSearch {
        table: Some(index.clone()),
        columns: candidates(
            cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())),
            value,
            mode,
            &[],
        ),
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

async fn finds(s: &mut Box<dyn Session>, index: &ObjectRef) -> Result<(), String> {
    for (value, mode, cs, want) in [
        ("acme", ValueMatch::Contains, false, set(&[("1", "title")])),
        (
            "AC-1",
            ValueMatch::Exact,
            false,
            set(&[("1", "sku"), ("3", "sku")]),
        ),
        ("AC-1", ValueMatch::Exact, true, set(&[("1", "sku")])),
        ("off*?", ValueMatch::Contains, false, set(&[("2", "title")])),
        (
            "ac-",
            ValueMatch::StartsWith,
            false,
            set(&[("1", "sku"), ("3", "sku")]),
        ),
        ("1420", ValueMatch::Exact, false, set(&[("1", "qty")])),
        // ISO, epoch milliseconds and a custom format: the server's range
        // finds all three.
        (
            "2024-01-05",
            ValueMatch::Exact,
            false,
            set(&[("1", "born"), ("2", "seen"), ("3", "day")]),
        ),
        // A hostile value is data: no hit, no error.
        ("x\"}'\\;--", ValueMatch::Contains, false, set(&[])),
    ] {
        let got = hits(s, index, value, mode, cs).await?;
        if got != want {
            return Err(format!("{value} {mode:?} {cs}: {got:?}"));
        }
    }
    Ok(())
}

async fn finds_values_on(id: &str, url: &str) {
    let d = driver(id);
    let c = config(id, url);
    let mut rw = d.connect(&c, None).await.expect("connect");
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("dbine-vs-{}-{n}", std::process::id());
    let index = ObjectRef {
        kind: "index".into(),
        schema: None,
        name: name.clone(),
    };
    let result = async {
        run(
            &mut rw,
            &format!(
                r#"PUT /{name}
{{"mappings": {{"properties": {{
  "title": {{"type": "text", "fields": {{"keyword": {{"type": "keyword"}}}}}},
  "sku": {{"type": "keyword"}},
  "qty": {{"type": "long"}},
  "born": {{"type": "date"}},
  "seen": {{"type": "date", "format": "epoch_millis"}},
  "day": {{"type": "date", "format": "dd/MM/yyyy"}}
}}}}}}

POST /_bulk?refresh=true
{{"index":{{"_index":"{name}","_id":"1"}}}}
{{"title":"Acme Corp","sku":"AC-1","qty":1420,"born":"2024-01-05T10:00:00Z"}}
{{"index":{{"_index":"{name}","_id":"2"}}}}
{{"title":"50%_off*?","sku":"x","qty":7,"seen":1704448800000}}
{{"index":{{"_index":"{name}","_id":"3"}}}}
{{"title":"other","sku":"ac-1","qty":42,"day":"05/01/2024"}}
"#
            ),
        )
        .await?;
        let s = d.connect(&c, None).await.map_err(|e| e.to_string())?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        finds(&mut ro, &index).await
    }
    .await;
    let _ = run(&mut rw, &format!("DELETE /{name}")).await;
    result.unwrap_or_else(|e| panic!("{id}: {e}"));
}

#[tokio::test]
#[ignore]
async fn finds_values() {
    for (id, var) in [
        ("elasticsearch", "DBINE_TEST_ELASTICSEARCH_URL"),
        ("opensearch", "DBINE_TEST_OPENSEARCH_URL"),
        ("opendistro", "DBINE_TEST_OPENDISTRO_URL"),
    ] {
        if let Ok(url) = std::env::var(var) {
            finds_values_on(id, &url).await;
        }
    }
}
