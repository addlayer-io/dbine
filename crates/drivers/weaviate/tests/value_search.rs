//! Value search ("Buscar en la base" › Datos) against a real Weaviate,
//! ignored by default. Container as in `tests/integration.rs`:
//!
//! ```sh
//! DBINE_TEST_WEAVIATE_URL=http://127.0.0.1:25067 DBINE_TEST_WEAVIATE_GRPC_PORT=25068 \
//!   cargo test -p dbine-driver-weaviate --test value_search -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::value_search::{candidates, ValueMatch, ValueSearch, ValueSearchReport};
use dbine_driver::{ConnectionConfig, Driver, ObjectRef, QueryOutcome, Session};
use std::collections::BTreeSet;
use std::sync::Arc;

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out)
        .await
        .map(|_| out)
        .map_err(|e| format!("{e}\n{text}"))
}

fn coll(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

/// The session the app searches on: read-only.
async fn read_only(d: &Arc<dyn Driver>, c: &ConnectionConfig) -> Result<Box<dyn Session>, String> {
    let s = d.connect(c, None).await.map_err(|e| e.to_string())?;
    Ok(Box::new(ReadOnlySession::with_dialect(
        s,
        d.script_dialect(),
    )))
}

/// The search of `value` in `table`, with the candidates of its columns.
async fn search(
    s: &mut Box<dyn Session>,
    table: &ObjectRef,
    value: &str,
    mode: ValueMatch,
) -> Result<ValueSearchReport, String> {
    let cols = s.columns(table).await.map_err(|e| e.to_string())?;
    let search = ValueSearch {
        table: Some(table.clone()),
        columns: candidates(
            cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())),
            value,
            mode,
            &[],
        ),
        value: value.into(),
        mode,
        ..Default::default()
    };
    s.search_values(&search)
        .await
        .map_err(|e| format!("{value}: {e}"))?
        .ok_or_else(|| "no native search".to_string())
}

/// (row id, column) pairs.
type Hits = BTreeSet<(String, String)>;

/// (row id, column) of each hit; a renamed column without its prefix.
fn hits(r: &ValueSearchReport) -> Hits {
    r.hits
        .iter()
        .map(|h| {
            let id = h
                .key
                .iter()
                .find(|k| k.column == "id")
                .map(|k| match &k.value {
                    serde_json::Value::String(s) => s.clone(),
                    v => v.to_string(),
                });
            let col = ["payload.", "metadata.", "properties."]
                .iter()
                .find_map(|p| h.column.strip_prefix(p))
                .unwrap_or(&h.column);
            (id.unwrap_or_default(), col.to_string())
        })
        .collect()
}

fn set(items: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// Each search and the hits it must give.
async fn expect(
    s: &mut Box<dyn Session>,
    table: &ObjectRef,
    cases: &[(&str, ValueMatch, Hits)],
) -> Result<(), String> {
    for (value, mode, want) in cases {
        let r = search(s, table, value, *mode).await?;
        if hits(&r) != *want {
            return Err(format!("{value} {mode:?}: {:?}", hits(&r)));
        }
    }
    Ok(())
}

fn unique(prefix: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("{prefix}{}{n}", std::process::id())
}

/// The value the injection checks search: quotes, a backslash, wildcards
/// and a `;`.
const HOSTILE: &str = "x\"'\\*%_;";

const U1: &str = "00000000-0000-0000-0000-000000000001";
const U2: &str = "00000000-0000-0000-0000-000000000002";

#[tokio::test]
#[ignore]
async fn finds_values() {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_URL") else {
        return;
    };
    let d: Arc<dyn Driver> = dbine_driver_weaviate::drivers().remove(0);
    let mut c = ConnectionConfig {
        driver: "weaviate".into(),
        host: url,
        ..Default::default()
    };
    if let Ok(p) = std::env::var("DBINE_TEST_WEAVIATE_GRPC_PORT") {
        c.options.insert("grpc_port".into(), p);
    }
    let mut rw = d.connect(&c, None).await.expect("connect");
    let name = unique("DbineVs");
    let result = async {
        run(
            &mut rw,
            &format!(
                r#"POST /v1/schema
{{"class":"{name}","properties":[
  {{"name":"title","dataType":["text"]}},
  {{"name":"qty","dataType":["int"]}}],"vectorizer":"none"}}

POST /v1/batch/objects
{{"objects":[
 {{"class":"{name}","id":"{U1}","properties":{{"title":"Acme Corp","qty":1420}},"vector":[0.1,0.2]}},
 {{"class":"{name}","id":"{U2}","properties":{{"title":"other","qty":7}},"vector":[0.3,0.4]}}]}}"#
            ),
        )
        .await?;
        let mut s = read_only(&d, &c).await?;
        // The search browses the collection as the explorer knows it.
        s.list_objects().await.map_err(|e| e.to_string())?;
        expect(
            &mut s,
            &coll(&name),
            &[
                ("Acme", ValueMatch::Contains, set(&[(U1, "title")])),
                ("acme corp", ValueMatch::Exact, set(&[(U1, "title")])),
                ("1420", ValueMatch::Exact, set(&[(U1, "qty")])),
                (HOSTILE, ValueMatch::Contains, set(&[])),
            ],
        )
        .await
    }
    .await;
    let _ = run(&mut rw, &format!("DELETE /v1/schema/{name}")).await;
    result.unwrap();
}
