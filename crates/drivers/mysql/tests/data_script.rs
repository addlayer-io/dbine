//! A table's rows written the way a database script with data (a DBine
//! copy) writes them, run into another database: the bytes of BINARY,
//! VARBINARY, BLOB, BIT and spatial columns are the same afterwards (issue
//! #240: they went as quoted '0x…' text). Against real servers (see
//! `integration.rs` for the containers):
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//! DBINE_TEST_MARIADB_URL=mysql://root:pw@localhost:25012 \
//!   cargo test -p dbine-driver-mysql --test data_script -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, DdlParts, Driver, ObjectRef, QueryOutcome, Session};
use std::sync::Arc;

fn parse_url(driver: &str, url: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport
        .rsplit_once(':')
        .map_or((hostport, 0), |(h, p)| (h, p.parse().unwrap()));
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    }
}

fn driver(id: &str) -> Arc<dyn Driver> {
    dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == id)
        .unwrap()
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

async fn round_trip(id: &str, env: &str) {
    let Ok(url) = std::env::var(env) else {
        eprintln!("{env} not set; skipping");
        return;
    };
    let cfg = parse_url(id, &url);
    let d = driver(id);
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    let (src, dst) = ("dbine_bytes_src", "dbine_bytes_dst");
    for db in [src, dst] {
        rows(&mut admin, &format!("DROP DATABASE IF EXISTS {db}")).await;
        rows(&mut admin, &format!("CREATE DATABASE {db}")).await;
    }
    let mut a = d.connect(&cfg, Some(src)).await.unwrap();
    rows(
        &mut a,
        "CREATE TABLE bytes (
            id int PRIMARY KEY, b binary(4), vb varbinary(10), bl blob, empty_bl blob,
            bt bit(8), g geometry, p point, txt varchar(10), big longblob, long_txt mediumtext
        );
        INSERT INTO bytes VALUES
          (1, X'00FF2700', X'0A0B', X'DEADBEEF00', X'', b'00000010',
           ST_GeomFromText('LINESTRING(0 0, 1 1)'), POINT(1, -1), '0x41',
           REPEAT(X'00FF2780DEADBEEF', 131072), REPEAT('ñ''x\\\\', 50000)),
          (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);",
    )
    .await;
    let schema = a.database_schema().await.unwrap();
    let t = schema.iter().find(|t| t.name == "bytes").unwrap();
    // As the backup reads it: 1 MiB and 200K values come whole.
    let data = sink_rows(&mut a, "SELECT * FROM bytes ORDER BY id").await;
    let types: Vec<dbine_driver::ResultColumn> = t
        .columns
        .iter()
        .map(|c| dbine_driver::ResultColumn::new(c.name.clone(), c.data_type.clone()))
        .collect();
    let target = ObjectRef {
        kind: "table".into(),
        schema: None,
        name: t.name.clone(),
    };
    let script = d.insert_script_typed(&target, &types, &data).unwrap();
    let ddl = d
        .table_ddl(
            t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
    let mut b = d.connect(&cfg, Some(dst)).await.unwrap();
    rows(&mut b, &ddl).await;
    rows(&mut b, &script).await;
    let read = "SELECT id, HEX(b), HEX(vb), HEX(bl), HEX(empty_bl), bt + 0, ST_AsText(g), ST_AsText(p), txt,
                       LENGTH(big), MD5(big), CHAR_LENGTH(long_txt), MD5(long_txt)
                FROM bytes ORDER BY id";
    let (before, after) = (rows(&mut a, read).await, rows(&mut b, read).await);
    assert_eq!(after, before, "{script}");
    assert_eq!(before[0][3], serde_json::json!("DEADBEEF00"));
    assert_eq!(before[0][9], serde_json::json!(1_048_576));
    assert_eq!(before[0][11], serde_json::json!(200_000));

    drop((a, b));
    for db in [src, dst] {
        rows(&mut admin, &format!("DROP DATABASE IF EXISTS {db}")).await;
    }
}

#[tokio::test]
#[ignore]
async fn mysql_bytes_round_trip() {
    round_trip("mysql", "DBINE_TEST_MYSQL_URL").await;
}

#[tokio::test]
#[ignore]
async fn mariadb_bytes_round_trip() {
    round_trip("mariadb", "DBINE_TEST_MARIADB_URL").await;
}
