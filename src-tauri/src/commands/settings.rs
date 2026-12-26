//! User preferences (synced with the cloud backup): a key → JSON map.

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::state::LOCAL_PREFIX;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use tauri::State;

#[tauri::command]
pub async fn list_settings(state: State<'_, AppState>) -> CommandResult<BTreeMap<String, Value>> {
    Ok(state.store.list_settings()?)
}

#[derive(Deserialize)]
pub struct SetSettingArgs {
    pub key: String,
    /// `null` removes it (back to the default).
    pub value: Option<Value>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn set_setting(state: State<'_, AppState>, args: SetSettingArgs) -> CommandResult<()> {
    if args.key.starts_with(LOCAL_PREFIX) || args.key.is_empty() {
        return Err(CommandError::BadRequest(
            "clave de configuración inválida".into(),
        ));
    }
    check_value(&args.key, args.value.as_ref())?;
    Ok(state
        .store
        .set_setting(&args.key, args.value.as_ref().filter(|v| !v.is_null()))?)
}

/// A setting whose value the backend uses as is is checked before it's
/// kept: the DuckDB extension repository goes into SQL (as a literal) and
/// must be an http(s) address or a full folder path.
fn check_value(key: &str, value: Option<&Value>) -> CommandResult<()> {
    if key == crate::local_duckdb::EXTENSION_REPOSITORY_SETTING {
        crate::local_duckdb::extension_repository_of(value)
            .map_err(|e| CommandError::BadRequest(e.into()))?;
    }
    Ok(())
}

/// The folder with the drivers' executables, for a machine without internet
/// (machine-local: it isn't synced with the other machines' preferences).
pub const DRIVERS_DIR_SETTING: &str = "local.drivers_dir";

/// What a drivers folder must be to be kept: a folder, given by its full path.
fn check_drivers_dir(path: &str) -> CommandResult<std::path::PathBuf> {
    let p = std::path::PathBuf::from(path);
    if path.chars().any(char::is_control) || !p.is_absolute() {
        return Err(CommandError::BadRequest(
            "La carpeta de drivers tiene que ser una ruta completa.".into(),
        ));
    }
    if !p.is_dir() {
        return Err(CommandError::BadRequest(
            "La carpeta de drivers no existe.".into(),
        ));
    }
    Ok(p)
}

/// Use the folder kept in Settings from now on (at start).
pub fn apply_drivers_dir(state: &AppState) {
    let dir = state
        .store
        .get_setting(DRIVERS_DIR_SETTING)
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(std::path::PathBuf::from))
        .filter(|p| p.is_dir());
    dbine_plugin::install::set_drivers_dir(dir);
}

/// The drivers folder set in Settings (`None`: they're downloaded).
#[tauri::command]
pub async fn get_drivers_dir(state: State<'_, AppState>) -> CommandResult<Option<String>> {
    Ok(state
        .store
        .get_setting(DRIVERS_DIR_SETTING)?
        .and_then(|v| v.as_str().map(str::to_string)))
}

/// Set (or, with `None`, clear) the drivers folder: DBine downloads nothing
/// and takes each driver's executable from there. `DBINE_DRIVERS_DIR` still
/// wins over it.
#[tauri::command(rename_all = "camelCase")]
pub async fn set_drivers_dir(
    state: State<'_, AppState>,
    path: Option<String>,
) -> CommandResult<()> {
    let path = path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
    let value = match &path {
        Some(p) => Some(serde_json::Value::String(
            check_drivers_dir(p)?.to_string_lossy().into_owned(),
        )),
        None => None,
    };
    state
        .store
        .set_local_quietly(DRIVERS_DIR_SETTING, value.as_ref())?;
    apply_drivers_dir(&state);
    Ok(())
}

/// Where "Apoyar el proyecto" goes (Buy Me a Coffee, while GitHub Sponsors
/// is pending approval). Voluntary support: nothing in the app depends on it.
pub const SUPPORT_URL: &str = "https://buymeacoffee.com/addlayer";

/// Open the support page in the browser. The URL is fixed: the web side
/// can't open arbitrary links through this.
#[tauri::command]
pub async fn open_support_page(app: tauri::AppHandle) -> CommandResult<()> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(SUPPORT_URL, None::<&str>)
        .map_err(|e| CommandError::Internal(format!("no se pudo abrir el navegador: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_drivers_folder_must_be_a_full_path_to_a_folder() {
        assert!(check_drivers_dir("drivers").is_err());
        assert!(check_drivers_dir("").is_err());
        let missing = std::env::temp_dir().join("dbine-no-such-drivers-folder");
        assert!(check_drivers_dir(&missing.to_string_lossy()).is_err());
        let ok = std::env::temp_dir();
        assert_eq!(check_drivers_dir(&ok.to_string_lossy()).unwrap(), ok);
    }

    #[test]
    fn the_duckdb_extension_repository_is_checked_before_it_is_kept() {
        let key = crate::local_duckdb::EXTENSION_REPOSITORY_SETTING;
        for ok in [
            None,
            Some(json!(null)),
            Some(json!("")),
            Some(json!("https://mirror.example.com/duckdb")),
            Some(json!("/srv/duckdb-extensions")),
            Some(json!("C:\\duckdb\\extensions")),
        ] {
            assert!(check_value(key, ok.as_ref()).is_ok(), "{ok:?}");
        }
        for bad in [
            json!("extensions.example.com"),
            json!("ftp://x/y"),
            json!("relative/dir"),
            json!("https://x/'; DROP TABLE t; --\n"),
            json!(42),
        ] {
            assert!(
                matches!(
                    check_value(key, Some(&bad)),
                    Err(CommandError::BadRequest(_))
                ),
                "{bad:?}"
            );
        }
        // Any other setting is kept as it comes.
        assert!(check_value("query.maxRows", Some(&json!("relative/dir"))).is_ok());
    }
}
