//! The read-only check reads a session's text as its server does now: with
//! `NO_BACKSLASH_ESCAPES` in the `sql_mode`, `\` is a character, so `'a\'`
//! ends there and what follows runs (`INTO OUTFILE` writes a file, a DELETE
//! after a `;` deletes); with `ANSI_QUOTES`, "…" is a name where `\` never
//! escapes. The session reads its `sql_mode` (at connect and after a
//! statement that names it) and the check reads with it, so both are
//! refused and the row stays. The session never asks the server for its
//! mode between the user's statements: FOUND_ROWS(), ROW_COUNT() and
//! LAST_INSERT_ID() stay the user's. The databases are dropped at the end.
//! Skipped without the variable:
//!
//! ```sh
//! DBINE_TEST_MYSQL_URL=mysql://root:pw@localhost:25011 \
//!   cargo test -p dbine-driver-mysql --test read_only_modes -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_MYSQL_URL").ok()?;
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let (auth, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = auth
        .split_once(':')
        .map_or((auth, None), |(u, p)| (u, Some(p)));
    let (host, port) = hostport.trim_end_matches('/').rsplit_once(':')?;
    Some(ConnectionConfig {
        driver: "mysql".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: pass.map(Into::into),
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

const DB: &str = "dbine_ro_modes";

#[tokio::test]
#[ignore]
async fn the_sql_mode_is_read_as_the_server_reads_it() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_MYSQL_URL not set; skipping");
        return;
    };
    let d = dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == "mysql")
        .unwrap();
    let mut admin = d.connect(&c, None).await.unwrap();
    run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}"))
        .await
        .unwrap();
    run(&mut admin, &format!("CREATE DATABASE {DB}"))
        .await
        .unwrap();
    run(
        &mut admin,
        &format!("CREATE TABLE {DB}.t (a int); INSERT INTO {DB}.t VALUES (1)"),
    )
    .await
    .unwrap();
    let res = async {
        for (mode, hostile) in [
            (
                "NO_BACKSLASH_ESCAPES",
                format!(r"SELECT 'a\'; DELETE FROM {DB}.t; -- '"),
            ),
            (
                "NO_BACKSLASH_ESCAPES",
                r"SELECT 'a\' --1 INTO OUTFILE '/var/lib/mysql-files/dbine_ro_modes'".to_string(),
            ),
            (
                "ANSI_QUOTES",
                format!(r#"SELECT "a\"; DELETE FROM {DB}.t; -- ""#),
            ),
        ] {
            let mut s = d.connect(&c, None).await?;
            run(&mut s, &format!("SET SESSION sql_mode = '{mode}'")).await?;
            let mut ro: Box<dyn Session> =
                Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
            let refused = run(&mut ro, &hostile).await;
            if refused.is_ok() {
                return Err(dbine_driver::Error::Query(format!(
                    "{mode}: not refused: {hostile}"
                )));
            }
            // A read with a backslash, as this mode reads it.
            let out = run(&mut ro, r"SELECT 'C:\' AS dir").await;
            if mode == "NO_BACKSLASH_ESCAPES"
                && out.map(|o| first_cell(&o)).ok().as_deref() != Some(r"C:\")
            {
                return Err(dbine_driver::Error::Query(format!("{mode}: the read")));
            }
        }
        Ok::<(), dbine_driver::Error>(())
    }
    .await;
    let left = run(&mut admin, &format!("SELECT count(*) FROM {DB}.t")).await;
    let _ = run(&mut admin, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    res.unwrap();
    assert_eq!(first_cell(&left.unwrap()), "1", "the DELETE ran");
}

const COUNTERS: &str = "dbine_ro_counters";

/// Reading the mode never runs a statement between the user's: a read-only
/// session's `SELECT FOUND_ROWS()` gives the full count of the
/// `SQL_CALC_FOUND_ROWS` before it, and a write session's ROW_COUNT() and
/// LAST_INSERT_ID() after an INSERT are the INSERT's, also when the app
/// asks the session how it reads in between (a production check) and
/// after a `SET sql_mode` the session follows from its text. One it can't
/// tell (`= @saved`) is read again, so the check still reads as the server.
#[tokio::test]
#[ignore]
async fn reading_the_mode_leaves_the_users_counters_alone() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_MYSQL_URL not set; skipping");
        return;
    };
    let d = dbine_driver_mysql::drivers()
        .into_iter()
        .find(|d| d.info().id == "mysql")
        .unwrap();
    let mut admin = d.connect(&c, None).await.unwrap();
    run(&mut admin, &format!("DROP DATABASE IF EXISTS {COUNTERS}"))
        .await
        .unwrap();
    run(&mut admin, &format!("CREATE DATABASE {COUNTERS}"))
        .await
        .unwrap();
    run(
        &mut admin,
        &format!(
            "CREATE TABLE {COUNTERS}.t (id int AUTO_INCREMENT PRIMARY KEY, a int); \
             INSERT INTO {COUNTERS}.t (a) VALUES (1), (2), (3)"
        ),
    )
    .await
    .unwrap();
    let fail = |what: String| Err(dbine_driver::Error::Query(what));
    let res = async {
        let found = format!("SELECT SQL_CALC_FOUND_ROWS a FROM {COUNTERS}.t ORDER BY a LIMIT 1");
        // A read-only connection, its reads through the check.
        let mut ro_cfg = c.clone();
        ro_cfg.read_only = true;
        let s = d.connect(&ro_cfg, None).await?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        run(&mut ro, &found).await?;
        let n = first_cell(&run(&mut ro, "SELECT FOUND_ROWS()").await?);
        if n != "3" {
            return fail(format!("read-only FOUND_ROWS(): {n}"));
        }
        // A write session: the INSERT's counters, with the app asking how
        // the session reads in between.
        let mut w = d.connect(&c, None).await?;
        run(&mut w, &format!("INSERT INTO {COUNTERS}.t (a) VALUES (4)")).await?;
        w.effective_script_dialect().await?;
        let out = run(&mut w, "SELECT ROW_COUNT(), LAST_INSERT_ID()").await?;
        let row = &out.results[0].rows[0];
        let (rows, id) = (row[0].to_string(), row[1].to_string());
        if rows.trim_matches('"') != "1" || id.trim_matches('"') != "4" {
            return fail(format!("ROW_COUNT(), LAST_INSERT_ID(): {rows}, {id}"));
        }
        // A literal mode, followed from the text: still no statement.
        run(&mut w, "SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'").await?;
        if w.effective_script_dialect()
            .await?
            .is_none_or(|d| d.backslash_escapes)
        {
            return fail("NO_BACKSLASH_ESCAPES not followed".into());
        }
        run(&mut w, &found).await?;
        w.effective_script_dialect().await?;
        // Four rows now, one of them read.
        let n = first_cell(&run(&mut w, "SELECT FOUND_ROWS()").await?);
        if n != "4" {
            return fail(format!("FOUND_ROWS() after SET sql_mode: {n}"));
        }
        // A value the text can't tell: read again, and the check reads
        // "…" as a name.
        run(&mut w, "SET @m = 'ANSI_QUOTES'; SET SESSION sql_mode = @m").await?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(w, d.script_dialect()));
        let hostile = format!(r#"SELECT "a\"; DELETE FROM {COUNTERS}.t; -- ""#);
        if run(&mut ro, &hostile).await.is_ok() {
            return fail("ANSI_QUOTES set from a variable: not refused".into());
        }
        Ok::<(), dbine_driver::Error>(())
    }
    .await;
    let left = run(&mut admin, &format!("SELECT count(*) FROM {COUNTERS}.t")).await;
    let _ = run(&mut admin, &format!("DROP DATABASE IF EXISTS {COUNTERS}")).await;
    res.unwrap();
    assert_eq!(first_cell(&left.unwrap()), "4", "the DELETE ran");
}
