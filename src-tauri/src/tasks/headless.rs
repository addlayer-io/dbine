//! `dbine --run-task <id>`: the OS scheduler starts the app this way. It
//! runs the task with no window and exits; nothing of the app's start runs
//! (single instance, windows, updater, MCP server, telemetry, cloud sync).
//! An agent step gets what it needs here: the AI providers and the tools'
//! activity log (tasks/agent.rs). What needs the user's approval is asked
//! of the open DBine through the state store (mcp/relay.rs), and refused at
//! once when DBine is closed.
//!
//! Exit codes: 0 it worked (alerts included), 1 it failed or ended with
//! errors, 2 it couldn't start (no such task, the state didn't open).

use crate::state::AppState;
use dbine_core::tasks::RunStatus;
use dbine_core::StateStore;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// Reading the saved passwords waits at most this long: macOS asks the
/// user after an update changes the app's signature, and nobody may be
/// there to answer.
pub(crate) const SECRETS_LIMIT: Duration = Duration::from_secs(45);

/// The task id when the process was started as `--run-task <id>`.
pub fn requested() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--run-task" {
            return args.next();
        }
        if let Some(id) = a.strip_prefix("--run-task=") {
            return Some(id.to_string());
        }
    }
    None
}

/// Where the build with this `identifier` keeps its state (as Tauri's
/// `app_config_dir`) and its downloaded components (`app_data_dir`): the
/// app's (the old identifier's while its migration is deferred, another
/// DBine process running), or a test instance's own folders.
fn dirs(identifier: &str) -> Option<(PathBuf, PathBuf)> {
    crate::identifier::state_dirs_of(identifier)
}

/// Run the task and return the exit code. `identifier`: this build's.
pub fn run(task_id: &str, identifier: &str) -> i32 {
    crate::identifier::use_instance_keychain(identifier);
    let Some((dir, data_dir)) = dirs(identifier) else {
        eprintln!("dbine: no se encontró la carpeta del usuario");
        return 2;
    };
    let guard = init_logging(&dir);
    crate::identifier::log_report();
    let code = run_logged(task_id, &dir, &data_dir);
    drop(guard);
    code
}

/// The log of a run without a window: `logs/app.log` next to the state, as
/// the app's. Keep the guard until the end: dropping it closes the writer.
pub(crate) fn init_logging(dir: &Path) -> tracing_appender::non_blocking::WorkerGuard {
    let logs_dir = dir.join("logs");
    let _ = std::fs::create_dir_all(&logs_dir);
    let _ = crate::LOG_DIR.set(logs_dir.clone());
    let (writer, guard) =
        tracing_appender::non_blocking(tracing_appender::rolling::daily(&logs_dir, "app.log"));
    let _ = tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(writer),
        )
        .try_init();
    guard
}

/// The app's state without a window: the vault next to the state, the
/// downloaded components, and the state store.
pub(crate) fn open_state(dir: &Path, data_dir: &Path) -> Result<AppState, String> {
    dbine_core::secrets::set_vault_path(dir.join("dbine-secrets.vault"));
    dbine_driver::runtime::set_components_dir(data_dir.join("components"));
    // AWS SSM and Kubernetes forwards a DBine that crashed left running.
    crate::forwards::registry::init(data_dir.join("forwards"), false);
    let store = StateStore::open(&dir.join("dbine-state.sqlite")).map_err(|e| e.to_string())?;
    Ok(AppState::new(store))
}

/// The saved passwords of these connections, each read with a time limit:
/// a keychain prompt nobody answers must fail the run, not hang it.
pub(crate) async fn read_saved_secrets(
    state: &AppState,
    connection_ids: &[String],
) -> Result<(), String> {
    for conn in connection_ids {
        let saved = state.store.get_connection(conn).ok().flatten();
        if !saved.as_ref().is_some_and(|c| c.save_password) {
            continue;
        }
        let id = conn.clone();
        match tokio::time::timeout(
            SECRETS_LIMIT,
            tokio::task::spawn_blocking(move || dbine_core::secrets::get(&id)),
        )
        .await
        {
            Ok(Ok(Ok(_))) => {}
            Ok(Ok(Err(e))) => return Err(keychain_message(&e.to_string())),
            Ok(Err(e)) => return Err(e.to_string()),
            Err(_) => return Err(keychain_message("no respondió")),
        }
    }
    Ok(())
}

/// Every keychain item a connect of these connections reads (theirs, and
/// their tunnels' SSH profiles'), read now, each with the time limit, and
/// kept for the run: a keychain prompt nobody answers fails the command
/// instead of hanging it in the middle of a connect. An item the connect
/// can do without (a connection that doesn't save its password) is left to
/// the connect when it can't be read.
pub(crate) async fn read_keychain_items(
    state: &AppState,
    connection_ids: &[String],
) -> Result<(), String> {
    for conn in connection_ids {
        for (item, needed) in state.keychain_items(conn).map_err(|e| e.to_string())? {
            if state.keychain_cache.contains_key(&item) {
                continue;
            }
            let id = item.clone();
            match tokio::time::timeout(
                SECRETS_LIMIT,
                tokio::task::spawn_blocking(move || dbine_core::secrets::get(&id)),
            )
            .await
            {
                Ok(Ok(Ok(s))) => {
                    state.keychain_cache.insert(item, s);
                }
                Ok(Ok(Err(e))) if needed => return Err(keychain_message(&e.to_string())),
                Ok(Ok(Err(e))) => tracing::warn!(%e, "keychain read refused"),
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_) => return Err(keychain_message("no respondió")),
            }
        }
    }
    Ok(())
}

fn run_logged(task_id: &str, dir: &Path, data_dir: &Path) -> i32 {
    let state = match open_state(dir, data_dir) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(task = task_id, "scheduled task: state unavailable: {e}");
            return 2;
        }
    };
    let task = match crate::tasks::load(&state, task_id) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!(task = task_id, "scheduled task: {e}");
            return 2;
        }
    };
    if !task.enabled {
        tracing::info!(task = task_id, "scheduled task disabled: not run");
        return 0;
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("scheduled task: no runtime: {e}");
            return 2;
        }
    };
    let run = rt.block_on(async {
        // The saved passwords first, each with a time limit: a keychain
        // prompt nobody answers must fail the run, not hang it.
        read_saved_secrets(&state, &crate::tasks::connections_of(&state, &task)).await?;
        // The mail server's password, the same way.
        if task
            .steps
            .iter()
            .any(|s| s.kind == dbine_core::tasks::kinds::SEND_MAIL)
        {
            let read = tokio::task::spawn_blocking(|| {
                dbine_core::secrets::get_raw(crate::tasks::mail::PASSWORD)
            });
            match tokio::time::timeout(SECRETS_LIMIT, read).await {
                Ok(Ok(Ok(_))) => {}
                Ok(Ok(Err(e))) => return Err(keychain_message(&e.to_string())),
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_) => return Err(keychain_message("no respondió")),
            }
        }
        // An agent step: the tools' runtime (its activity log, no MCP
        // server) and the AI providers with their keys, the same way.
        if task
            .steps
            .iter()
            .any(|s| s.kind == dbine_core::tasks::kinds::AI_AGENT)
        {
            crate::tasks::agent::prepare_headless(&state, dir, data_dir, SECRETS_LIMIT).await?;
        }
        Ok(crate::tasks::run_task(&state, None, &task, "schedule").await)
    });
    let code = match run {
        Ok(run) => match run.status {
            RunStatus::Ok => 0,
            _ => 1,
        },
        Err(msg) => {
            // Recorded as a run, so the app's history shows why.
            let failed = dbine_core::tasks::TaskRun {
                id: uuid::Uuid::new_v4().to_string(),
                task_id: task.id.clone(),
                trigger: "schedule".into(),
                status: RunStatus::Failed,
                started_at: dbine_core::tasks::now_text(),
                finished_at: dbine_core::tasks::now_text(),
                error: Some(msg.clone()),
                ..Default::default()
            };
            let _ = state.store.save_task_run(&failed);
            tracing::error!(
                task = task_id,
                "scheduled task failed before starting: {msg}"
            );
            if task.notify != dbine_core::tasks::Notify::Never {
                crate::tasks::notify::send(&format!("DBine · {}", task.name), &msg);
            }
            1
        }
    };
    // A keychain call still blocked (the prompt): don't wait for it.
    rt.shutdown_timeout(Duration::from_secs(2));
    code
}

fn keychain_message(e: &str) -> String {
    format!(
        "No se pudo leer la contraseña guardada en el llavero del sistema ({e}). \
         Abrí DBine una vez y permití el acceso al llavero («Permitir siempre»): después de una actualización el sistema vuelve a pedirlo."
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn config_dir_ends_with_identifier() {
        let (config, data) = super::dirs(crate::identifier::NEW_ID).unwrap();
        assert!(config.ends_with(crate::identifier::NEW_ID));
        assert!(data.ends_with(crate::identifier::NEW_ID));
    }

    /// A test instance's scheduled task runs on its own folders, never the
    /// app's, as its command line does.
    #[test]
    fn a_test_instance_runs_its_tasks_on_its_own_folders() {
        let id = "io.addlayer.dbine.e2etest";
        let (config, data) = super::dirs(id).unwrap();
        assert!(config.ends_with(id) && data.ends_with(id));
        let (app, _) = super::dirs(crate::identifier::NEW_ID).unwrap();
        assert_ne!(config, app);
        assert_eq!(super::dirs(id), crate::cli::dirs(id));
    }
}
