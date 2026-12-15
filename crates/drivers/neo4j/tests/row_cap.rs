//! An editor read that stops at the display cap (`QueryOutcome::stop_at_cap`):
//! the first PULL asks for cap + 1 rows and the rest is DISCARDed, which
//! ends the result as a success (an explicit transaction stays open).
//! Against real servers:
//!
//! ```sh
//! DBINE_TEST_NEO4J_URL=neo4j:dbine-test-pass@localhost:17687 \
//! DBINE_TEST_MEMGRAPH_URL=localhost:27687 \
//!   cargo test -p dbine-driver-neo4j --test row_cap -- --ignored --nocapture
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, StatementResult, TxState};
use std::time::Instant;

const CAP: usize = 5_000;
const LABEL: &str = "RowcapAnalyticsNeo4j";

fn cfg(driver: &str, url: &str) -> ConnectionConfig {
    let (auth, hp) = url
        .rsplit_once('@')
        .map_or((None, url), |(a, h)| (Some(a), h));
    let (host, port) = hp.rsplit_once(':').unwrap();
    let (user, pass) = auth
        .and_then(|a| a.split_once(':'))
        .map_or((None, None), |(u, p)| {
            (Some(u.to_string()), Some(p.to_string()))
        });
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: user,
        password: pass,
        ..Default::default()
    }
}

async fn open(id: &str, url: &str) -> Box<dyn Session> {
    let d = dbine_driver_neo4j::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap();
    assert!(d.stops_at_cap(), "{id}");
    d.connect(&cfg(id, url), None).await.unwrap()
}

async fn run(s: &mut Box<dyn Session>, q: &str, max_rows: usize, armed: bool) -> StatementResult {
    let mut out = QueryOutcome {
        stop_at_cap: armed,
        ..Default::default()
    };
    s.execute(q, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    out.results.pop().expect("a result")
}

async fn stops_at_the_cap(id: &str, url: &str) {
    let mut s = open(id, url).await;
    run(
        &mut s,
        &format!("MATCH (n:{LABEL}) DETACH DELETE n"),
        10,
        false,
    )
    .await;
    run(
        &mut s,
        &format!("UNWIND range(1, 20000) AS i CREATE (:{LABEL} {{i: i, s: toString(i)}})"),
        10,
        false,
    )
    .await;
    let q = format!("MATCH (n:{LABEL}) RETURN n.i AS i, n.s AS s ORDER BY i");

    let full = run(&mut s, &q, CAP, false).await;
    assert_eq!((full.total_rows, full.total_exact), (20_000, true), "{id}");
    let capped = run(&mut s, &q, CAP, true).await;
    assert_eq!(
        capped.rows, full.rows,
        "{id}: the first cap rows, as unarmed"
    );
    assert_eq!(
        (capped.total_rows, capped.truncated, capped.total_exact),
        (CAP as u64, true, false),
        "{id}"
    );
    // The count on click (Cypher has no wrap: the statement again, nothing
    // kept, every row counted).
    let again = run(&mut s, &q, 0, false).await;
    assert!(again.rows.is_empty());
    assert_eq!(
        (again.total_rows, again.total_exact),
        (20_000, true),
        "{id}"
    );
    // The session goes on; within the cap a read is exact.
    let one = run(&mut s, "RETURN 1 AS x", CAP, true).await;
    assert_eq!((one.rows.len(), one.total_exact), (1, true), "{id}");
    let small = run(&mut s, &format!("{q} LIMIT 10"), CAP, true).await;
    assert_eq!((small.total_rows, small.total_exact), (10, true), "{id}");

    // A stop inside an explicit transaction leaves it open, its own write
    // still there.
    let mut out = QueryOutcome::default();
    s.execute(
        &format!(":begin\nCREATE (:{LABEL} {{i: -1}})"),
        10,
        &mut out,
    )
    .await
    .unwrap();
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let r = run(&mut s, &q, CAP, true).await;
    assert_eq!((r.rows.len(), r.total_exact), (CAP, false), "{id}");
    let one = run(&mut s, "RETURN 1 AS x", 10, true).await;
    assert_eq!(one.rows.len(), 1);
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Open));
    let mine = run(
        &mut s,
        &format!("MATCH (n:{LABEL} {{i: -1}}) RETURN count(n) AS c"),
        10,
        false,
    )
    .await;
    assert_eq!(mine.rows[0][0].as_u64(), Some(1), "{id}");
    let mut out = QueryOutcome::default();
    s.execute(":rollback", 10, &mut out).await.unwrap();
    assert_eq!(s.transaction_state().await.unwrap(), Some(TxState::Idle));

    // A write is never stopped, armed or not (the app doesn't arm it; the
    // driver checks again): every row it returns is counted.
    let w = run(
        &mut s,
        &format!(
            "UNWIND range(1, {}) AS i CREATE (n:{LABEL}W {{i: i}}) RETURN n.i",
            CAP + 10
        ),
        CAP,
        true,
    )
    .await;
    assert_eq!(
        (w.total_rows, w.total_exact),
        (CAP as u64 + 10, true),
        "{id}"
    );
    let made = run(
        &mut s,
        &format!("MATCH (n:{LABEL}W) RETURN count(n) AS c"),
        10,
        false,
    )
    .await;
    assert_eq!(made.rows[0][0].as_u64(), Some(CAP as u64 + 10), "{id}");

    run(
        &mut s,
        &format!("MATCH (n:{LABEL}) DETACH DELETE n"),
        10,
        false,
    )
    .await;
    run(
        &mut s,
        &format!("MATCH (n:{LABEL}W) DETACH DELETE n"),
        10,
        false,
    )
    .await;
}

#[tokio::test]
#[ignore]
async fn neo4j_stops_at_the_cap() {
    let Ok(url) = std::env::var("DBINE_TEST_NEO4J_URL") else {
        return;
    };
    stops_at_the_cap("neo4j", &url).await;
}

#[tokio::test]
#[ignore]
async fn memgraph_stops_at_the_cap() {
    let Ok(url) = std::env::var("DBINE_TEST_MEMGRAPH_URL") else {
        return;
    };
    stops_at_the_cap("memgraph", &url).await;
}

/// Time to the grid on 1M nodes × 10 properties, read to the end against
/// stopped at the cap.
#[tokio::test]
#[ignore]
async fn neo4j_time_to_grid() {
    let Ok(url) = std::env::var("DBINE_TEST_NEO4J_URL") else {
        return;
    };
    let mut s = open("neo4j", &url).await;
    let big = format!("{LABEL}Big");
    run(
        &mut s,
        &format!(
            "UNWIND range(1, 1000000) AS i CALL (i) {{ CREATE (:{big} {{c0: i, c1: i * 2, c2: toString(i),
             c3: i % 7, c4: toString(i * 3), c5: datetime(), c6: i / 3.0, c7: 'abc', c8: i % 1000,
             c9: toString(i % 13)}}) }} IN TRANSACTIONS OF 50000 ROWS"
        ),
        10,
        false,
    )
    .await;
    let q = format!(
        "MATCH (n:{big}) RETURN n.c0, n.c1, n.c2, n.c3, n.c4, n.c5, n.c6, n.c7, n.c8, n.c9"
    );
    for armed in [false, true, false, true] {
        let t = Instant::now();
        let r = run(&mut s, &q, CAP, armed).await;
        println!(
            "neo4j 1M x 10, armed {armed}: {} ms (rows {}, total {}, exact {})",
            t.elapsed().as_millis(),
            r.rows.len(),
            r.total_rows,
            r.total_exact
        );
    }
    run(
        &mut s,
        &format!("MATCH (n:{big}) CALL (n) {{ DETACH DELETE n }} IN TRANSACTIONS OF 50000 ROWS"),
        10,
        false,
    )
    .await;
}
