//! Value search ("Buscar en la base" › Datos) against a real Chroma,
//! ignored by default. Container as in `tests/data.rs`:
//!
//! ```sh
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 \
//!   cargo test -p dbine-driver-chroma --test value_search -- --ignored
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

#[tokio::test]
#[ignore]
async fn finds_values() {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        return;
    };
    let d: Arc<dyn Driver> = dbine_driver_chroma::drivers().remove(0);
    let c = ConnectionConfig {
        driver: "chroma".into(),
        host: url,
        ..Default::default()
    };
    let mut rw = d.connect(&c, None).await.expect("connect");
    let name = unique("dbine_vs_");
    let result = async {
        run(
            &mut rw,
            &format!(
                r#"POST /collections
{{"name":"{name}"}}

POST /collections/{name}/add
{{"ids":["a","b"],
  "embeddings":[[0.1,0.2],[0.3,0.4]],
  "documents":["Acme Corp report","other"],
  "metadatas":[{{"title":"Acme Corp","qty":1420}},{{"title":"other","qty":7}}]}}"#
            ),
        )
        .await?;
        let mut s = read_only(&d, &c).await?;
        expect(
            &mut s,
            &coll(&name),
            &[
                // Contains: the documents.
                ("Acme", ValueMatch::Contains, set(&[("a", "document")])),
                // Exact: the documents and the metadata.
                ("Acme Corp", ValueMatch::Exact, set(&[("a", "title")])),
                ("1420", ValueMatch::Exact, set(&[("a", "qty")])),
                (HOSTILE, ValueMatch::Exact, set(&[])),
                (HOSTILE, ValueMatch::Contains, set(&[])),
            ],
        )
        .await
    }
    .await;
    let _ = run(&mut rw, &format!("DELETE /collections/{name}")).await;
    result.unwrap();
}
