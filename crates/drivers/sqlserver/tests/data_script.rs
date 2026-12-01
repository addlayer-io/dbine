//! A table's rows written the way a database script with data (a DBine
//! copy) writes them, run into another database (issue #240): sql_variant
//! values of different base types in one INSERT, an empty varbinary, and a
//! table with computed and rowversion columns, whose values the server
//! makes, restore. Against a real server (`DBINE_TEST_SQLSERVER_URL`, see
//! `integration.rs`):
//!
//! ```sh
//! DBINE_TEST_SQLSERVER_URL='mssql://sa:Pw_12345!@localhost:25013' \
//!   cargo test -p dbine-driver-sqlserver --test data_script -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, DdlParts, ObjectRef, QueryOutcome, Session};

fn parse_url(url: &str) -> ConnectionConfig {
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
        driver: "sqlserver".into(),
        host: host.into(),
        port,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    }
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
async fn sqlserver_data_round_trip() {
    let Ok(url) = std::env::var("DBINE_TEST_SQLSERVER_URL") else {
        eprintln!("DBINE_TEST_SQLSERVER_URL not set; skipping");
        return;
    };
    let cfg = parse_url(&url);
    let d = dbine_driver_sqlserver::drivers().remove(0);
    let mut admin = d.connect(&cfg, None).await.expect("connect");
    let (src, dst) = ("dbine_data_src", "dbine_data_dst");
    let drop_db = |db: &str| {
        format!(
            "IF DB_ID('{db}') IS NOT NULL BEGIN ALTER DATABASE [{db}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [{db}] END"
        )
    };
    for db in [src, dst] {
        rows(&mut admin, &drop_db(db)).await;
        rows(&mut admin, &format!("CREATE DATABASE [{db}]")).await;
    }
    let mut a = d.connect(&cfg, Some(src)).await.unwrap();
    rows(
        &mut a,
        "CREATE TABLE dbo.datos (
            id int IDENTITY PRIMARY KEY, sv sql_variant, b varbinary(10), dt datetime2(7),
            dto datetimeoffset(7), t time(7), doble AS (id * 2), rv rowversion,
            big varbinary(max), long_txt nvarchar(max)
        )",
    )
    .await;
    rows(
        &mut a,
        "INSERT INTO dbo.datos (sv, b, dt, dto, t) VALUES
            (CAST(5 AS sql_variant), 0x, '2024-01-02 03:04:05.1234567', '2024-01-02 03:04:05.1234567 +05:30', '23:59:59.9999999'),
            (CAST(N'txt' AS sql_variant), 0x0A0B, '0001-01-01', '9999-12-30 00:00:00 -14:00', '00:00:00'),
            (NULL, NULL, NULL, NULL, NULL)",
    )
    .await;
    rows(
        &mut a,
        "INSERT INTO dbo.datos (big, long_txt) VALUES (
            CAST(REPLICATE(CAST(0x00FF2780DEADBEEF AS varbinary(max)), 131072) AS varbinary(max)),
            REPLICATE(CAST(N'ñ''x\\' AS nvarchar(max)), 50000))",
    )
    .await;
    let schema = a.database_schema().await.unwrap();
    let t = schema.iter().find(|t| t.name == "datos").unwrap();
    // As the backup reads it: 1 MiB and 200K values come whole.
    let data = sink_rows(&mut a, "SELECT * FROM dbo.datos ORDER BY id").await;
    let types: Vec<dbine_driver::ResultColumn> = t
        .columns
        .iter()
        .map(|c| dbine_driver::ResultColumn::new(c.name.clone(), c.data_type.clone()))
        .collect();
    let target = ObjectRef {
        kind: "table".into(),
        schema: Some("dbo".into()),
        name: "datos".into(),
    };
    let (before, after) = d.data_load_wrap(t);
    let script = format!(
        "{before}\n{}\n{after}",
        d.insert_script_typed(&target, &types, &data).unwrap()
    );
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
    let read = "SELECT id, CAST(sv AS nvarchar(100)), CAST(SQL_VARIANT_PROPERTY(sv, 'BaseType') AS nvarchar(20)),
                       CONVERT(varchar(30), b, 1), CONVERT(varchar(40), dt, 121), CONVERT(varchar(40), dto, 121),
                       CONVERT(varchar(20), t, 121), doble,
                       DATALENGTH(big), CONVERT(varchar(70), HASHBYTES('SHA2_256', big), 1),
                       LEN(long_txt), CONVERT(varchar(70), HASHBYTES('SHA2_256', long_txt), 1)
                FROM dbo.datos ORDER BY id";
    let (x, y) = (rows(&mut a, read).await, rows(&mut b, read).await);

    drop((a, b));
    for db in [src, dst] {
        rows(&mut admin, &drop_db(db)).await;
    }
    // A string sql_variant comes back as nvarchar; a number keeps its type.
    assert_eq!(y, x);
    assert_eq!(x[3][8], serde_json::json!(1_048_576));
    assert_eq!(x[3][10], serde_json::json!(200_000));
}
