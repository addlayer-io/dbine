//! Saved ER diagrams: the "Diagramas" node of a database in the explorer (docs/er-diagram.md).
//! Each one keeps the tables it shows, where, the zoom and a note per table, as the UI's own
//! document (`layout`): the backend checks its size and shape, never its contents.

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::{LayoutWrite, SavedDiagram};
use serde::{Deserialize, Serialize};
use tauri::State;

/// The most a diagram's layout takes, serialized (thousands of tables with long notes fit).
pub const MAX_LAYOUT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
pub struct ListArgs {
    pub connection_id: String,
    pub database: String,
}

#[derive(Deserialize)]
pub struct IdArgs {
    pub id: String,
}

#[derive(Deserialize)]
pub struct SaveArgs {
    pub diagram: SavedDiagram,
}

#[derive(Deserialize)]
pub struct SaveLayoutArgs {
    pub id: String,
    #[serde(default)]
    pub layout: serde_json::Value,
    /// The `updated_at` the tab read: a diagram saved elsewhere since isn't overwritten.
    #[serde(default)]
    pub expected_updated_at: Option<String>,
}

/// A layout save's answer: `written` false when the diagram was saved elsewhere since (`diagram`
/// is then the stored one, for the tab to read again).
#[derive(Serialize)]
pub struct LayoutSaved {
    pub diagram: SavedDiagram,
    pub written: bool,
}

#[derive(Deserialize)]
pub struct RenameArgs {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize)]
pub struct DuplicateArgs {
    pub id: String,
    pub name: String,
}

fn gone() -> CommandError {
    CommandError::NotFound("el diagrama ya no existe".into())
}

fn name_needed() -> CommandError {
    CommandError::BadRequest("el diagrama necesita un nombre".into())
}

/// A layout that is a JSON object or null of at most [`MAX_LAYOUT_BYTES`] serialized.
fn checked_layout(layout: &serde_json::Value) -> CommandResult<()> {
    if !(layout.is_object() || layout.is_null()) {
        return Err(CommandError::BadRequest("el diagrama no es válido".into()));
    }
    let size = serde_json::to_vec(layout)
        .map_err(|e| CommandError::BadRequest(e.to_string()))?
        .len();
    if size > MAX_LAYOUT_BYTES {
        return Err(CommandError::BadRequest(
            "el diagrama es demasiado grande para guardarlo (más de 4 MiB)".into(),
        ));
    }
    Ok(())
}

/// What a save may store: a uuid when `id` is empty, a trimmed non-empty name, a layout that is a
/// JSON object or null of at most [`MAX_LAYOUT_BYTES`] serialized.
pub(crate) fn checked(mut d: SavedDiagram) -> CommandResult<SavedDiagram> {
    if d.id.is_empty() {
        d.id = uuid::Uuid::new_v4().to_string();
    }
    d.name = d.name.trim().to_string();
    if d.name.is_empty() {
        return Err(name_needed());
    }
    checked_layout(&d.layout)?;
    Ok(d)
}

/// A database's diagrams, by name.
#[tauri::command(rename_all = "camelCase")]
pub async fn list_saved_diagrams(
    state: State<'_, AppState>,
    args: ListArgs,
) -> CommandResult<Vec<SavedDiagram>> {
    Ok(state
        .store
        .list_diagrams(&args.connection_id, &args.database)?)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_saved_diagram(
    state: State<'_, AppState>,
    args: IdArgs,
) -> CommandResult<SavedDiagram> {
    state.store.get_diagram(&args.id)?.ok_or_else(gone)
}

/// Create (an empty id gets a new one) or update one that exists (its creation date stays). A
/// diagram that no longer exists is never created again: `not_found`.
#[tauri::command(rename_all = "camelCase")]
pub async fn save_saved_diagram(
    state: State<'_, AppState>,
    args: SaveArgs,
) -> CommandResult<SavedDiagram> {
    let new = args.diagram.id.is_empty();
    let d = checked(args.diagram)?;
    if new {
        return Ok(state.store.save_diagram(&d)?);
    }
    state.store.update_diagram(&d)?.ok_or_else(gone)
}

/// A tab's autosave: the layout only, of a diagram that still exists and wasn't saved elsewhere
/// since `expected_updated_at` (then nothing is written and the stored one comes back).
#[tauri::command(rename_all = "camelCase")]
pub async fn save_saved_diagram_layout(
    state: State<'_, AppState>,
    args: SaveLayoutArgs,
) -> CommandResult<LayoutSaved> {
    checked_layout(&args.layout)?;
    match state.store.update_diagram_layout(
        &args.id,
        &args.layout,
        args.expected_updated_at.as_deref(),
    )? {
        LayoutWrite::Saved(diagram) => Ok(LayoutSaved {
            diagram,
            written: true,
        }),
        LayoutWrite::Stale(diagram) => Ok(LayoutSaved {
            diagram,
            written: false,
        }),
        LayoutWrite::Gone => Err(gone()),
    }
}

#[tauri::command(rename_all = "camelCase")]
pub async fn rename_saved_diagram(
    state: State<'_, AppState>,
    args: RenameArgs,
) -> CommandResult<SavedDiagram> {
    let name = args.name.trim();
    if name.is_empty() {
        return Err(name_needed());
    }
    if state.store.get_diagram(&args.id)?.is_none() {
        return Err(gone());
    }
    Ok(state.store.rename_diagram(&args.id, name)?)
}

/// The same tables, positions, zoom and notes under a new id and name.
#[tauri::command(rename_all = "camelCase")]
pub async fn duplicate_saved_diagram(
    state: State<'_, AppState>,
    args: DuplicateArgs,
) -> CommandResult<SavedDiagram> {
    let from = state.store.get_diagram(&args.id)?.ok_or_else(gone)?;
    let copy = checked(SavedDiagram {
        id: String::new(),
        name: args.name,
        created_at: String::new(),
        updated_at: String::new(),
        ..from
    })?;
    Ok(state.store.save_diagram(&copy)?)
}

/// Only the diagram goes: the database it draws is not touched.
#[tauri::command(rename_all = "camelCase")]
pub async fn delete_saved_diagram(state: State<'_, AppState>, args: IdArgs) -> CommandResult<()> {
    Ok(state.store.delete_diagram(&args.id)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saving_a_diagram_checks_it() {
        let d = |name: &str, layout: serde_json::Value| SavedDiagram {
            connection_id: "c".into(),
            database: "db".into(),
            name: name.into(),
            layout,
            ..Default::default()
        };
        let ok = checked(d("  Ventas ", json!({"version": 1}))).unwrap();
        assert_eq!(ok.name, "Ventas");
        assert_eq!(ok.id.len(), 36);
        assert_eq!(
            checked(SavedDiagram {
                id: "keep".into(),
                ..ok.clone()
            })
            .unwrap()
            .id,
            "keep"
        );
        assert!(
            checked(d("x", serde_json::Value::Null)).is_ok(),
            "a damaged one can be saved again"
        );
        assert!(checked(d("  ", json!({})))
            .unwrap_err()
            .to_string()
            .contains("necesita un nombre"));
        assert!(checked(d("x", json!([1])))
            .unwrap_err()
            .to_string()
            .contains("no es válido"));
        let big = json!({ "notes": [{ "schema": null, "name": "t", "text": "a".repeat(MAX_LAYOUT_BYTES) }] });
        assert!(checked(d("x", big))
            .unwrap_err()
            .to_string()
            .contains("4 MiB"));
    }
}
