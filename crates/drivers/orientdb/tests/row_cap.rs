//! The display cap against a real server: a read past the cap asks for one
//! row past it and stops there, its total marked as not exact ("5.000+");
//! the count on click (`max_rows` 0) is `count(*)` over the statement on
//! the server, equal to the real number (a filter, a LIMIT, a MATCH). Drops
//! its database at the end.
//!
//! ```sh
//! DBINE_TEST_ORIENTDB_URL=root:dbine-test-pass@localhost:22480 \
//!   cargo test -p dbine-driver-orientdb --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::fmt::Write;
use std::time::Instant;

const DB: &str = "rowcap_nonsql_orientdb";
const ROWS: u64 = 20_000;
const CAP: usize = 5_000;

fn cfg(url: &str) -> ConnectionConfig {
    let (auth, hp) = url.rsplit_once('@').unwrap();
    let (user, pass) = auth.split_once(':').unwrap();
    let (host, port) = hp.rsplit_once(':').unwrap();
    ConnectionConfig {
        driver: "orientdb".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// Drops the database however the test ends.
struct Cleanup(ConnectionConfig);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let c = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let d = dbine_driver_orientdb::drivers().remove(0);
                if let Ok(mut s) = d.connect(&c, None).await {
                    let _ = s.drop_database(DB).await;
                }
            })
        })
        .join();
    }
}

#[tokio::test]
#[ignore]
async fn reads_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_ORIENTDB_URL") else {
        return;
    };
    let d = dbine_driver_orientdb::drivers().remove(0);
    let c = cfg(&url);
    let mut admin = d.connect(&c, None).await.expect("connect");
    let _ = admin.drop_database(DB).await;
    let _cleanup = Cleanup(c.clone());
    admin.create_database(DB).await.unwrap();
    let mut s = d.connect(&c, Some(DB)).await.unwrap();
    run(&mut s, "CREATE CLASS T EXTENDS V", 1).await;
    let started = Instant::now();
    let mut i = 0u64;
    while i < ROWS {
        let mut stmt = String::from("INSERT INTO T (n, g) VALUES ");
        for j in 0..1000 {
            if j > 0 {
                stmt.push_str(", ");
            }
            write!(stmt, "({i}, {})", i % 10).unwrap();
            i += 1;
        }
        run(&mut s, &stmt, 1).await;
    }
    eprintln!("fixture: {ROWS} records in {:?}", started.elapsed());

    let sql = "SELECT n FROM T ORDER BY n";
    let t = Instant::now();
    let capped = run(&mut s, sql, CAP).await;
    let to_grid = t.elapsed();
    let r = &capped.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    let wider = run(&mut s, sql, CAP + 10).await;
    assert_eq!(r.rows[..], wider.results[0].rows[..CAP]);
    let small = run(&mut s, "SELECT n FROM T WHERE n < 10", CAP).await;
    assert_eq!(
        (small.results[0].total_rows, small.results[0].total_exact),
        (10, true)
    );

    for (text, real) in [
        (sql, ROWS),
        ("SELECT n FROM T WHERE g = 3", ROWS / 10),
        ("SELECT n FROM T ORDER BY n SKIP 100 LIMIT 7000", 7_000),
        (
            "MATCH {class: T, as: t, where: (g = 4)} RETURN t.n",
            ROWS / 10,
        ),
    ] {
        let t = Instant::now();
        let out = run(&mut s, text, 0).await;
        let r = &out.results[0];
        eprintln!("count {text}: {} in {:?}", r.total_rows, t.elapsed());
        assert!(r.rows.is_empty() && r.total_exact, "{text}");
        assert_eq!(r.total_rows, real, "{text}");
    }
    eprintln!("time to grid (cap {CAP}): {to_grid:?}");
}
