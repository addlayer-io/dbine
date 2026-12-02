use crate::error::CommandResult;
use crate::state::{AppState, SessionEntry};
use dbine_driver::{Error, MonitorSnapshot};
use serde::Deserialize;
use std::sync::Arc;
use tauri::State;

/// The key of a connection's Monitor session.
pub(crate) fn monitor_key(connection_id: &str) -> String {
    format!("monitor:{connection_id}")
}

/// The connection's Monitor session, opened if missing: the dashboard's,
/// the blocking chains', and the estimated time's engine reads (#231). A
/// session of its own, so those reads never wait behind the explorer or a
/// running query.
pub(crate) async fn monitor_entry(
    state: &AppState,
    connection_id: &str,
) -> CommandResult<Arc<SessionEntry>> {
    state
        .session(&monitor_key(connection_id), connection_id, "")
        .await
}

#[derive(Deserialize)]
pub struct MonitorArgs {
    pub connection_id: String,
}

/// One snapshot for the monitor dashboard. The dashboard polls every few
/// seconds, so it gets its own session: polling never waits behind the
/// explorer or a running query.
#[tauri::command(rename_all = "camelCase")]
pub async fn monitor_snapshot(
    state: State<'_, AppState>,
    args: MonitorArgs,
) -> CommandResult<MonitorSnapshot> {
    let key = monitor_key(&args.connection_id);
    let entry = monitor_entry(&state, &args.connection_id).await?;
    let result = entry.session.lock().await.monitor().await;
    if matches!(
        result,
        Err(Error::Connect(_) | Error::ConnectFailed(_) | Error::Io(_))
    ) {
        // A dropped connection would fail every poll: reconnect next time.
        state.sessions.remove(&key);
    }
    Ok(result?)
}

/// The sessions in blocking chains (the Monitor's "Bloqueos"), on the
/// monitor's own session.
#[tauri::command(rename_all = "camelCase")]
pub async fn monitor_blocking(
    state: State<'_, AppState>,
    args: MonitorArgs,
) -> CommandResult<Vec<dbine_driver::BlockedSession>> {
    let key = monitor_key(&args.connection_id);
    let entry = monitor_entry(&state, &args.connection_id).await?;
    let result = entry.session.lock().await.blocking().await;
    if matches!(
        result,
        Err(Error::Connect(_) | Error::ConnectFailed(_) | Error::Io(_))
    ) {
        state.sessions.remove(&key);
    }
    Ok(result?)
}

#[derive(Deserialize)]
pub struct KillSessionArgs {
    pub connection_id: String,
    /// The engine's session id, as `monitor_blocking` reported it.
    pub id: String,
}

/// End a server session (the user confirmed it). Refused on read-only
/// connections.
#[tauri::command(rename_all = "camelCase")]
pub async fn monitor_kill_session(
    state: State<'_, AppState>,
    args: KillSessionArgs,
) -> CommandResult<()> {
    let entry = monitor_entry(&state, &args.connection_id).await?;
    let result = entry.session.lock().await.kill_session(&args.id).await;
    Ok(result?)
}

/// The server's sessions (the Monitor's "Procesos"). The list polls on its
/// own session, so it never waits behind a dashboard snapshot.
#[tauri::command(rename_all = "camelCase")]
pub async fn monitor_processes(
    state: State<'_, AppState>,
    args: MonitorArgs,
) -> CommandResult<Vec<dbine_driver::ServerProcess>> {
    let key = format!("processes:{}", args.connection_id);
    let entry = state.session(&key, &args.connection_id, "").await?;
    let result = entry.session.lock().await.processes().await;
    if matches!(
        result,
        Err(Error::Connect(_) | Error::ConnectFailed(_) | Error::Io(_))
    ) {
        state.sessions.remove(&key);
    }
    Ok(result?)
}

/// Stop another session's statement and leave the session open (the user
/// confirmed it). Refused on read-only connections.
#[tauri::command(rename_all = "camelCase")]
pub async fn monitor_cancel_query(
    state: State<'_, AppState>,
    args: KillSessionArgs,
) -> CommandResult<()> {
    let entry = monitor_entry(&state, &args.connection_id).await?;
    let result = entry.session.lock().await.cancel_query(&args.id).await;
    Ok(result?)
}
