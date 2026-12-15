//! The display cap against a real server: a `find` / `aggregate` past the
//! cap ends at it with a total marked as not exact ("5.000+"), and the
//! count on click (`max_rows` 0) is the server's `$count`, equal to the real
//! number, for a filter, a skip and limit, a pipeline and a command
//! document. Prints the time to the capped grid and to each count on a
//! 1,000,000-document collection, and drops its database at the end.
//!
//! ```sh
//! DBINE_TEST_MONGODB_URL=mongodb://root:secret@localhost:25201/?authSource=admin \
//!   cargo test -p dbine-driver-mongodb --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use mongodb::bson::doc;
use std::time::Instant;

const DB: &str = "rowcap_nonsql_mongodb";
const ROWS: i64 = 1_000_000;
const CAP: usize = 5_000;

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    assert!(out.error.is_none(), "{text}: {:?}", out.error);
    out
}

/// Drops the test's database however the test ends.
struct Drop(mongodb::Client);

impl std::ops::Drop for Drop {
    fn drop(&mut self) {
        let c = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(async { c.database(DB).drop().await })
        })
        .join();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn finds_stop_at_the_cap_and_count_on_the_server() {
    let Ok(url) = std::env::var("DBINE_TEST_MONGODB_URL") else {
        return;
    };
    let client = mongodb::Client::with_uri_str(&url).await.unwrap();
    let _drop = Drop(client.clone());
    let coll = client
        .database(DB)
        .collection::<mongodb::bson::Document>("t");
    coll.drop().await.unwrap();
    let started = Instant::now();
    let mut batch = Vec::with_capacity(50_000);
    for i in 0..ROWS {
        batch.push(doc! { "_id": i, "g": i % 10, "s": format!("row {i}") });
        if batch.len() == 50_000 {
            coll.insert_many(std::mem::take(&mut batch)).await.unwrap();
        }
    }
    eprintln!("fixture: {ROWS} documents in {:?}", started.elapsed());

    let mut cfg = ConnectionConfig {
        driver: "mongodb".into(),
        database: DB.into(),
        ..Default::default()
    };
    cfg.options.insert("connection_string".into(), url);
    let d = dbine_driver_mongodb::drivers().remove(0);
    let mut s = d.connect(&cfg, None).await.unwrap();

    // The capped read: the cap's rows, the total not exact.
    let find = "db.t.find({}).sort({_id: 1})";
    let t = Instant::now();
    let capped = run(&mut s, find, CAP).await;
    let to_grid = t.elapsed();
    let r = &capped.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    // The same rows a larger cap gives first.
    let wider = run(&mut s, find, CAP + 10).await;
    assert_eq!(r.rows[..], wider.results[0].rows[..CAP]);
    // Within the cap: exact.
    let small = run(&mut s, "db.t.find({_id: {$lt: 10}})", CAP).await;
    assert_eq!(
        (small.results[0].total_rows, small.results[0].total_exact),
        (10, true)
    );

    // The count on click, per shape, against the real numbers.
    for (text, real) in [
        (find.to_string(), ROWS as u64),
        ("db.t.find({g: 3})".into(), (ROWS / 10) as u64),
        (
            "db.t.find({g: {$lt: 5}}).skip(1000).limit(300000)".into(),
            300_000,
        ),
        ("db.t.find({}).skip(999990)".into(), 10),
        (
            "db.t.aggregate([{ $match: { g: { $in: [1, 2] } } }, { $project: { s: 1 } }])".into(),
            (ROWS / 5) as u64,
        ),
        (
            r#"{ "find": "t", "filter": { "g": 9 } }"#.into(),
            (ROWS / 10) as u64,
        ),
        // Options a pipeline can't take: the documents counted instead.
        (
            "db.t.find({g: 0}).hint({_id: 1}).max({_id: 100000})".into(),
            10_000,
        ),
    ] {
        let t = Instant::now();
        let out = run(&mut s, &text, 0).await;
        let r = &out.results[0];
        eprintln!("count {text}: {} in {:?}", r.total_rows, t.elapsed());
        assert!(r.rows.is_empty() && r.total_exact, "{text}");
        assert_eq!(r.total_rows, real, "{text}");
    }
    // What the count costs read the old way: every document fetched.
    let t = Instant::now();
    let mut n = 0u64;
    let mut cur = coll.find(doc! {}).await.unwrap();
    while cur.advance().await.unwrap() {
        n += 1;
    }
    eprintln!(
        "time to grid (cap {CAP}): {to_grid:?}; reading all {n} documents instead: {:?}",
        t.elapsed()
    );
}
