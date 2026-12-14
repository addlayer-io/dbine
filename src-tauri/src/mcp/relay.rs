//! Approvals across processes (docs/scheduled-tasks.md, "AI agent"): the OS
//! scheduler runs a task in a process of its own (`dbine --run-task`), and
//! an agent step there asks the open DBine for the user's approval through
//! the state store, as cancelling a run does (`local.task-cancel.<run>`).
//!
//! - The open app holds an OS advisory lock on [`GUI_LOCK`], next to the
//!   state file, for its whole life ([`GuiLock`]). Nothing is written or
//!   timed for it, and the OS lets it go when the app ends, a crash
//!   included.
//! - The scheduled run, when a call needs approval and the lock is held
//!   ([`gui_alive`]), writes the request under [`REQUEST_PREFIX`]`<id>` and
//!   polls [`ANSWER_PREFIX`]`<id>` until the step's wait ends; then it's
//!   refused. With the lock free (DBine closed), it's refused at once.
//! - The app polls the requests, shows each in DBine's approval dialog (the
//!   same one, worded as the task's) and writes the decision. It polls only
//!   while a run can ask: while an enabled task has an AI agent step, or a
//!   run of a task with one is still going ([`wanted`]), looked at again
//!   whenever the tasks or their runs change ([`state_changed`]). Otherwise
//!   it waits, with no timer.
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
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// The file the open app holds locked, in the state file's folder.
pub const GUI_LOCK: &str = "gui.lock";
/// The heartbeat earlier versions wrote every 3 seconds: removed at start.
const OLD_ALIVE: &str = "local.gui-alive";
/// A scheduled run's request, by its id: `{ request, expires }`.
pub const REQUEST_PREFIX: &str = "local.approval-request.";
/// The app's answer to it: `{ decision, at }`.
pub const ANSWER_PREFIX: &str = "local.approval-answer.";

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

// -- whether DBine is open -----------------------------------------------------------

/// The lock file of the state at `store` (none for a store in memory).
pub fn lock_path(store: &StateStore) -> Option<PathBuf> {
    store.path().map(|p| p.with_file_name(GUI_LOCK))
}

/// An exclusive advisory lock on the lock file: while it lives, every
/// process sees DBine open. Dropping it, or the process ending, frees it.
pub struct GuiLock(#[allow(dead_code)] File);

impl GuiLock {
    fn open(path: &Path) -> std::io::Result<File> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
    }

    /// Takes the lock if it's free; `None` when another holder has it.
    pub fn try_take(path: &Path) -> std::io::Result<Option<Self>> {
        let file = Self::open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    /// Takes the lock, waiting for whoever holds it.
    pub fn take(path: &Path) -> std::io::Result<Self> {
        let file = Self::open(path)?;
        file.lock()?;
        Ok(Self(file))
    }
}

/// Whether a process holds the lock at `path`: a shared lock that can't be
/// had. Checking takes it for a moment, so two checks don't clash.
pub fn held(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    match file.try_lock_shared() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => {
            tracing::warn!(path = %path.display(), "approval relay: the app's lock: {e}");
            false
        }
    }
}

/// Whether DBine is open on this machine, on the state at `store`.
pub fn gui_alive(store: &StateStore) -> bool {
    lock_path(store).is_some_and(|p| held(&p))
}

/// The app's hold on its lock, for its life.
static HELD: Mutex<Option<GuiLock>> = Mutex::new(None);

fn keep(lock: GuiLock) {
    *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some(lock);
}

/// Holds the lock at `path` for the app's life. Busy (a run checking it
/// that very moment, or another DBine on the same state), a thread waits
/// for it so the start doesn't.
fn hold(path: PathBuf) {
    match GuiLock::try_take(&path) {
        Ok(Some(lock)) => keep(lock),
        Ok(None) => {
            std::thread::spawn(move || match GuiLock::take(&path) {
                Ok(lock) => keep(lock),
                Err(e) => tracing::warn!("approval relay: the app's lock: {e}"),
            });
        }
        Err(e) => tracing::warn!("approval relay: the app's lock: {e}"),
    }
}

/// The app is closing: the lock goes, so a scheduled run stops asking.
pub fn stop() {
    HELD.lock().unwrap_or_else(|e| e.into_inner()).take();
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
/// DBine closing meanwhile (its lock freed) refuses it.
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
        if now_ms() >= expires {
            return Outcome::TimedOut;
        }
        if !gui_alive(store) {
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
/// up, the run stopped) leave it. Returns how many requests are still in
/// the store.
pub(crate) fn serve_once(inner: &Arc<Inner>, shown: &mut Shown, now: i64) -> usize {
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
    live.len()
}

/// Why the app serves the scheduled runs' requests, if it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Want {
    /// Nothing can ask: no timer, no read until the tasks change.
    Idle,
    /// An enabled task has an AI agent step (`--run-task` doesn't run a
    /// disabled task, and only an agent step asks). Changes only with the
    /// tasks, which tell the app. Also when the tasks can't be read.
    Tasks,
    /// Only a run still going whose task has an agent step (the task was
    /// disabled or deleted meanwhile; or the run says so itself). It ends
    /// in another process, which tells nobody: looked at again every poll.
    Running,
}

pub(crate) fn wanted(store: &StateStore) -> Want {
    use dbine_core::tasks::{kinds::AI_AGENT, ScheduledTask};
    let agent = |t: &ScheduledTask| t.steps.iter().any(|s| s.kind == AI_AGENT);
    let Ok(tasks) = store.list_tasks() else {
        return Want::Tasks;
    };
    if tasks.iter().any(|t| t.enabled && agent(t)) {
        return Want::Tasks;
    }
    let Ok(runs) = store.running_task_runs() else {
        return Want::Tasks;
    };
    let asking = runs.iter().any(|r| {
        r.steps.iter().any(|s| s.kind == AI_AGENT)
            || tasks.iter().any(|t| t.id == r.task_id && agent(t))
    });
    if asking {
        Want::Running
    } else {
        Want::Idle
    }
}

/// Whether a change of this kind can change [`wanted`]: a task saved or
/// deleted, one of its runs saved, or the whole state restored.
fn touches_tasks(kind: &str) -> bool {
    matches!(kind, "scheduled_task" | "task_run" | "restore")
}

/// Wakes the app's loop to look at the tasks again.
static TASKS_CHANGED: Notify = Notify::const_new();

/// The state changed (the app's change hook, lib.rs): a change to the tasks
/// wakes the app's loop.
pub fn state_changed(kind: &str) {
    if touches_tasks(kind) {
        TASKS_CHANGED.notify_one();
    }
}

/// The app's side, for its life: its lock, and serving the scheduled runs'
/// requests. Started once with the app (`McpRuntime::attach`).
pub(crate) fn start(inner: Arc<Inner>) {
    let store = &inner.state.store;
    if let Some(path) = lock_path(store) {
        hold(path);
    }
    if store.get_setting(OLD_ALIVE).ok().flatten().is_some() {
        write(store, OLD_ALIVE, None);
    }
    tauri::async_runtime::spawn(serve(inner, &TASKS_CHANGED));
}

/// Serves the requests every [`POLL`] while a run can ask ([`wanted`]), and
/// while any is still in the store; otherwise waits, with no timer, until
/// `changed` says the tasks changed.
pub(crate) async fn serve(inner: Arc<Inner>, changed: &Notify) {
    let store = &inner.state.store;
    let mut shown = Shown::new();
    let mut want = wanted(store);
    let mut live = 0;
    loop {
        if want == Want::Idle && live == 0 {
            changed.notified().await;
            want = wanted(store);
            continue;
        }
        live = serve_once(&inner, &mut shown, now_ms());
        tokio::select! {
            () = tokio::time::sleep(POLL) => {
                if want == Want::Running {
                    want = wanted(store);
                }
            }
            () = changed.notified() => want = wanted(store),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::activity::ActivityLog;
    use crate::mcp::approvals::{ApprovalKind, Decision, Origin};
    use crate::mcp::McpRuntime;
    use crate::state::AppState;
    use dbine_core::tasks::{kinds, RunStatus, ScheduledTask, Step, StepRun, TaskRun};

    fn runtime(state: &AppState) -> Arc<Inner> {
        McpRuntime::with_log(state.clone(), ActivityLog::in_memory())
            .inner
            .clone()
    }

    /// A state file in a folder of its own, removed with it.
    struct OnDisk {
        dir: PathBuf,
        state: AppState,
    }

    impl OnDisk {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("dbine-relay-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let store = StateStore::open(&dir.join("dbine-state.sqlite")).unwrap();
            Self {
                dir,
                state: AppState::new(store),
            }
        }

        fn lock(&self) -> PathBuf {
            lock_path(&self.state.store).unwrap()
        }

        /// DBine opens: it takes the lock.
        fn open_dbine(&self) -> GuiLock {
            GuiLock::try_take(&self.lock()).unwrap().unwrap()
        }
    }

    impl Drop for OnDisk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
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
    fn relay_lock_tells_whether_dbine_is_open() {
        let disk = OnDisk::new();
        let store = &disk.state.store;
        assert_eq!(
            disk.lock().parent().map(|d| d.canonicalize().unwrap()),
            Some(disk.dir.canonicalize().unwrap()),
            "next to the state file"
        );
        assert!(!gui_alive(store), "never opened: DBine is closed");
        let lock = disk.open_dbine();
        assert!(gui_alive(store), "DBine holds its lock");
        assert!(gui_alive(store), "checking doesn't take it away");
        assert!(
            GuiLock::try_take(&disk.lock()).unwrap().is_none(),
            "a second DBine on the same state waits for it"
        );
        drop(lock);
        assert!(!gui_alive(store), "DBine closed");
        // Nothing is written for it.
        assert!(store.get_setting(OLD_ALIVE).unwrap().is_none());
        // A store in memory has no lock: nobody can be asked.
        assert!(!gui_alive(&StateStore::open_in_memory().unwrap()));
    }

    /// The test process's own copy, started by the next test: it holds the
    /// lock at `DBINE_RELAY_LOCK_HOLDER` until it's killed.
    #[test]
    #[ignore]
    fn relay_lock_holder_process() {
        let Ok(path) = std::env::var("DBINE_RELAY_LOCK_HOLDER") else {
            return;
        };
        let _lock = GuiLock::try_take(Path::new(&path)).unwrap().unwrap();
        println!("LOCK-HELD");
        std::thread::sleep(Duration::from_secs(120));
    }

    /// The scheduled run is another process: it sees the lock of a DBine
    /// process, and sees it free once that process ends, killed included.
    #[test]
    fn relay_lock_is_seen_from_another_process_and_freed_when_it_dies() {
        use std::io::BufRead;
        let disk = OnDisk::new();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "mcp::relay::tests::relay_lock_holder_process",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("DBINE_RELAY_LOCK_HOLDER", disk.lock())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("LOCK-HELD") {
            line.clear();
            assert!(out.read_line(&mut line).unwrap() > 0, "the holder ended");
        }
        assert!(gui_alive(&disk.state.store));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!gui_alive(&disk.state.store), "freed by the OS");
    }

    /// The run's side and the app's, through one store: the request shows
    /// in the app's dialog with its countdown, the answer comes back, and
    /// both keys go away.
    #[tokio::test]
    async fn relay_carries_the_request_and_the_answer() {
        let disk = OnDisk::new();
        let state = &disk.state;
        let (run, app) = (runtime(state), runtime(state));
        let _open = disk.open_dbine();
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
        let disk = OnDisk::new();
        let state = &disk.state;
        let (run, app) = (runtime(state), runtime(state));
        let open = disk.open_dbine();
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
        drop(open);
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

        // Closed from the start: refused without writing anything.
        assert_eq!(
            ask(&run, request("c"), Duration::from_secs(30)).await,
            Outcome::NoUser
        );
    }

    fn agent_task(enabled: bool) -> ScheduledTask {
        ScheduledTask {
            id: "control".into(),
            name: "Control".into(),
            enabled,
            steps: vec![Step {
                id: "1".into(),
                kind: kinds::AI_AGENT.into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn running(task: &str, steps: &[&str]) -> TaskRun {
        TaskRun {
            id: format!("run-{task}"),
            task_id: task.into(),
            trigger: "schedule".into(),
            status: RunStatus::Running,
            started_at: dbine_core::tasks::now_text(),
            steps: steps
                .iter()
                .map(|k| StepRun {
                    kind: (*k).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn relay_is_wanted_with_an_enabled_agent_task_or_its_run_going() {
        let store = StateStore::open_in_memory().unwrap();
        assert_eq!(wanted(&store), Want::Idle, "no tasks");
        let mut export = agent_task(true);
        export.id = "export".into();
        export.steps[0].kind = kinds::EXPORT.into();
        store.save_task(&export).unwrap();
        store.save_task_run(&running("export", &[])).unwrap();
        assert_eq!(wanted(&store), Want::Idle, "no agent step");
        store.save_task(&agent_task(false)).unwrap();
        assert_eq!(
            wanted(&store),
            Want::Idle,
            "disabled: `--run-task` doesn't run it"
        );
        store.save_task(&agent_task(true)).unwrap();
        assert_eq!(wanted(&store), Want::Tasks);

        // Disabled while a run of it goes on: that run can still ask.
        store.save_task_run(&running("control", &[])).unwrap();
        store.save_task(&agent_task(false)).unwrap();
        assert_eq!(wanted(&store), Want::Running);
        let mut ended = running("control", &[]);
        ended.status = RunStatus::Ok;
        store.save_task_run(&ended).unwrap();
        assert_eq!(wanted(&store), Want::Idle);

        // Deleted (its runs go with it), and the run saves itself again:
        // what it ran says it has an agent step.
        store.delete_task("control").unwrap();
        assert_eq!(wanted(&store), Want::Idle);
        store
            .save_task_run(&running("control", &[kinds::AI_AGENT]))
            .unwrap();
        assert_eq!(wanted(&store), Want::Running);

        for kind in ["scheduled_task", "task_run", "restore"] {
            assert!(touches_tasks(kind), "{kind}");
        }
        assert!(!touches_tasks("setting") && !touches_tasks("history"));
    }

    /// A task disabled while its scheduled run goes on: the run asks
    /// afterwards and the app still shows it; once the run ends (in its own
    /// process, which tells nobody) the app goes back to waiting.
    #[tokio::test]
    async fn relay_serves_a_run_whose_task_was_disabled_meanwhile() {
        let disk = OnDisk::new();
        let state = &disk.state;
        let (run, app) = (runtime(state), runtime(state));
        let _open = disk.open_dbine();
        let changed: &'static Notify = Box::leak(Box::new(Notify::new()));
        state.store.set_change_hook(Box::new(move |c| {
            if touches_tasks(&c.kind) {
                changed.notify_one();
            }
        }));
        state.store.save_task(&agent_task(true)).unwrap();
        state.store.save_task_run(&running("control", &[])).unwrap();
        let serving = tokio::spawn(serve(app.clone(), changed));
        // The user disables it in the app; the run goes on.
        state.store.save_task(&agent_task(false)).unwrap();
        tokio::time::sleep(POLL * 5).await;

        let asking = tokio::spawn({
            let run = run.clone();
            async move { ask(&run, request("late"), Duration::from_secs(30)).await }
        });
        until("the app shows it", || app.approvals.pending().len() == 1).await;
        let shown = app.approvals.pending().remove(0);
        app.approvals.answer(&shown.id, Decision::Approve).unwrap();
        assert_eq!(asking.await.unwrap(), Outcome::Approved);

        // The run ends in its own process: no notification here.
        state.store.set_change_hook(Box::new(|_| {}));
        let mut ended = running("control", &[]);
        ended.status = RunStatus::Ok;
        state.store.save_task_run(&ended).unwrap();
        until("the keys are gone", || {
            state
                .store
                .local_settings(REQUEST_PREFIX)
                .unwrap()
                .is_empty()
        })
        .await;
        tokio::time::sleep(POLL * 5).await;
        let entry = json!({ "request": request("unseen"), "expires": now_ms() + 30_000 });
        state
            .store
            .set_local_quietly(&request_key("unseen"), Some(&entry))
            .unwrap();
        tokio::time::sleep(POLL * 15).await;
        assert!(app.approvals.pending().is_empty(), "the loop is idle again");
        serving.abort();
    }

    /// The app's loop: with no agent task it never looks at the store; an
    /// agent task saved wakes it and a run's request reaches the dialog at
    /// once; disabled again, it goes back to waiting.
    #[tokio::test]
    async fn relay_serves_only_while_an_agent_task_exists() {
        let disk = OnDisk::new();
        let state = &disk.state;
        let (run, app) = (runtime(state), runtime(state));
        let _open = disk.open_dbine();
        let changed: &'static Notify = Box::leak(Box::new(Notify::new()));
        state.store.set_change_hook(Box::new(move |c| {
            if touches_tasks(&c.kind) {
                changed.notify_one();
            }
        }));
        let serving = tokio::spawn(serve(app.clone(), changed));
        let put = |id: &str| {
            let entry = json!({ "request": request(id), "expires": now_ms() + 30_000 });
            state
                .store
                .set_local_quietly(&request_key(id), Some(&entry))
                .unwrap();
        };

        // No agent task: a request (left by hand) is never looked at.
        put("unseen");
        tokio::time::sleep(POLL * 15).await;
        assert!(app.approvals.pending().is_empty(), "the loop is idle");

        // An agent task saved: the loop starts and shows it.
        state.store.save_task(&agent_task(true)).unwrap();
        until("the app shows it", || app.approvals.pending().len() == 1).await;
        let shown = app.approvals.pending().remove(0);
        app.approvals.answer(&shown.id, Decision::Reject).unwrap();
        until("the answer is written", || {
            state
                .store
                .get_setting(&answer_key("unseen"))
                .unwrap()
                .is_some()
        })
        .await;
        write(&state.store, &request_key("unseen"), None);
        write(&state.store, &answer_key("unseen"), None);

        // A run asks: approved through the dialog.
        let asking = tokio::spawn({
            let run = run.clone();
            async move { ask(&run, request("asked"), Duration::from_secs(30)).await }
        });
        until("the app shows it", || app.approvals.pending().len() == 1).await;
        let shown = app.approvals.pending().remove(0);
        app.approvals.answer(&shown.id, Decision::Approve).unwrap();
        assert_eq!(asking.await.unwrap(), Outcome::Approved);

        // Disabled: once nothing is left in the store, it waits again.
        state.store.save_task(&agent_task(false)).unwrap();
        until("the keys are gone", || {
            state
                .store
                .local_settings(REQUEST_PREFIX)
                .unwrap()
                .is_empty()
        })
        .await;
        tokio::time::sleep(POLL * 5).await;
        put("unseen-again");
        tokio::time::sleep(POLL * 15).await;
        assert!(app.approvals.pending().is_empty(), "the loop is idle again");
        serving.abort();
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

    /// Measurement, not run by default (`--ignored`): the WAL frames the
    /// app's relay writes to a state file in 60 s with no scheduled task.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn measure_idle_wal_frames_in_60s() {
        let disk = OnDisk::new();
        let wal = disk.dir.join("dbine-state.sqlite-wal");
        let size = || std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        let before = size();
        start(runtime(&disk.state));
        tokio::time::sleep(Duration::from_secs(60)).await;
        let after = size();
        stop();
        println!(
            "MEASURE wal bytes before={before} after={after} frames={}",
            (after - before) / 4120
        );
    }
}
