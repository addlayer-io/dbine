//! A query run again in the same session, after the server describes it
//! again (its statistics were gathered, a bind grew) or with repeated values
//! in many columns, against a real server:
//!
//! ```sh
//! docker start dbine-test-oracle   # -p 25601:1521, user dbine/Dbine123, FREEPDB1
//! cargo test -p dbine-driver-oracle --test reexecute -- --ignored
//! ```
//!
//! `DBINE_TEST_ORACLE_URL` overrides the server (default
//! `oracle://dbine:Dbine123@localhost:25601/FREEPDB1`). These are the cases
//! where the thin client used to answer ORA-01002, lose the rows or misread
//! the response (vendor/oracledb/PATCHES.md).

use dbine_driver::{
    BoundPart, BoundStatement, ConnectionConfig, ParamValue, QueryOutcome, Session,
};

fn config() -> ConnectionConfig {
    let url = std::env::var("DBINE_TEST_ORACLE_URL")
        .unwrap_or_else(|_| "oracle://dbine:Dbine123@localhost:25601/FREEPDB1".into());
    let rest = url
        .strip_prefix("oracle://")
        .expect("oracle://user:pass@host:port/service");
    let (cred, addr) = rest.split_once('@').unwrap();
    let (user, pass) = cred.split_once(':').unwrap();
    let (hostport, service) = addr.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    cfg
}

async fn session() -> Box<dyn Session> {
    let driver = dbine_driver_oracle::drivers().remove(0);
    driver.connect(&config(), None).await.expect("connect")
}

/// The rows of `sql`, or the error it ended with.
async fn rows(s: &mut Box<dyn Session>, sql: &str) -> Result<Vec<Vec<serde_json::Value>>, String> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 1000, &mut out)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(e) = out.error {
        return Err(e);
    }
    Ok(out
        .results
        .into_iter()
        .next()
        .map(|r| r.rows)
        .unwrap_or_default())
}

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    if let Err(e) = rows(s, sql).await {
        panic!("{sql}: {e}");
    }
}

async fn drop_table(s: &mut Box<dyn Session>, name: &str) {
    let _ = rows(s, &format!("DROP TABLE {name} PURGE")).await;
}

/// Gathered statistics invalidate the session's cursor on the table: the
/// next run of the same query is described again by the server, which has
/// already fetched with the columns' defines. Asking for the define again
/// answered ORA-01002 then, and on every later run in the session.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn lob_query_again_after_statistics() {
    let mut s = session().await;
    drop_table(&mut s, "dbine_rx_stats").await;
    run(
        &mut s,
        "CREATE TABLE dbine_rx_stats (id NUMBER, js JSON, cl CLOB, bl BLOB)",
    )
    .await;
    for i in 1..=3 {
        run(
            &mut s,
            &format!("INSERT INTO dbine_rx_stats VALUES ({i}, JSON('{{\"n\":{i}}}'), 'texto {i}', HEXTORAW('0{i}'))"),
        )
        .await;
    }
    run(&mut s, "COMMIT").await;
    let select = "SELECT id, js, cl, bl FROM dbine_rx_stats ORDER BY id";
    let first = rows(&mut s, select).await.expect("first run");
    assert_eq!(first.len(), 3);
    // An empty result too: the server then answers the end of the fetch
    // along with the new description.
    let empty = "SELECT id, js FROM dbine_rx_stats WHERE id < 0";
    assert_eq!(rows(&mut s, empty).await.expect("first empty run").len(), 0);

    run(
        &mut s,
        "BEGIN DBMS_STATS.GATHER_TABLE_STATS(USER, 'DBINE_RX_STATS', no_invalidate => FALSE); END;",
    )
    .await;
    for attempt in ["second", "third"] {
        assert_eq!(
            rows(&mut s, select).await.expect(attempt),
            first,
            "{attempt} run"
        );
        assert_eq!(
            rows(&mut s, empty).await.expect(attempt).len(),
            0,
            "{attempt} empty run"
        );
    }
    drop_table(&mut s, "dbine_rx_stats").await;
}

/// A longer value for a bind changes the bind's size: the same cursor runs
/// again with a full execute, which the server answers with a new
/// description and the rows. The define asked for again lost those rows
/// (or answered ORA-01002 when they were all fetched).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn lob_query_again_with_a_longer_bind() {
    let mut s = session().await;
    drop_table(&mut s, "dbine_rx_bind").await;
    run(
        &mut s,
        "CREATE TABLE dbine_rx_bind (name VARCHAR2(200), cl CLOB)",
    )
    .await;
    run(
        &mut s,
        "INSERT INTO dbine_rx_bind SELECT 'n' || level, 'texto ' || level FROM dual CONNECT BY level <= 3",
    )
    .await;
    run(&mut s, "COMMIT").await;
    let bound = |pattern: &str| BoundStatement {
        parts: vec![
            BoundPart::Text("SELECT cl FROM dbine_rx_bind WHERE name LIKE ".into()),
            BoundPart::Param(0),
            BoundPart::Text(" ORDER BY name".into()),
        ],
        values: vec![ParamValue::Text(pattern.into())],
    };
    for pattern in [
        "n%",
        &format!("n{}", "%".repeat(40)),
        &format!("n{}", "%".repeat(150)),
        "n%",
    ] {
        let mut out = QueryOutcome::default();
        s.execute_bound(&bound(pattern), 1000, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{} characters: {e}", pattern.len()));
        assert!(
            out.error.is_none(),
            "{} characters: {:?}",
            pattern.len(),
            out.error
        );
        let texts: Vec<_> = out.results[0].rows.iter().map(|r| r[0].clone()).collect();
        assert_eq!(
            texts,
            vec![
                serde_json::json!("texto 1"),
                serde_json::json!("texto 2"),
                serde_json::json!("texto 3")
            ],
            "{} characters",
            pattern.len()
        );
    }
    drop_table(&mut s, "dbine_rx_bind").await;
}

/// Run again, a query with a LOB is a full execute without a description:
/// its rows come with the bit vector of repeated values, whose size is one
/// bit per column of the statement. With more than 8 columns, the client
/// read it short and misread the rest of the response ("read integer of
/// length 7…", "unknown TTC message type…").
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn wide_lob_query_again_with_repeated_values() {
    let mut s = session().await;
    drop_table(&mut s, "dbine_rx_wide").await;
    run(
        &mut s,
        "CREATE TABLE dbine_rx_wide (id NUMBER, a VARCHAR2(9), b VARCHAR2(9), c VARCHAR2(9), d VARCHAR2(9),
           e VARCHAR2(9), f VARCHAR2(9), g VARCHAR2(9), h VARCHAR2(9), i VARCHAR2(9), cl CLOB)",
    )
    .await;
    run(
        &mut s,
        "INSERT INTO dbine_rx_wide SELECT level, 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'igual'
           FROM dual CONNECT BY level <= 6",
    )
    .await;
    run(&mut s, "COMMIT").await;
    let select = "SELECT * FROM dbine_rx_wide ORDER BY id";
    let first = rows(&mut s, select).await.expect("first run");
    assert_eq!(first.len(), 6);
    for attempt in ["second", "third"] {
        assert_eq!(
            rows(&mut s, select).await.expect(attempt),
            first,
            "{attempt} run"
        );
    }
    drop_table(&mut s, "dbine_rx_wide").await;
}
