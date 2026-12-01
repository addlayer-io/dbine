//! The vector search ("Buscar similares" and the search panel): the native
//! query of a search, written by the connection's driver
//! (`Driver::vector_search`). The UI runs it like any other read, so the
//! connection's read-only rules and approvals apply unchanged.

use crate::error::CommandResult;
use crate::state::AppState;
use dbine_driver::{ObjectRef, VectorSearch, VectorSearchScript};
use serde::Deserialize;
use tauri::State;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorSearchArgs {
    pub connection_id: String,
    pub object: ObjectRef,
    pub request: VectorSearch,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn vector_search_query(
    state: State<'_, AppState>,
    args: VectorSearchArgs,
) -> CommandResult<VectorSearchScript> {
    let driver = crate::commands::schema::driver_of(&state, &args.connection_id)?;
    Ok(driver.vector_search(&args.object, &args.request)?)
}
