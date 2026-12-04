//! The cell editor's foreign-key list (`Session::lookup_rows`) against a
//! real HelixDB: an edge's end label, keyed by `$id`, through the driver's
//! own filtered browse (`contains`, which is case-sensitive), the search
//! one JSON string. Reads `DBINE_TEST_HELIXDB_URL`; its label is
//! `dbine_it_lk_person`, removed before asserting.
//!
//! ```sh
//! DBINE_TEST_HELIXDB_URL=http://127.0.0.1:25096 \
//!   cargo test -p dbine-driver-helixdb --test lookup -- --ignored
//! ```

mod common;

use common::{cfg, clean, connect, object, run, url, write};
use dbine_driver::LookupRow;

/// A value holding every character that could end a literal or a statement,
/// and the LIKE wildcards.
const NASTY: &str = "a'b\"c\\d;e%f_g!h[i";

const PERSON: &str = "dbine_it_lk_person";

fn labels(rows: &[LookupRow]) -> Vec<String> {
    rows.iter()
        .map(|r| r.label.clone().unwrap_or_default())
        .collect()
}

#[tokio::test]
#[ignore]
async fn lookup_survives_quotes_backslashes_and_semicolons() {
    let Some(url) = url() else { return };
    clean(&url, &[PERSON], &[], &[]).await;
    let mut s = connect(&cfg(&url, false)).await.expect("connect");
    let mut failed = None;
    for (i, name) in ["Argentina", NASTY, "Brasil"].iter().enumerate() {
        let value = serde_json::to_string(name).unwrap();
        let root = format!(
            r#"{{"add_n":{{"label":"{PERSON}","properties":[["name",{{"value":{{"string":{value}}}}}]]}}}}"#
        );
        if let Err(e) = run(&mut s, &write(&format!("p{i}"), &root)).await {
            failed = Some(e.to_string());
            break;
        }
    }
    let person = object(dbine_driver_helixdb::LABEL, PERSON);
    let id = ["$id".to_string()];
    let label = Some("name");
    let arg = s.lookup_rows(&person, &id, label, "Arg", 50).await;
    let upper = s.lookup_rows(&person, &id, label, "ARG", 50).await;
    let nasty = s
        .lookup_rows(&person, &id, label, "b\"c\\d;e%f_g!h[", 50)
        .await;
    let percent = s.lookup_rows(&person, &id, label, "%", 50).await;
    let all = s.lookup_rows(&person, &id, label, "", 50).await;
    let no_label = s.lookup_rows(&person, &id, None, "zzz", 50).await;
    let limited = s.lookup_rows(&person, &id, label, "", 2).await;
    drop(s);
    clean(&url, &[PERSON], &[], &[]).await;
    if let Some(e) = failed {
        panic!("setup: {e}");
    }
    assert_eq!(labels(&arg.unwrap()), ["Argentina"]);
    assert!(upper.unwrap().is_empty(), "contains is case-sensitive");
    assert_eq!(labels(&nasty.unwrap()), [NASTY]);
    assert_eq!(labels(&percent.unwrap()), [NASTY], "% matches itself");
    let all = all.unwrap();
    let mut got = labels(&all);
    got.sort();
    assert_eq!(got, ["Argentina", "Brasil", NASTY]);
    assert!(all.iter().all(|r| !r.key[0].is_null()));
    let no_label = no_label.unwrap();
    assert_eq!(no_label.len(), 3);
    assert!(no_label.iter().all(|r| r.label.is_none()));
    assert_eq!(limited.unwrap().len(), 2);
}
