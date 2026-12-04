//! Names and values a remote client may send (through DBine Enterprise's
//! Bastion every name and value of a Session call comes from one), against
//! a real server: a table and columns whose names end in `\`, hold a
//! backtick, a quote, `;`, `--` or `*/`, browsed, filtered, sorted,
//! grouped, written and deleted through the driver's own SQL. Each name
//! has to stay one name, or the statement fails or does something else.
//! Reads `DBINE_TEST_CLICKHOUSE_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_CLICKHOUSE_URL=http://dbine:dbine@localhost:25123 \
//!   cargo test -p dbine-driver-clickhouse --test hostile_names -- --ignored
//! ```

use dbine_driver::aggregate::{AggFn, AggregateSpec, Measure};
use dbine_driver::filter::FilterOp;
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{
    ColumnFilter, ConnectionConfig, ObjectRef, QueryOutcome, RowChange, Session, SortKey,
};
use serde_json::{json, Value};

fn cfg(env: &str, id: &str) -> Option<ConnectionConfig> {
    let url = reqwest::Url::parse(&std::env::var(env).ok()?).expect("URL");
    Some(ConnectionConfig {
        driver: id.into(),
        host: url.host_str()?.into(),
        port: url.port().unwrap_or(0),
        username: Some(url.username().to_string()).filter(|u| !u.is_empty()),
        password: url.password().map(str::to_string),
        ..Default::default()
    })
}

/// Runs `sql`: its rows, or its error as text.
async fn rows(s: &mut Box<dyn Session>, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    let mut out = QueryOutcome::default();
    match s.execute(sql, 100, &mut out).await {
        Err(e) => Err(format!("{sql}: {e}")),
        Ok(()) => match out.error {
            Some(e) => Err(format!("{sql}: {e:?}")),
            None => Ok(out
                .results
                .into_iter()
                .next_back()
                .map(|r| r.rows)
                .unwrap_or_default()),
        },
    }
}

fn q(name: &str) -> String {
    quote_ident(Quote::BacktickBackslash, name)
}

const DB: &str = "dbine_hostile_names";
const TABLE: &str = "t\\` x; --";
const KEY: &str = "k\\";
const B: &str = "b`c";
const X: &str = "x'\"; --*/";

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The rows of `sql` once its first cell reads `want` (a mutation applies
/// in the background), or after five seconds.
async fn settled(
    s: &mut Box<dyn Session>,
    sql: &str,
    want: &str,
) -> Result<Vec<Vec<Value>>, String> {
    for _ in 0..50 {
        let r = rows(s, sql).await?;
        if r.first().map(|r| text(&r[0])).as_deref() == Some(want) {
            return Ok(r);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    rows(s, sql).await
}

#[tokio::test]
#[ignore]
async fn hostile_names_stay_one_name() {
    let Some(c) = cfg("DBINE_TEST_CLICKHOUSE_URL", "clickhouse") else {
        eprintln!("DBINE_TEST_CLICKHOUSE_URL not set; skipping");
        return;
    };
    let d = dbine_driver_clickhouse::drivers()
        .into_iter()
        .find(|d| d.info().id == "clickhouse")
        .unwrap();
    let mut s = d.connect(&c, None).await.unwrap();
    let _ = rows(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    let res = async {
        rows(&mut s, &format!("CREATE DATABASE {DB}")).await?;
        rows(
            &mut s,
            &format!(
                "CREATE TABLE {DB}.{} ({} UInt32, {} String, {} String) ENGINE = MergeTree ORDER BY {}",
                q(TABLE),
                q(KEY),
                q(B),
                q(X),
                q(KEY)
            ),
        )
        .await?;
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some(DB.into()),
            name: TABLE.into(),
        };
        let cols = [KEY.to_string(), B.to_string(), X.to_string()];
        // Values with a quote, a backslash, `;` and comment marks.
        let insert = d
            .insert_script(
                &t,
                &cols,
                &[
                    vec![json!(1), json!("it's \\ ; -- */"), json!("x\\")],
                    vec![json!(2), json!("b"), json!("y")],
                ],
            )
            .map_err(|e| e.to_string())?;
        rows(&mut s, &insert).await?;

        let browse = s.browse_query(&t, 100);
        let all = rows(&mut s, &browse).await?;
        if all.len() != 2 {
            return Err(format!("browse: {all:?}"));
        }

        let f = |column: &str, op: FilterOp, values: Vec<Value>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        let filtered = d
            .filtered_browse(
                &browse,
                &[
                    f(B, FilterOp::Eq, vec![json!("it's \\ ; -- */")]),
                    f(X, FilterOp::EndsWith, vec![json!("\\")]),
                    f(KEY, FilterOp::Ge, vec![json!(1)]),
                ],
            )
            .map_err(|e| e.to_string())?;
        let one = rows(&mut s, &filtered).await?;
        if one.len() != 1 || text(&one[0][0]) != "1" {
            return Err(format!("filtered: {one:?}\n{filtered}"));
        }

        // The sort's clause finder doesn't read `\`` in a name: the driver
        // leaves that query to the grid. Hostile sort keys on a plain table.
        let by_key = [SortKey {
            column: KEY.into(),
            descending: true,
        }];
        if d.sorted_browse(&browse, &by_key).is_ok() {
            return Err("a name with an escaped backtick was sorted on the server".into());
        }
        rows(
            &mut s,
            &format!(
                "CREATE TABLE {DB}.plain ENGINE = MergeTree ORDER BY {} AS SELECT * FROM {DB}.{}",
                q(KEY),
                q(TABLE)
            ),
        )
        .await?;
        let plain = ObjectRef {
            kind: "table".into(),
            schema: Some(DB.into()),
            name: "plain".into(),
        };
        let sorted = d
            .sorted_browse(&s.browse_query(&plain, 100), &by_key)
            .map_err(|e| e.to_string())?;
        let desc = rows(&mut s, &sorted).await?;
        if desc.len() != 2 || text(&desc[0][0]) != "2" {
            return Err(format!("sorted: {desc:?}\n{sorted}"));
        }

        // Grouped on the server, by the column whose name holds a backtick.
        let spec = AggregateSpec {
            x: Some(B.into()),
            split: None,
            measures: vec![Measure {
                column: Some(KEY.into()),
                func: AggFn::Sum,
            }],
            max_groups: 10,
            more: Vec::new(),
        };
        let grouped = d
            .aggregate_query(&browse, &spec)
            .map_err(|e| e.to_string())?;
        let groups = rows(&mut s, &grouped).await?;
        if groups.len() != 2 {
            return Err(format!("grouped: {groups:?}\n{grouped}"));
        }

        let key = |k: u32| vec![(KEY.to_string(), json!(k))];
        let update = d
            .update_script(
                &t,
                &[RowChange {
                    key: key(2),
                    set: vec![(X.to_string(), json!("z'\\"))],
                    row: vec![], ..Default::default()
                }],
            )
            .map_err(|e| e.to_string())?;
        rows(&mut s, &update).await?;
        let check = format!(
            "SELECT {} FROM {DB}.{} WHERE {} = 2",
            q(X),
            q(TABLE),
            q(KEY)
        );
        // A mutation applies in the background.
        let changed = settled(&mut s, &check, "z'\\").await?;
        if changed.first().map(|r| text(&r[0])).as_deref() != Some("z'\\") {
            return Err(format!("updated: {changed:?}\n{update}"));
        }

        let delete = d
            .delete_script(&t, &[key(1)])
            .map_err(|e| e.to_string())?;
        rows(&mut s, &delete).await?;
        let count = format!("SELECT count() FROM {DB}.{}", q(TABLE));
        let left = settled(&mut s, &count, "1").await?;
        if left.first().map(|r| text(&r[0])).as_deref() != Some("1") {
            return Err(format!("deleted: {left:?}\n{delete}"));
        }
        Ok::<(), String>(())
    }
    .await;
    let _ = rows(&mut s, &format!("DROP DATABASE IF EXISTS {DB}")).await;
    res.unwrap();
}
