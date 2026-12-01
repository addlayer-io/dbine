//! A run's row sink that calls its own driver back (a database script with
//! data writes each batch of rows as the driver's INSERTs, issue #240): the
//! rows arrive on the host's reader thread, the same one that brings the
//! replies to those calls.

use dbine_driver::{
    ConnectionConfig, Driver, ObjectRef, QueryOutcome, ResultColumn, RowSink, RowSinkRef,
};
use dbine_plugin::{DriverMeta, Launcher, RemoteDriver};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const EXE: &str = env!("CARGO_BIN_EXE_dbine-plugin-host");

fn sqlite_remote() -> (Arc<dyn Driver>, Arc<Launcher>) {
    let (_, drivers) = dbine_drivers::packages()
        .into_iter()
        .find(|(p, _)| *p == "sqlite")
        .expect("package");
    let local = drivers
        .into_iter()
        .find(|d| d.info().id == "sqlite")
        .expect("driver");
    let meta = DriverMeta::of("sqlite", local.as_ref());
    let launcher = Launcher::at(
        "sqlite",
        EXE.into(),
        vec!["--package".into(), "sqlite".into()],
        None,
    );
    (
        Arc::new(RemoteDriver::new(meta, launcher.clone())),
        launcher,
    )
}

/// What the script generator's sink does: every 500 rows, the driver
/// writes them as its INSERT statements.
struct Script {
    driver: Arc<dyn Driver>,
    columns: Vec<String>,
    buf: Vec<Vec<Value>>,
    text: String,
    rows: usize,
}

impl Script {
    fn flush(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let target = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "copy".into(),
        };
        let rows = std::mem::take(&mut self.buf);
        let s = self
            .driver
            .insert_script(&target, &self.columns, &rows)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        self.text.push_str(&s);
        Ok(())
    }
}

impl RowSink for Script {
    fn begin(&mut self, _: usize, columns: &[ResultColumn]) -> std::io::Result<()> {
        self.columns = columns.iter().map(|c| c.name.clone()).collect();
        Ok(())
    }
    fn row(&mut self, _: usize, row: &[Value]) -> std::io::Result<()> {
        self.buf.push(row.to_vec());
        self.rows += 1;
        if self.buf.len() >= 500 {
            self.flush()?;
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_sink_may_call_its_own_driver() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnectionConfig {
        driver: "sqlite".into(),
        host: dir.path().join("t.db").display().to_string(),
        ..Default::default()
    };
    let (driver, launcher) = sqlite_remote();
    launcher.set_side_idle(Duration::from_millis(300));
    let mut s = driver.connect(&cfg, None).await.unwrap();
    let mut out = QueryOutcome::default();
    s.execute(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO t SELECT i, 'fila ' || i FROM n;",
        10,
        &mut out,
    )
    .await
    .unwrap();

    let script = Arc::new(Mutex::new(Script {
        driver: driver.clone(),
        columns: Vec::new(),
        buf: Vec::new(),
        text: String::new(),
        rows: 0,
    }));
    let mut out = QueryOutcome {
        sink: Some(RowSinkRef(script.clone())),
        ..Default::default()
    };
    // Before #240 the first 500 rows hung the run for good: the sink's call
    // waited for a reply only the thread it held could read.
    let run = tokio::time::timeout(
        Duration::from_secs(60),
        s.execute("SELECT id, name FROM t ORDER BY id", usize::MAX, &mut out),
    )
    .await
    .expect("the run hung: the sink's call to its driver never got its reply");
    run.unwrap();
    assert_eq!(out.sink_error, None);
    {
        let mut script = script.lock().unwrap();
        script.flush().unwrap();
        assert_eq!(script.rows, 2_000);
        for v in ["'fila 1'", "'fila 500'", "'fila 501'", "'fila 2000'"] {
            assert!(script.text.contains(v), "{v} missing");
        }
    }

    // The calls went to a second host, which closes once idle.
    let side = launcher.side_pid().expect("a second host");
    assert_ne!(Some(side), launcher.pid());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while launcher.side_pid().is_some() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(launcher.side_pid(), None, "the second host is still up");
    #[cfg(unix)]
    {
        let alive = || {
            std::process::Command::new("kill")
                .args(["-0", &side.to_string()])
                .status()
                .is_ok_and(|s| s.success())
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while alive() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !alive(),
            "the second host's process {side} is still running"
        );
    }

    // The session's host still answers.
    let mut out = QueryOutcome::default();
    s.execute("SELECT count(*) FROM t", 10, &mut out)
        .await
        .unwrap();
    assert_eq!(out.results[0].rows[0][0], serde_json::json!(2000));
}
