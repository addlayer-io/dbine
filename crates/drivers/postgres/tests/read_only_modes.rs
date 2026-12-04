//! The read-only check reads a session's text as its server does now: with
//! `standard_conforming_strings` off, '…' strings read backslash escapes,
//! so `'a\''` ends after the quote and a DELETE after the `;` is a
//! statement of its own. The session reads the setting (at connect and
//! after a statement that may change it) and the check reads with it, so
//! the DELETE is refused and the row stays. The table is dropped at the
//! end. Skipped without the variable:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//!   cargo test -p dbine-driver-postgres --test read_only_modes -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, Driver, QueryOutcome, Session};
use std::sync::Arc;

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_POSTGRES_URL").ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "postgres".into(),
        host: host.into(),
        port: port.parse().ok()?,
        database: db.into(),
        username: (!user.is_empty()).then(|| user.into()),
        password: pass.map(Into::into),
        ..Default::default()
    })
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
        .into_iter()
        .find(|d| d.info().id == "postgres")
        .unwrap()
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

#[tokio::test]
#[ignore]
async fn backslash_strings_are_read_as_the_server_reads_them() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_POSTGRES_URL not set; skipping");
        return;
    };
    let d = driver();
    let mut admin = d.connect(&c, None).await.unwrap();
    run(
        &mut admin,
        "DROP TABLE IF EXISTS dbine_ro_modes; CREATE TABLE dbine_ro_modes (a int); \
         INSERT INTO dbine_ro_modes VALUES (1)",
    )
    .await
    .unwrap();
    let res = async {
        let mut s = d.connect(&c, None).await?;
        // A SET the session follows: its strings now read backslashes.
        run(&mut s, "SET standard_conforming_strings = off").await?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        let hostile = r"SELECT 'a\''; DELETE FROM dbine_ro_modes WHERE TRUE; -- '";
        let refused = run(&mut ro, hostile).await;
        if !refused
            .as_ref()
            .is_err_and(|e| e.to_string().contains("DELETE"))
        {
            return Err(dbine_driver::Error::Query(format!(
                "not refused: {refused:?}"
            )));
        }
        // A read with backslashes, as this server reads it.
        let out = run(&mut ro, r"SELECT 'C:\\Windows\\' AS dir").await?;
        if first_cell(&out) != r"C:\Windows\" {
            return Err(dbine_driver::Error::Query(format!("read: {out:?}")));
        }
        Ok::<(), dbine_driver::Error>(())
    }
    .await;
    let left = run(&mut admin, "SELECT count(*) FROM dbine_ro_modes").await;
    let _ = run(&mut admin, "DROP TABLE IF EXISTS dbine_ro_modes").await;
    res.unwrap();
    assert_eq!(first_cell(&left.unwrap()), "1", "the DELETE ran");
}

/// A ROLLBACK undoes a SET made inside its transaction: the session reads
/// the mode again after it, so it doesn't go on splitting with backslash
/// escapes the server no longer reads.
#[tokio::test]
#[ignore]
async fn a_rollback_brings_the_string_mode_back() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_POSTGRES_URL not set; skipping");
        return;
    };
    let mut s = driver().connect(&c, None).await.unwrap();
    let backslash = |d: Option<dbine_driver::ScriptDialect>| d.unwrap().backslash_escapes;
    run(&mut s, "BEGIN").await.unwrap();
    run(&mut s, "SET standard_conforming_strings = off")
        .await
        .unwrap();
    assert!(backslash(s.effective_script_dialect().await.unwrap()));
    run(&mut s, "ROLLBACK").await.unwrap();
    assert!(!backslash(s.effective_script_dialect().await.unwrap()));
}

/// Reading the mode again (a SHOW after a SET, COMMIT or ROLLBACK) changes
/// nothing the user can see: it takes no snapshot, so the transaction's
/// isolation can still be chosen after it. In an aborted transaction,
/// where the SHOW can't run, the session keeps what it knew until the
/// ROLLBACK.
#[tokio::test]
#[ignore]
async fn reading_the_mode_changes_nothing_the_user_sees() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_POSTGRES_URL not set; skipping");
        return;
    };
    let mut s = driver().connect(&c, None).await.unwrap();
    let backslash = |d: Option<dbine_driver::ScriptDialect>| d.unwrap().backslash_escapes;
    run(&mut s, "BEGIN").await.unwrap();
    run(&mut s, "SET LOCAL work_mem = '8MB'").await.unwrap();
    run(&mut s, "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .await
        .unwrap();
    run(&mut s, "SET LOCAL standard_conforming_strings = off")
        .await
        .unwrap();
    assert!(backslash(s.effective_script_dialect().await.unwrap()));
    assert!(run(&mut s, "SELECT 1/0").await.is_err());
    assert!(run(&mut s, "SET LOCAL work_mem = '4MB'").await.is_err());
    assert!(backslash(s.effective_script_dialect().await.unwrap()));
    run(&mut s, "ROLLBACK").await.unwrap();
    assert!(!backslash(s.effective_script_dialect().await.unwrap()));
}
