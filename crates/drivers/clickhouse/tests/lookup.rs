//! Enum values for the cell editor (`ColumnDef::enum_values`) from
//! `Enum8` / `Enum16` columns, also inside `Nullable(…)`, against a real
//! server. ClickHouse has no foreign keys, so no foreign-key list. Reads
//! `DBINE_TEST_CLICKHOUSE_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//!   cargo test -p dbine-driver-clickhouse --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn cfg(env: &str, id: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(env).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
}

/// Runs `sql`; its error as text.
async fn exec(s: &mut Box<dyn Session>, sql: &str) -> std::result::Result<(), String> {
    let mut out = QueryOutcome::default();
    match s.execute(sql, 10, &mut out).await {
        Err(e) => Err(format!("{sql}: {e}")),
        Ok(()) => match out.error {
            Some(e) => Err(format!("{sql}: {e:?}")),
            None => Ok(()),
        },
    }
}

const DB: &str = "dbine_lk_enum";

#[tokio::test]
#[ignore]
async fn enum_columns_carry_their_values() {
    let Some(c) = cfg("DBINE_TEST_CLICKHOUSE_URL", "clickhouse") else {
        eprintln!("DBINE_TEST_CLICKHOUSE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == "clickhouse")
        .unwrap();
    let mut s = d.connect(&c, None).await.unwrap();
    let _ = exec(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    let mut failed = None;
    for sql in [
        format!("CREATE DATABASE {DB}"),
        format!(
            "CREATE TABLE {DB}.dbine_enum_t (e Enum8('ok' = 1, 'it\\'s' = 2, 'a,b' = 3, 'c\\\\d' = 4, 'x;y' = 5), \
             n Nullable(Enum16('q' = 1000)), l LowCardinality(String), a Array(Enum8('z' = 1))) ENGINE = Memory"
        ),
    ] {
        if let Err(e) = exec(&mut s, &sql).await {
            failed = Some(e);
            break;
        }
    }
    let mut c2 = c.clone();
    c2.database = DB.into();
    let tables = match failed {
        None => match d.connect(&c2, Some(DB)).await {
            Ok(mut s2) => s2.database_schema().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        },
        Some(_) => Err("not created".into()),
    };
    let _ = exec(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    if let Some(e) = failed {
        panic!("setup: {e}");
    }
    let tables = tables.expect("database_schema");
    let t = tables
        .iter()
        .find(|t| t.name == "dbine_enum_t")
        .expect("dbine_enum_t");
    let col = |n: &str| t.columns.iter().find(|c| c.name == n).unwrap();
    let strings = |xs: &[&str]| Some(xs.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(
        col("e").enum_values,
        strings(&["ok", "it's", "a,b", "c\\d", "x;y"])
    );
    assert_eq!(col("n").enum_values, strings(&["q"]));
    assert_eq!(col("l").enum_values, None);
    assert_eq!(col("a").enum_values, None, "an array of enums");
}
