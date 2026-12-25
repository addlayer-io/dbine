use crate::commands::query_rows;
use crate::error::CommandResult;
use crate::state::{AppState, SessionEntry};
use dbine_driver::changes::default_changes;
use dbine_driver::sql::{self, ScriptMode, ScriptStatement, StatementKind};
use dbine_driver::{
    Change, Driver, Error, Message, MessageLevel, MessageSinkRef, ProgressSinkRef, QueryOutcome,
    ScriptError, Session, StatementEnd, StatementResult, TxState,
};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, State};

/// Rows kept per result set when the UI doesn't say.
const DEFAULT_MAX_ROWS: usize = 5_000;

#[derive(Deserialize)]
pub struct ExecuteArgs {
    /// The editor tab's session: its connection persists between runs.
    pub session_id: String,
    pub connection_id: String,
    pub database: String,
    pub sql: String,
    pub max_rows: Option<usize>,
    /// Saved query being run, to record when it last ran.
    pub query_id: Option<String>,
    /// The project file being run (its project and path), for its timeline.
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub plan: PlanMode,
    /// Keep it in the history (what the user ran from the editor; not a
    /// table's data being browsed).
    #[serde(default)]
    pub record: bool,
    /// How the script runs (see [`RunMode`]). Every caller but the editor
    /// leaves it out: one call to the driver, as always (Users and
    /// permissions, Backups, the designer…).
    #[serde(default)]
    pub mode: RunMode,
    /// Go on after a failed statement; `None`: the engine's default
    /// ([`Driver::script_defaults`]). Only when the script runs statement
    /// by statement.
    #[serde(default)]
    pub continue_on_error: Option<bool>,
    /// The user confirmed what `needs_confirmation` listed (destructive
    /// statements, a production run's changes).
    #[serde(default)]
    pub confirmed_unsafe: bool,
    /// Ask before any statement that changes data or structure: the editor
    /// on a production database (docs/script-execution.md).
    #[serde(default)]
    pub confirm_changes: bool,
    /// The tab's transactions: `false` = manual (autocommit off), `true` =
    /// automatic. `None`: leave the session as it is.
    #[serde(default)]
    pub autocommit: Option<bool>,
    /// A notebook cell: `sql` uses the notebook's parameters as `{{name}}`
    /// (`notebook::params`). Each value is bound by the driver, or written
    /// as its literal, never pasted as text.
    #[serde(default)]
    pub params: Option<RunParams>,
    /// An editor run whose outcome also goes to the results store
    /// (docs/results-store.md), once it's back. `None`: memory only.
    #[serde(default)]
    pub store: Option<crate::commands::results::StoreArgs>,
    /// The query editor's interactive run: each statement that only reads
    /// stops at the first row past `max_rows` on a driver that can
    /// ([`crate::commands::row_cap`]); its total shows as "5.000+" until
    /// the user counts it. Every other caller (exports, charts, notebooks,
    /// MCP, the CLI…) leaves it out and reads whole results.
    #[serde(default)]
    pub stop_at_cap: bool,
    /// [`RunMode::Unit`]: how many times the unit runs (its `GO N`); 1 when
    /// left out. Ignored by every other mode.
    #[serde(default)]
    pub repeat: Option<u32>,
}

/// The parameters of a notebook run: their definitions and the values given.
#[derive(Deserialize, Default, Clone)]
pub struct RunParams {
    #[serde(default)]
    pub definitions: Vec<crate::notebook::params::NotebookParameter>,
    #[serde(default)]
    pub values: crate::notebook::params::Values,
}

/// How `execute_query` runs a script.
#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// One `execute` with the whole text, no checks: the driver splits it and
    /// stops at the first error (what every caller got before).
    #[default]
    Whole,
    /// As the driver says ([`Driver::script_mode`]): the editor. Also asks
    /// before destructive statements (and, with `confirm_changes`, before
    /// any change), reports each statement as it
    /// ends (`query-progress`), streams messages (`query-message`) and
    /// reports the transaction state.
    Auto,
    /// Statement by statement whatever the driver says.
    PerStatement,
    /// Batch by batch (the driver's dialect batches: T-SQL `GO [N]`).
    Batches,
    /// The editor's step-by-step run: `sql` is one unit of
    /// [`split_script`]'s (`repeat` times, a `GO N` batch). Checked,
    /// reported and run as `Auto` runs each unit of a script, but never cut
    /// again: a `DELIMITER` body or a batch runs as it would inside the
    /// whole script.
    Unit,
}

/// What `execute_query` returns: the outcome, or what must be confirmed
/// before anything runs.
#[derive(Serialize, Debug)]
pub struct ExecuteResponse {
    #[serde(flatten)]
    pub outcome: QueryOutcome,
    /// Nothing ran: these statements ask first. Run again with
    /// `confirmed_unsafe` once the user agrees.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs_confirmation: Vec<ConfirmItem>,
    /// A cancel closed the tab's session: its open transaction (manual
    /// mode) was rolled back by the server, and the next run opens a new one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub session_closed: bool,
    /// The run's rows went through its `rows` channel, in this many
    /// messages, and `outcome`'s results carry none: the UI waits for them
    /// and puts them back ([`query_rows`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub row_batches: u32,
    /// The run's history entry (`record`), for a count on demand to update
    /// its rows (`row_cap::count_result`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_id: Option<i64>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A statement the editor asks about before running: one that changes data
/// or structure on a production database, or a `destructive` one (DROP,
/// TRUNCATE, UPDATE / DELETE without WHERE) on any connection. Offsets are
/// JS string indices (UTF-16) into the `sql` sent.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ConfirmItem {
    pub keyword: String,
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub destructive: bool,
}

/// What an `execute_query` checks before running.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Check {
    /// Not an editor run, or already confirmed: nothing.
    Nothing,
    /// The destructive statements, on every connection.
    Destructive,
    /// Every statement that changes something (production), the
    /// destructive ones marked.
    Production,
}

/// The editor's runs ask (`mode` other than `Whole`), unless the user
/// already confirmed or only the estimated plan is asked for (the actual
/// plan runs the script). A read-only connection can't change anything, so
/// production asks nothing there beyond the destructive check.
fn check_mode(args: &ExecuteArgs, read_only: bool) -> Check {
    if args.mode == RunMode::Whole || args.confirmed_unsafe || args.plan == PlanMode::Estimated {
        Check::Nothing
    } else if args.confirm_changes && !read_only {
        Check::Production
    } else {
        Check::Destructive
    }
}

/// `query-progress`: a statement of an editor run ended.
#[derive(Serialize, Clone, Debug)]
pub struct QueryProgress {
    pub session_id: String,
    /// Index among [`split_script`]'s units, or among the driver's own
    /// statements when it splits the script itself (`Whole`).
    pub statement: usize,
    /// `0`: unknown (the driver splits the script itself).
    pub total: usize,
    /// The statement in the `sql` sent (UTF-16 indices) and its line.
    pub start: usize,
    pub end: usize,
    pub line: u32,
    /// 1-based run of a `GO N` batch, and N.
    pub iteration: u32,
    pub repeat: u32,
    pub elapsed_ms: u64,
    /// What this statement added to the outcome, without rows: they go
    /// through the run's `rows` channel ([`query_rows`]). The first one is
    /// `first_result` among the outcome's results.
    pub results: Vec<StatementResult>,
    pub first_result: usize,
    pub log: Vec<Message>,
    pub errors: Vec<ScriptError>,
}

/// `query-message`: a message while a statement runs.
#[derive(Serialize, Clone, Debug)]
pub struct QueryMessage {
    pub session_id: String,
    pub message: Message,
}

#[derive(Deserialize, Default, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PlanMode {
    /// Just run it.
    #[default]
    None,
    /// The estimated plan; nothing runs.
    Estimated,
    /// Run it and bring the actual plan with the results.
    Actual,
}

/// Run a script. Server errors don't fail the call: they come back in
/// `error` / `errors` next to whatever ran. Connection problems do fail it.
///
/// `rows`: a channel for the results' rows ([`query_rows`]): they go there
/// in batches, each statement's as it ends, and the response has none.
/// Without it (an older caller) the response carries them.
#[tauri::command(rename_all = "camelCase")]
pub async fn execute_query(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: ExecuteArgs,
    rows: Option<tauri::ipc::JavaScriptChannelId>,
) -> CommandResult<ExecuteResponse> {
    let stream = rows.map(|id| {
        let channel: tauri::ipc::Channel = id.channel_on(window.as_ref().clone());
        Arc::new(query_rows::RowStream::new(move |json| {
            let _ = channel.send(tauri::ipc::InvokeResponseBody::Json(json));
        }))
    });
    // A results-store clear while this runs: its outcome isn't stored.
    let store_generation = crate::results_store::generation();
    let conn = state
        .store
        .get_connection(&args.connection_id)
        .ok()
        .flatten();
    let read_only = conn.as_ref().is_some_and(|c| c.config.read_only);
    let driver = conn
        .as_ref()
        .and_then(|c| dbine_drivers::find(&c.config.driver));
    // A notebook cell's parameters: from here on `sql` has each value as
    // the engine's literal (what the checks and a driver that doesn't bind
    // see); `prepared` keeps them apart for the ones that do. The history
    // keeps the text as written ([`history_text`]).
    let prepared = match (&args.params, driver) {
        (Some(p), Some(d)) => {
            use crate::notebook::params;
            let values = params::resolve(&p.definitions, &p.values)?;
            Some(params::prepare_text(
                &args.sql,
                &params::Engine::Driver(d.as_ref()),
                &p.definitions,
                &values,
                None,
            )?)
        }
        _ => None,
    };
    let sql: &str = prepared
        .as_ref()
        .map_or(args.sql.as_str(), |p| p.text.as_str());
    let units = match (args.plan, driver) {
        (PlanMode::None, Some(_)) if args.mode == RunMode::Unit => {
            Some(vec![one_unit(sql, args.repeat.unwrap_or(1))])
        }
        (PlanMode::None, Some(d)) => script_units(args.mode, d.as_ref(), sql),
        _ => None,
    };
    let editor = args.mode != RunMode::Whole;
    let pos = Utf16::new(sql);
    // The actual plan runs the script too (EXPLAIN ANALYZE, SET STATISTICS
    // XML…): only the estimated one is exempt.
    let check = driver.map_or(Check::Nothing, |_| check_mode(&args, read_only));
    let found = match (check, driver) {
        (Check::Destructive | Check::Production, Some(d)) => destructive(d.as_ref(), sql),
        _ => Vec::new(),
    };
    if check == Check::Destructive && !found.is_empty() {
        return Ok(ExecuteResponse {
            outcome: QueryOutcome::default(),
            needs_confirmation: confirm_items(&[], &found, &pos),
            session_closed: false,
            row_batches: 0,
            history_id: None,
        });
    }
    let entry = state
        .session(&args.session_id, &args.connection_id, &args.database)
        .await?;
    // A count on demand still running on the tab's session
    // (`row_cap::count_result`): this run cancels it first, as the
    // editor's Cancel would, and waits for the session.
    crate::commands::row_cap::stop_count(&args.session_id, &entry);
    // Production: what the run changes, asked of the tab's session (one
    // call per run); nothing runs until the user agrees.
    if let (Check::Production, Some(d)) = (check, driver) {
        let changes = {
            let mut session = entry.session.lock().await;
            run_changes(d.as_ref(), session.as_mut(), sql).await
        };
        let needs_confirmation = confirm_items(&changes, &found, &pos);
        if !needs_confirmation.is_empty() {
            return Ok(ExecuteResponse {
                outcome: QueryOutcome::default(),
                needs_confirmation,
                session_closed: false,
                row_batches: 0,
                history_id: None,
            });
        }
    }
    if let Some(id) = &args.query_id {
        if let Err(e) = state.store.mark_query_run(id) {
            tracing::warn!(%e, "could not record query run");
        }
        // A run is a moment worth keeping in the query's timeline.
        if args.record {
            if let Ok(Some(q)) = state.store.get_query(id) {
                if let Err(e) = state.store.add_query_version(
                    id,
                    &q.sql,
                    &chrono::Utc::now().to_rfc3339(),
                    None,
                ) {
                    tracing::warn!(%e, "could not record the query's version");
                }
            }
        }
    }
    let started = std::time::Instant::now();
    let started_at = chrono::Utc::now().to_rfc3339();
    // An editor run shows on the paired phones while it runs.
    let watched = (args.record && args.plan == PlanMode::None)
        .then(|| {
            use tauri::Manager;
            app.try_state::<crate::link::LinkRuntime>().map(|l| {
                l.query_started(
                    &args.session_id,
                    &args.connection_id,
                    &args.database,
                    &args.sql,
                )
            })
        })
        .flatten();
    let max_rows = args.max_rows.unwrap_or(DEFAULT_MAX_ROWS).max(1);
    // The editor's reads stop at the cap, on drivers that can
    // (`row_cap::arms`); never a plan, nor a notebook cell's parameters.
    let arm = match driver {
        Some(d) if args.stop_at_cap && args.plan == PlanMode::None && prepared.is_none() => {
            Some(d.as_ref()).filter(|d| d.stops_at_cap())
        }
        _ => None,
    };
    let mut out = QueryOutcome::default();
    let mut session = entry.session.lock().await;
    // A cancel left over from an earlier run (the session outlives it now).
    entry.cancelled.store(false, Ordering::SeqCst);
    if let Some(on) = args.autocommit {
        if entry.autocommit.load(Ordering::SeqCst) != on {
            match session.set_autocommit(on).await {
                Ok(()) => entry.autocommit.store(on, Ordering::SeqCst),
                Err(e) => {
                    // Nothing runs: in manual mode the user expects to commit
                    // it themselves.
                    out.push_error(e.to_script_error());
                    out.elapsed_ms = started.elapsed().as_millis() as u64;
                    return Ok(ExecuteResponse {
                        outcome: out,
                        needs_confirmation: Vec::new(),
                        session_closed: false,
                        row_batches: 0,
                        history_id: None,
                    });
                }
            }
        }
    }
    let shared_units = units.map(Arc::new);
    // The estimated time (#231) of what the editor runs: the estimate now,
    // the engine's progress while it runs, each statement's time at its
    // end. Not for a notebook cell's parameters (`sql` has their values).
    let eta = match driver {
        Some(d) if args.record && args.plan == PlanMode::None && prepared.is_none() => {
            Some(crate::commands::estimate::RunEta::start(
                &app,
                &state,
                &args.session_id,
                &args.connection_id,
                &args.database,
                d,
                sql,
                shared_units.clone(),
            ))
        }
        _ => None,
    };
    if let Some(eta) = &eta {
        eta.watch_progress(&entry, &mut **session).await;
    }
    let watch = eta.as_ref().map(|e| e.watch());
    if let Some(units) = &shared_units {
        // Messages reach the UI as they arrive, with lines of the script.
        let (app, id, units) = (app.clone(), args.session_id.clone(), units.clone());
        out.message_sink = Some(MessageSinkRef(Arc::new(move |m: &Message| {
            let mut message = m.clone();
            rebase_line(&mut message.line, m.statement.and_then(|i| units.get(i)));
            let _ = app.emit(
                "query-message",
                QueryMessage {
                    session_id: id.clone(),
                    message,
                },
            );
        })));
    }
    let continue_on_error = args
        .continue_on_error
        .unwrap_or_else(|| driver.is_some_and(|d| d.script_defaults().continue_on_error));
    if editor && args.plan == PlanMode::None && shared_units.is_none() {
        // The driver splits the script itself (`Whole`): it reports each
        // statement as it ends and its messages as they arrive (lines of
        // the text it got: the script), and goes on after a failure when
        // the run does. Every other caller leaves these unset: one call
        // that stops at the first error, as always.
        out.continue_on_error = Some(continue_on_error);
        let (app2, id) = (app.clone(), args.session_id.clone());
        out.message_sink = Some(MessageSinkRef(Arc::new(move |m: &Message| {
            let _ = app2.emit(
                "query-message",
                QueryMessage {
                    session_id: id.clone(),
                    message: m.clone(),
                },
            );
        })));
        let (app2, id, sql, watch, stream) = (
            app.clone(),
            args.session_id.clone(),
            Arc::new(sql.to_string()),
            watch.clone(),
            stream.clone(),
        );
        // The driver reports its results in order: each statement's follow
        // the ones reported before.
        let reported = std::sync::atomic::AtomicUsize::new(0);
        out.progress_sink = Some(ProgressSinkRef(Arc::new(move |p: &StatementEnd| {
            if let Some(w) = &watch {
                w.driver_statement_ended(p);
            }
            let first = reported.fetch_add(p.results.len(), Ordering::SeqCst);
            if let Some(s) = &stream {
                s.send(first, &p.results);
            }
            let pos = Utf16::new(&sql);
            let at = pos.at(p.offset);
            let _ = app2.emit(
                "query-progress",
                QueryProgress {
                    session_id: id.clone(),
                    statement: p.statement,
                    total: 0,
                    start: at,
                    end: at,
                    line: p.line,
                    iteration: 1,
                    repeat: 1,
                    elapsed_ms: p.elapsed_ms,
                    results: p
                        .results
                        .iter()
                        .map(|r| {
                            let mut r = query_rows::meta(r);
                            r.offset = r.offset.map(|o| pos.at(o));
                            r
                        })
                        .collect(),
                    first_result: first,
                    log: p.log.clone(),
                    errors: p
                        .errors
                        .iter()
                        .cloned()
                        .map(|mut e| {
                            e.offset = e.offset.map(|o| pos.at(o));
                            e
                        })
                        .collect(),
                },
            );
        })));
    }
    let progress = |p: Progress<'_>| {
        watch_unit(watch.as_deref(), &p);
        if let Some(s) = &stream {
            s.send(p.first, p.results);
        }
        let _ = app.emit("query-progress", progress_event(&args.session_id, &p, &pos));
    };
    let run = async {
        match (args.plan, &shared_units) {
            (PlanMode::None, Some(units)) => {
                let script = ScriptRun {
                    units,
                    continue_on_error,
                    max_rows,
                    cancelled: &entry.cancelled,
                    progress: &progress,
                    bound: prepared.as_ref(),
                    arm,
                };
                run_script(&mut **session, script, &mut out).await
            }
            (PlanMode::None, None) => match prepared
                .as_ref()
                .filter(|p| p.bound.len() == 1)
                .and_then(|p| p.bound_unit(0))
            {
                Some(b) => {
                    execute_bound_or_literal(&mut **session, b, sql, max_rows, &mut out).await
                }
                None => {
                    // The driver gets the whole script: it stops at the cap
                    // only when the script is one read.
                    out.stop_at_cap =
                        arm.is_some_and(|d| crate::commands::row_cap::arms_script(d, sql));
                    let r = session.execute(sql, max_rows, &mut out).await;
                    out.stop_at_cap = false;
                    r
                }
            },
            (PlanMode::Estimated, _) => session.explain(sql, false, max_rows, &mut out).await,
            (PlanMode::Actual, _) => session.explain(sql, true, max_rows, &mut out).await,
        }
    };
    let registered = || {
        state
            .sessions
            .get(&args.session_id)
            .is_some_and(|e| Arc::ptr_eq(&e, &entry))
    };
    let run_started = std::time::Instant::now();
    let finished = run_cancellable(run, &entry, CANCEL_GRACE, registered).await;
    let run_ms = run_started.elapsed().as_millis() as u64;
    let ended_alone = matches!(finished, Run::Finished(_));
    if let Some(eta) = &eta {
        eta.stop();
    }
    let usable = matches!(
        finished,
        Run::Finished(_) | Run::Cancelled { keep: true, .. }
    );
    if editor && usable {
        out.transaction = session.transaction_state().await.unwrap_or_else(|e| {
            tracing::debug!(%e, "transaction state unknown");
            None
        });
    }
    drop(session);
    out.message_sink = None;
    out.progress_sink = None;
    // A statement switched the database (`USE`): the tab follows it on this
    // same session (see `AppState::session`).
    if let Some(db) = out.database.as_deref().filter(|d| !d.is_empty()) {
        if usable {
            *entry.switched_to.lock().unwrap_or_else(|p| p.into_inner()) =
                (db != entry.database).then(|| db.to_string());
        } else {
            out.database = None;
        }
    }
    let mut session_closed = false;
    // The connection broke (a network cut, the server went away): the next
    // run opens a new session instead of failing on this one, and a tunnel
    // that no longer reaches the server is opened again too.
    if matches!(
        &finished,
        Run::Finished(Err(Error::Connect(_)
            | Error::ConnectFailed(_)
            | Error::Io(_)))
    ) {
        forget_session(&state, &args.session_id, &entry);
        session_closed = true;
        out.transaction = None;
        state.recheck_tunnel(&args.connection_id);
    }
    match finished {
        Run::Finished(Ok(())) => {}
        // The statement loop already recorded its errors.
        Run::Finished(Err(e)) if shared_units.is_some() && !matches!(e, Error::Cancelled) => {}
        // The driver recorded them itself (several per call: SQL Server
        // batches) and returned one to say it failed.
        Run::Finished(Err(e)) if recorded(&out.errors, &e) => {}
        Run::Finished(Err(e)) => {
            out.error = None;
            out.push_error(e.to_script_error());
        }
        Run::Cancelled { keep, completed } => {
            let driver = state
                .store
                .get_connection(&args.connection_id)
                .ok()
                .flatten()
                .map(|c| c.config.driver);
            if !keep || cancel_ends_session(driver.as_deref()) {
                // The statement was dropped mid-flight, the server closed the
                // connection, or the driver's interrupter ends the session
                // (Babelfish's KILL): its state is unknown or gone, so the
                // next run opens a new one.
                forget_session(&state, &args.session_id, &entry);
                session_closed = true;
                // A new session has no transaction; the UI tells the user
                // when one held work (`session_closed`).
                out.transaction = None;
            }
            // Finished before the cancel reached it: its results stand.
            if !completed {
                out.error = Some("Ejecución cancelada.".into());
                out.message(Message {
                    level: MessageLevel::Error,
                    text: "Ejecución cancelada.".into(),
                    ..Default::default()
                });
            }
        }
    }
    out.current_statement = None;
    // Offsets in the outcome become indices of the JS string the UI sent.
    for r in &mut out.results {
        r.offset = r.offset.map(|o| pos.at(o));
    }
    for e in &mut out.errors {
        e.offset = e.offset.map(|o| pos.at(o));
    }
    out.elapsed_ms = started.elapsed().as_millis() as u64;
    // The phone's "Actividad": how it ended (a long run also notifies, and
    // on the desktop too when its window isn't in front and nobody
    // cancelled it).
    if let Some(g) = watched {
        let cancelled = entry.cancelled.load(Ordering::SeqCst);
        g.finish(
            &out,
            crate::query_notice::quiet(cancelled, window.is_focused().ok()),
        );
    }
    // The run's end, in one commit: its history entry and its statements'
    // times (never fails the query: an error is only logged).
    let history = if args.record {
        let origin = crate::commands::history::Origin {
            query_id: args.query_id.clone(),
            project_id: args.project_id.clone(),
            file_path: args.file_path.clone(),
        };
        crate::commands::history::entry(
            &state,
            &args.connection_id,
            &args.database,
            history_text(&args),
            started_at,
            &out,
            origin,
        )
    } else {
        None
    };
    let times = match eta {
        Some(eta) => {
            let ok = out.errors.is_empty() && out.error.is_none();
            eta.finish(sql, ended_alone.then_some((run_ms, ok))).await
        }
        None => None,
    };
    let mut history_id = None;
    if history.is_some() || times.is_some() {
        let times = times
            .as_ref()
            .map(|(c, d, t)| (c.as_str(), d.as_str(), t.as_slice()));
        match state.store.record_run_end(history.as_ref(), times) {
            Ok(id) => history_id = id,
            Err(e) => tracing::warn!(%e, "could not record the run in the history"),
        }
    }
    // Rows the channel hasn't carried yet go now; the response carries none.
    let row_batches = stream.as_ref().map_or(0, |s| s.finish(&out));
    if let Some(store) = &args.store {
        let mut run = store.run.clone();
        // The connection that ran it, whatever the UI said (a managed
        // connection's runs are never stored).
        run.extra.insert(
            "connection_id".into(),
            serde_json::Value::String(args.connection_id.clone()),
        );
        if stream.is_some() {
            // The store keeps the rows; the response is the rest.
            let rows = query_rows::take_rows(&mut out);
            let response = out.clone();
            query_rows::put_rows(&mut out, rows);
            crate::results_store::save_later(run, out, store.max_bytes(), store_generation);
            out = response;
        } else {
            crate::results_store::save_later(run, out.clone(), store.max_bytes(), store_generation);
        }
    } else if stream.is_some() {
        query_rows::take_rows(&mut out);
    }
    Ok(ExecuteResponse {
        outcome: out,
        needs_confirmation: Vec::new(),
        session_closed,
        row_batches,
        history_id,
    })
}

/// What the history keeps of a run: the text the user wrote. A notebook
/// cell's parameters stay as their `{{name}}` markers, never the literals
/// the run wrote in (a password parameter's value among them).
fn history_text(args: &ExecuteArgs) -> &str {
    &args.sql
}

/// The units an editor run goes through one by one, or `None` to hand the
/// driver the whole script (`Whole`, or `Auto` on a driver that wants it).
pub(crate) fn script_units(
    mode: RunMode,
    driver: &dyn Driver,
    sql: &str,
) -> Option<Vec<ScriptStatement>> {
    let per = match mode {
        RunMode::Whole => false,
        RunMode::Auto => driver.script_mode() != ScriptMode::Whole,
        RunMode::PerStatement | RunMode::Batches => true,
        RunMode::Unit => return Some(vec![one_unit(sql, 1)]),
    };
    per.then(|| driver.split_script(sql))
}

/// `sql` as the single unit of a step-by-step run ([`RunMode::Unit`]),
/// run `repeat` times.
fn one_unit(sql: &str, repeat: u32) -> ScriptStatement {
    ScriptStatement {
        text: sql.to_string(),
        start: 0,
        end: sql.len(),
        line: 1,
        kind: StatementKind::Sql,
        repeat: repeat.max(1),
        error: None,
    }
}

/// The destructive statements of `sql` (DROP, TRUNCATE, UPDATE / DELETE
/// without WHERE: [`sql::destructive_statements`]), on the SQL engines that
/// check them and on CQL.
pub(crate) fn destructive(driver: &dyn Driver, sql: &str) -> Vec<sql::UnsafeStatement> {
    if !driver.script_defaults().confirm_unsafe_dml
        && driver.info().language != dbine_driver::Language::Cql
    {
        return Vec::new();
    }
    let dialect = driver.script_dialect();
    if !sqlplus_units(&dialect) {
        return sql::destructive_statements(sql, &dialect);
    }
    // Only its SQL statements: words of a PROMPT or REM line aren't DML.
    driver
        .split_script(sql)
        .into_iter()
        .filter(|u| u.kind == StatementKind::Sql)
        .flat_map(|u| {
            sql::destructive_statements(&u.text, &dialect)
                .into_iter()
                .map(move |mut x| {
                    x.start += u.start;
                    x.end += u.start;
                    x.line += u.line - 1;
                    x
                })
        })
        .collect()
}

/// What a run of `sql` changes, for a production run: the session's own
/// answer ([`Session::script_changes`]: the driver's read-only allowlist).
/// When it gives none, or fails, the language's default
/// ([`default_changes`]), where whatever can't be told a read asks: a
/// classifier that can't answer never lets a run through unasked.
pub(crate) async fn run_changes(
    driver: &dyn Driver,
    session: &mut dyn Session,
    sql: &str,
) -> Vec<Change> {
    match session.script_changes(sql).await {
        Ok(Some(changes)) => return changes,
        Ok(None) => {}
        Err(e) => tracing::warn!(%e, "script_changes failed: the language default asks"),
    }
    // Read as the session reads it now, runtime modes included
    // (PostgreSQL's `standard_conforming_strings`, MySQL's `sql_mode`). A
    // session that can't tell: the whole run asks.
    let dialect = match dbine_driver::read_only::session_dialect(driver, session).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(%e, "effective_script_dialect failed: the whole run asks");
            let keyword = sql::leading_keyword(sql, &driver.script_dialect())
                .map_or_else(|| "SQL".to_string(), |k| k.to_uppercase());
            return (!sql.trim().is_empty())
                .then(|| Change::at(sql, keyword, 0, sql.len()))
                .into_iter()
                .collect();
        }
    };
    // Exposing keeps the offsets, and makes MySQL's `/*!… */` code a unit of
    // its own rather than a comment a splitter drops.
    let exposed = sql::expose_versioned(sql, &dialect);
    let units = if dialect == driver.script_dialect() {
        driver.split_script(&exposed)
    } else {
        sql::split_script(&exposed, &dialect)
    };
    default_changes(driver.info().language, &dialect, &units)
}

/// The dialog's items: every change, marked `destructive` (with that
/// statement's keyword) when a destructive statement starts where it starts,
/// and every other destructive statement as an item of its own, inside a
/// change or not (a session may answer a whole batch as one change). Sorted
/// by where they start; offsets as UTF-16 (`pos`).
pub(crate) fn confirm_items(
    changes: &[Change],
    destructive: &[sql::UnsafeStatement],
    pos: &Utf16,
) -> Vec<ConfirmItem> {
    let item = |keyword: &str, start: usize, end: usize, line: u32, destructive: bool| {
        (
            start,
            ConfirmItem {
                keyword: keyword.to_string(),
                start: pos.at(start),
                end: pos.at(end),
                line,
                destructive,
            },
        )
    };
    let mut items: Vec<(usize, ConfirmItem)> = changes
        .iter()
        .map(|c| match destructive.iter().find(|d| d.start == c.start) {
            Some(d) => item(&d.keyword, c.start, c.end, c.line, true),
            None => item(&c.keyword, c.start, c.end, c.line, false),
        })
        .collect();
    for d in destructive {
        if !changes.iter().any(|c| c.start == d.start) {
            items.push(item(&d.keyword, d.start, d.end, d.line, true));
        }
    }
    items.sort_by_key(|(start, _)| *start);
    items.into_iter().map(|(_, item)| item).collect()
}

/// SQL*Plus scripts (`/` lines): they have no batches, so the driver's own
/// units are its statements, and only its splitter reads SQL*Plus command
/// lines (`PROMPT`, `EXEC`…) as units of their own.
fn sqlplus_units(dialect: &sql::ScriptDialect) -> bool {
    dialect.batch == sql::BatchLine::Slash
}

/// Byte offsets of a script as JS string (UTF-16) indices. For non-ASCII
/// text it keeps the UTF-16 index of every `STEP`-th byte, so each lookup
/// encodes at most `STEP` bytes, whatever the script's size.
pub(crate) struct Utf16<'a> {
    s: &'a str,
    /// `marks[k]`: UTF-16 length of `s[..floor(k * STEP)]` (floored to a
    /// char boundary). Empty for ASCII text.
    marks: Vec<usize>,
}

impl<'a> Utf16<'a> {
    const STEP: usize = 256;

    pub(crate) fn new(s: &'a str) -> Self {
        let mut marks = Vec::new();
        if !s.is_ascii() {
            let (mut at, mut units) = (0, 0);
            for k in 0..=s.len() / Self::STEP {
                let b = Self::floor(s, k * Self::STEP);
                units += s[at..b].encode_utf16().count();
                at = b;
                marks.push(units);
            }
        }
        Self { s, marks }
    }

    fn floor(s: &str, byte: usize) -> usize {
        let mut b = byte.min(s.len());
        while !s.is_char_boundary(b) {
            b -= 1;
        }
        b
    }

    pub(crate) fn at(&self, byte: usize) -> usize {
        let b = Self::floor(self.s, byte);
        if self.marks.is_empty() {
            return b;
        }
        let k = b / Self::STEP;
        let from = Self::floor(self.s, k * Self::STEP);
        self.marks[k] + self.s[from..b].encode_utf16().count()
    }
}

/// A line relative to a unit's text, made a line of the script.
fn rebase_line(line: &mut Option<u32>, unit: Option<&ScriptStatement>) {
    if let (Some(l), Some(u)) = (line.as_mut(), unit) {
        *l = u.line + l.saturating_sub(1);
    }
}

/// A unit's result placed in the script: its statement, and where it
/// starts. A driver that answers several results for one unit (a DAX
/// `DEFINE` followed by several `EVALUATE`s) may say where each one starts,
/// relative to the unit's text (`offset`, `line`): kept, moved to the
/// script. A line alone gives the offset where that line's code starts, so
/// what names results by offset (the editor) finds that result too.
/// Otherwise the result starts where its unit does.
fn place_result(res: &mut StatementResult, idx: usize, unit: &ScriptStatement) {
    res.statement = Some(idx);
    let inner = match (res.offset, res.line) {
        (Some(o), _) => Some(o.min(unit.text.len())),
        (None, Some(l)) => Some(line_start(&unit.text, l)),
        (None, None) => None,
    };
    res.line = Some(match (res.line, inner) {
        (Some(l), _) => unit.line + l.saturating_sub(1),
        (None, Some(o)) => unit.line + line_of(&unit.text, o) - 1,
        (None, None) => unit.line,
    });
    res.offset = Some(unit.start + inner.unwrap_or(0));
}

/// A unit's error as the driver placed it (offset and line relative to the
/// unit's text), with a line always: from its offset, or the unit's first.
fn unit_error(e: &Error, unit: &ScriptStatement) -> ScriptError {
    let mut se = e.to_script_error();
    if se.line.is_none() {
        se.line = Some(se.offset.map_or(1, |o| line_of(&unit.text, o)));
    }
    se
}

/// What a unit's end tells the run's estimated time (its duration, and
/// which statement runs next).
fn watch_unit(watch: Option<&crate::commands::estimate::RunWatch>, p: &Progress<'_>) {
    if let Some(w) = watch {
        w.unit_ended(
            p.statement,
            p.iteration,
            p.unit.repeat.max(1),
            p.elapsed_ms,
            p.errors.is_empty(),
        );
    }
}

/// An editor script run unit by unit.
struct ScriptRun<'a> {
    units: &'a [ScriptStatement],
    continue_on_error: bool,
    max_rows: usize,
    /// `cancel_query` was called: no further statement starts.
    cancelled: &'a AtomicBool,
    progress: &'a (dyn Fn(Progress<'_>) + Send + Sync),
    /// A notebook cell's units with their parameters apart (by index of
    /// `units`), for the driver to bind.
    bound: Option<&'a crate::notebook::params::Prepared>,
    /// The editor's interactive run on a driver that stops at the cap: each
    /// unit that only reads ends its results at the first row past
    /// `max_rows` ([`crate::commands::row_cap::arms`]).
    arm: Option<&'a dyn Driver>,
}

/// `bound` with its values bound; a driver that can't bind it (it says so
/// before running anything) gets `literal`, the same statement with the
/// values as its literals.
async fn execute_bound_or_literal(
    session: &mut dyn Session,
    bound: &dbine_driver::BoundStatement,
    literal: &str,
    max_rows: usize,
    out: &mut QueryOutcome,
) -> dbine_driver::Result<()> {
    match session.execute_bound(bound, max_rows, out).await {
        Err(Error::Unsupported(_)) => session.execute(literal, max_rows, out).await,
        r => r,
    }
}

/// The `query-progress` event of a unit that ended: its metadata, no rows.
fn progress_event(session_id: &str, p: &Progress<'_>, pos: &Utf16) -> QueryProgress {
    QueryProgress {
        session_id: session_id.to_string(),
        statement: p.statement,
        total: p.total,
        start: pos.at(p.unit.start),
        end: pos.at(p.unit.end),
        line: p.unit.line,
        iteration: p.iteration,
        repeat: p.unit.repeat.max(1),
        elapsed_ms: p.elapsed_ms,
        results: p
            .results
            .iter()
            .map(|r| {
                let mut r = query_rows::meta(r);
                r.offset = r.offset.map(|o| pos.at(o));
                r
            })
            .collect(),
        first_result: p.first,
        log: p.log.to_vec(),
        errors: p
            .errors
            .iter()
            .cloned()
            .map(|mut e| {
                e.offset = e.offset.map(|o| pos.at(o));
                e
            })
            .collect(),
    }
}

/// A unit (or one run of a `GO N` batch) ended.
struct Progress<'a> {
    statement: usize,
    total: usize,
    unit: &'a ScriptStatement,
    iteration: u32,
    elapsed_ms: u64,
    results: &'a [StatementResult],
    /// Where `results` start among the outcome's.
    first: usize,
    log: &'a [Message],
    errors: &'a [ScriptError],
}

/// Run `run.units` one by one on `session`, recording every failure in
/// `out` (with its statement, offset and line in the script). After a
/// failure it goes on only with `continue_on_error`; it always stops on a
/// cancel, a lost connection or an error the driver marks fatal, and then
/// returns that error (already recorded, except `Cancelled`).
async fn run_script(
    session: &mut dyn Session,
    run: ScriptRun<'_>,
    out: &mut QueryOutcome,
) -> dbine_driver::Result<()> {
    let total = run.units.len();
    // A client-side error (`GO 99999999999`): nothing runs, as in SSMS.
    if let Some((idx, unit, msg)) = run
        .units
        .iter()
        .enumerate()
        .find_map(|(i, u)| u.error.as_ref().map(|m| (i, u, m)))
    {
        let mut e = ScriptError::new(msg.clone()).fatal();
        e.statement = Some(idx);
        e.offset = Some(unit.start);
        e.line = Some(unit.line);
        out.push_error(e.clone());
        return Err(e.into());
    }
    for (idx, unit) in run.units.iter().enumerate() {
        if unit.kind == StatementKind::ClientCommand {
            continue;
        }
        if run.cancelled.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        out.current_statement = Some(idx);
        let repeat = unit.repeat.max(1);
        if repeat > 1 {
            out.info("Inicio del ciclo de ejecución");
        }
        let mut done = 0u32;
        let mut failed = None;
        for iteration in 1..=repeat {
            if iteration > 1 && run.cancelled.load(Ordering::SeqCst) {
                return Err(Error::Cancelled);
            }
            let (r0, l0, e0) = (out.results.len(), out.log.len(), out.errors.len());
            let started = std::time::Instant::now();
            out.stop_at_cap = run
                .arm
                .is_some_and(|d| crate::commands::row_cap::arms(d, &unit.text));
            let r = match run.bound.and_then(|p| p.bound_unit(idx)) {
                Some(b) => {
                    execute_bound_or_literal(session, b, &unit.text, run.max_rows, out).await
                }
                None => session.execute(&unit.text, run.max_rows, out).await,
            };
            out.stop_at_cap = false;
            out.adopt_plain_messages();
            let elapsed_ms = started.elapsed().as_millis() as u64;
            // Errors go in as the driver placed them (the live sink moves
            // their line once); everything is moved to the script below.
            let stop = match r {
                Ok(()) => {
                    done += 1;
                    false
                }
                Err(Error::Cancelled) => true,
                Err(e) => {
                    // A cancel that arrived mid-statement: the server's own
                    // words, and the script stops. A driver that recorded
                    // the statement's errors itself (`out.push_error`, several
                    // per batch on SQL Server) returns one of them to say it
                    // failed: not recorded twice.
                    if !recorded(&out.errors[e0..], &e) {
                        out.push_error(unit_error(&e, unit));
                    }
                    let cancelled = run.cancelled.load(Ordering::SeqCst);
                    if !cancelled {
                        // It ran (and failed): sqlcmd counts it and goes on
                        // with the next repetition. The first error is kept,
                        // unless a later one ends the script.
                        done += 1;
                        if failed.is_none() || e.ends_script() {
                            failed = Some(e);
                        }
                    }
                    cancelled
                }
            };
            for res in &mut out.results[r0..] {
                place_result(res, idx, unit);
                res.elapsed_ms.get_or_insert(elapsed_ms);
            }
            for m in &mut out.log[l0..] {
                rebase_line(&mut m.line, Some(unit));
            }
            for e in &mut out.errors[e0..] {
                e.statement = Some(idx);
                e.offset = e.offset.map(|o| unit.start + o.min(unit.text.len()));
                rebase_line(&mut e.line, Some(unit));
            }
            if stop {
                return Err(Error::Cancelled);
            }
            (run.progress)(Progress {
                statement: idx,
                total,
                unit,
                iteration,
                elapsed_ms,
                results: &out.results[r0..],
                first: r0,
                log: &out.log[l0..],
                errors: &out.errors[e0..],
            });
            // Only an error that ends the script stops `GO N` (as in sqlcmd).
            if failed.as_ref().is_some_and(|e| e.ends_script()) {
                break;
            }
        }
        if repeat > 1 {
            out.info(format!("Lote ejecutado {done} veces."));
        }
        if let Some(e) = failed {
            if e.ends_script() {
                out.current_statement = None;
                return Err(e);
            }
            if !run.continue_on_error {
                break;
            }
        }
    }
    out.current_statement = None;
    Ok(())
}

/// A script run with no editor behind it (scheduled tasks): split as the
/// editor's Auto mode does, on a session of its own under `key` (so
/// `cancel_query` stops it), committing each statement whatever the
/// connection's autocommit option says. Failures end up in `out.errors`;
/// the `Err` is for what kept it from starting (connecting, a password).
pub(crate) async fn run_unattended(
    state: &AppState,
    key: &str,
    connection_id: &str,
    database: &str,
    sql: &str,
    continue_on_error: Option<bool>,
    max_rows: usize,
) -> CommandResult<QueryOutcome> {
    let driver = crate::commands::schema::driver_of(state, connection_id)?;
    let entry = state
        .dedicated_session(key, connection_id, database, false)
        .await?;
    let out = run_on_entry(
        driver.as_ref(),
        &entry,
        sql,
        continue_on_error,
        max_rows,
        None,
    )
    .await;
    state.sessions.remove(key);
    Ok(out)
}

/// A [`run_unattended_atomic`] run: its outcome, and whether the
/// transaction was committed.
pub(crate) struct AtomicRun {
    pub out: QueryOutcome,
    pub committed: bool,
    /// After each unit that ran, by its index: a transaction was still open,
    /// as the session says (`None`: it can't tell, or the driver took the
    /// whole script at once).
    pub in_transaction: Vec<Option<bool>>,
}

/// [`run_unattended`] in one transaction: autocommit off on a session of
/// its own, the script's units (Auto mode, else the whole text) one by one,
/// asking the session after each whether its transaction is still open,
/// stopping at the first error, then COMMIT when nothing failed, else
/// ROLLBACK (a commit that fails is recorded and rolled back). The caller
/// checked `driver.supports_manual_transactions()` and that the script
/// neither controls the transaction nor holds what can't run in one.
pub(crate) async fn run_unattended_atomic(
    state: &AppState,
    key: &str,
    connection_id: &str,
    database: &str,
    sql: &str,
    max_rows: usize,
) -> CommandResult<AtomicRun> {
    let driver = crate::commands::schema::driver_of(state, connection_id)?;
    let entry = state
        .dedicated_session(key, connection_id, database, false)
        .await?;
    let units = script_units(RunMode::Auto, driver.as_ref(), sql);
    let mut out = QueryOutcome::default();
    let mut in_transaction = Vec::new();
    let committed = {
        let mut session = entry.session.lock().await;
        let mut started = session.set_autocommit(false).await;
        // SQL Server's implicit transactions open only on some statements:
        // a bare `EXEC`, a `BULK INSERT`… before the first one would commit
        // on their own. The transaction opens before the first unit.
        if started.is_ok() && driver.info().dialect == "mssql" {
            let mut opened = QueryOutcome::default();
            started = match session.execute("BEGIN TRANSACTION", 0, &mut opened).await {
                Ok(()) => match opened.errors.first() {
                    Some(e) => Err(Error::Query(e.message.clone())),
                    None => Ok(()),
                },
                Err(e) => Err(e),
            };
        }
        let finished = match started {
            Err(e) => Some(Err(e)),
            Ok(()) => {
                let run = async {
                    match &units {
                        // A client-side error (an invalid `GO` count):
                        // nothing runs, as run_script decides.
                        Some(units) if units.iter().any(|u| u.error.is_some()) => {
                            let script = ScriptRun {
                                units,
                                continue_on_error: false,
                                max_rows,
                                cancelled: &entry.cancelled,
                                progress: &|_| {},
                                bound: None,
                                arm: None,
                            };
                            run_script(&mut **session, script, &mut out).await
                        }
                        Some(units) => {
                            for (i, unit) in units.iter().enumerate() {
                                let (r0, e0) = (out.results.len(), out.errors.len());
                                let script = ScriptRun {
                                    units: std::slice::from_ref(unit),
                                    continue_on_error: false,
                                    max_rows,
                                    cancelled: &entry.cancelled,
                                    progress: &|_| {},
                                    bound: None,
                                    arm: None,
                                };
                                let r = run_script(&mut **session, script, &mut out).await;
                                // Placed in the whole script, not in this one unit.
                                for res in &mut out.results[r0..] {
                                    res.statement = Some(i);
                                }
                                for e in &mut out.errors[e0..] {
                                    e.statement = Some(i);
                                }
                                in_transaction.push(match session.transaction_state().await {
                                    Ok(Some(t)) => Some(t != TxState::Idle),
                                    _ => None,
                                });
                                if r.is_err() || out.errors.len() > e0 {
                                    return r;
                                }
                            }
                            Ok(())
                        }
                        None => {
                            out.continue_on_error = Some(false);
                            session.execute(sql, max_rows, &mut out).await
                        }
                    }
                };
                tokio::select! {
                    r = run => Some(r),
                    _ = entry.cancel.notified() => None,
                }
            }
        };
        match finished {
            Some(Ok(())) => {}
            Some(Err(e))
                if units.is_some() && !matches!(e, Error::Cancelled) && !out.errors.is_empty() => {}
            Some(Err(e)) if recorded(&out.errors, &e) => {}
            Some(Err(e)) => out.push_error(e.to_script_error()),
            None => out.push_error(ScriptError::new("Ejecución cancelada.")),
        }
        if out.errors.is_empty() {
            match session.commit().await {
                Ok(()) => true,
                Err(e) => {
                    out.push_error(ScriptError::new(format!(
                        "no se pudo confirmar la transacción: {e}"
                    )));
                    let _ = session.rollback().await;
                    false
                }
            }
        } else {
            if let Err(e) = session.rollback().await {
                out.push_error(ScriptError::new(format!(
                    "no se pudo deshacer la transacción: {e}"
                )));
            }
            false
        }
    };
    out.current_statement = None;
    state.sessions.remove(key);
    Ok(AtomicRun {
        out,
        committed,
        in_transaction,
    })
}

/// [`run_unattended`] on a session the caller keeps (a scheduled notebook
/// runs its cells on one session per connection and database, as the
/// notebook tab does): split as the editor's Auto mode does, each
/// statement committed. Every failure ends up in `errors`.
/// `bound`: a notebook cell's parameters apart (`sql` is then its literal
/// form), for the driver to bind unit by unit.
pub(crate) async fn run_on_entry(
    driver: &dyn Driver,
    entry: &SessionEntry,
    sql: &str,
    continue_on_error: Option<bool>,
    max_rows: usize,
    bound: Option<&crate::notebook::params::Prepared>,
) -> QueryOutcome {
    let units = script_units(RunMode::Auto, driver, sql);
    let continue_on_error =
        continue_on_error.unwrap_or_else(|| driver.script_defaults().continue_on_error);
    let mut out = QueryOutcome::default();
    let finished = {
        let mut session = entry.session.lock().await;
        let ready = if entry.autocommit.load(Ordering::SeqCst) {
            Ok(())
        } else {
            session.set_autocommit(true).await
        };
        let run = async {
            ready?;
            match &units {
                Some(units) => {
                    let script = ScriptRun {
                        units,
                        continue_on_error,
                        max_rows,
                        cancelled: &entry.cancelled,
                        progress: &|_| {},
                        bound,
                        arm: None,
                    };
                    run_script(&mut **session, script, &mut out).await
                }
                None => {
                    out.continue_on_error = Some(continue_on_error);
                    match bound
                        .filter(|p| p.bound.len() == 1)
                        .and_then(|p| p.bound_unit(0))
                    {
                        Some(b) => {
                            execute_bound_or_literal(&mut **session, b, sql, max_rows, &mut out)
                                .await
                        }
                        None => session.execute(sql, max_rows, &mut out).await,
                    }
                }
            }
        };
        tokio::select! {
            r = run => Some(r),
            _ = entry.cancel.notified() => None,
        }
    };
    if finished.as_ref().is_some_and(|r| r.is_ok()) {
        entry.autocommit.store(true, Ordering::SeqCst);
    }
    match finished {
        Some(Ok(())) => {}
        Some(Err(e)) if units.is_some() && !matches!(e, Error::Cancelled) => {}
        Some(Err(e)) if recorded(&out.errors, &e) => {}
        Some(Err(e)) => out.push_error(e.to_script_error()),
        None => out.push_error(ScriptError::new("Ejecución cancelada.")),
    }
    out.current_statement = None;
    out
}

/// The driver already put this error in the outcome (`out.push_error`) and
/// returned it only to say the call failed.
fn recorded(errors: &[ScriptError], e: &Error) -> bool {
    !matches!(e, Error::Cancelled) && errors.iter().any(|x| x.message == e.to_string())
}

/// Byte offset where the 1-based `line` of `text` starts, past its indent;
/// the end of the text when it has fewer lines.
fn line_start(text: &str, line: u32) -> usize {
    let start: usize = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1) as usize)
        .map(str::len)
        .sum();
    let rest = &text[start..];
    start + rest.len() - rest.trim_start_matches([' ', '\t']).len()
}

/// 1-based line of a byte offset.
fn line_of(script: &str, offset: usize) -> u32 {
    let end = offset.min(script.len());
    script.as_bytes()[..end]
        .iter()
        .filter(|&&c| c == b'\n')
        .count() as u32
        + 1
}

pub(crate) fn forget_session(state: &AppState, key: &str, entry: &Arc<SessionEntry>) {
    state.sessions.remove_if(key, |_, e| Arc::ptr_eq(e, entry));
}

/// How long a cancelled statement gets to stop once the driver's interrupter
/// fired (TDS attention, PostgreSQL cancel request, KILL QUERY…) before its
/// connection is given up.
pub(crate) const CANCEL_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) enum Run {
    /// It ended on its own; nobody cancelled it.
    Finished(dbine_driver::Result<()>),
    /// It was cancelled. `keep`: the session is still usable (the server
    /// stopped the statement and the connection lives on, with its SET
    /// options, temporary tables and open transaction). `completed`: it had
    /// already finished without error when the cancel got there.
    Cancelled { keep: bool, completed: bool },
}

/// Run a statement on `entry`'s session until it ends or is cancelled.
///
/// On `cancel_query` (which fires the interrupter first), the statement is
/// awaited up to `grace` more: a driver that stops it on the server returns,
/// and the connection is kept, as psql or SSMS do. It is dropped instead, and
/// the session with it, when there's no interrupter (dropping is the only
/// way to stop it), when it doesn't return in time, when the driver reports
/// the connection lost, or when the wake-up came from closing the session
/// (`registered` false) rather than from a cancel.
pub(crate) async fn run_cancellable<F>(
    run: F,
    entry: &SessionEntry,
    grace: Duration,
    registered: impl Fn() -> bool,
) -> Run
where
    F: Future<Output = dbine_driver::Result<()>>,
{
    let dropped = Run::Cancelled {
        keep: false,
        completed: false,
    };
    tokio::pin!(run);
    tokio::select! {
        // The interrupter may stop it before the wake-up arrives.
        r = &mut run => return if entry.cancelled.load(Ordering::SeqCst) { after_cancel(r) } else { Run::Finished(r) },
        _ = entry.cancel.notified() => {}
    }
    if !entry.cancelled.load(Ordering::SeqCst) || entry.interrupter.is_none() || !registered() {
        return dropped;
    }
    let deadline = tokio::time::sleep(grace);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            r = &mut run => return after_cancel(r),
            _ = &mut deadline => {
                tracing::warn!("the cancelled statement did not stop in {} s; dropping its connection", grace.as_secs());
                return dropped;
            }
            // Another cancel is ignored; a close ends the wait.
            _ = entry.cancel.notified() => {
                if !registered() {
                    return dropped;
                }
            }
        }
    }
}

/// A cancelled statement returned: its session is kept unless the driver
/// reports the connection gone with it.
fn after_cancel(r: dbine_driver::Result<()>) -> Run {
    match r {
        Ok(()) => Run::Cancelled {
            keep: true,
            completed: true,
        },
        Err(
            dbine_driver::Error::Connect(_)
            | dbine_driver::Error::ConnectFailed(_)
            | dbine_driver::Error::Io(_),
        ) => Run::Cancelled {
            keep: false,
            completed: false,
        },
        Err(_) => Run::Cancelled {
            keep: true,
            completed: false,
        },
    }
}

/// Drivers whose interrupter stops the statement by ending the server session:
/// Babelfish's is a `KILL` of the session (verified as this one) from another
/// connection, since Babelfish reads the TDS attention only once the batch is
/// over. The driver still returns `Error::Cancelled`, but every later
/// statement fails on the dead connection with a plain query error, and the
/// #temp tables and SET options are gone anyway: the session is always
/// dropped after a cancel. Oracle's is an `ALTER SYSTEM KILL SESSION` (its
/// thin client has no break): the driver reconnects, but the transaction
/// and session state are gone, so the session is dropped and the UI told.
/// SQL Server, Azure SQL and Fabric send the attention, which keeps the
/// session. An unknown driver (the connection couldn't be read) is dropped
/// too, as before.
const CANCEL_ENDS_SESSION: &[&str] = &["babelfish", "oracle", "oracle_adb"];

pub(crate) fn cancel_ends_session(driver: Option<&str>) -> bool {
    driver.is_none_or(|d| CANCEL_ENDS_SESSION.contains(&d))
}

/// Stop what runs on `entry`: the driver's interrupter first (it stops the
/// statement on the server), then the flag long jobs check between steps and
/// the wake-up for the statement's wait.
pub(crate) fn request_cancel(entry: &SessionEntry) {
    // Set first: a statement the interrupter stops at once reads as cancelled.
    entry.cancelled.store(true, Ordering::SeqCst);
    if let Some(interrupt) = &entry.interrupter {
        interrupt();
    }
    entry.cancel.notify_waiters();
}

#[derive(Deserialize)]
pub struct SessionArgs {
    pub session_id: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn cancel_query(state: State<'_, AppState>, args: SessionArgs) -> CommandResult<()> {
    cancel_session(&state, &args.session_id);
    Ok(())
}

/// Cancel what a session runs (the editor's tab, or the phone app), and
/// the long job registered under that key, even before its session exists.
pub fn cancel_session(state: &AppState, session_id: &str) {
    if let Some(job) = state.job_cancels.get(session_id).map(|j| j.clone()) {
        job.request();
    }
    if let Some(entry) = state.sessions.get(session_id).map(|e| e.clone()) {
        request_cancel(&entry);
    }
}

/// The tab closed: release its connection.
#[tauri::command(rename_all = "camelCase")]
pub async fn close_session(state: State<'_, AppState>, args: SessionArgs) -> CommandResult<()> {
    if let Some((_, entry)) = state.sessions.remove(&args.session_id) {
        entry.cancel.notify_waiters();
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct AutocommitArgs {
    pub session_id: String,
    pub connection_id: String,
    pub database: String,
    pub autocommit: bool,
}

/// The tab's Auto/Manual toggle: opens the tab's session if needed and
/// switches it. Returns the transaction state after the switch (a driver
/// may commit the open transaction when autocommit comes back on).
#[tauri::command(rename_all = "camelCase")]
pub async fn set_tab_autocommit(
    state: State<'_, AppState>,
    args: AutocommitArgs,
) -> CommandResult<Option<TxState>> {
    let entry = state
        .session(&args.session_id, &args.connection_id, &args.database)
        .await?;
    let mut s = entry.session.lock().await;
    s.set_autocommit(args.autocommit).await?;
    entry.autocommit.store(args.autocommit, Ordering::SeqCst);
    Ok(s.transaction_state().await.unwrap_or(None))
}

/// Commit the tab's open transaction. `None` when the tab has no session.
#[tauri::command(rename_all = "camelCase")]
pub async fn commit_tab(
    state: State<'_, AppState>,
    args: SessionArgs,
) -> CommandResult<Option<TxState>> {
    let Some(entry) = state.sessions.get(&args.session_id).map(|e| e.clone()) else {
        return Ok(None);
    };
    let mut s = entry.session.lock().await;
    s.commit().await?;
    Ok(s.transaction_state().await.unwrap_or(None))
}

/// Roll back the tab's open transaction. `None` when the tab has no session.
#[tauri::command(rename_all = "camelCase")]
pub async fn rollback_tab(
    state: State<'_, AppState>,
    args: SessionArgs,
) -> CommandResult<Option<TxState>> {
    let Some(entry) = state.sessions.get(&args.session_id).map(|e| e.clone()) else {
        return Ok(None);
    };
    let mut s = entry.session.lock().await;
    s.rollback().await?;
    Ok(s.transaction_state().await.unwrap_or(None))
}

/// Whether the tab's session has a transaction open (before closing the tab
/// or switching database). `None`: no session, or the driver doesn't track
/// it.
#[tauri::command(rename_all = "camelCase")]
pub async fn tab_transaction_state(
    state: State<'_, AppState>,
    args: SessionArgs,
) -> CommandResult<Option<TxState>> {
    let Some(entry) = state.sessions.get(&args.session_id).map(|e| e.clone()) else {
        return Ok(None);
    };
    let mut s = entry.session.lock().await;
    Ok(s.transaction_state().await?)
}

#[derive(Deserialize)]
pub struct SplitArgs {
    /// The engine: a saved connection's, or a driver id.
    pub connection_id: Option<String>,
    pub driver: Option<String>,
    pub sql: String,
    /// Statement by statement even inside batches (T-SQL): for "run the
    /// statement at the cursor". `false`: the units a run goes through.
    #[serde(default)]
    pub statements: bool,
}

/// A unit of a script for the UI: offsets are JS string (UTF-16) indices.
#[derive(Serialize, Debug, PartialEq)]
pub struct SplitStatement {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub kind: StatementKind,
    pub repeat: u32,
    /// A client-side error found while splitting (`GO 99999999999`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The script cut as the engine's tool would (see [`Driver::split_script`]).
#[tauri::command(rename_all = "camelCase")]
pub async fn split_script(
    state: State<'_, AppState>,
    args: SplitArgs,
) -> CommandResult<Vec<SplitStatement>> {
    let id = match (&args.driver, &args.connection_id) {
        (Some(d), _) => Some(d.clone()),
        (None, Some(c)) => state.store.get_connection(c)?.map(|c| c.config.driver),
        (None, None) => None,
    };
    let driver = id.as_deref().and_then(dbine_drivers::find);
    Ok(split_for_ui(
        driver.map(|d| d.as_ref()),
        &args.sql,
        args.statements,
    ))
}

/// With `statements`, the driver's own units where they already are its
/// statements: SQL*Plus scripts, and every dialect where the terminator
/// ends a statement (there `statements()` changes nothing, and the driver
/// may know more, such as a console's requests or a `USE` line). Only
/// dialects where a batch goes whole (T-SQL's `GO`) are cut again at `;`.
fn split_for_ui(driver: Option<&dyn Driver>, sql: &str, statements: bool) -> Vec<SplitStatement> {
    let dialect = driver.map_or_else(sql::ScriptDialect::generic, |d| d.script_dialect());
    let units = match (driver, statements) {
        (Some(d), true) if sqlplus_units(&dialect) || dialect.semicolons => d.split_script(sql),
        (_, true) => sql::split_script(sql, &dialect.statements()),
        (Some(d), false) => d.split_script(sql),
        (None, false) => sql::split_script(sql, &dialect),
    };
    let pos = Utf16::new(sql);
    units
        .into_iter()
        .map(|u| SplitStatement {
            start: pos.at(u.start),
            end: pos.at(u.end),
            line: u.line,
            kind: u.kind,
            repeat: u.repeat,
            text: u.text,
            error: u.error,
        })
        .collect()
}

/// An editor run of `sql` as `execute_query` does it unit by unit, with
/// the editor's cap (for `row_cap`'s tests).
#[cfg(test)]
pub(crate) async fn run_editor_units(
    driver: &dyn Driver,
    session: &mut dyn Session,
    sql: &str,
    max_rows: usize,
    stop_at_cap: bool,
) -> QueryOutcome {
    let units = script_units(RunMode::PerStatement, driver, sql).unwrap();
    let cancelled = AtomicBool::new(false);
    let mut out = QueryOutcome::default();
    let run = ScriptRun {
        units: &units,
        continue_on_error: true,
        max_rows,
        cancelled: &cancelled,
        progress: &|_| {},
        bound: None,
        arm: (stop_at_cap && driver.stops_at_cap()).then_some(driver),
    };
    let _ = run_script(session, run, &mut out).await;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{async_trait, ColumnInfo, DbObject, ObjectRef};
    use tokio::sync::{Mutex, Notify};

    /// A session nothing is called on: the runs below are plain futures.
    struct Idle;

    #[async_trait]
    impl Session for Idle {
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
    }

    fn entry(interrupter: Option<Arc<dyn Fn() + Send + Sync>>) -> Arc<SessionEntry> {
        Arc::new(SessionEntry {
            connection_id: "c".into(),
            database: "d".into(),
            session: Mutex::new(Box::new(Idle)),
            cancel: Notify::new(),
            cancelled: Default::default(),
            interrupter,
            autocommit: AtomicBool::new(true),
            switched_to: Default::default(),
            process_id: Default::default(),
        })
    }

    /// An interrupter that wakes `stop`, as a server cancel does.
    fn signalling(stop: &Arc<Notify>) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let stop = stop.clone();
        Some(Arc::new(move || stop.notify_one()))
    }

    /// `cancel_query` once the run is waiting.
    fn cancel_soon(entry: &Arc<SessionEntry>) {
        let entry = entry.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            request_cancel(&entry);
        });
    }

    const GRACE: Duration = Duration::from_millis(300);

    #[tokio::test]
    async fn uncancelled_run_finishes() {
        let e = entry(None);
        let r = run_cancellable(async { Ok(()) }, &e, GRACE, || true).await;
        assert!(matches!(r, Run::Finished(Ok(()))), "{r:?}");
    }

    #[tokio::test]
    async fn interrupted_statement_keeps_the_session() {
        let stop = Arc::new(Notify::new());
        let e = entry(signalling(&stop));
        cancel_soon(&e);
        let run = async {
            stop.notified().await;
            Err(Error::Query(
                "canceling statement due to user request".into(),
            ))
        };
        let r = run_cancellable(run, &e, GRACE, || true).await;
        assert!(
            matches!(
                r,
                Run::Cancelled {
                    keep: true,
                    completed: false
                }
            ),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn statement_done_before_the_cancel_keeps_its_results() {
        let stop = Arc::new(Notify::new());
        let e = entry(signalling(&stop));
        cancel_soon(&e);
        let run = async {
            stop.notified().await;
            Ok(())
        };
        let r = run_cancellable(run, &e, GRACE, || true).await;
        assert!(
            matches!(
                r,
                Run::Cancelled {
                    keep: true,
                    completed: true
                }
            ),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn without_interrupter_the_session_is_dropped() {
        let e = entry(None);
        cancel_soon(&e);
        let r = run_cancellable(std::future::pending(), &e, GRACE, || true).await;
        assert!(
            matches!(
                r,
                Run::Cancelled {
                    keep: false,
                    completed: false
                }
            ),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn statement_that_ignores_the_interrupter_is_dropped_after_the_grace() {
        let e = entry(Some(Arc::new(|| {})));
        cancel_soon(&e);
        let started = std::time::Instant::now();
        let r = run_cancellable(std::future::pending(), &e, GRACE, || true).await;
        assert!(
            matches!(
                r,
                Run::Cancelled {
                    keep: false,
                    completed: false
                }
            ),
            "{r:?}"
        );
        assert!(started.elapsed() >= GRACE);
    }

    #[tokio::test]
    async fn lost_connection_drops_the_session() {
        // Oracle-like: the interrupter ends the server session.
        let stop = Arc::new(Notify::new());
        let e = entry(signalling(&stop));
        cancel_soon(&e);
        let run = async {
            stop.notified().await;
            Err(Error::Connect("connection closed".into()))
        };
        let r = run_cancellable(run, &e, GRACE, || true).await;
        assert!(
            matches!(
                r,
                Run::Cancelled {
                    keep: false,
                    completed: false
                }
            ),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn babelfish_kill_drops_the_session_despite_cancelled() {
        // Babelfish-like: the interrupter KILLs the session; the driver
        // reports Error::Cancelled, yet the connection is dead.
        let stop = Arc::new(Notify::new());
        let e = entry(signalling(&stop));
        cancel_soon(&e);
        let run = async {
            stop.notified().await;
            Err(Error::Cancelled)
        };
        let r = run_cancellable(run, &e, GRACE, || true).await;
        let Run::Cancelled {
            keep,
            completed: false,
        } = r
        else {
            panic!("{r:?}")
        };
        assert!(keep, "the run itself looks recoverable");
        for id in CANCEL_ENDS_SESSION {
            assert!(cancel_ends_session(Some(id)), "{id}");
        }
    }

    #[test]
    fn engines_with_a_server_cancel_keep_the_session() {
        // SQL Server and its cloud variants: TDS attention, the session lives on.
        for id in [
            "postgres",
            "mysql",
            "clickhouse",
            "mongodb",
            "sqlserver",
            "azuresql",
            "fabric",
        ] {
            assert!(!cancel_ends_session(Some(id)), "{id}");
        }
        assert!(cancel_ends_session(None));
    }

    #[test]
    fn session_ending_ids_are_real_drivers() {
        for id in CANCEL_ENDS_SESSION {
            assert!(dbine_drivers::find(id).is_some(), "{id}");
        }
        for id in [
            "postgres",
            "mysql",
            "oracle",
            "sqlserver",
            "azuresql",
            "fabric",
        ] {
            assert!(dbine_drivers::find(id).is_some(), "{id}");
        }
    }

    /// A session that records what it runs: "boom" fails with details,
    /// "lost" loses the connection, "stop" presses Cancel while it runs.
    struct Scripted {
        ran: Vec<String>,
        cancel: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Session for Scripted {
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
            text: &str,
            _: usize,
            out: &mut QueryOutcome,
        ) -> dbine_driver::Result<()> {
            self.ran.push(text.to_string());
            out.messages.push(format!("ran {text}"));
            if let Some(at) = text.find("boom") {
                return Err(ScriptError::new("Incorrect syntax near 'boom'.")
                    .with_code("102")
                    .at_offset(at)
                    .into());
            }
            if text.contains("lost") {
                return Err(Error::Connect("connection reset".into()));
            }
            if let Some(at) = text.find("stop") {
                self.cancel.store(true, Ordering::SeqCst);
                return Err(ScriptError::new("canceling statement due to user request")
                    .at_offset(at)
                    .into());
            }
            if let Some(n) = text.trim().strip_prefix("rows ") {
                let n: usize = n.trim().parse().unwrap_or(0);
                out.results.push(StatementResult {
                    columns: vec![Default::default(), Default::default()],
                    rows: (0..n)
                        .map(|i| {
                            vec![
                                serde_json::json!(i),
                                serde_json::json!(format!("{text}:{i}")),
                            ]
                        })
                        .collect(),
                    total_rows: n as u64,
                    ..Default::default()
                });
                return Ok(());
            }
            out.push_affected(1);
            Ok(())
        }
    }

    /// An editor run's rows reach the UI once, in order, through the
    /// channel; its `query-progress` events carry none.
    #[tokio::test]
    async fn an_editor_run_sends_each_row_once_and_events_without_rows() {
        use crate::commands::query_rows::RowStream;
        let sql = "rows 3000;\nupdate t;\nrows 0;\nrows 7";
        let units = sql::split_script(sql, &sql::ScriptDialect::generic());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut s = Scripted {
            ran: Vec::new(),
            cancel: cancel.clone(),
        };
        let mut out = QueryOutcome::default();
        let messages = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let keep = messages.clone();
        let stream = RowStream::new(move |m| keep.lock().unwrap().push(m));
        let events = std::sync::Mutex::new(Vec::new());
        let pos = Utf16::new(sql);
        // What `execute_query`'s progress does.
        let progress = |p: Progress<'_>| {
            stream.send(p.first, p.results);
            events
                .lock()
                .unwrap()
                .push(serde_json::to_value(progress_event("tab", &p, &pos)).unwrap());
        };
        let run = ScriptRun {
            units: &units,
            continue_on_error: true,
            max_rows: 10_000,
            cancelled: &cancel,
            progress: &progress,
            bound: None,
            arm: None,
        };
        run_script(&mut s, run, &mut out).await.unwrap();
        let live = messages.lock().unwrap().len();
        // Nothing is sent twice at the end.
        assert_eq!(stream.finish(&out) as usize, live);
        let events = events.into_inner().unwrap();
        assert_eq!(events.len(), 4);
        let mut firsts = Vec::new();
        for e in &events {
            for r in e["results"].as_array().unwrap() {
                assert_eq!(r["rows"], serde_json::json!([]), "{e}");
            }
            assert!(e.to_string().len() < 2_048);
            firsts.push(e["first_result"].as_u64().unwrap());
        }
        // `update t` added an affected-rows result.
        assert_eq!(firsts, [0, 1, 2, 3]);
        assert_eq!(events[0]["results"][0]["total_rows"], 3000);
        // Put back together as the UI does: every result's rows, in order.
        let mut parts: Vec<Vec<serde_json::Value>> = vec![Vec::new(); out.results.len()];
        for m in messages.lock().unwrap().iter() {
            let m: serde_json::Value = serde_json::from_str(m).unwrap();
            let i = m["result"].as_u64().unwrap() as usize;
            parts[i].extend(m["rows"].as_array().unwrap().iter().cloned());
        }
        for (i, r) in out.results.iter().enumerate() {
            let want: Vec<serde_json::Value> = r
                .rows
                .iter()
                .map(|row| serde_json::Value::Array(row.clone()))
                .collect();
            assert_eq!(parts[i], want, "result {i}");
        }
        assert_eq!(parts[0].len(), 3000);
        assert_eq!(parts[3].len(), 7);
    }

    struct Ran {
        result: dbine_driver::Result<()>,
        ran: Vec<String>,
        out: QueryOutcome,
        progress: Vec<(usize, u32, usize)>,
    }

    async fn run_units(sql: &str, dialect: sql::ScriptDialect, continue_on_error: bool) -> Ran {
        let units = sql::split_script(sql, &dialect);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut s = Scripted {
            ran: Vec::new(),
            cancel: cancel.clone(),
        };
        let mut out = QueryOutcome::default();
        let seen = std::sync::Mutex::new(Vec::new());
        let progress = |p: Progress<'_>| {
            seen.lock()
                .unwrap()
                .push((p.statement, p.iteration, p.errors.len()))
        };
        let run = ScriptRun {
            units: &units,
            continue_on_error,
            max_rows: 10,
            cancelled: &cancel,
            progress: &progress,
            bound: None,
            arm: None,
        };
        let result = run_script(&mut s, run, &mut out).await;
        Ran {
            result,
            ran: s.ran,
            out,
            progress: seen.into_inner().unwrap(),
        }
    }

    #[tokio::test]
    async fn script_continues_after_an_error_when_asked() {
        let sql = "select 1;\nselect boom;\nselect 3";
        let r = run_units(sql, sql::ScriptDialect::generic(), true).await;
        assert!(r.result.is_ok());
        assert_eq!(r.ran, vec!["select 1", "select boom", "select 3"]);
        assert_eq!(
            r.out
                .results
                .iter()
                .map(|x| x.statement)
                .collect::<Vec<_>>(),
            vec![Some(0), Some(2)]
        );
        assert_eq!(r.out.results[1].line, Some(3));
        let e = &r.out.errors[0];
        assert_eq!(
            (e.statement, e.code.as_deref(), e.line),
            (Some(1), Some("102"), Some(2))
        );
        assert_eq!(&sql[e.offset.unwrap()..e.offset.unwrap() + 4], "boom");
        assert_eq!(
            r.out.error.as_deref(),
            Some("Incorrect syntax near 'boom'.")
        );
        // Messages and the error, in order, each with its statement.
        let log: Vec<_> = r.out.log.iter().map(|m| (m.level, m.statement)).collect();
        assert_eq!(
            log,
            vec![
                (MessageLevel::Info, Some(0)),
                (MessageLevel::Info, Some(1)),
                (MessageLevel::Error, Some(1)),
                (MessageLevel::Info, Some(2)),
            ]
        );
        assert_eq!(r.out.log[2].line, Some(2));
        assert_eq!(r.progress, vec![(0, 1, 0), (1, 1, 1), (2, 1, 0)]);
    }

    #[tokio::test]
    async fn script_stops_at_the_first_error_by_default() {
        let r = run_units(
            "select 1; select boom; select 3",
            sql::ScriptDialect::generic(),
            false,
        )
        .await;
        assert!(r.result.is_ok());
        assert_eq!(r.ran, vec!["select 1", "select boom"]);
        assert_eq!(r.out.errors.len(), 1);
    }

    #[tokio::test]
    async fn a_lost_connection_ends_the_script_even_when_continuing() {
        let r = run_units(
            "select 1; select lost; select 3",
            sql::ScriptDialect::generic(),
            true,
        )
        .await;
        assert!(matches!(r.result, Err(Error::Connect(_))));
        assert_eq!(r.ran, vec!["select 1", "select lost"]);
        assert!(r.out.errors[0].fatal);
    }

    #[tokio::test]
    async fn each_statement_of_a_script_reaches_the_estimated_time() {
        use crate::commands::estimate::RunWatch;
        let sql = "select 1;\nselect boom;\nselect 3";
        let units = sql::split_script(sql, &sql::ScriptDialect::generic());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut s = Scripted {
            ran: Vec::new(),
            cancel: cancel.clone(),
        };
        let mut out = QueryOutcome::default();
        let watch = RunWatch::new();
        // What `execute_query`'s progress does first.
        let progress = |p: Progress<'_>| watch_unit(Some(&watch), &p);
        let run = ScriptRun {
            units: &units,
            continue_on_error: true,
            max_rows: 10,
            cancelled: &cancel,
            progress: &progress,
            bound: None,
            arm: None,
        };
        run_script(&mut s, run, &mut out).await.unwrap();
        let times = watch.times(&units, sql, Some((0, false)));
        assert_eq!(
            times
                .iter()
                .map(|t| (t.sql.as_str(), t.ok))
                .collect::<Vec<_>>(),
            vec![
                ("select 1", true),
                ("select boom", false),
                ("select 3", true)
            ]
        );
    }

    #[tokio::test]
    async fn go_n_repeats_its_batch() {
        let r = run_units(
            "insert x\nGO 3\nselect 1",
            sql::ScriptDialect::tsql(),
            false,
        )
        .await;
        assert_eq!(r.ran, vec!["insert x", "insert x", "insert x", "select 1"]);
        assert_eq!(r.out.results.len(), 4);
        assert!(r
            .out
            .messages
            .contains(&"Lote ejecutado 3 veces.".to_string()));
        assert_eq!(
            r.progress.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(),
            vec![(0, 1), (0, 2), (0, 3), (1, 1)]
        );
        // A failing repetition doesn't end the repeats (sqlcmd runs all of
        // them and counts them); the script goes on after them.
        let r = run_units(
            "select boom\nGO 5\nselect 2",
            sql::ScriptDialect::tsql(),
            true,
        )
        .await;
        assert_eq!(
            r.ran,
            vec![
                "select boom",
                "select boom",
                "select boom",
                "select boom",
                "select boom",
                "select 2"
            ]
        );
        assert!(
            r.out
                .messages
                .contains(&"Lote ejecutado 5 veces.".to_string()),
            "{:?}",
            r.out.messages
        );
    }

    #[tokio::test]
    async fn an_invalid_go_count_runs_nothing() {
        let sql = "insert x\nGO 99999999999\nselect 1";
        let r = run_units(sql, sql::ScriptDialect::tsql(), true).await;
        assert!(matches!(r.result, Err(Error::Statement(_))));
        assert!(r.ran.is_empty(), "{:?}", r.ran);
        let e = &r.out.errors[0];
        assert_eq!(
            (e.message.as_str(), e.statement, e.line, e.fatal),
            (sql::GO_COUNT_ERROR, Some(1), Some(2), true)
        );
        assert_eq!(&sql[e.offset.unwrap()..e.offset.unwrap() + 2], "GO");
        assert_eq!(r.out.error.as_deref(), Some(sql::GO_COUNT_ERROR));
    }

    #[tokio::test]
    async fn cancel_stops_the_script() {
        let r = run_units(
            "select 1; select stop; select 3",
            sql::ScriptDialect::generic(),
            true,
        )
        .await;
        assert!(matches!(r.result, Err(Error::Cancelled)));
        assert_eq!(r.ran, vec!["select 1", "select stop"]);
        assert_eq!(r.out.errors.len(), 1, "the server's cancel message is kept");
    }

    #[tokio::test]
    async fn a_cancel_mid_statement_is_placed_in_the_script() {
        let sql = "select 1;

select stop;";
        let r = run_units(sql, sql::ScriptDialect::generic(), false).await;
        let e = &r.out.errors[0];
        assert_eq!((e.statement, e.line), (Some(1), Some(3)));
        assert_eq!(&sql[e.offset.unwrap()..e.offset.unwrap() + 4], "stop");
        assert_eq!(r.out.log.last().map(|m| m.line), Some(Some(3)));
    }

    #[tokio::test]
    async fn live_messages_carry_script_lines_once() {
        let sql = "select 1;

select
 boom;";
        let units = Arc::new(sql::split_script(sql, &sql::ScriptDialect::generic()));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut out = QueryOutcome::default();
        let (u2, s2) = (units.clone(), seen.clone());
        out.message_sink = Some(MessageSinkRef(Arc::new(move |m: &Message| {
            let mut line = m.line;
            rebase_line(&mut line, m.statement.and_then(|i| u2.get(i)));
            s2.lock().unwrap().push((m.level, line));
        })));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut s = Scripted {
            ran: Vec::new(),
            cancel: cancel.clone(),
        };
        let progress = |_: Progress<'_>| {};
        let run = ScriptRun {
            units: &units,
            continue_on_error: true,
            max_rows: 10,
            cancelled: &cancel,
            progress: &progress,
            bound: None,
            arm: None,
        };
        run_script(&mut s, run, &mut out).await.unwrap();
        // The error is on line 4 of the script, live and in the outcome.
        let live: Vec<_> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(l, _)| *l == MessageLevel::Error)
            .map(|x| x.1)
            .collect();
        assert_eq!(live, vec![Some(4)]);
        assert_eq!(out.errors[0].line, Some(4));
        assert_eq!(
            out.log
                .iter()
                .find(|m| m.level == MessageLevel::Error)
                .unwrap()
                .line,
            Some(4)
        );
    }

    #[test]
    fn a_driver_can_place_each_result_of_a_unit() {
        // A DAX unit: one DEFINE, two EVALUATEs, each with its comment.
        let script = "EVALUATE {1}\n\nDEFINE MEASURE 'T'[m] = 1\n// first\nEVALUATE {[m]}\n// second\nEVALUATE {[m] + 1}";
        let unit_start = script.find("DEFINE").unwrap();
        let unit = ScriptStatement {
            text: script[unit_start..].to_string(),
            start: unit_start,
            end: script.len(),
            line: 3,
            kind: StatementKind::Block,
            repeat: 1,
            error: None,
        };
        let second = unit.text.find("EVALUATE {[m] + 1}").unwrap();
        // The driver says where each one starts (offset, or line, or both).
        let mut a = StatementResult {
            offset: Some(unit.text.find("EVALUATE {[m]}").unwrap()),
            ..Default::default()
        };
        let mut b = StatementResult {
            offset: Some(second),
            line: Some(5),
            ..Default::default()
        };
        place_result(&mut a, 1, &unit);
        place_result(&mut b, 1, &unit);
        assert_eq!((a.statement, a.line), (Some(1), Some(5)));
        assert_eq!(&script[a.offset.unwrap()..][..14], "EVALUATE {[m]}");
        assert_eq!((b.statement, b.line), (Some(1), Some(7)));
        assert_eq!(&script[b.offset.unwrap()..][..18], "EVALUATE {[m] + 1}");
        // A line alone: the offset follows it, so naming by offset works.
        let mut e = StatementResult {
            line: Some(5),
            ..Default::default()
        };
        place_result(&mut e, 1, &unit);
        assert_eq!(e.line, Some(7));
        assert_eq!(e.offset, b.offset);
        // A line past the unit's text: its end.
        let mut f = StatementResult {
            line: Some(99),
            ..Default::default()
        };
        place_result(&mut f, 1, &unit);
        assert_eq!(f.offset, Some(script.len()));
        assert_eq!(line_start("a\n  \tEVALUATE {1}", 2), 5);
        // A driver that says nothing: where the unit starts, as before.
        let mut c = StatementResult::default();
        place_result(&mut c, 1, &unit);
        assert_eq!((c.offset, c.line), (Some(unit_start), Some(3)));
        // An offset past the unit's text stays inside it.
        let mut d = StatementResult {
            offset: Some(10_000),
            ..Default::default()
        };
        place_result(&mut d, 1, &unit);
        assert_eq!(d.offset, Some(script.len()));
    }

    #[tokio::test]
    async fn client_commands_are_not_sent() {
        let r = run_units(
            "DELIMITER //\nselect 1//\nDELIMITER ;\nselect 2;",
            sql::ScriptDialect::mysql(),
            false,
        )
        .await;
        assert_eq!(r.ran, vec!["select 1", "select 2"]);
        // Statement numbers follow split_script's, client commands included.
        assert_eq!(
            r.out
                .results
                .iter()
                .map(|x| x.statement)
                .collect::<Vec<_>>(),
            vec![Some(1), Some(3)]
        );
    }

    #[test]
    fn whole_mode_drivers_get_the_whole_script() {
        // Snowflake runs a script as one request (its own scripting).
        let sf = dbine_drivers::find("snowflake").unwrap().as_ref();
        assert_eq!(sf.script_mode(), ScriptMode::Whole);
        assert!(script_units(RunMode::Whole, sf, "select 1; select 2").is_none());
        assert!(script_units(RunMode::Auto, sf, "select 1; select 2").is_none());
        assert_eq!(
            script_units(RunMode::PerStatement, sf, "select 1; select 2")
                .unwrap()
                .len(),
            2
        );
    }

    /// "Ejecutar paso a paso" asks `split_script` (not `statements`) for the
    /// units, which are the ones a whole run goes through: SQL statement by
    /// statement, T-SQL batches with their `GO N`, and the consoles that cut
    /// their own scripts. Each unit then runs as one ([`RunMode::Unit`]),
    /// never cut again: a `DELIMITER` body keeps its `;`.
    #[test]
    fn step_by_step_runs_the_units_of_a_whole_run() {
        let cases = [
            (
                "postgres",
                "create temp table t (a int);\ninsert into t values (1);\nselect * from t;",
                3,
            ),
            (
                "mysql",
                "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END//\nDELIMITER ;\nCALL p();",
                2,
            ),
            ("sqlserver", "SELECT 1; SELECT 2\nGO 3\nSELECT 3\nGO", 2),
            (
                "mongodb",
                "use shop\ndb.orders.find({a: 1})\ndb.orders.countDocuments()",
                3,
            ),
            ("redis", "SET k 1\nINCR k\nGET k", 3),
            (
                "neo4j",
                ":param x => 1\nRETURN $x;\nMATCH (n) RETURN count(n);",
                3,
            ),
        ];
        for (id, script, statements) in cases {
            let d = dbine_drivers::find(id).unwrap().as_ref();
            let ui = split_for_ui(Some(d), script, false);
            let whole_run = script_units(RunMode::PerStatement, d, script).unwrap();
            assert_eq!(
                ui.iter().map(|u| (&u.text, u.repeat)).collect::<Vec<_>>(),
                whole_run
                    .iter()
                    .map(|u| (&u.text, u.repeat))
                    .collect::<Vec<_>>(),
                "{id}"
            );
            let run: Vec<_> = ui
                .iter()
                .filter(|u| u.kind != StatementKind::ClientCommand)
                .collect();
            assert_eq!(run.len(), statements, "{id}: {ui:?}");
            for u in run {
                let once = script_units(RunMode::Unit, d, &u.text).unwrap();
                assert_eq!(once.len(), 1, "{id}");
                assert_eq!(once[0].text, u.text, "{id}");
            }
        }
        // A `GO 3` batch: its count goes with it, not in its text.
        let ms = dbine_drivers::find("sqlserver").unwrap().as_ref();
        let batches = split_for_ui(Some(ms), "SELECT 1; SELECT 2\nGO 3\nSELECT 3\nGO", false);
        assert_eq!(batches[0].text, "SELECT 1; SELECT 2");
        assert_eq!(batches[0].repeat, 3);
        assert_eq!(one_unit(&batches[0].text, 3).repeat, 3);
        assert_eq!(one_unit("SELECT 1", 0).repeat, 1);
    }

    fn kw_lines<T: KwLine>(found: &[T]) -> Vec<(&str, u32)> {
        found.iter().map(KwLine::kw_line).collect()
    }

    trait KwLine {
        fn kw_line(&self) -> (&str, u32);
    }

    impl KwLine for sql::UnsafeStatement {
        fn kw_line(&self) -> (&str, u32) {
            (self.keyword.as_str(), self.line)
        }
    }

    impl KwLine for Change {
        fn kw_line(&self) -> (&str, u32) {
            (self.keyword.as_str(), self.line)
        }
    }

    fn d(id: &str) -> &'static dyn Driver {
        dbine_drivers::find(id).unwrap().as_ref()
    }

    #[test]
    fn destructive_is_checked_on_sql_and_cql_engines() {
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        let found = destructive(
            pg,
            "select 1;\ndelete from t;\nupdate t set a = 1 where b = 2",
        );
        assert_eq!(
            found
                .iter()
                .map(|u| (u.keyword.as_str(), u.line))
                .collect::<Vec<_>>(),
            vec![("DELETE", 2)]
        );
        let redis = dbine_drivers::find("redis").unwrap().as_ref();
        assert!(destructive(redis, "delete from t").is_empty());
        assert_eq!(
            kw_lines(&destructive(pg, "drop table t;\ntruncate u")),
            [("DROP", 1), ("TRUNCATE", 2)]
        );
        let cql = dbine_drivers::find("cassandra").unwrap().as_ref();
        assert_eq!(
            kw_lines(&destructive(cql, "DROP TABLE ks.t")),
            [("DROP", 1)]
        );
        for id in ["redis", "mongodb"] {
            assert!(destructive(d(id), "drop table t").is_empty(), "{id}");
        }
    }

    /// A session whose only answer is `script_changes`'.
    struct Says(fn() -> dbine_driver::Result<Option<Vec<Change>>>);

    #[async_trait]
    impl Session for Says {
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
        async fn script_changes(&mut self, _: &str) -> dbine_driver::Result<Option<Vec<Change>>> {
            (self.0)()
        }
    }

    #[tokio::test]
    async fn production_changes_on_each_dialect() {
        let mut none = Says(|| Ok(None));
        for (id, script, want) in [
            (
                "postgres",
                "select 1;\ninsert into t values (1);\ncommit",
                vec![("INSERT", 2)],
            ),
            (
                "mysql",
                "/*!50000 INSERT INTO t VALUES (1) */;\n# delete from t\nSELECT 1",
                vec![("INSERT", 1)],
            ),
            (
                "sqlserver",
                "SELECT 1\nGO\nEXEC sp_who\nGO\nCOMMIT",
                vec![("EXEC", 3)],
            ),
            (
                "oracle",
                "PROMPT Borrando\nEXEC p(1)\nSELECT 1 FROM dual;\nUPDATE t SET a = 1;",
                vec![("EXEC", 2), ("UPDATE", 4)],
            ),
            (
                "sqlite",
                "PRAGMA table_info(t);\nPRAGMA journal_mode = WAL",
                vec![("PRAGMA", 2)],
            ),
            (
                "cassandra",
                "SELECT * FROM ks.t;\nINSERT INTO ks.t (a) VALUES (1)",
                vec![("INSERT", 2)],
            ),
            // No session answer: every unit asks.
            ("redis", "GET k\nSET k v", vec![("GET", 1), ("SET", 2)]),
            // Session options, declarations and transaction control alone
            // change nothing; a read calling MySQL's TRUNCATE() reads.
            ("oracle", "SET SERVEROUTPUT ON\nSELECT 1 FROM dual;", vec![]),
            (
                "sqlserver",
                "SET NOCOUNT ON\nDECLARE @d date = GETDATE()\nSELECT * FROM t WHERE d > @d\nCOMMIT",
                vec![],
            ),
            ("mysql", "SELECT TRUNCATE(price, 2) FROM t", vec![]),
            (
                "sqlserver",
                "BEGIN TRAN\nEXEC('DELETE FROM dbo.Orders')",
                vec![("EXEC", 2)],
            ),
        ] {
            assert_eq!(
                kw_lines(&run_changes(d(id), &mut none, script).await),
                want,
                "{id}"
            );
        }
    }

    /// A session with no `script_changes` answer that reads scripts as its
    /// `effective_script_dialect` says.
    struct ReadsAs(fn() -> dbine_driver::Result<Option<sql::ScriptDialect>>);

    #[async_trait]
    impl Session for ReadsAs {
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
        async fn effective_script_dialect(
            &mut self,
        ) -> dbine_driver::Result<Option<sql::ScriptDialect>> {
            (self.0)()
        }
    }

    /// A production run is read as the session reads it now: a DELETE only
    /// PostgreSQL with `standard_conforming_strings` off sees asks there;
    /// a session that can't tell how it reads asks the whole run.
    #[tokio::test]
    async fn production_changes_read_with_the_sessions_mode() {
        let pg = d("postgres");
        let hidden = "SELECT '\\''; DELETE FROM t; -- '";
        let mut standard = ReadsAs(|| Ok(None));
        assert!(run_changes(pg, &mut standard, hidden).await.is_empty());
        let mut backslash = ReadsAs(|| {
            Ok(dbine_drivers::find("postgres")
                .unwrap()
                .script_dialects()
                .into_iter()
                .find(|d| d.backslash_escapes))
        });
        assert_eq!(
            kw_lines(&run_changes(pg, &mut backslash, hidden).await),
            [("DELETE", 1)]
        );
        let mut unknown = ReadsAs(|| Err(Error::Query("x".into())));
        assert_eq!(
            kw_lines(&run_changes(pg, &mut unknown, "SELECT 1").await),
            [("SELECT", 1)]
        );
    }

    #[tokio::test]
    async fn run_changes_falls_back_to_the_language_default() {
        let mongo = d("mongodb");
        let script = "db.t.find()\ndb.t.drop()";
        let mut fails = Says(|| Err(Error::Query("x".into())));
        assert_eq!(run_changes(mongo, &mut fails, script).await.len(), 2);
        let mut none = Says(|| Ok(None));
        assert_eq!(run_changes(mongo, &mut none, script).await.len(), 2);
        let mut empty = Says(|| Ok(Some(vec![])));
        assert_eq!(run_changes(mongo, &mut empty, script).await.len(), 0);
    }

    #[test]
    fn confirm_items_merge_production_and_destructive() {
        let sql = "-- café\ninsert into t values (1);\ndrop table u";
        let pos = Utf16::new(sql);
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        let d = destructive(pg, sql);
        let changes = default_changes(
            dbine_driver::Language::Sql,
            &pg.script_dialect(),
            &pg.split_script(sql),
        );
        let items = confirm_items(&changes, &d, &pos);
        assert_eq!(
            items
                .iter()
                .map(|i| (i.keyword.as_str(), i.line, i.destructive))
                .collect::<Vec<_>>(),
            [("INSERT", 2, false), ("DROP", 3, true)]
        );
        assert_eq!(items[0].start, 8); // UTF-16: "é" is one unit, two bytes
                                       // Not production: the destructive ones only.
        let only = confirm_items(&[], &d, &pos);
        assert_eq!(
            (only.len(), only[0].keyword.as_str(), only[0].destructive),
            (1, "DROP", true)
        );
    }

    /// A T-SQL batch is one unit: each of its statements that changes
    /// something gets its own row, each destructive one marked.
    #[tokio::test]
    async fn a_batch_lists_every_change() {
        let ms = d("sqlserver");
        let sql = "UPDATE t SET a=1 WHERE id=1\nDROP TABLE u\nTRUNCATE TABLE v";
        let pos = Utf16::new(sql);
        let mut none = Says(|| Ok(None));
        let changes = run_changes(ms, &mut none, sql).await;
        let rows = |items: Vec<ConfirmItem>| {
            items
                .into_iter()
                .map(|i| (i.keyword, i.line, i.destructive))
                .collect::<Vec<_>>()
        };
        let want = vec![
            ("UPDATE".to_string(), 1, false),
            ("DROP".to_string(), 2, true),
            ("TRUNCATE".to_string(), 3, true),
        ];
        assert_eq!(
            rows(confirm_items(&changes, &destructive(ms, sql), &pos)),
            want
        );
        // A session that answers the whole batch as one change: the
        // destructive statements inside it still get their rows.
        let whole = vec![Change::at(sql, "EXEC", 0, sql.len())];
        assert_eq!(
            rows(confirm_items(&whole, &destructive(ms, sql), &pos)),
            [
                ("EXEC".to_string(), 1, false),
                ("DROP".to_string(), 2, true),
                ("TRUNCATE".to_string(), 3, true)
            ]
        );
    }

    #[test]
    fn check_mode_by_run() {
        let args = |extra: serde_json::Value| -> ExecuteArgs {
            let mut v = serde_json::json!({
                "session_id": "s", "connection_id": "c", "database": "", "sql": "x",
                "max_rows": null, "query_id": null, "mode": "auto", "confirm_changes": true,
            });
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            serde_json::from_value(v).unwrap()
        };
        let none = serde_json::json!({});
        assert_eq!(check_mode(&args(none.clone()), false), Check::Production);
        assert_eq!(check_mode(&args(none), true), Check::Destructive);
        assert_eq!(
            check_mode(&args(serde_json::json!({"confirmed_unsafe": true})), false),
            Check::Nothing
        );
        assert_eq!(
            check_mode(&args(serde_json::json!({"plan": "estimated"})), false),
            Check::Nothing
        );
        assert_eq!(
            check_mode(&args(serde_json::json!({"mode": "whole"})), false),
            Check::Nothing
        );
        assert_eq!(
            check_mode(&args(serde_json::json!({"confirm_changes": false})), false),
            Check::Destructive
        );
    }

    #[test]
    fn engines_get_their_dialect_before_adapting() {
        // PostgreSQL: a dollar-quoted body is one statement, asked nothing.
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        let f = "create function f() returns void as $$ begin delete from log; end $$ language plpgsql;\nselect 1";
        assert!(destructive(pg, f).is_empty());
        let st = split_for_ui(Some(pg), f, true);
        assert_eq!(st.len(), 2);
        assert!(st[0].text.ends_with("language plpgsql"));
        // SQL Server: GO lines split, a procedure body is kept whole.
        let ms = dbine_drivers::find("sqlserver").unwrap().as_ref();
        let p = "CREATE PROCEDURE p AS SET NOCOUNT ON; UPDATE t SET a = 1;\nGO\nUPDATE t SET a = 2\nSELECT * FROM t WHERE id = 1";
        let found = destructive(ms, p);
        assert_eq!(
            found
                .iter()
                .map(|u| (&p[u.start..u.end], u.line))
                .collect::<Vec<_>>(),
            vec![("UPDATE t SET a = 2", 3)]
        );
        assert_eq!(
            split_for_ui(Some(ms), p, true)[0].text,
            "CREATE PROCEDURE p AS SET NOCOUNT ON; UPDATE t SET a = 1;"
        );
    }

    #[test]
    fn sqlplus_scripts_use_the_drivers_units() {
        // Oracle: SQL*Plus lines are units of their own, for the statement
        // at the cursor and the UPDATE/DELETE check too.
        let ora = dbine_drivers::find("oracle").unwrap().as_ref();
        let sql = "PROMPT Delete old rows\nEXEC p(1)\nSELECT 1 FROM dual;\nUPDATE t SET a = 1;\nDROP TABLE x;";
        let st = split_for_ui(Some(ora), sql, true);
        assert_eq!(
            st.iter().map(|u| u.text.as_str()).collect::<Vec<_>>(),
            [
                "PROMPT Delete old rows",
                "EXEC p(1)",
                "SELECT 1 FROM dual",
                "UPDATE t SET a = 1",
                "DROP TABLE x"
            ]
        );
        let found = destructive(ora, sql);
        assert_eq!(
            found
                .iter()
                .map(|u| (&sql[u.start..u.end], u.line))
                .collect::<Vec<_>>(),
            vec![("UPDATE t SET a = 1", 4), ("DROP TABLE x", 5)]
        );
    }

    #[test]
    fn the_statement_at_the_cursor_is_the_drivers_unit() {
        // Where the terminator ends a statement, the driver's own units
        // reach the run lens and "run the statement at the cursor": a
        // console's requests, a command per line, a context line.
        for (id, script) in [
            (
                "elasticsearch",
                "GET /_cat/indices\nGET /idx/_search\n{\n  \"size\": 1\n}",
            ),
            ("solr", "GET /solr/admin/cores\nGET /solr/c/select?q=*:*"),
            ("couchdb", "GET /_all_dbs\n{\"selector\": {}}"),
            ("redis", "SET k \"a;b\"\nGET k"),
            ("etcd", "put k v\nget k"),
            ("mongodb", "db.a.find()\ndb.b.find({x: 1})"),
            ("influxdb1", "USE mydb\nSHOW MEASUREMENTS"),
            ("cosmosdb", "-- container: items\nSELECT * FROM c"),
            ("cassandra", "CONSISTENCY ONE\nSELECT * FROM ks.t"),
            ("neo4j", ":use db\nMATCH (n) RETURN n"),
        ] {
            let d = dbine_drivers::find(id).unwrap().as_ref();
            let st = split_for_ui(Some(d), script, true);
            assert_eq!(st.len(), 2, "{id}: {st:?}");
            assert_eq!(
                st.iter().map(|u| u.text.as_str()).collect::<Vec<_>>(),
                d.split_script(script)
                    .iter()
                    .map(|u| u.text.as_str())
                    .collect::<Vec<_>>(),
                "{id}"
            );
        }
        // The other engines with units of their own: statements, a
        // scripting block whole (a statement inside it can't run alone).
        for id in ["snowflake", "bigquery", "databricks"] {
            let d = dbine_drivers::find(id).unwrap().as_ref();
            let two = "SELECT 1;\nSELECT 2;";
            assert_eq!(split_for_ui(Some(d), two, true).len(), 2, "{id}");
            let block = "BEGIN\n  SELECT 1;\n  SELECT 2;\nEND;\nSELECT 3;";
            assert_eq!(split_for_ui(Some(d), block, true).len(), 2, "{id}");
        }
        // psql: a meta-command line is a statement of its own.
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        let st = split_for_ui(Some(pg), "\\timing on\nselect 1", true);
        assert_eq!(
            st.iter().map(|u| u.text.as_str()).collect::<Vec<_>>(),
            ["\\timing on", "select 1"]
        );
        // T-SQL: a batch runs whole, its statements are cut at `;`.
        let ms = dbine_drivers::find("sqlserver").unwrap().as_ref();
        assert_eq!(split_for_ui(Some(ms), "SELECT 1; SELECT 2", false).len(), 1);
        assert_eq!(split_for_ui(Some(ms), "SELECT 1; SELECT 2", true).len(), 2);
    }

    #[test]
    fn split_for_the_ui_uses_js_indices() {
        let sql = "select 'ñandú';\nselect 2";
        let st = split_for_ui(None, sql, false);
        assert_eq!(st.len(), 2);
        let js: Vec<u16> = sql.encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&js[st[1].start..st[1].end]).unwrap(),
            "select 2"
        );
        assert_eq!(st[1].line, 2);
        // A driver's own units.
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        assert_eq!(split_for_ui(Some(pg), "select 1; select 2", false).len(), 2);
    }

    #[test]
    fn utf16_positions_match_a_full_encode() {
        let mut s = String::new();
        for i in 0..2000 {
            s.push_str(["a", "é", "😀", "ñandú ", "\n", "中"][i % 6]);
        }
        let p = Utf16::new(&s);
        for b in 0..=s.len() + 3 {
            let mut f = b.min(s.len());
            while !s.is_char_boundary(f) {
                f -= 1;
            }
            assert_eq!(p.at(b), s[..f].encode_utf16().count(), "{b}");
        }
    }

    #[test]
    fn utf16_positions() {
        let p = Utf16::new("aé😀b");
        assert_eq!(
            (p.at(0), p.at(1), p.at(3), p.at(7), p.at(8)),
            (0, 1, 2, 4, 5)
        );
        assert_eq!(line_of("a\nb\nc", 4), 3);
    }

    #[tokio::test]
    async fn closing_the_tab_drops_without_waiting() {
        let e = entry(Some(Arc::new(|| {})));
        let closer = e.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            // close_session: no cancel flag, just the wake-up.
            closer.cancel.notify_waiters();
        });
        let started = std::time::Instant::now();
        let r = run_cancellable(std::future::pending(), &e, Duration::from_secs(30), || {
            false
        })
        .await;
        assert!(
            matches!(
                r,
                Run::Cancelled {
                    keep: false,
                    completed: false
                }
            ),
            "{r:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn closing_the_tab_during_the_grace_ends_the_wait() {
        let e = entry(Some(Arc::new(|| {})));
        let open = Arc::new(std::sync::atomic::AtomicBool::new(true));
        cancel_soon(&e);
        let (closer, flag) = (e.clone(), open.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flag.store(false, Ordering::SeqCst);
            closer.cancel.notify_waiters();
        });
        let started = std::time::Instant::now();
        let r = run_cancellable(std::future::pending(), &e, Duration::from_secs(30), || {
            open.load(Ordering::SeqCst)
        })
        .await;
        assert!(
            matches!(
                r,
                Run::Cancelled {
                    keep: false,
                    completed: false
                }
            ),
            "{r:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_history_keeps_a_notebook_run_without_its_values() {
        use crate::notebook::params;
        let args: ExecuteArgs = serde_json::from_value(serde_json::json!({
            "session_id": "s", "connection_id": "c", "database": "", "sql": "SELECT * FROM t WHERE pwd = {{db_password}} AND n = {{n}}",
            "max_rows": null, "query_id": null, "record": true,
            "params": {
                "definitions": [{ "name": "db_password", "type": "text" }, { "name": "n", "type": "number" }],
                "values": { "db_password": "hunter2-secret", "n": 7 },
            },
        }))
        .unwrap();
        let p = args.params.as_ref().unwrap();
        let pg = dbine_drivers::find("postgres").unwrap();
        let values = params::resolve(&p.definitions, &p.values).unwrap();
        let run = params::prepare_text(
            &args.sql,
            &params::Engine::Driver(pg.as_ref()),
            &p.definitions,
            &values,
            None,
        )
        .unwrap();
        // What runs has the values; what the history keeps doesn't.
        assert!(run.text.contains("hunter2-secret"), "{}", run.text);
        assert_eq!(
            history_text(&args),
            "SELECT * FROM t WHERE pwd = {{db_password}} AND n = {{n}}"
        );
        assert!(!history_text(&args).contains("hunter2"));
    }
}
