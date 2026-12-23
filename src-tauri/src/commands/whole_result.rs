//! A result cut at the display cap, read whole again: the grid's "Replace
//! all" covers every row of a result, not only the rows it fetched
//! (docs/query-editor.md, "Find and replace in results").
//!
//! The result's own statement runs again on a read-only session of its own
//! (as an export's "every row" does), so nothing it runs can write, whatever
//! the connection or the statement says. Its rows go to the webview through
//! the `rows` channel, as an editor run's do ([`query_rows`]); the response
//! carries the result without them. `cancel_query` on `whole:<read_id>`
//! stops it.

use crate::commands::{query_rows, row_cap};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_driver::{Driver, QueryOutcome, Session, StatementResult};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::State;

/// The read gave nothing for that result (the statement no longer returns
/// it, or returns no rows).
const NO_RESULT: &str = "la consulta no devolvió ese resultado";

#[derive(Deserialize, Debug, Clone)]
pub struct WholeArgs {
    /// Names the read's session, `whole:<read_id>`.
    pub read_id: String,
    pub connection_id: String,
    pub database: String,
    /// The script the result came from, as it was sent (or the result's
    /// own statement, when the pane knows it).
    pub sql: String,
    /// The result's statement (its `statement`), and which of that
    /// statement's results it is.
    #[serde(default)]
    pub statement: Option<usize>,
    #[serde(default)]
    pub set: usize,
    /// The result's index in the script's outcome: what's taken when the
    /// statement can't be told apart (a driver that gets the whole script).
    #[serde(default)]
    pub result_index: usize,
}

#[derive(Serialize, Debug, Default)]
pub struct WholeResponse {
    /// The result, its rows sent through the channel (here only without
    /// one); `None` when the read was cancelled.
    pub result: Option<StatementResult>,
    /// Channel messages the rows took: the UI waits for them all.
    pub row_batches: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
}

/// What runs and which of its results is the one: the result's statement
/// alone when the script's units tell it (`set` among its results), else the
/// whole script (`result_index` among its results).
pub(crate) fn plan(driver: &dyn Driver, args: &WholeArgs) -> (String, usize) {
    match row_cap::unit_of(driver, &args.sql, args.statement) {
        Some(u) => (u.text, args.set),
        None => (args.sql.clone(), args.result_index),
    }
}

/// Runs `sql` on `session` with no row limit and takes result `index`.
/// A failure the driver recorded instead of returning counts as one.
pub(crate) async fn read_on(
    session: &mut dyn Session,
    sql: &str,
    index: usize,
) -> CommandResult<StatementResult> {
    let mut out = QueryOutcome::default();
    session.execute(sql, usize::MAX, &mut out).await?;
    if let Some(e) = out
        .errors
        .first()
        .map(|e| e.message.clone())
        .or(out.error.clone())
    {
        return Err(CommandError::Sql(e));
    }
    out.results
        .into_iter()
        .nth(index)
        .filter(|r| !r.columns.is_empty())
        .ok_or_else(|| CommandError::Sql(NO_RESULT.into()))
}

/// Read a result whole again (see the module's doc), on a read-only session
/// of its own.
#[tauri::command(rename_all = "camelCase")]
pub async fn read_whole_result(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: WholeArgs,
    rows: Option<tauri::ipc::JavaScriptChannelId>,
) -> CommandResult<WholeResponse> {
    let conn = state
        .store
        .get_connection(&args.connection_id)?
        .ok_or_else(|| CommandError::NotFound("La conexión ya no existe.".into()))?;
    let driver = dbine_drivers::find(&conn.config.driver)
        .ok_or_else(|| CommandError::NotFound(format!("no hay driver '{}'", conn.config.driver)))?;
    let (sql, index) = plan(driver.as_ref(), &args);
    let key = format!("whole:{}", args.read_id);
    // Reading only, whatever the connection says.
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await?;
    let finished = {
        let mut s = entry.session.lock().await;
        tokio::select! {
            r = read_on(&mut **s, &sql, index) => Some(r),
            _ = entry.cancel.notified() => None,
        }
    };
    state.sessions.remove(&key);
    // The interrupter may end the read with an error before the notice.
    let finished = finished.filter(|_| !entry.cancelled.load(Ordering::SeqCst));
    let Some(result) = finished else {
        return Ok(WholeResponse {
            cancelled: true,
            ..Default::default()
        });
    };
    let result = result?;
    let Some(id) = rows else {
        return Ok(WholeResponse {
            result: Some(result),
            ..Default::default()
        });
    };
    let channel: tauri::ipc::Channel = id.channel_on(window.as_ref().clone());
    let stream = Arc::new(query_rows::RowStream::new(move |json| {
        let _ = channel.send(tauri::ipc::InvokeResponseBody::Json(json));
    }));
    let mut one = QueryOutcome {
        results: vec![result],
        ..Default::default()
    };
    let row_batches = stream.finish(&one);
    query_rows::take_rows(&mut one);
    Ok(WholeResponse {
        result: one.results.pop(),
        row_batches,
        cancelled: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ConnectionConfig;

    fn d(id: &str) -> &'static dyn Driver {
        dbine_drivers::find(id).unwrap().as_ref()
    }

    fn args(sql: &str, statement: Option<usize>, set: usize, result_index: usize) -> WholeArgs {
        WholeArgs {
            read_id: "t".into(),
            connection_id: "c".into(),
            database: String::new(),
            sql: sql.into(),
            statement,
            set,
            result_index,
        }
    }

    /// The result's own statement runs alone when the script's units tell
    /// it; a one-statement script is that statement; otherwise the whole
    /// script runs and the result is taken by its index.
    #[test]
    fn runs_the_results_own_statement() {
        let script = "update t set a = 1;\nselect * from t;\nselect 2";
        let (sql, i) = plan(d("postgres"), &args(script, Some(1), 0, 7));
        assert_eq!(
            (sql.trim().trim_end_matches(';'), i),
            ("select * from t", 0)
        );
        let (sql, i) = plan(d("postgres"), &args("select * from t", None, 0, 3));
        assert_eq!((sql.trim(), i), ("select * from t", 0));
        // No statement given and several units: the whole script, by index.
        let (sql, i) = plan(d("postgres"), &args(script, None, 0, 2));
        assert_eq!((sql.as_str(), i), (script, 2));
    }

    fn sqlite_cfg(path: &std::path::Path, read_only: bool) -> ConnectionConfig {
        ConnectionConfig {
            driver: "sqlite".into(),
            host: path.display().to_string(),
            read_only,
            ..Default::default()
        }
    }

    /// Every row comes back, far past any display cap, and on a read-only
    /// session (what the command opens) a statement that writes is refused
    /// and changes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn reads_every_row_and_never_writes() {
        let path = std::env::temp_dir().join(format!("dbine-whole-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let driver = dbine_drivers::find("sqlite").unwrap();
        let mut w = driver
            .connect(&sqlite_cfg(&path, false), None)
            .await
            .unwrap();
        let mut out = QueryOutcome::default();
        w.execute(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 12000)
             INSERT INTO t SELECT i, 'name ' || i FROM n;",
            10,
            &mut out,
        )
        .await
        .unwrap();
        drop(w);
        let mut s = driver
            .connect(&sqlite_cfg(&path, true), None)
            .await
            .unwrap();
        let r = read_on(&mut *s, "select * from t order by id", 0).await;
        let refused = read_on(&mut *s, "delete from t", 0).await;
        let mut out = QueryOutcome::default();
        s.execute("select count(*) from t", 10, &mut out)
            .await
            .unwrap();
        drop(s);
        let _ = std::fs::remove_file(&path);
        let r = r.unwrap();
        assert_eq!(r.rows.len(), 12000);
        assert!(!r.truncated);
        assert_eq!(r.rows[11999][1], serde_json::json!("name 12000"));
        assert!(refused.is_err(), "a write ran on the read-only session");
        assert_eq!(out.results[0].rows[0][0], serde_json::json!(12000));
    }

    /// A result the statement doesn't give is an error, not another one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_result_is_an_error() {
        let path = std::env::temp_dir().join(format!("dbine-whole-miss-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let driver = dbine_drivers::find("sqlite").unwrap();
        let mut s = driver
            .connect(&sqlite_cfg(&path, false), None)
            .await
            .unwrap();
        let r = read_on(&mut *s, "select 1", 3).await;
        drop(s);
        let _ = std::fs::remove_file(&path);
        assert!(matches!(r, Err(CommandError::Sql(m)) if m == NO_RESULT));
    }
}
