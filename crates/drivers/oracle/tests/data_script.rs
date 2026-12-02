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

/// The rows of `sql` as a database script reads them: through a row sink,
/// whose runs take their cells whole (issue #240).
async fn sink_rows(s: &mut Box<dyn Session>, sql: &str) -> Vec<Vec<serde_json::Value>> {
    #[derive(Default)]
    struct Collect(Vec<Vec<serde_json::Value>>);
    impl dbine_driver::RowSink for Collect {
        fn begin(&mut self, _: usize, _: &[dbine_driver::ResultColumn]) -> std::io::Result<()> {
            Ok(())
        }
        fn row(&mut self, index: usize, row: &[serde_json::Value]) -> std::io::Result<()> {
            if index == 0 {
                self.0.push(row.to_vec());
            }
            Ok(())
        }
    }
    let rows = std::sync::Arc::new(std::sync::Mutex::new(Collect::default()));
    let mut out = QueryOutcome {
        sink: Some(dbine_driver::RowSinkRef(rows.clone())),
        ..Default::default()
    };
    dbine_driver::whole_values(true, s.execute(sql, usize::MAX, &mut out))
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{sql}"));
    assert_eq!(out.sink_error, None);
    let mut rows = rows.lock().unwrap();
    std::mem::take(&mut rows.0)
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
            IYM INTERVAL YEAR(3) TO MONTH, BIG BLOB, LONG_TXT CLOB
        )",
    )
    .await;
    rows(
        &mut s,
        "INSERT INTO DBINE_DATA_SRC VALUES (1, HEXTORAW('00FF27'), TO_BLOB(HEXTORAW('DEADBEEF')),
            TO_DATE('2024-01-02 03:04:05', 'YYYY-MM-DD HH24:MI:SS'),
            TIMESTAMP '2024-01-02 03:04:05.123456', TIMESTAMP '2024-01-02 03:04:05.5 +05:30',
            INTERVAL '-1 02:03:04.5' DAY TO SECOND, INTERVAL '-1-2' YEAR TO MONTH, NULL, NULL)",
    )
    .await;
    rows(
        &mut s,
        "INSERT INTO DBINE_DATA_SRC VALUES (2, NULL, NULL, NULL, NULL, NULL,
            INTERVAL '3 00:00:01' DAY TO SECOND, INTERVAL '2-0' YEAR TO MONTH, NULL, NULL)",
    )
    .await;
    // 1 MiB of bytes (a quote and non-UTF-8 among them) and 200K characters.
    rows(
        &mut s,
        "DECLARE
            b BLOB;
            c CLOB;
        BEGIN
            DBMS_LOB.CREATETEMPORARY(b, TRUE);
            DBMS_LOB.CREATETEMPORARY(c, TRUE);
            FOR i IN 1 .. 64 LOOP
                DBMS_LOB.WRITEAPPEND(b, 16384, UTL_RAW.COPIES(HEXTORAW('00FF2780DEADBEEF'), 2048));
            END LOOP;
            FOR i IN 1 .. 50 LOOP
                DBMS_LOB.WRITEAPPEND(c, 4000, RPAD('ñ''x', 4000, 'ñ''x'));
            END LOOP;
            INSERT INTO DBINE_DATA_SRC (ID, BIG, LONG_TXT) VALUES (3, b, c);
        END;",
    )
    .await;
    rows(
        &mut s,
        "CREATE TABLE DBINE_DATA_DST AS SELECT * FROM DBINE_DATA_SRC WHERE 1 = 0",
    )
    .await;

    let schema = s.database_schema().await.unwrap();
    let t = schema.iter().find(|t| t.name == "DBINE_DATA_SRC").unwrap();
    // As the backup reads it: 1 MiB and 200K values come whole.
    let data = sink_rows(&mut s, "SELECT * FROM DBINE_DATA_SRC ORDER BY ID").await;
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
    rows(&mut s, &script).await;
    let read = |t: &str| {
        format!(
            "SELECT ID, RAWTOHEX(R), RAWTOHEX(DBMS_LOB.SUBSTR(BL, 100, 1)),
                    TO_CHAR(D, 'YYYY-MM-DD HH24:MI:SS'), TO_CHAR(TS, 'YYYY-MM-DD HH24:MI:SS.FF6'),
                    TO_CHAR(TZ, 'YYYY-MM-DD HH24:MI:SS.FF6 TZH:TZM'), TO_CHAR(IDS), TO_CHAR(IYM),
                    DBMS_LOB.GETLENGTH(BIG), DBMS_LOB.GETLENGTH(LONG_TXT)
             FROM {t} ORDER BY ID"
        )
    };
    let before = rows(&mut s, &read("DBINE_DATA_SRC")).await;
    let after = rows(&mut s, &read("DBINE_DATA_DST")).await;
    // The big values byte for byte.
    let same = rows(
        &mut s,
        "SELECT COUNT(*) FROM DBINE_DATA_SRC a JOIN DBINE_DATA_DST b ON b.ID = a.ID
         WHERE a.ID = 3 AND DBMS_LOB.COMPARE(a.BIG, b.BIG) = 0
           AND DBMS_LOB.COMPARE(a.LONG_TXT, b.LONG_TXT) = 0",
    )
    .await;

    for t in ["DBINE_DATA_SRC", "DBINE_DATA_DST"] {
        rows(&mut s, &format!("DROP TABLE {t} PURGE")).await;
    }
    assert_eq!(after, before);
    assert_eq!(same[0][0], serde_json::json!(1));
    assert_eq!(before[2][8], serde_json::json!(1_048_576));
    assert_eq!(before[2][9], serde_json::json!(200_000));
    assert_eq!(before[0][1], serde_json::json!("00FF27"));
}
