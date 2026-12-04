//! Names and values a remote client may send (through DBine Enterprise's
//! Bastion every name and value of a Session call comes from one), against
//! the Spanner emulator's GoogleSQL parser: a quoted name escapes `\` and the
//! backtick with a backslash, so each one comes back whole as an alias, a
//! browse of a table whose name would have ended its quote early names a
//! table that isn't there instead of running what follows, and the grid's
//! filters and the delete script find values with quotes, backslashes, `;`
//! and comment marks. The database is dropped at the end. Skipped without
//! the variable:
//!
//! ```sh
//! docker start dbine-test-spanner   # -p 25303:9020
//! DBINE_TEST_SPANNER_URL=http://localhost:25303 \
//!   cargo test -p dbine-driver-spanner --test hostile_names -- --ignored
//! ```

use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{ColumnFilter, ConnectionConfig, FilterOp, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

const DB: &str = "dbine_hostile";

async fn database(url: &str, create: bool) {
    let http = reqwest::Client::new();
    if create {
        let _ = http
            .post(format!("{url}/v1/projects/test/instances"))
            .json(&json!({ "instanceId": "i1", "instance": { "config": "projects/test/instanceConfigs/emulator-config", "displayName": "i1", "nodeCount": 1 } }))
            .send()
            .await;
    }
    let _ = http
        .delete(format!(
            "{url}/v1/projects/test/instances/i1/databases/{DB}"
        ))
        .send()
        .await;
    if create {
        http.post(format!("{url}/v1/projects/test/instances/i1/databases"))
            .json(&json!({ "createStatement": format!("CREATE DATABASE `{DB}`") }))
            .send()
            .await
            .unwrap();
    }
}

/// Runs `sql`: its outcome, or its error as text.
async fn outcome(s: &mut Box<dyn Session>, sql: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    match s.execute(sql, 100, &mut out).await {
        Err(e) => Err(format!("{sql}: {e}")),
        Ok(()) => match out.error.take() {
            Some(e) => Err(format!("{sql}: {e:?}")),
            None => Ok(out),
        },
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn first_column(out: &QueryOutcome) -> Vec<String> {
    out.results
        .iter()
        .find(|r| !r.columns.is_empty())
        .map(|r| r.rows.iter().map(|row| text(&row[0])).collect())
        .unwrap_or_default()
}

const HOSTILE: &[&str] = &["a\\", "b`c", "d\\`e", "x; --", "q'\"", "*/ y", "n\nl"];

#[tokio::test]
#[ignore]
async fn hostile_names_stay_one_name() {
    let Ok(url) = std::env::var("DBINE_TEST_SPANNER_URL") else {
        eprintln!("DBINE_TEST_SPANNER_URL not set; skipping");
        return;
    };
    database(&url, true).await;
    let mut cfg = ConnectionConfig {
        driver: "spanner".into(),
        database: DB.into(),
        ..Default::default()
    };
    for (k, v) in [
        ("project_id", "test"),
        ("instance", "i1"),
        ("endpoint_url", url.as_str()),
    ] {
        cfg.options.insert(k.into(), v.into());
    }
    let d = dbine_driver_spanner::drivers().pop().unwrap();
    let mut s = d.connect(&cfg, None).await.unwrap();

    let res = async {
        // GoogleSQL reads each quoted name as that very name; a raw line
        // break inside one makes the statement refused whole.
        for name in HOSTILE {
            let q = quote_ident(Quote::BacktickBackslash, name);
            match outcome(&mut s, &format!("SELECT 'v' AS {q}")).await {
                Ok(out) => {
                    let r = out.results.iter().find(|r| !r.columns.is_empty()).unwrap();
                    if r.columns[0].name != *name || first_column(&out) != ["v"] {
                        return Err(format!("{q}: {:?}", r.columns));
                    }
                }
                Err(_) if name.contains('\n') => {}
                Err(e) => return Err(e),
            }
        }

        // A schema whose name ends in `\`, then a table name holding SQL:
        // one path that isn't there, never `UNION ALL SELECT …` run.
        let obj = ObjectRef {
            kind: "table".into(),
            schema: Some("s\\".into()),
            name: " UNION ALL SELECT 'injected' --".into(),
        };
        let browse = s.browse_query(&obj, 5);
        if let Ok(out) = outcome(&mut s, &browse).await {
            return Err(format!("{browse} ran: {:?}", out.results));
        }
        // What a doubled backtick (the old quoting) gives: not the name.
        if outcome(&mut s, "SELECT 'v' AS `b``c`").await.is_ok() {
            return Err("a doubled backtick was read as one".into());
        }

        outcome(
            &mut s,
            "CREATE TABLE H (id INT64 NOT NULL, note STRING(MAX)) PRIMARY KEY (id)",
        )
        .await?;
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "H".into(),
        };
        let insert = d
            .insert_script(
                &t,
                &["id".into(), "note".into()],
                &[
                    vec![json!(1), json!("it's \\ ; -- */")],
                    vec![json!(2), json!("x\\")],
                    vec![json!(3), json!("line\nbreak")],
                ],
            )
            .map_err(|e| e.to_string())?;
        outcome(&mut s, &insert).await?;
        for (value, op, want) in [
            ("it's \\ ; -- */", FilterOp::Eq, "1"),
            ("x\\", FilterOp::Eq, "2"),
            ("\\", FilterOp::EndsWith, "2"),
            ("'s \\ ;", FilterOp::Contains, "1"),
            ("line\nbreak", FilterOp::Eq, "3"),
        ] {
            let f = ColumnFilter {
                column: "note".into(),
                op,
                values: vec![json!(value)],
                sql: None,
            };
            let q = d
                .filtered_browse(&s.browse_query(&t, 100), &[f])
                .map_err(|e| e.to_string())?;
            let rows = first_column(&outcome(&mut s, &q).await?);
            if rows != [want] {
                return Err(format!("{q}: {rows:?}"));
            }
        }
        let delete = d
            .delete_script(&t, &[vec![("note".into(), json!("it's \\ ; -- */"))]])
            .map_err(|e| e.to_string())?;
        outcome(&mut s, &delete).await?;
        let left = first_column(&outcome(&mut s, "SELECT id FROM H ORDER BY id").await?);
        if left != ["2", "3"] {
            return Err(format!("{delete}: {left:?}"));
        }
        Ok::<(), String>(())
    }
    .await;
    drop(s);
    database(&url, false).await;
    res.unwrap();
}
