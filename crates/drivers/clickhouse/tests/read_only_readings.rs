//! The read-only check reads a ClickHouse text as clickhouse-client does:
//! backslash escapes in '…', nested comments and backtick names. A string
//! `'a\''` ends after the escaped quote, the nested comment ends at its
//! second `*/`, and a DELETE after the `;` is a statement of its own: the
//! check refuses it and the row stays. The database is dropped at the end.
//! Reads `DBINE_TEST_CLICKHOUSE_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//!   cargo test -p dbine-driver-clickhouse --test read_only_readings -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn cfg() -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var("DBINE_TEST_CLICKHOUSE_URL").ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: "clickhouse".into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> dbine_driver::Result<QueryOutcome> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out).await?;
    match out.error.take() {
        Some(e) => Err(dbine_driver::Error::Query(format!("{e:?}"))),
        None => Ok(out),
    }
}

fn first_cell(out: &QueryOutcome) -> String {
    let r = out
        .results
        .iter()
        .rev()
        .find(|r| !r.columns.is_empty())
        .unwrap();
    match &r.rows[0][0] {
        serde_json::Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

const DB: &str = "dbine_ro_readings";

#[tokio::test]
#[ignore]
async fn backslashes_and_nested_comments_never_hide_a_write() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_CLICKHOUSE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == "clickhouse")
        .unwrap();
    let mut admin = d.connect(&c, None).await.unwrap();
    let _ = run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    run(&mut admin, &format!("CREATE DATABASE {DB}"))
        .await
        .unwrap();
    run(
        &mut admin,
        &format!("CREATE TABLE {DB}.t (a UInt8) ENGINE = MergeTree ORDER BY a"),
    )
    .await
    .unwrap();
    run(&mut admin, &format!("INSERT INTO {DB}.t VALUES (1)"))
        .await
        .unwrap();
    let res = async {
        let s = d.connect(&c, None).await?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        for hostile in [
            format!("SELECT 'a\\'' /* /* */ ` */ ; DELETE FROM {DB}.t WHERE 1; -- ` '"),
            format!("SELECT 1 /* x /*/; DELETE FROM {DB}.t WHERE 1; -- */"),
        ] {
            if run(&mut ro, &hostile).await.is_ok() {
                return Err(dbine_driver::Error::Query(format!(
                    "not refused: {hostile}"
                )));
            }
        }
        Ok::<(), dbine_driver::Error>(())
    }
    .await;
    let left = run(&mut admin, &format!("SELECT count() FROM {DB}.t")).await;
    let _ = run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    res.unwrap();
    assert_eq!(first_cell(&left.unwrap()), "1", "the DELETE ran");
}
