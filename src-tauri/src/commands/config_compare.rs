//! "Comparar configuración" (docs/config-compare.md): a server's settings,
//! extensions and version (`Session::server_settings`), and the statements
//! that make one server like another (`Driver::settings_script`). The UI
//! compares; snapshots are kept in the sealed store (`config_snapshots`),
//! never in the clear. Nothing here changes a server: the script opens in a
//! query tab.

use crate::error::CommandResult;
use crate::state::{AppState, Lane};
use serde::Deserialize;
use tauri::State;

#[derive(Deserialize)]
pub struct ServerSettingsArgs {
    pub connection_id: String,
    /// The database whose own settings and extensions come along (`""`: the
    /// connection's, for engines without databases).
    #[serde(default)]
    pub database: String,
}

/// The connection's configuration: settings, extensions, version.
#[tauri::command(rename_all = "camelCase")]
pub async fn server_settings(
    state: State<'_, AppState>,
    args: ServerSettingsArgs,
) -> CommandResult<dbine_driver::ServerSettings> {
    let database = args.database.clone();
    state
        .meta_read_on(
            Lane::Default,
            &args.connection_id,
            &args.database,
            crate::commands::explorer::META_LIMIT,
            move |s| {
                Box::pin(async move {
                    let db = (!database.is_empty()).then_some(database.as_str());
                    s.server_settings(db).await
                })
            },
        )
        .await
}

#[derive(Deserialize)]
pub struct SettingsScriptArgs {
    /// The server the script is for (the target of the comparison).
    pub connection_id: String,
    pub changes: dbine_driver::SettingsChanges,
}

/// "Generar script para igualar…": the target engine's statements. The UI
/// opens them in a query tab; nothing runs here.
#[tauri::command(rename_all = "camelCase")]
pub async fn settings_script(
    state: State<'_, AppState>,
    args: SettingsScriptArgs,
) -> CommandResult<dbine_driver::SyncScript> {
    let driver = crate::commands::schema::driver_of(&state, &args.connection_id)?;
    Ok(driver.settings_script(&args.changes)?)
}
