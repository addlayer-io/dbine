//! The commands of the "On connect" section of the connection form.

use super::{digest, driver_of, remember_asked, templates, text, Definition, VarDefs};
use crate::error::{CommandError, CommandResult};
use dbine_core::secret_sources as defs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct ApproveOnConnectArgs {
    pub connection_id: Option<String>,
    /// The text and variables the dialog showed: the confirmation is bound
    /// to them, so a text changed since asks again.
    pub text: String,
    #[serde(default)]
    pub vars: VarDefs,
}

/// The user confirmed a setup in the dialog that showed it.
#[tauri::command(rename_all = "camelCase")]
pub async fn approve_on_connect(args: ApproveOnConnectArgs) -> CommandResult<()> {
    let id = args.connection_id.as_deref().unwrap_or("");
    defs::approve(&digest(
        id,
        &Definition {
            text: args.text,
            vars: args.vars,
        },
    ))?;
    Ok(())
}

#[derive(Deserialize)]
pub struct SetOnConnectValuesArgs {
    pub connection_id: String,
    pub values: BTreeMap<String, String>,
}

/// Values typed for the variables asked when connecting: kept in memory
/// for this run (until disconnect, an edit or a failed setup).
#[tauri::command(rename_all = "camelCase")]
pub async fn set_on_connect_values(args: SetOnConnectValuesArgs) -> CommandResult<()> {
    if let Some(bad) = args.values.keys().find(|k| !text::valid_name(k)) {
        return Err(CommandError::BadRequest(format!(
            "«{bad}» no es un nombre de variable válido"
        )));
    }
    remember_asked(&args.connection_id, args.values);
    Ok(())
}

#[derive(Deserialize)]
pub struct RenderOnConnectTemplateArgs {
    pub driver: String,
    pub id: String,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub read_only: bool,
}

/// A template's text with the form's inputs, for the form to append.
#[tauri::command(rename_all = "camelCase")]
pub async fn render_on_connect_template(
    args: RenderOnConnectTemplateArgs,
) -> CommandResult<String> {
    let driver = driver_of(&args.driver)?;
    templates::render(driver.as_ref(), &args.id, &args.inputs, args.read_only)
        .map_err(CommandError::BadRequest)
}

#[derive(Deserialize)]
pub struct CheckOnConnectArgs {
    pub driver: String,
    pub text: String,
}

#[derive(Serialize)]
pub struct OnConnectCheck {
    /// The variables the text uses, in order of first use.
    pub variables: Vec<String>,
    /// Why the text can't run, if it can't (a placeholder in quotes, an
    /// unclosed `${`…).
    pub error: Option<String>,
}

/// The variables a setup text uses, and whether it reads: the form lists a
/// source for each and warns before saving.
#[tauri::command(rename_all = "camelCase")]
pub async fn check_on_connect(args: CheckOnConnectArgs) -> CommandResult<OnConnectCheck> {
    let driver = driver_of(&args.driver)?;
    Ok(match validate(driver.as_ref(), &args.text) {
        Ok(variables) => OnConnectCheck {
            variables,
            error: None,
        },
        Err(e) => OnConnectCheck {
            variables: text::placeholders_lenient(&args.text),
            error: Some(e),
        },
    })
}

/// Whether `text` can be kept as a setup of `driver`: not too long, its
/// placeholders well written, its statements split. Returns the variables
/// it uses.
pub fn validate(driver: &dyn dbine_driver::Driver, setup: &str) -> Result<Vec<String>, String> {
    if setup.len() > text::MAX_TEXT {
        return Err(format!(
            "la configuración al conectar tiene más de {} KB",
            text::MAX_TEXT / 1024
        ));
    }
    if !super::supported(driver.info().id) {
        return Err(format!(
            "{} no mantiene una sesión entre sentencias: no tiene configuración al conectar",
            driver.info().name
        ));
    }
    let d = text::dialect(driver);
    let names = text::used_names(setup, &d)?;
    text::units(driver, setup)?;
    Ok(names)
}
