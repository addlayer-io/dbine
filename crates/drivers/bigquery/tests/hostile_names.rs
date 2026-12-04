//! Names and values a remote client may send (through DBine Enterprise's
//! Bastion every name and value of a Session call comes from one), against
//! bigquery-emulator's GoogleSQL parser: a quoted name escapes `\` and the
//! backtick with a backslash, so each one comes back whole as an alias, a
//! browse of a table whose name would have ended its quote early names a
//! table that isn't there instead of running what follows, and the grid's
//! filters find values with quotes, backslashes, `;` and comment marks.
//! Data is written and read back through the driver's own scripts.
//! Skipped without the variable:
//!
//! ```sh
//! DBINE_TEST_BIGQUERY_URL=http://localhost:25302 \
//!   cargo test -p dbine-driver-bigquery --test hostile_names -- --ignored
//! ```

use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{ColumnFilter, ConnectionConfig, FilterOp, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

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

const HOSTILE: &[&str] = &["a\\", "b`c", "d\\`e", "x; --", "q'\"", "*/ y", "n\nl"];

#[tokio::test]
#[ignore]
async fn hostile_names_stay_one_name() {
    let Ok(url) = std::env::var("DBINE_TEST_BIGQUERY_URL") else {
        eprintln!("DBINE_TEST_BIGQUERY_URL not set; skipping");
        return;
    };
    let mut c = ConnectionConfig {
        driver: "bigquery".into(),
        ..Default::default()
    };
    c.options.insert("project_id".into(), "test".into());
    c.options.insert("endpoint_url".into(), url);
    let d = dbine_driver_bigquery::drivers().pop().unwrap();
    let mut s = d.connect(&c, Some("ds1")).await.unwrap();

    // The GoogleSQL parser reads each quoted name as that very name. The
    // emulator runs queries on SQLite, which can't take some of them as a
    // column name once parsed: that comes back as a SQLite error, never as
    // GoogleSQL's syntax error (a doubled backtick or a lone trailing `\`
    // gets one).
    for name in HOSTILE {
        let q = quote_ident(Quote::BacktickBackslash, name);
        match outcome(&mut s, &format!("SELECT 'v' AS {q}")).await {
            Ok(out) => {
                let r = out.results.iter().find(|r| !r.columns.is_empty()).unwrap();
                assert_eq!(r.columns[0].name, *name, "{q}");
                assert_eq!(text(&r.rows[0][0]), "v", "{q}");
            }
            // GoogleSQL takes no raw line break inside a quoted name: the
            // statement is refused whole.
            Err(e) if name.contains('\n') => {
                assert!(e.contains("Unclosed identifier literal"), "{e}")
            }
            Err(e) => assert!(e.contains("sqlite3") && !e.contains("Syntax error"), "{e}"),
        }
    }

    // A dataset whose name ends in `\`, then a table name holding SQL: one
    // path that isn't there, never `UNION ALL SELECT …` read as SQL.
    let obj = ObjectRef {
        kind: "table".into(),
        schema: Some("ds1\\".into()),
        name: " UNION ALL SELECT 'injected' --".into(),
    };
    let browse = s.browse_query(&obj, 5);
    match outcome(&mut s, &browse).await {
        Ok(out) => panic!("{browse} ran: {:?}", out.results),
        Err(e) => assert!(
            e.contains("Table not found") && e.contains("SELECT 'injected' --`"),
            "{e}"
        ),
    }

    // Values with a quote, a backslash, `;` and comment marks, filtered on
    // a real table.
    let _ = outcome(&mut s, "DROP TABLE IF EXISTS ds1.dbine_hostile").await;
    let res = async {
        outcome(
            &mut s,
            "CREATE TABLE ds1.dbine_hostile (id INT64, note STRING)",
        )
        .await?;
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("ds1".into()),
            name: "dbine_hostile".into(),
        };
        let insert = d
            .insert_script(
                &t,
                &["id".into(), "note".into()],
                &[
                    vec![json!(1), json!("it's \\ ; -- */")],
                    vec![json!(2), json!("x\\")],
                    vec![json!(3), json!("plain")],
                ],
            )
            .map_err(|e| e.to_string())?;
        outcome(&mut s, &insert).await?;
        // Equality only: the emulator's LIKE reads no escapes (the LIKE
        // patterns are checked in the unit tests).
        for (value, op, want) in [
            ("it's \\ ; -- */", FilterOp::Eq, "1"),
            ("x\\", FilterOp::Eq, "2"),
            ("x\\", FilterOp::In, "2"),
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
            let out = outcome(&mut s, &q).await?;
            let rows: Vec<String> = out
                .results
                .iter()
                .find(|r| !r.columns.is_empty())
                .map(|r| r.rows.iter().map(|row| text(&row[0])).collect())
                .unwrap_or_default();
            if rows != [want] {
                return Err(format!("{q}: {rows:?}"));
            }
        }
        Ok::<(), String>(())
    }
    .await;
    let _ = outcome(&mut s, "DROP TABLE IF EXISTS ds1.dbine_hostile").await;
    res.unwrap();
}
