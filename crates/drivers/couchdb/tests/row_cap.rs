//! The display cap against a real server: a Mango query without a `limit`
//! of its own asks for one past the cap, and when that many come its total
//! is marked as not exact ("5.000+"); one with its own `limit`, or under
//! the cap, stays exact. Deletes its database at the end.
//!
//! ```sh
//! DBINE_TEST_COUCHDB_URL=http://admin:secret@localhost:25202 \
//!   cargo test -p dbine-driver-couchdb --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::fmt::Write;

const DB: &str = "rowcap_nonsql_couchdb";
const CAP: usize = 50;

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_COUCHDB_URL").ok()?;
    let rest = url.strip_prefix("http://")?;
    let (auth, host) = rest.split_once('@')?;
    let (user, pass) = auth.split_once(':')?;
    let (h, p) = host.trim_end_matches('/').split_once(':')?;
    Some(ConnectionConfig {
        driver: "couchdb".into(),
        host: h.into(),
        port: p.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, q: &str, max: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(q, max, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    out
}

/// Deletes the database however the test ends.
struct Cleanup(ConnectionConfig);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let c = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = &dbine_driver_couchdb::drivers()[0];
                if let Ok(mut s) = d.connect(&c, None).await {
                    let mut out = QueryOutcome::default();
                    let _ = s.execute(&format!("DELETE /{DB}"), 1, &mut out).await;
                }
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn mango_reads_past_the_cap_are_not_exact() {
    let Some(c) = cfg() else { return };
    let d = &dbine_driver_couchdb::drivers()[0];
    let mut s = d.connect(&c, None).await.expect("connect");
    let mut out = QueryOutcome::default();
    let _ = s.execute(&format!("DELETE /{DB}"), 1, &mut out).await;
    let _cleanup = Cleanup(c.clone());
    let mut docs = String::new();
    for i in 0..200 {
        write!(
            docs,
            r#"{}{{"_id": "{i:03}", "n": {i}}}"#,
            if i > 0 { "," } else { "" }
        )
        .unwrap();
    }
    run(
        &mut s,
        &format!("PUT /{DB}\nPOST /{DB}/_bulk_docs\n{{\"docs\": [{docs}]}}"),
        10,
    )
    .await;
    let mut s = d.connect(&c, Some(DB)).await.unwrap();
    let all = run(&mut s, r#"{"selector": {}}"#, CAP).await;
    let r = &all.results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
        (CAP, CAP as u64, true, false)
    );
    let few = run(&mut s, r#"{"selector": {"n": {"$lt": 10}}}"#, CAP).await;
    let r = &few.results[0];
    assert_eq!((r.total_rows, r.total_exact), (10, true));
    let own = run(&mut s, r#"{"selector": {}, "limit": 120}"#, CAP).await;
    let r = &own.results[0];
    assert_eq!(
        (r.rows.len(), r.total_rows, r.truncated, r.total_exact),
        (CAP, 120, true, true)
    );
}
