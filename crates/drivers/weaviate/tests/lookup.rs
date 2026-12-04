//! The cell editor's foreign-key list (`Session::lookup_rows`) against a
//! real Weaviate: a reference's target collection, keyed by `id`, through
//! the driver's own filtered browse (`Like`, case-insensitive on a
//! word-tokenized text, the whole value on a field-tokenized one). Reads
//! `DBINE_TEST_WEAVIATE_URL` (and `DBINE_TEST_WEAVIATE_GRPC_PORT`); its
//! collections are `DbineLk*`, dropped before asserting.
//!
//! ```sh
//! DBINE_TEST_WEAVIATE_URL=http://127.0.0.1:25067 DBINE_TEST_WEAVIATE_GRPC_PORT=25068 \
//!   cargo test -p dbine-driver-weaviate --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, Error, LookupRow, ObjectRef, QueryOutcome, Session};
use serde_json::json;

/// A value holding every character that could end a literal or a statement,
/// and the LIKE wildcards (not Weaviate's `*` and `?`, which it can't
/// search for).
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

const AUTHOR: &str = "DbineLkAuthor";
const ARTICLE: &str = "DbineLkArticle";

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "weaviate".into(),
        host: url.into(),
        ..Default::default()
    };
    if let Ok(p) = std::env::var("DBINE_TEST_WEAVIATE_GRPC_PORT") {
        c.options.insert("grpc_port".into(), p);
    }
    c
}

/// Runs one console request; its error as text.
async fn exec(s: &mut Box<dyn Session>, text: &str) -> std::result::Result<(), String> {
    let mut out = QueryOutcome::default();
    match s.execute(text, 10, &mut out).await {
        Err(e) => Err(format!("{text}: {e}")),
        Ok(()) => match out.error {
            Some(e) => Err(format!("{text}: {e:?}")),
            None => Ok(()),
        },
    }
}

fn uuid(n: u8) -> String {
    format!("00000000-0000-0000-0000-00000000000{n}")
}

fn keys(rows: &[LookupRow]) -> Vec<String> {
    rows.iter()
        .map(|r| r.key[0].as_str().unwrap_or_default().to_string())
        .collect()
}

async fn drop_all(s: &mut Box<dyn Session>) {
    for c in [ARTICLE, AUTHOR] {
        let _ = exec(s, &format!("DELETE /v1/schema/{c}")).await;
    }
}

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_weaviate::drivers().remove(0);
    let mut s = d.connect(&cfg(&url), None).await.expect("connect");
    drop_all(&mut s).await;
    let objects = json!({ "objects": [
        { "class": AUTHOR, "id": uuid(1), "properties": { "name": "Argentina", "code": "c1" } },
        { "class": AUTHOR, "id": uuid(2), "properties": { "name": "Otro Nombre", "code": NASTY } },
        { "class": AUTHOR, "id": uuid(3), "properties": { "name": "Brasil", "code": "c3" } },
    ] });
    let setup = [
        format!(
            r#"POST /v1/schema
{{"class":"{AUTHOR}","vectorizer":"none","properties":[
  {{"name":"name","dataType":["text"],"tokenization":"word"}},
  {{"name":"code","dataType":["text"],"tokenization":"field"}}]}}"#
        ),
        format!(
            r#"POST /v1/schema
{{"class":"{ARTICLE}","vectorizer":"none","properties":[
  {{"name":"title","dataType":["text"]}},
  {{"name":"by","dataType":["{AUTHOR}"]}}]}}"#
        ),
        format!("POST /v1/batch/objects\n{objects}"),
    ];
    let mut failed = None;
    for text in &setup {
        if let Err(e) = exec(&mut s, text).await {
            failed = Some(e);
            break;
        }
    }
    // The schema cache sees the new collections.
    let _ = s.database_schema().await;
    let author = ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: AUTHOR.into(),
    };
    let id = ["id".to_string()];
    let arg = s.lookup_rows(&author, &id, Some("name"), "ARG", 50).await;
    let all = s.lookup_rows(&author, &id, Some("name"), "", 50).await;
    let no_label = s.lookup_rows(&author, &id, None, "zzz", 50).await;
    let limited = s.lookup_rows(&author, &id, Some("name"), "", 2).await;
    let whole = s
        .lookup_rows(&author, &id, Some("code"), "b\"c\\d;e%f_g!h[", 50)
        .await;
    let across_words = s.lookup_rows(&author, &id, Some("name"), "o N", 50).await;
    drop_all(&mut s).await;
    if let Some(e) = failed {
        panic!("setup: {e}");
    }
    let arg = arg.unwrap();
    assert_eq!(keys(&arg), [uuid(1)]);
    assert_eq!(arg[0].label.as_deref(), Some("Argentina"));
    assert_eq!(keys(&all.unwrap()), [uuid(1), uuid(2), uuid(3)], "by id");
    let no_label = no_label.unwrap();
    assert_eq!(no_label.len(), 3);
    assert!(no_label.iter().all(|r| r.label.is_none()));
    assert_eq!(keys(&limited.unwrap()), [uuid(1), uuid(2)]);
    let whole = whole.unwrap();
    assert_eq!(keys(&whole), [uuid(2)], "a field-tokenized text, as is");
    assert_eq!(whole[0].label.as_deref(), Some(NASTY));
    // Word by word, a search across words can't run on the server: an
    // error the list shows, not "no lookup on this engine".
    match across_words {
        Err(Error::Query(m)) => assert!(m.contains("palabra"), "{m}"),
        other => panic!("{other:?}"),
    }
}
