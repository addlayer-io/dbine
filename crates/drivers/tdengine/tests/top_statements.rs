//! "Consultas costosas" from TDengine's slow query log, with rows written the
//! way taosKeeper does (a real one needs a query over `slowLogThreshold`).
//! Skipped without `DBINE_TEST_TDENGINE_NEW_URL`, a 3.3 or later with
//! taosKeeper:
//!
//! ```sh
//! DBINE_TEST_TDENGINE_NEW_URL=http://localhost:25741 \
//!   cargo test -p dbine-driver-tdengine --test top_statements -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session, TopStatementsOptions};

const LOG: &str = "log.dbine_top_statements";

async fn run(s: &mut Box<dyn Session>, sql: &str) {
    let mut out = QueryOutcome::default();
    s.execute(sql, 10, &mut out).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn statement_with_its_runs() {
    let Ok(url) = std::env::var("DBINE_TEST_TDENGINE_NEW_URL") else {
        eprintln!("DBINE_TEST_TDENGINE_NEW_URL not set; skipping");
        return;
    };
    let url = reqwest::Url::parse(&url).expect("URL");
    let cfg = ConnectionConfig {
        driver: "tdengine".into(),
        host: url.host_str().unwrap().into(),
        port: url.port().unwrap_or(0),
        username: Some("root".into()),
        password: Some("taosdata".into()),
        ..Default::default()
    };
    let d = dbine_driver_tdengine::drivers().remove(0);
    assert!(d.capabilities().top_statements.is_some());
    let mut s = d.connect(&cfg, None).await.unwrap();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    run(&mut s, &format!("DROP TABLE IF EXISTS {LOG}")).await;
    for n in 0..4i64 {
        run(
            &mut s,
            &format!(
                "INSERT INTO {LOG} USING log.taos_slow_sql_detail TAGS ('dbine_top', 'root', '127.0.0.1', '1') \
                 (start_ts, request_id, query_time, code, error_info, type, rows_num, `sql`, process_name, process_id) \
                 VALUES ({}, {n}, {}, 0, '', 1, 3, 'SELECT * FROM ventas WHERE cliente = ''secreto{n}''', 'x', '1')",
                t - 1000 * (n + 1),
                1000 * (n + 1),
            ),
        )
        .await;
    }
    let opts = |from, to| TopStatementsOptions {
        from,
        to,
        database: Some("dbine_top".into()),
        ..Default::default()
    };
    let top = s.top_statements(&opts(Some(t - 60_000), None)).await;
    let before = s.top_statements(&opts(None, Some(t - 60_000))).await;
    run(&mut s, &format!("DROP TABLE IF EXISTS {LOG}")).await;
    let top = top.unwrap();
    assert_eq!(top.statements.len(), 1, "{top:?}");
    let x = &top.statements[0];
    assert_eq!(x.text, "SELECT * FROM ventas WHERE cliente = ?");
    assert_eq!((x.runs, x.total_ms, x.max_ms), (4, 10_000.0, Some(4000.0)));
    assert_eq!(x.last_run, Some(t - 1000));
    assert_eq!(x.database.as_deref(), Some("dbine_top"));
    assert!(before.unwrap().statements.is_empty());
}
