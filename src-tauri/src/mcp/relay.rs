//! Approvals across processes (docs/scheduled-tasks.md, "AI agent"): the OS
//! scheduler runs a task in a process of its own (`dbine --run-task`), and
//! an agent step there asks the open DBine for the user's approval through
//! the state store, as cancelling a run does (`local.task-cancel.<run>`).
//!
//! - The app writes a heartbeat, [`ALIVE`], every few seconds while it runs.
//! - The scheduled run, when a call needs approval and the heartbeat is
//!   fresh, writes the request under [`REQUEST_PREFIX`]`<id>` and polls
//!   [`ANSWER_PREFIX`]`<id>` until the step's wait ends; then it's refused.
//!   With no fresh heartbeat (DBine closed), it's refused at once.
//! - The app polls the requests, shows each in DBine's approval dialog (the
//!   same one, worded as the task's) and writes the decision.
//! - The run removes both keys when it has the answer, gives up or stops;
//!   [`sweep`] removes what a process that died left, by age.
//!
//! These keys are machine-local and written without telling the windows
//! (`StateStore::set_local_quietly`). The code to approve isn't secret (SQL
//! text); nothing else goes through them.

use super::approvals::{ApprovalRequest, Outcome};
use super::Inner;
use dbine_core::StateStore;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// The open app's heartbeat: the time of its last beat (Unix ms).
pub const ALIVE: &str = "local.gui-alive";
/// A scheduled run's request, by its id: `{ request, expires }`.
pub const REQUEST_PREFIX: &str = "local.approval-request.";
/// The app's answer to it: `{ decision, at }`.
pub const ANSWER_PREFIX: &str = "local.approval-answer.";

/// How often the app beats.
const BEAT_EVERY: Duration = Duration::from_secs(3);
/// A heartbeat older than this: DBine isn't open.
const FRESH_MS: i64 = 10_000;
/// How often each side looks at the store.
const POLL: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(1)
};
/// A request this long past its end, or an answer this old, was left by a
/// process that stopped: [`sweep`] removes it.
const GRACE_MS: i64 = 60_000;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn request_key(id: &str) -> String {
    format!("{REQUEST_PREFIX}{id}")
}

fn answer_key(id: &str) -> String {
    format!("{ANSWER_PREFIX}{id}")
}

fn write(store: &StateStore, key: &str, value: Option<&Value>) {
    if let Err(e) = store.set_local_quietly(key, value) {
        tracing::warn!(%key, "approval relay: {e}");
    }
}

/// The app is open: its heartbeat.
pub fn beat(store: &StateStore, at_ms: i64) {
    write(store, ALIVE, Some(&json!(at_ms)));
}

/// Whether DBine is open on this machine (a fresh heartbeat).
pub fn gui_alive(store: &StateStore) -> bool {
    alive_at(store, now_ms())
}

fn alive_at(store: &StateStore, now: i64) -> bool {
    store
        .get_setting(ALIVE)
        .ok()
        .flatten()
        .and_then(|v| v.as_i64())
        .is_some_and(|t| (now - t).abs() < FRESH_MS)
}

// -- the scheduled run's side ------------------------------------------------------

/// Removes the request and its answer however [`ask`] ends (answered,
/// given up, or the step stopped).
struct Cleanup<'a> {
    store: &'a StateStore,
    id: String,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        write(self.store, &request_key(&self.id), None);
        write(self.store, &answer_key(&self.id), None);
    }
}

/// Ask the open DBine for the user's approval of `request`, waiting at most
/// `wait`. "Approve all" there covers the rest of this run (its client is
/// the run): later requests of the same kind are approved here at once.
/// DBine closing meanwhile (the heartbeat goes stale) refuses it.
pub async fn ask(inner: &Inner, mut request: ApprovalRequest, wait: Duration) -> Outcome {
    if inner
        .approvals
        .approves_all(&request.client_id, request.kind)
    {
        return Outcome::AutoApproved;
    }
    let store = &inner.state.store;
    let expires = now_ms() + wait.as_millis() as i64;
    request.expires_at = chrono::DateTime::from_timestamp_millis(expires)
        .unwrap_or_default()
        .to_rfc3339();
    request.timeout_secs = wait.as_secs();
    let id = request.id.clone();
    let (client, kind) = (request.client_id.clone(), request.kind);
    let entry = json!({ "request": request, "expires": expires });
    if let Err(e) = store.set_local_quietly(&request_key(&id), Some(&entry)) {
        tracing::warn!("approval relay: the request couldn't be written: {e}");
        return Outcome::NoUser;
    }
    let _cleanup = Cleanup {
        store,
        id: id.clone(),
    };
    loop {
        let answer = store.get_setting(&answer_key(&id)).ok().flatten();
        if let Some(decision) = answer.as_ref().and_then(|a| a["decision"].as_str()) {
            return match decision {
                "approve" => Outcome::Approved,
                "approve_all" => {
                    inner.approvals.approve_all_for(&client, kind);
                    Outcome::Approved
                }
                _ => Outcome::Rejected,
            };
        }
        let now = now_ms();
        if now >= expires {
            return Outcome::TimedOut;
        }
        if !alive_at(store, now) {
            return Outcome::NoUser;
        }
        tokio::time::sleep(POLL).await;
    }
}

// -- the app's side ----------------------------------------------------------------

/// Remove what nobody will collect: requests past their end (plus
/// [`GRACE_MS`]) or that can't be read, and answers older than that.
pub fn sweep(store: &StateStore, now: i64) {
    for (key, v) in store.local_settings(REQUEST_PREFIX).unwrap_or_default() {
        let stale = v["expires"].as_i64().is_none_or(|e| now - e > GRACE_MS);
        if stale {
            write(store, &key, None);
            if let Some(id) = key.strip_prefix(REQUEST_PREFIX) {
                write(store, &answer_key(id), None);
            }
        }
    }
    for (key, v) in store.local_settings(ANSWER_PREFIX).unwrap_or_default() {
        if v["at"].as_i64().is_none_or(|at| now - at > GRACE_MS) {
            write(store, &key, None);
        }
    }
}

/// The requests the app shows, by id.
pub(crate) type Shown = HashMap<String, tauri::async_runtime::JoinHandle<()>>;

/// One look at the store: new requests go to DBine's approval dialog (each
/// answer is written back), requests gone (answered and collected, given
/// up, the run stopped) leave it.
pub(crate) fn serve_once(inner: &Arc<Inner>, shown: &mut Shown, now: i64) {
    let store = &inner.state.store;
    sweep(store, now);
    let mut live = Vec::new();
    for (key, v) in store.local_settings(REQUEST_PREFIX).unwrap_or_default() {
        let Some(id) = key.strip_prefix(REQUEST_PREFIX) else {
            continue;
        };
        live.push(id.to_string());
        if shown.contains_key(id) || store.get_setting(&answer_key(id)).ok().flatten().is_some() {
            continue;
        }
        let Ok(mut request) = serde_json::from_value::<ApprovalRequest>(v["request"].clone())
        else {
            continue;
        };
        let left = v["expires"].as_i64().unwrap_or(0) - now;
        if left <= 0 {
            continue;
        }
        request.id = id.to_string();
        let inner = inner.clone();
        let id_owned = id.to_string();
        let handle = tauri::async_runtime::spawn(async move {
            let (client, kind) = (request.client_id.clone(), request.kind);
            let outcome = inner
                .approvals
                .ask(request, Duration::from_millis(left as u64))
                .await;
            let decision = match outcome {
                Outcome::Approved | Outcome::AutoApproved
                    if inner.approvals.approves_all(&client, kind) =>
                {
                    "approve_all"
                }
                Outcome::Approved | Outcome::AutoApproved => "approve",
                _ => "reject",
            };
            write(
                &inner.state.store,
                &answer_key(&id_owned),
                Some(&json!({ "decision": decision, "at": now_ms() })),
            );
        });
        shown.insert(id.to_string(), handle);
    }
    shown.retain(|id, handle| {
        let keep = live.contains(id);
        if !keep {
            handle.abort();
        }
        keep
    });
}

/// The app's loop: the heartbeat, and serving the scheduled runs'
/// requests. Started once with the app (`McpRuntime::attach`).
pub(crate) fn start(inner: Arc<Inner>) {
    tauri::async_runtime::spawn(async move {
        let mut shown = Shown::new();
        let mut last_beat = 0;
        loop {
            let now = now_ms();
            if now - last_beat >= BEAT_EVERY.as_millis() as i64 {
                beat(&inner.state.store, now);
                last_beat = now;
            }
            serve_once(&inner, &mut shown, now);
            tokio::time::sleep(POLL).await;
        }
    });
}

/// The app is closing: no heartbeat, so a scheduled run stops asking.
pub fn stop(store: &StateStore) {
    write(store, ALIVE, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::activity::ActivityLog;
    use crate::mcp::approvals::{ApprovalKind, Decision, Origin};
    use crate::mcp::McpRuntime;
    use crate::state::AppState;

    fn runtime(state: &AppState) -> Arc<Inner> {
        McpRuntime::with_log(state.clone(), ActivityLog::in_memory())
            .inner
            .clone()
    }

    fn request(id: &str) -> ApprovalRequest {
        ApprovalRequest {
            id: id.into(),
            kind: ApprovalKind::Write,
            origin: Origin::Task,
            task: Some("Cierre".into()),
            client_id: "task:run-1".into(),
            client: "Tarea «Cierre»".into(),
            connection: "ventas".into(),
            database: "main".into(),
            engine: "SQLite".into(),
            language: "sql".into(),
            dialect: "sqlite".into(),
            code: "delete from t".into(),
            expires_at: String::new(),
            timeout_secs: 0,
        }
    }

    async fn until(what: &str, mut f: impl FnMut() -> bool) {
        for _ in 0..500 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never: {what}");
    }

    #[test]
    fn relay_heartbeat_is_fresh_for_ten_seconds() {
        let store = StateStore::open_in_memory().unwrap();
        let now = now_ms();
        assert!(!alive_at(&store, now), "no heartbeat: DBine is closed");
        beat(&store, now - 3_000);
        assert!(alive_at(&store, now));
        beat(&store, now - 20_000);
        assert!(!alive_at(&store, now), "a stale heartbeat");
        beat(&store, now);
        stop(&store);
        assert!(!alive_at(&store, now), "the app closed");
    }

    /// The run's side and the app's, through one store: the request shows
    /// in the app's dialog with its countdown, the answer comes back, and
    /// both keys go away.
    #[tokio::test]
    async fn relay_carries_the_request_and_the_answer() {
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        let (run, app) = (runtime(&state), runtime(&state));
        beat(&state.store, now_ms());
        let serving = tokio::spawn({
            let app = app.clone();
            async move {
                let mut shown = Shown::new();
                loop {
                    serve_once(&app, &mut shown, now_ms());
                    tokio::time::sleep(POLL).await;
                }
            }
        });
        for (decision, want) in [
            (Decision::Reject, Outcome::Rejected),
            (Decision::Approve, Outcome::Approved),
            (Decision::ApproveAll, Outcome::Approved),
        ] {
            let asking = tokio::spawn({
                let run = run.clone();
                async move {
                    ask(
                        &run,
                        request(&uuid::Uuid::new_v4().to_string()),
                        Duration::from_secs(30),
                    )
                    .await
                }
            });
            until("the app shows it", || !app.approvals.pending().is_empty()).await;
            let shown = app.approvals.pending().remove(0);
            assert_eq!(shown.origin, Origin::Task);
            assert_eq!(shown.task.as_deref(), Some("Cierre"));
            assert_eq!(shown.timeout_secs, 30);
            assert!(!shown.expires_at.is_empty());
            app.approvals.answer(&shown.id, decision).unwrap();
            assert_eq!(asking.await.unwrap(), want);
        }
        // "Approve all" covers the rest of the run: not asked again.
        assert_eq!(
            ask(&run, request("later"), Duration::from_secs(30)).await,
            Outcome::AutoApproved
        );
        until("the keys are gone", || {
            state
                .store
                .local_settings(REQUEST_PREFIX)
                .unwrap()
                .is_empty()
                && state
                    .store
                    .local_settings(ANSWER_PREFIX)
                    .unwrap()
                    .is_empty()
        })
        .await;
        serving.abort();
    }

    /// Unanswered, the run gives up at the step's limit; DBine closing
    /// meanwhile refuses it at once; either way the request leaves the
    /// app's dialog.
    #[tokio::test]
    async fn relay_gives_up_when_unanswered_or_dbine_closes() {
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        let (run, app) = (runtime(&state), runtime(&state));
        beat(&state.store, now_ms());
        let mut shown = Shown::new();
        assert_eq!(
            ask(&run, request("a"), Duration::from_millis(100)).await,
            Outcome::TimedOut
        );
        assert!(state
            .store
            .local_settings(REQUEST_PREFIX)
            .unwrap()
            .is_empty());

        let asking = tokio::spawn({
            let run = run.clone();
            async move { ask(&run, request("b"), Duration::from_secs(30)).await }
        });
        until("the request is written", || {
            !state
                .store
                .local_settings(REQUEST_PREFIX)
                .unwrap()
                .is_empty()
        })
        .await;
        serve_once(&app, &mut shown, now_ms());
        until("the app shows it", || app.approvals.pending().len() == 1).await;
        stop(&state.store);
        assert_eq!(asking.await.unwrap(), Outcome::NoUser);
        assert!(state
            .store
            .local_settings(REQUEST_PREFIX)
            .unwrap()
            .is_empty());
        serve_once(&app, &mut shown, now_ms());
        until("the dialog lets it go", || {
            app.approvals.pending().is_empty()
        })
        .await;
        assert!(shown.is_empty());
    }

    /// What a process that died left is removed by age; what's alive stays.
    #[test]
    fn relay_sweep_removes_what_nobody_will_collect() {
        let store = StateStore::open_in_memory().unwrap();
        let now = now_ms();
        let put = |k: String, v: Value| store.set_local_quietly(&k, Some(&v)).unwrap();
        put(
            request_key("old"),
            json!({ "request": {}, "expires": now - GRACE_MS - 1 }),
        );
        put(
            answer_key("old"),
            json!({ "decision": "approve", "at": now }),
        );
        put(request_key("broken"), json!("x"));
        put(
            request_key("live"),
            json!({ "request": {}, "expires": now + 30_000 }),
        );
        put(
            request_key("just-ended"),
            json!({ "request": {}, "expires": now - 1_000 }),
        );
        put(
            answer_key("orphan"),
            json!({ "decision": "reject", "at": now - GRACE_MS - 1 }),
        );
        put(
            answer_key("fresh"),
            json!({ "decision": "reject", "at": now }),
        );
        sweep(&store, now);
        let keys = |p: &str| -> Vec<String> {
            store
                .local_settings(p)
                .unwrap()
                .into_iter()
                .map(|(k, _)| k)
                .collect()
        };
        assert_eq!(
            keys(REQUEST_PREFIX),
            [request_key("just-ended"), request_key("live")]
        );
        assert_eq!(keys(ANSWER_PREFIX), [answer_key("fresh")]);
    }
}
