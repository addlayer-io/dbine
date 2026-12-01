//! A table's rows written the way a database script with data (a DBine
//! copy) writes them, run into another table: RAW and BLOB bytes, DATE and
//! TIMESTAMP values (whatever the session's NLS date format), intervals,
//! negative ones too, are the same afterwards (issue #240:
//! they went as text Oracle doesn't convert implicitly). Against a real
//! server (`DBINE_TEST_ORACLE_URL`, see `integration.rs`):
//!
//! ```sh
//! DBINE_TEST_ORACLE_URL=oracle://dbine:dbine@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test data_script -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, ObjectRef, QueryOutcome, Session};

fn config_from(url: &str) -> ConnectionConfig {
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

async fn rows(s: &mut Box<dyn Session>, sql: &str) -> Vec<Vec<serde_json::Value>> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 1000, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    if let Some(e) = out.error {
        panic!("{e}\n---\n{sql}");
    }
    out.results
        .into_iter()
        .rev()
        .find(|r| !r.columns.is_empty())
        .map(|r| r.rows)
        .unwrap_or_default()
}

#[tokio::test]
#[ignore]
async fn oracle_data_round_trip() {
    let Ok(url) = std::env::var("DBINE_TEST_ORACLE_URL") else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_oracle::drivers().remove(0);
    let mut s = d.connect(&config_from(&url), None).await.expect("connect");
    for t in ["DBINE_DATA_SRC", "DBINE_DATA_DST"] {
        let _ = s
            .execute(
                &format!("DROP TABLE {t} PURGE"),
                1,
                &mut QueryOutcome::default(),
            )
            .await;
    }
    // Not the format the values come in.
    rows(&mut s, "ALTER SESSION SET NLS_DATE_FORMAT = 'DD-MON-RR'").await;
    rows(
        &mut s,
        "ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'DD-MON-RR HH.MI.SSXFF AM'",
    )
    .await;
    rows(
        &mut s,
        "CREATE TABLE DBINE_DATA_SRC (
            ID NUMBER PRIMARY KEY, R RAW(16), BL BLOB, D DATE, TS TIMESTAMP(6),
            TZ TIMESTAMP(6) WITH TIME ZONE, IDS INTERVAL DAY(3) TO SECOND(6),
            IYM INTERVAL YEAR(3) TO MONTH
        )",
    )
    .await;
    rows(
        &mut s,
        "INSERT INTO DBINE_DATA_SRC VALUES (1, HEXTORAW('00FF27'), TO_BLOB(HEXTORAW('DEADBEEF')),
            TO_DATE('2024-01-02 03:04:05', 'YYYY-MM-DD HH24:MI:SS'),
            TIMESTAMP '2024-01-02 03:04:05.123456', TIMESTAMP '2024-01-02 03:04:05.5 +05:30',
            INTERVAL '-1 02:03:04.5' DAY TO SECOND, INTERVAL '-1-2' YEAR TO MONTH)",
    )
    .await;
    rows(
        &mut s,
        "INSERT INTO DBINE_DATA_SRC VALUES (2, NULL, NULL, NULL, NULL, NULL,
            INTERVAL '3 00:00:01' DAY TO SECOND, INTERVAL '2-0' YEAR TO MONTH)",
    )
    .await;
    rows(
        &mut s,
        "CREATE TABLE DBINE_DATA_DST AS SELECT * FROM DBINE_DATA_SRC WHERE 1 = 0",
    )
    .await;

    let schema = s.database_schema().await.unwrap();
    let t = schema.iter().find(|t| t.name == "DBINE_DATA_SRC").unwrap();
    let data = rows(&mut s, "SELECT * FROM DBINE_DATA_SRC ORDER BY ID").await;
    let types: Vec<dbine_driver::ResultColumn> = t
        .columns
        .iter()
        .map(|c| dbine_driver::ResultColumn::new(c.name.clone(), c.data_type.clone()))
        .collect();
    let target = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: "DBINE_DATA_DST".into(),
    };
    let script = d.insert_script_typed(&target, &types, &data).unwrap();
    for stmt in script.split(";\n").map(|s| s.trim().trim_end_matches(';')) {
        if !stmt.is_empty() {
            rows(&mut s, stmt).await;
        }
    }
    let read = |t: &str| {
        format!(
            "SELECT ID, RAWTOHEX(R), RAWTOHEX(DBMS_LOB.SUBSTR(BL, 100, 1)),
                    TO_CHAR(D, 'YYYY-MM-DD HH24:MI:SS'), TO_CHAR(TS, 'YYYY-MM-DD HH24:MI:SS.FF6'),
                    TO_CHAR(TZ, 'YYYY-MM-DD HH24:MI:SS.FF6 TZH:TZM'), TO_CHAR(IDS), TO_CHAR(IYM)
             FROM {t} ORDER BY ID"
        )
    };
    let before = rows(&mut s, &read("DBINE_DATA_SRC")).await;
    let after = rows(&mut s, &read("DBINE_DATA_DST")).await;

    for t in ["DBINE_DATA_SRC", "DBINE_DATA_DST"] {
        rows(&mut s, &format!("DROP TABLE {t} PURGE")).await;
    }
    assert_eq!(after, before, "{script}");
    assert_eq!(before[0][1], serde_json::json!("00FF27"));
}
