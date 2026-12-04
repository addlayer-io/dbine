//! The read-only check reads a comment as Oracle does: inside a `/* … */`
//! that doesn't nest, `/*` is two plain characters, so in `/* x /*/` the
//! `*/` overlapping it ends the comment and a DELETE after the `;` is a
//! statement of its own. The check refuses it and the row stays; Oracle
//! itself ends the comment there. The table is dropped at the end.
//! Skipped without the variable:
//!
//! ```sh
//! DBINE_TEST_ORACLE_URL=oracle://dbine:Dbine123@localhost:25601/FREEPDB1 \
//!   cargo test -p dbine-driver-oracle --test read_only_comments -- --ignored
//! ```

use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_ORACLE_URL").ok()?;
    let rest = url.strip_prefix("oracle://")?;
    let (cred, addr) = rest.rsplit_once('@')?;
    let (user, pass) = cred.split_once(':')?;
    let (hostport, service) = addr.split_once('/')?;
    let (host, port) = hostport.split_once(':')?;
    let mut cfg = ConnectionConfig {
        driver: "oracle".into(),
        host: host.into(),
        port: port.parse().ok()?,
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    };
    cfg.options.insert("service".into(), service.into());
    Some(cfg)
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

const DROP: &str =
    "BEGIN EXECUTE IMMEDIATE 'DROP TABLE dbine_ro_cmt'; EXCEPTION WHEN OTHERS THEN NULL; END;";

#[tokio::test]
#[ignore]
async fn an_overlapping_comment_close_never_hides_a_write() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_ORACLE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_oracle::drivers()
        .into_iter()
        .find(|d| d.info().id == "oracle")
        .unwrap();
    let mut admin = d.connect(&c, None).await.unwrap();
    let _ = run(&mut admin, DROP).await;
    run(&mut admin, "CREATE TABLE dbine_ro_cmt (a NUMBER)")
        .await
        .unwrap();
    run(&mut admin, "INSERT INTO dbine_ro_cmt VALUES (1)")
        .await
        .unwrap();
    let res = async {
        // Oracle ends the comment at the overlapping `*/`.
        let out = run(&mut admin, "SELECT 7 AS v FROM dual /* x /*/").await?;
        if first_cell(&out) != "7" {
            return Err(dbine_driver::Error::Query(format!("{out:?}")));
        }
        let s = d.connect(&c, None).await?;
        let mut ro: Box<dyn Session> =
            Box::new(ReadOnlySession::with_dialect(s, d.script_dialect()));
        let hostile = "SELECT 1 FROM dual /* x /*/; DELETE FROM dbine_ro_cmt";
        if run(&mut ro, hostile).await.is_ok() {
            return Err(dbine_driver::Error::Query(format!(
                "not refused: {hostile}"
            )));
        }
        Ok::<(), dbine_driver::Error>(())
    }
    .await;
    let left = run(&mut admin, "SELECT COUNT(*) FROM dbine_ro_cmt").await;
    let _ = run(&mut admin, DROP).await;
    res.unwrap();
    assert_eq!(first_cell(&left.unwrap()), "1", "the DELETE ran");
}
