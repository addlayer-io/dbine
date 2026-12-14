//! The estimated time of a query (#231).
//!
//! - **Before a run:** how long each statement took the last times on this
//!   connection and database (`statement_times`, recorded here when each
//!   statement of an editor run ends), as the median of its successful runs,
//!   else of the same statement with other values ("similar").
//! - **What DBine never ran:** the engine's own statistics
//!   (`Session::statement_stats`), asked on the connection's Monitor session
//!   at the run's start, within [`ENGINE_STATS_TIMEOUT`], never delaying the
//!   run.
//! - **While a statement runs:** the progress the engine reports for it
//!   (`Session::statement_progress`), polled on the Monitor session once it
//!   has run [`PROGRESS_AFTER`], every [`PROGRESS_EVERY`].
//!
//! Events: `query-estimate` (`{session_id, estimate}`) at the run's start,
//! and again when the engine filled some statements; `query-engine-progress`
//! (`{session_id, statement, progress}`) while a statement runs.

use crate::commands::monitor::{monitor_entry, monitor_key};
use crate::commands::query::Utf16;
use crate::error::CommandResult;
use crate::state::{AppState, SessionEntry};
use dbine_core::statement_times::StatementTime;
use dbine_core::StateStore;
use dbine_driver::sql::{ScriptStatement, StatementKind};
use dbine_driver::{Driver, Error, Session, StatementEnd, StatementProgress};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::Notify;

/// How long the engine's statistics may take at a run's start.
const ENGINE_STATS_TIMEOUT: Duration = Duration::from_millis(1_500);
/// A statement's progress is asked for once it has run this long…
const PROGRESS_AFTER: Duration = Duration::from_secs(3);
/// …and then this often.
const PROGRESS_EVERY: Duration = Duration::from_secs(2);

/// When the poller asks (the tests run it faster).
#[derive(Clone, Copy)]
struct Cadence {
    after: Duration,
    every: Duration,
}

const CADENCE: Cadence = Cadence {
    after: PROGRESS_AFTER,
    every: PROGRESS_EVERY,
};
/// Failed polls in a row after which a run stops asking.
const POLL_FAILURES: u32 = 3;

/// What a script is expected to take (`query_estimate`, `query-estimate`).
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct QueryEstimate {
    /// One per unit of the script, in its order (the indices of
    /// `query-progress`'s `statement` when DBine splits the script).
    pub statements: Vec<StatementEta>,
    /// The sum of the known statements; `None` when none is known.
    pub total_ms: Option<u64>,
    /// Statements that run and have no estimate.
    pub unknown: u32,
}

/// One statement's expected time.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct StatementEta {
    /// UTF-16 offsets in the `sql` sent, and its line (as `QueryProgress`).
    pub start: usize,
    pub end: usize,
    pub line: u32,
    /// `Some(0)` for a client command (`DELIMITER //`): nothing runs.
    pub ms: Option<u64>,
    /// `history`, `similar` or `engine`.
    pub source: Option<String>,
    /// How many runs it's based on (the engine's own count for `engine`;
    /// `0` when that is the plan's estimate).
    pub runs: u32,
    /// Where the engine's figure comes from (`pg_stat_statements`,
    /// `v$sql`…), with `source` `engine`.
    pub engine_source: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
struct EstimateEvent {
    session_id: String,
    estimate: QueryEstimate,
}

#[derive(Serialize, Clone, Debug)]
struct EngineProgressEvent {
    session_id: String,
    statement: usize,
    progress: Option<StatementProgress>,
}

/// The estimate of `sql` on a connection and database, from what DBine
/// recorded: split as a run splits it for the connection's driver. Local
/// only: it never contacts the server.
#[tauri::command(rename_all = "camelCase")]
pub async fn query_estimate(
    state: State<'_, AppState>,
    connection_id: String,
    database: String,
    sql: String,
) -> CommandResult<QueryEstimate> {
    estimate_for(&state, &connection_id, &database, &sql)
}

pub(crate) fn estimate_for(
    state: &AppState,
    connection_id: &str,
    database: &str,
    sql: &str,
) -> CommandResult<QueryEstimate> {
    let driver = crate::commands::schema::driver_of(state, connection_id)?;
    let units = run_units(driver.as_ref(), sql);
    Ok(local_estimate(
        &state.store,
        connection_id,
        database,
        sql,
        &units,
    ))
}

/// The units an editor run goes through: the driver's split, which is what
/// the app runs one by one (`PerStatement`, `Batches`) and, for a driver
/// that gets the whole script, the closest the app has to its statements.
fn run_units(driver: &dyn Driver, sql: &str) -> Vec<ScriptStatement> {
    driver.split_script(sql)
}

/// A unit the server runs: a client command (`DELIMITER //`) doesn't go
/// to it, and a unit with a client-side error stops the script before
/// anything runs.
fn sent(u: &ScriptStatement) -> bool {
    u.kind != StatementKind::ClientCommand && u.error.is_none()
}

/// Each unit's estimate from `statement_times`.
pub(crate) fn local_estimate(
    store: &StateStore,
    connection_id: &str,
    database: &str,
    sql: &str,
    units: &[ScriptStatement],
) -> QueryEstimate {
    let pos = Utf16::new(sql);
    let statements = units
        .iter()
        .map(|u| {
            let mut eta = StatementEta {
                start: pos.at(u.start),
                end: pos.at(u.end),
                line: u.line,
                ..Default::default()
            };
            if u.kind == StatementKind::ClientCommand {
                eta.ms = Some(0);
            } else if sent(u) {
                match store.statement_estimate(connection_id, database, &u.text) {
                    Ok(Some(e)) => {
                        // `GO 5` runs its batch five times.
                        eta.ms = Some(e.ms.saturating_mul(u64::from(u.repeat.max(1))));
                        eta.source = Some(e.source.as_str().to_string());
                        eta.runs = e.runs;
                    }
                    Ok(None) => {}
                    Err(e) => tracing::debug!(%e, "estimate unavailable for a statement"),
                }
            }
            eta
        })
        .collect();
    with_totals(statements, units)
}

/// `total_ms` and `unknown` over the units that run.
fn with_totals(statements: Vec<StatementEta>, units: &[ScriptStatement]) -> QueryEstimate {
    let (mut total, mut unknown) = (None::<u64>, 0u32);
    for (s, u) in statements.iter().zip(units) {
        if !sent(u) {
            continue;
        }
        match s.ms {
            Some(ms) => total = Some(total.unwrap_or(0).saturating_add(ms)),
            None => unknown += 1,
        }
    }
    QueryEstimate {
        statements,
        total_ms: total,
        unknown,
    }
}

/// Fills the statements of `estimate` that have none from the engine's
/// statistics, on the connection's Monitor session, one call at a time (the
/// session is free between them). No call starts after `deadline`. Whether
/// it filled any.
async fn fill_from_engine(
    state: &AppState,
    connection_id: &str,
    units: &[ScriptStatement],
    estimate: &mut QueryEstimate,
    deadline: Instant,
) -> bool {
    let entry = match monitor_entry(state, connection_id).await {
        Ok(e) => e,
        Err(e) => {
            tracing::debug!(%e, "Monitor session unavailable for the engine's statistics");
            return false;
        }
    };
    let mut filled = false;
    for (u, eta) in units.iter().zip(estimate.statements.iter_mut()) {
        if !sent(u) || eta.ms.is_some() {
            continue;
        }
        if Instant::now() >= deadline {
            break;
        }
        let r = entry.session.lock().await.statement_stats(&u.text).await;
        match r {
            Ok(Some(stats)) => {
                eta.ms = Some(stats.mean_ms.saturating_mul(u64::from(u.repeat.max(1))));
                eta.source = Some("engine".into());
                eta.runs = u32::try_from(stats.executions).unwrap_or(u32::MAX);
                eta.engine_source = Some(stats.source);
                filled = true;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::debug!(%e, "the engine's statistics failed");
                forget_if_broken(state, connection_id, &entry, &e);
                break;
            }
        }
    }
    if filled {
        let statements = std::mem::take(&mut estimate.statements);
        *estimate = with_totals(statements, units);
    }
    filled
}

/// A Monitor session whose connection broke is dropped: the next use opens
/// a new one (as the dashboard does).
fn forget_if_broken(
    state: &AppState,
    connection_id: &str,
    entry: &Arc<SessionEntry>,
    e: &Error,
) -> bool {
    let broken = matches!(
        e,
        Error::Connect(_) | Error::ConnectFailed(_) | Error::Io(_)
    );
    if broken {
        state
            .sessions
            .remove_if(&monitor_key(connection_id), |_, x| Arc::ptr_eq(x, entry));
    }
    broken
}

/// Where an ended statement is in the script.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Place {
    /// A unit DBine ran (its index).
    Unit(usize),
    /// A statement the driver ran inside the whole script: its byte offset.
    Offset(usize),
}

#[derive(Debug, Clone, PartialEq)]
struct Ended {
    place: Place,
    ms: u64,
    ok: bool,
}

/// What a run tells its estimate as it goes: which statement runs and since
/// when (for the progress poller), what ended (for `statement_times`), and
/// whether it's over.
pub(crate) struct RunWatch {
    current: Mutex<(usize, Instant)>,
    ends: Mutex<Vec<Ended>>,
    stopped: AtomicBool,
    wake: Notify,
}

impl RunWatch {
    pub(crate) fn new() -> Self {
        Self {
            current: Mutex::new((0, Instant::now())),
            ends: Mutex::new(Vec::new()),
            stopped: AtomicBool::new(false),
            wake: Notify::new(),
        }
    }

    /// A unit DBine runs ended (one run of a `GO N` batch counts as one).
    pub(crate) fn unit_ended(
        &self,
        statement: usize,
        iteration: u32,
        repeat: u32,
        elapsed_ms: u64,
        ok: bool,
    ) {
        self.ended(Ended {
            place: Place::Unit(statement),
            ms: elapsed_ms,
            ok,
        });
        // A `GO N` batch runs again before the next unit.
        let next = if iteration < repeat {
            statement
        } else {
            statement + 1
        };
        self.set_current(next);
    }

    /// A statement ended inside a driver that runs the whole script.
    pub(crate) fn driver_statement_ended(&self, end: &StatementEnd) {
        self.ended(Ended {
            place: Place::Offset(end.offset),
            ms: end.elapsed_ms,
            ok: end.errors.is_empty(),
        });
        self.set_current(end.statement + 1);
    }

    fn ended(&self, e: Ended) {
        self.ends.lock().unwrap_or_else(|p| p.into_inner()).push(e);
    }

    fn set_current(&self, statement: usize) {
        *self.current.lock().unwrap_or_else(|p| p.into_inner()) = (statement, Instant::now());
    }

    /// The statement running now (the last that ended + 1) and since when.
    fn current(&self) -> (usize, Instant) {
        *self.current.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The run is over: the poller stops.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Waits `d`, or less if the run ends meanwhile: whether it's over.
    async fn wait(&self, d: Duration) -> bool {
        let woken = self.wake.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if self.stopped() {
            return true;
        }
        tokio::select! {
            _ = woken => {}
            _ = tokio::time::sleep(d) => {}
        }
        self.stopped()
    }

    /// The statements to record: each end placed on its unit of `units`
    /// (the split of `sql`). An end the driver placed where no unit starts
    /// (its split and the app's differ) is left out. A run where nothing
    /// reported an end, that ended on its own (`whole`: its time and
    /// whether it failed) and is one statement, is that statement.
    pub(crate) fn times(
        &self,
        units: &[ScriptStatement],
        sql: &str,
        whole: Option<(u64, bool)>,
    ) -> Vec<StatementTime> {
        let ends = std::mem::take(&mut *self.ends.lock().unwrap_or_else(|p| p.into_inner()));
        if ends.is_empty() {
            let mut run = units.iter().filter(|u| sent(u));
            return match (whole, run.next(), run.next()) {
                (Some((ms, ok)), Some(u), None) => vec![StatementTime {
                    sql: u.text.clone(),
                    duration_ms: ms,
                    ok,
                }],
                _ => Vec::new(),
            };
        }
        ends.into_iter()
            .filter_map(|e| {
                let unit = match e.place {
                    Place::Unit(i) => units.get(i),
                    Place::Offset(o) => unit_at(units, sql, o),
                }?;
                sent(unit).then(|| StatementTime {
                    sql: unit.text.clone(),
                    duration_ms: e.ms,
                    ok: e.ok,
                })
            })
            .collect()
    }
}

/// The unit a driver's statement at byte `offset` is: the one that starts
/// there, or right after it past comments, blank space and terminators.
fn unit_at<'a>(
    units: &'a [ScriptStatement],
    sql: &str,
    offset: usize,
) -> Option<&'a ScriptStatement> {
    let u = units.iter().find(|u| u.end > offset)?;
    if u.start == offset {
        return Some(u);
    }
    let gap = sql.get(offset..u.start)?;
    dbine_core::fingerprint::fingerprint(gap)
        .is_none()
        .then_some(u)
}

/// The estimated time of one editor run: the estimate at its start, the
/// engine's progress while it runs, the statements' durations when it ends.
/// Dropping it stops the poller.
pub(crate) struct RunEta {
    app: AppHandle,
    state: AppState,
    session_id: String,
    connection_id: String,
    database: String,
    watch: Arc<RunWatch>,
    progress: bool,
    /// The local estimate, made off the run's path; it gives the units.
    local: Option<tauri::async_runtime::JoinHandle<Arc<Vec<ScriptStatement>>>>,
}

impl Drop for RunEta {
    fn drop(&mut self) {
        self.watch.stop();
    }
}

impl RunEta {
    /// Emits the local estimate of `sql` (`units`: the run's own split,
    /// when DBine splits it) and, for what it doesn't know, asks the
    /// engine's statistics: both in the background, so the run starts at
    /// once.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        app: &AppHandle,
        state: &AppState,
        session_id: &str,
        connection_id: &str,
        database: &str,
        driver: &'static Arc<dyn Driver>,
        sql: &str,
        units: Option<Arc<Vec<ScriptStatement>>>,
    ) -> Self {
        let caps = driver.capabilities();
        let (stats, progress) = (caps.statement_stats, caps.statement_progress);
        let watch = Arc::new(RunWatch::new());
        let local = {
            let (app, state, watch) = (app.clone(), state.clone(), watch.clone());
            let (sid, conn, db, sql) = (
                session_id.to_string(),
                connection_id.to_string(),
                database.to_string(),
                sql.to_string(),
            );
            tauri::async_runtime::spawn(async move {
                let units = units.unwrap_or_else(|| Arc::new(run_units(driver.as_ref(), &sql)));
                let estimate = local_estimate(&state.store, &conn, &db, &sql, &units);
                emit_estimate(&app, &sid, estimate.clone());
                if stats && estimate.unknown > 0 {
                    ask_engine(app, state, sid, conn, units.clone(), estimate, watch);
                }
                units
            })
        };
        Self {
            app: app.clone(),
            state: state.clone(),
            session_id: session_id.to_string(),
            connection_id: connection_id.to_string(),
            database: database.to_string(),
            watch,
            progress,
            local: Some(local),
        }
    }

    /// What the run's progress hooks report to.
    pub(crate) fn watch(&self) -> Arc<RunWatch> {
        self.watch.clone()
    }

    /// Starts the engine's progress poller, on drivers that report it: the
    /// tab session's own id is read once (on `session`, before the run) and
    /// kept in its entry.
    pub(crate) async fn watch_progress(&self, entry: &SessionEntry, session: &mut dyn Session) {
        if !self.progress {
            return;
        }
        let id = match entry.process_id.get() {
            Some(id) => id.clone(),
            None => match session.own_process_id().await {
                Ok(id) => {
                    let _ = entry.process_id.set(id.clone());
                    id
                }
                // Tried again on the next run (an aborted transaction).
                Err(e) => {
                    tracing::debug!(%e, "the session's own id is unknown");
                    None
                }
            },
        };
        let Some(id) = id else { return };
        let (app, sid) = (self.app.clone(), self.session_id.clone());
        let emit = move |statement: usize, progress: Option<StatementProgress>| {
            let _ = app.emit(
                "query-engine-progress",
                EngineProgressEvent {
                    session_id: sid.clone(),
                    statement,
                    progress,
                },
            );
        };
        tauri::async_runtime::spawn(poll_progress(
            self.state.clone(),
            self.connection_id.clone(),
            id,
            self.watch.clone(),
            CADENCE,
            emit,
        ));
    }

    /// The run ended (on its own, cancelled or failed): the poller stops.
    pub(crate) fn stop(&self) {
        self.watch.stop();
    }

    /// The statements that ended (`whole`: the run's time and whether it
    /// failed, when it ended on its own), as `(connection, database,
    /// times)` for the run's end to record (`StateStore::record_run_end`).
    /// `None` when there's nothing to record.
    pub(crate) async fn finish(
        mut self,
        sql: &str,
        whole: Option<(u64, bool)>,
    ) -> Option<(String, String, Vec<StatementTime>)> {
        self.watch.stop();
        let local = self.local.take()?;
        // After the estimate read the store: this run isn't its own estimate.
        let units = match local.await {
            Ok(u) => u,
            Err(e) => {
                tracing::debug!(%e, "the run's estimate did not finish");
                return None;
            }
        };
        let times = self.watch.times(&units, sql, whole);
        Some((
            std::mem::take(&mut self.connection_id),
            std::mem::take(&mut self.database),
            times,
        ))
    }
}

fn emit_estimate(app: &AppHandle, session_id: &str, estimate: QueryEstimate) {
    let _ = app.emit(
        "query-estimate",
        EstimateEvent {
            session_id: session_id.to_string(),
            estimate,
        },
    );
}

/// Asks the engine's statistics for the statements `estimate` lacks and
/// emits it again if it filled any, within [`ENGINE_STATS_TIMEOUT`]. The
/// lookup itself is never dropped mid-call (that could leave the Monitor
/// session mid-protocol): it stops starting calls at the deadline, and an
/// answer after it is ignored.
fn ask_engine(
    app: AppHandle,
    state: AppState,
    session_id: String,
    connection_id: String,
    units: Arc<Vec<ScriptStatement>>,
    estimate: QueryEstimate,
    watch: Arc<RunWatch>,
) {
    let deadline = Instant::now() + ENGINE_STATS_TIMEOUT;
    let lookup = tauri::async_runtime::spawn(async move {
        let mut estimate = estimate;
        fill_from_engine(&state, &connection_id, &units, &mut estimate, deadline)
            .await
            .then_some(estimate)
    });
    tauri::async_runtime::spawn(async move {
        match tokio::time::timeout_at(deadline.into(), lookup).await {
            Ok(Ok(Some(estimate))) if !watch.stopped() => {
                emit_estimate(&app, &session_id, estimate)
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::debug!(%e, "the engine's statistics lookup failed"),
            Err(_) => tracing::debug!("the engine's statistics took too long"),
        }
    });
}

/// Polls the progress the engine reports for session `id` while the run
/// goes on: once the current statement has run [`PROGRESS_AFTER`], every
/// [`PROGRESS_EVERY`], on the Monitor session (opened then if needed, and
/// held for one call at a time). Errors are logged, never shown; it gives
/// up after [`POLL_FAILURES`] in a row or a broken connection.
async fn poll_progress(
    state: AppState,
    connection_id: String,
    id: String,
    watch: Arc<RunWatch>,
    cadence: Cadence,
    emit: impl Fn(usize, Option<StatementProgress>) + Send + 'static,
) {
    let mut entry: Option<Arc<SessionEntry>> = None;
    let mut failures = 0;
    loop {
        let (statement, since) = watch.current();
        let due = since + cadence.after;
        let now = Instant::now();
        if now < due {
            if watch.wait(due - now).await {
                return;
            }
            continue;
        }
        let monitor = match &entry {
            Some(e) => e.clone(),
            None => match monitor_entry(&state, &connection_id).await {
                Ok(e) => entry.insert(e).clone(),
                Err(e) => {
                    tracing::debug!(%e, "Monitor session unavailable for the statement's progress");
                    return;
                }
            },
        };
        if watch.stopped() {
            return;
        }
        let r = monitor.session.lock().await.statement_progress(&id).await;
        if watch.stopped() {
            return;
        }
        match r {
            Ok(progress) => {
                failures = 0;
                // A statement that ended meanwhile gets nothing.
                if watch.current().0 == statement {
                    emit(statement, progress);
                }
            }
            Err(e) => {
                tracing::debug!(%e, "the statement's progress failed");
                failures += 1;
                if forget_if_broken(&state, &connection_id, &monitor, &e)
                    || failures >= POLL_FAILURES
                {
                    return;
                }
            }
        }
        if watch.wait(cadence.every).await {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_core::SavedConnection;
    use dbine_driver::{
        async_trait, ColumnInfo, ConnectionConfig, DbObject, ObjectRef, QueryOutcome,
    };

    fn state_with(driver: &str) -> AppState {
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        state
            .store
            .save_connection(&SavedConnection {
                id: "c".into(),
                name: "c".into(),
                color: None,
                config: ConnectionConfig {
                    driver: driver.into(),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        state
    }

    fn ran(sql: &str, ms: u64) -> StatementTime {
        StatementTime {
            sql: sql.into(),
            duration_ms: ms,
            ok: true,
        }
    }

    #[test]
    fn the_estimate_sums_what_it_knows_and_counts_the_rest() {
        let state = state_with("postgres");
        state
            .store
            .record_statement_times(
                "c",
                "db",
                &[
                    ran("select 'ñandú'", 1_000),
                    ran("select 'ñandú'", 3_000),
                    ran("select * from t where id = 5", 400),
                ],
            )
            .unwrap();
        let sql = "select 'ñandú';\n-- next\nselect * from t where id = 9;\nselect now()";
        let e = estimate_for(&state, "c", "db", sql).unwrap();
        assert_eq!(e.statements.len(), 3);
        let s = &e.statements;
        assert_eq!(
            (s[0].ms, s[0].source.as_deref(), s[0].runs),
            (Some(2_000), Some("history"), 2)
        );
        assert_eq!(
            (s[1].ms, s[1].source.as_deref(), s[1].runs),
            (Some(400), Some("similar"), 1)
        );
        assert_eq!(
            (s[2].ms, s[2].source.as_deref(), s[2].runs),
            (None, None, 0)
        );
        assert_eq!((e.total_ms, e.unknown), (Some(2_400), 1));
        // UTF-16 offsets of the text sent, with its lines.
        let units: Vec<u16> = sql.encode_utf16().collect();
        let text = |s: &StatementEta| String::from_utf16(&units[s.start..s.end]).unwrap();
        assert_eq!(text(&s[1]), "select * from t where id = 9");
        assert_eq!((s[1].line, s[2].line), (3, 4));
        // Another database knows nothing of them.
        let other = estimate_for(&state, "c", "otra", sql).unwrap();
        assert_eq!((other.total_ms, other.unknown), (None, 3));
    }

    #[test]
    fn the_estimate_splits_as_the_run_does() {
        // T-SQL: batches, `GO 3` runs its batch three times.
        let state = state_with("sqlserver");
        state
            .store
            .record_statement_times("c", "db", &[ran("UPDATE t SET a = 1", 500)])
            .unwrap();
        let sql = "UPDATE t SET a = 1\nGO 3\nSELECT 1\nGO";
        let e = estimate_for(&state, "c", "db", sql).unwrap();
        let d = dbine_drivers::find("sqlserver").unwrap();
        assert_eq!(e.statements.len(), d.split_script(sql).len());
        assert_eq!(e.statements.len(), 2);
        assert_eq!(e.statements[0].ms, Some(1_500));
        assert_eq!((e.total_ms, e.unknown), (Some(1_500), 1));
        // PostgreSQL: a dollar-quoted body is one statement.
        let state = state_with("postgres");
        let f = "create function f() returns void as $$ begin delete from log; end $$ language plpgsql;\nselect 1";
        assert_eq!(
            estimate_for(&state, "c", "db", f).unwrap().statements.len(),
            2
        );
        // A driver that gets the whole script: its statements as split.
        let state = state_with("snowflake");
        assert_eq!(
            estimate_for(&state, "c", "db", "select 1; select 2")
                .unwrap()
                .statements
                .len(),
            2
        );
        // An unknown connection.
        assert!(estimate_for(&state, "nada", "db", "select 1").is_err());
    }

    #[test]
    fn a_query_with_its_parameters_unfilled_is_similar_to_its_runs() {
        // The editor asks before the run, with `:name` as written; the run
        // had the values in the text.
        let state = state_with("postgres");
        state
            .store
            .record_statement_times(
                "c",
                "db",
                &[ran(
                    "select * from t where id = 42 and d > '2026-01-01'",
                    800,
                )],
            )
            .unwrap();
        let e = estimate_for(
            &state,
            "c",
            "db",
            "select * from t where id = :id and d > :desde",
        )
        .unwrap();
        assert_eq!(e.statements.len(), 1);
        assert_eq!(
            (e.statements[0].ms, e.statements[0].source.as_deref()),
            (Some(800), Some("similar"))
        );
    }

    #[test]
    fn client_commands_take_no_time_and_are_never_unknown() {
        let state = state_with("mysql");
        let sql =
            "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END //\nDELIMITER ;\nSELECT 2";
        let e = estimate_for(&state, "c", "db", sql).unwrap();
        let kinds: Vec<_> = e.statements.iter().map(|s| s.ms).collect();
        assert_eq!(kinds.iter().filter(|m| **m == Some(0)).count(), 2, "{e:?}");
        assert_eq!((e.total_ms, e.unknown), (None, 2));
    }

    fn units_of(driver: &str, sql: &str) -> Vec<ScriptStatement> {
        dbine_drivers::find(driver).unwrap().split_script(sql)
    }

    #[test]
    fn each_unit_that_ends_is_recorded_as_a_statement() {
        let sql = "select 1;\nselect boom;\nselect 3";
        let units = units_of("postgres", sql);
        let w = RunWatch::new();
        w.unit_ended(0, 1, 1, 100, true);
        w.unit_ended(1, 1, 1, 5, false);
        w.unit_ended(2, 1, 1, 300, true);
        assert_eq!(w.current().0, 3);
        let times = w.times(&units, sql, Some((999, false)));
        assert_eq!(
            times,
            vec![
                ran("select 1", 100),
                StatementTime {
                    sql: "select boom".into(),
                    duration_ms: 5,
                    ok: false
                },
                ran("select 3", 300),
            ]
        );
        // Taken once.
        assert!(w.times(&units, sql, None).is_empty());
        // Into the store, and back as the next run's estimate.
        let store = StateStore::open_in_memory().unwrap();
        store.record_statement_times("c", "db", &times).unwrap();
        let e = local_estimate(&store, "c", "db", sql, &units);
        assert_eq!(e.statements[0].ms, Some(100));
        assert_eq!(e.statements[1].ms, None, "a failed run isn't an estimate");
        assert_eq!((e.total_ms, e.unknown), (Some(400), 1));
    }

    #[test]
    fn a_go_n_batch_stays_current_until_its_last_run() {
        let w = RunWatch::new();
        w.unit_ended(0, 1, 3, 10, true);
        assert_eq!(w.current().0, 0);
        w.unit_ended(0, 3, 3, 10, true);
        assert_eq!(w.current().0, 1);
        let sql = "UPDATE t SET a = 1\nGO 3\nSELECT 1";
        let times = w.times(&units_of("sqlserver", sql), sql, None);
        assert_eq!(times, vec![ran("UPDATE t SET a = 1", 10); 2]);
    }

    #[test]
    fn a_drivers_statements_are_placed_on_the_units() {
        let sql = "select 1;\n-- the second\nselect 2;\nselect 3; select 4";
        let units = units_of("snowflake", sql);
        let w = RunWatch::new();
        let end = |statement, offset: usize, ms, errors: usize| StatementEnd {
            statement,
            offset,
            elapsed_ms: ms,
            errors: vec![dbine_driver::ScriptError::new("x"); errors],
            ..Default::default()
        };
        // At the unit's start.
        w.driver_statement_ended(&end(0, 0, 10, 0));
        // Before its comment: the gap is only a comment.
        w.driver_statement_ended(&end(1, sql.find("\n--").unwrap(), 20, 0));
        // Inside a unit: the driver's split differs, left out.
        w.driver_statement_ended(&end(2, sql.find("lect 3").unwrap(), 30, 0));
        // Right after the previous terminator, and failed.
        w.driver_statement_ended(&end(3, sql.find(" select 4").unwrap(), 40, 1));
        assert_eq!(w.current().0, 4);
        let times = w.times(&units, sql, Some((1, true)));
        assert_eq!(
            times,
            vec![
                ran("select 1", 10),
                ran("select 2", 20),
                StatementTime {
                    sql: "select 4".into(),
                    duration_ms: 40,
                    ok: false
                },
            ]
        );
    }

    #[test]
    fn a_single_statement_run_is_one_statement() {
        let one = "-- the report\nselect * from big;";
        let w = RunWatch::new();
        // A driver that reports no statement ends: the run's own time.
        assert_eq!(
            w.times(&units_of("snowflake", one), one, Some((7_000, true))),
            vec![ran("select * from big", 7_000)]
        );
        // Cancelled (it didn't end on its own): nothing.
        assert!(w.times(&units_of("snowflake", one), one, None).is_empty());
        // Several statements and no ends: whose time would it be?
        let two = "select 1; select 2";
        assert!(w
            .times(&units_of("snowflake", two), two, Some((5, true)))
            .is_empty());
    }

    #[tokio::test]
    async fn the_watch_wakes_when_the_run_ends() {
        let w = Arc::new(RunWatch::new());
        let waiting = {
            let w = w.clone();
            tokio::spawn(async move { w.wait(Duration::from_secs(60)).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        w.stop();
        let over = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("woken")
            .unwrap();
        assert!(over);
        assert!(w.wait(Duration::from_secs(60)).await, "already over");
    }

    /// A Monitor session that reports progress for session "53", and counts
    /// its calls.
    struct Reporting {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        fail: bool,
    }

    #[async_trait]
    impl Session for Reporting {
        async fn server_version(&mut self) -> dbine_driver::Result<String> {
            unimplemented!()
        }
        async fn list_databases(&mut self) -> dbine_driver::Result<Vec<String>> {
            unimplemented!()
        }
        async fn list_objects(&mut self) -> dbine_driver::Result<Vec<DbObject>> {
            unimplemented!()
        }
        async fn columns(&mut self, _: &ObjectRef) -> dbine_driver::Result<Vec<ColumnInfo>> {
            unimplemented!()
        }
        async fn definition(&mut self, _: &ObjectRef) -> dbine_driver::Result<Option<String>> {
            unimplemented!()
        }
        fn browse_query(&self, _: &ObjectRef, _: u32) -> String {
            unimplemented!()
        }
        async fn execute(
            &mut self,
            _: &str,
            _: usize,
            _: &mut QueryOutcome,
        ) -> dbine_driver::Result<()> {
            unimplemented!()
        }
        async fn statement_progress(
            &mut self,
            id: &str,
        ) -> dbine_driver::Result<Option<StatementProgress>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(Error::Query("no access to the view".into()));
            }
            Ok((id == "53").then(|| StatementProgress {
                percent: Some(40.0),
                remaining_ms: Some(6_000),
                phase: None,
                source: "sys.dm_exec_requests".into(),
            }))
        }
        async fn statement_stats(
            &mut self,
            sql: &str,
        ) -> dbine_driver::Result<Option<dbine_driver::StatementStats>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(sql.contains("big").then(|| dbine_driver::StatementStats {
                mean_ms: 60_000,
                executions: 12,
                source: "sys.dm_exec_query_stats".into(),
            }))
        }
    }

    /// `state` with a Monitor session for connection "c" already open.
    fn with_monitor(state: &AppState, fail: bool) -> Arc<std::sync::atomic::AtomicUsize> {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let entry = Arc::new(SessionEntry {
            connection_id: "c".into(),
            database: String::new(),
            session: tokio::sync::Mutex::new(Box::new(Reporting {
                calls: calls.clone(),
                fail,
            })),
            cancel: Notify::new(),
            cancelled: Default::default(),
            interrupter: None,
            autocommit: AtomicBool::new(true),
            switched_to: Default::default(),
            process_id: Default::default(),
        });
        state.sessions.insert(monitor_key("c"), entry);
        calls
    }

    type Seen = Arc<Mutex<Vec<(usize, Option<StatementProgress>)>>>;

    fn collect() -> (
        Seen,
        impl Fn(usize, Option<StatementProgress>) + Send + 'static,
    ) {
        let seen: Seen = Default::default();
        let s = seen.clone();
        (seen, move |i, p| s.lock().unwrap().push((i, p)))
    }

    /// Until `f` holds, within 10 s.
    async fn until(f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(10), "never happened");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn progress_is_polled_once_a_statement_runs_long_until_the_run_ends() {
        let state = state_with("sqlserver");
        let calls = with_monitor(&state, false);
        let watch = Arc::new(RunWatch::new());
        let (seen, emit) = collect();
        // 3 s and 2 s in the app.
        let cadence = Cadence {
            after: Duration::from_millis(600),
            every: Duration::from_millis(100),
        };
        let poller = tokio::spawn(poll_progress(
            state.clone(),
            "c".into(),
            "53".into(),
            watch.clone(),
            cadence,
            emit,
        ));
        // A statement that ends before `after` is never asked about.
        tokio::time::sleep(Duration::from_millis(200)).await;
        watch.unit_ended(0, 1, 1, 200, true);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // The next one ran long: asked, again and again.
        until(|| calls.load(Ordering::SeqCst) >= 3).await;
        {
            let seen = seen.lock().unwrap();
            assert!(seen.len() >= 2, "{seen:?}");
            assert!(seen
                .iter()
                .all(|(i, p)| *i == 1 && p.as_ref().and_then(|p| p.percent) == Some(40.0)));
        }
        // The Monitor session is free between calls.
        let monitor = state.sessions.get(&monitor_key("c")).unwrap().clone();
        until(|| monitor.session.try_lock().is_ok()).await;
        watch.stop();
        tokio::time::timeout(Duration::from_secs(5), poller)
            .await
            .expect("the poller stops with the run")
            .unwrap();
        let after = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(calls.load(Ordering::SeqCst), after);
    }

    #[tokio::test]
    async fn the_poller_gives_up_on_errors_without_showing_them() {
        let state = state_with("sqlserver");
        let calls = with_monitor(&state, true);
        let watch = Arc::new(RunWatch::new());
        let (seen, emit) = collect();
        let cadence = Cadence {
            after: Duration::from_millis(20),
            every: Duration::from_millis(20),
        };
        let poller = tokio::spawn(poll_progress(
            state.clone(),
            "c".into(),
            "53".into(),
            watch.clone(),
            cadence,
            emit,
        ));
        tokio::time::timeout(Duration::from_secs(10), poller)
            .await
            .expect("it gives up")
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), POLL_FAILURES as usize);
        assert!(seen.lock().unwrap().is_empty());
        assert!(!watch.stopped(), "the run goes on");
    }

    #[tokio::test]
    async fn the_poller_stops_before_asking_when_the_run_ends_first() {
        let state = state_with("sqlserver");
        let calls = with_monitor(&state, false);
        let watch = Arc::new(RunWatch::new());
        let (seen, emit) = collect();
        let poller = tokio::spawn(poll_progress(
            state.clone(),
            "c".into(),
            "53".into(),
            watch.clone(),
            CADENCE,
            emit,
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        watch.stop();
        tokio::time::timeout(Duration::from_secs(1), poller)
            .await
            .expect("woken by the run's end, not after 3 s")
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_engine_fills_what_dbine_never_ran() {
        let state = state_with("sqlserver");
        let calls = with_monitor(&state, false);
        state
            .store
            .record_statement_times("c", "db", &[ran("SELECT * FROM small", 100)])
            .unwrap();
        let sql = "SELECT * FROM small\nGO\nSELECT * FROM big\nGO\nSELECT * FROM other";
        let units = units_of("sqlserver", sql);
        let mut e = local_estimate(&state.store, "c", "db", sql, &units);
        assert_eq!((e.total_ms, e.unknown), (Some(100), 2));
        let deadline = Instant::now() + ENGINE_STATS_TIMEOUT;
        assert!(fill_from_engine(&state, "c", &units, &mut e, deadline).await);
        // Only the unknown ones were asked.
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let s = &e.statements[1];
        assert_eq!(
            (
                s.ms,
                s.source.as_deref(),
                s.runs,
                s.engine_source.as_deref()
            ),
            (
                Some(60_000),
                Some("engine"),
                12,
                Some("sys.dm_exec_query_stats")
            )
        );
        assert_eq!(e.statements[0].source.as_deref(), Some("history"));
        assert_eq!((e.total_ms, e.unknown), (Some(60_100), 1));
        // Past the deadline nothing is asked.
        let mut e = local_estimate(&state.store, "c", "db", sql, &units);
        assert!(!fill_from_engine(&state, "c", &units, &mut e, Instant::now()).await);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
