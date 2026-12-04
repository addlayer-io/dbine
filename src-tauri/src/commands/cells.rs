//! The value viewer's commands (docs/api-commands.md#value-viewer).
//!
//! - `cell_value`: a value the grid cut (binary past 1 KiB, a long text),
//!   read again whole by its row's key (`Session::cell_value`), up to the
//!   viewer's limit. It runs once, on a read-only session of its own
//!   (`cell:<request_id>`, which `cancel_query` stops: the viewer closed),
//!   closed afterwards whatever the outcome.
//! - `read_value_file`: "Cargar desde archivo…", a file read as the value
//!   to write into a cell: `0x…` hex for a binary column (the grid's form,
//!   which the change scripts write as bytes where
//!   `Driver::writes_binary_hex`), UTF-8 text otherwise.

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_driver::{CellRequest, CellValue, ObjectRef, ResultColumn};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::State;

/// The smallest viewer limit (the setting's 1 MiB).
pub const MIN_VIEWER_BYTES: u64 = 1 << 20;
/// The largest viewer limit: as hex (2×) plus the envelope it stays under
/// the plugin protocol's 512 MiB frame (the drivers hold any request to it
/// too: `dbine_driver::cell::clamp_limit`).
pub const MAX_VIEWER_BYTES: u64 = dbine_driver::cell::MAX_CELL_BYTES;
/// The largest file "Cargar desde archivo…" loads: the value travels inside
/// the change script.
pub const LOAD_MAX_BYTES: u64 = 16 << 20;

/// The limit the viewer asked for, within [`MIN_VIEWER_BYTES`] and
/// [`MAX_VIEWER_BYTES`].
pub fn viewer_limit(asked: u64) -> u64 {
    asked.clamp(MIN_VIEWER_BYTES, MAX_VIEWER_BYTES)
}

#[derive(Deserialize)]
pub struct CellValueArgs {
    /// Names this read's session (`cell:<request_id>`): `cancel_query` with
    /// that id stops it.
    pub request_id: String,
    pub connection_id: String,
    #[serde(default)]
    pub database: String,
    pub table: ObjectRef,
    /// The row's key (primary key, `_id`, or a unique key) as the grid has it.
    pub key: Vec<(String, serde_json::Value)>,
    pub column: String,
    /// The result's columns, for typed key literals.
    #[serde(default)]
    pub types: Vec<ResultColumn>,
    /// The viewer's limit (the setting); clamped by [`viewer_limit`].
    pub max_bytes: u64,
}

/// The driver's request for `args`: a key and a column are required.
pub fn cell_request(args: &CellValueArgs) -> CommandResult<CellRequest> {
    if args.key.is_empty() {
        return Err(CommandError::BadRequest(
            "falta la clave de la fila: sin ella no se lee una celda".into(),
        ));
    }
    if args.column.is_empty() {
        return Err(CommandError::BadRequest("falta la columna a leer".into()));
    }
    Ok(CellRequest {
        table: args.table.clone(),
        key: args.key.clone(),
        column: args.column.clone(),
        types: args.types.clone(),
        max_bytes: viewer_limit(args.max_bytes),
    })
}

/// One cell read whole by its row's key, up to the viewer's limit.
#[tauri::command(rename_all = "camelCase")]
pub async fn cell_value(
    state: State<'_, AppState>,
    args: CellValueArgs,
) -> CommandResult<CellValue> {
    let req = cell_request(&args)?;
    let key = format!("cell:{}", args.request_id);
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await?;
    let result = {
        let mut s = entry.session.lock().await;
        if entry.cancelled.load(Ordering::SeqCst) {
            Err(CommandError::Cancelled)
        } else {
            tokio::select! {
                r = s.cell_value(&req) => {
                    if entry.cancelled.load(Ordering::SeqCst) {
                        Err(CommandError::Cancelled)
                    } else {
                        r.map_err(CommandError::from)
                    }
                }
                _ = entry.cancel.notified() => Err(CommandError::Cancelled),
            }
        }
    };
    // The session was only for this read (and a stopped one is left in an
    // unknown state).
    state
        .sessions
        .remove_if(&key, |_, e| Arc::ptr_eq(e, &entry));
    result
}

#[derive(Deserialize)]
pub struct ReadValueFileArgs {
    pub path: String,
    /// The cell is binary: the bytes as `0x…` hex; else UTF-8 text.
    pub as_bytes: bool,
}

/// A file read as a cell's value.
#[derive(Serialize, Debug, PartialEq)]
pub struct ValueFile {
    pub value: String,
    /// The file's size in bytes.
    pub size: u64,
}

/// `path` as a cell's value: `0x` and uppercase hex (`as_bytes`), or its
/// UTF-8 text; at most [`LOAD_MAX_BYTES`].
pub fn read_value(path: &std::path::Path, as_bytes: bool) -> CommandResult<ValueFile> {
    let failed = |e: std::io::Error| {
        CommandError::Internal(format!("no se pudo leer {}: {e}", path.display()))
    };
    let too_big = |size: u64| {
        CommandError::BadRequest(format!(
            "el archivo pesa {size} bytes: se cargan hasta 16 MiB"
        ))
    };
    let meta = std::fs::metadata(path).map_err(failed)?;
    if !meta.is_file() {
        return Err(CommandError::BadRequest(format!(
            "«{}» no es un archivo",
            path.display()
        )));
    }
    if meta.len() > LOAD_MAX_BYTES {
        return Err(too_big(meta.len()));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .map_err(failed)?
        .take(LOAD_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    let size = bytes.len() as u64;
    // It grew since it was measured.
    if size > LOAD_MAX_BYTES {
        return Err(too_big(size));
    }
    let value = if as_bytes {
        const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
        let mut hex = String::with_capacity(2 + bytes.len() * 2);
        hex.push_str("0x");
        for b in &bytes {
            hex.push(DIGITS[usize::from(b >> 4)] as char);
            hex.push(DIGITS[usize::from(b & 0xF)] as char);
        }
        hex
    } else {
        String::from_utf8(bytes).map_err(|_| {
            CommandError::BadRequest(
                "el archivo no es texto UTF-8 y la columna guarda texto".into(),
            )
        })?
    };
    Ok(ValueFile { value, size })
}

/// "Cargar desde archivo…": the file the user picked, as the cell's new value.
#[tauri::command(rename_all = "camelCase")]
pub async fn read_value_file(args: ReadValueFileArgs) -> CommandResult<ValueFile> {
    let ReadValueFileArgs { path, as_bytes } = args;
    tokio::task::spawn_blocking(move || read_value(std::path::Path::new(&path), as_bytes))
        .await
        .map_err(|e| CommandError::Internal(format!("no se pudo leer el archivo: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_viewer_limit_is_clamped() {
        assert_eq!(viewer_limit(0), 1 << 20);
        assert_eq!(viewer_limit(64 << 20), 64 << 20);
        assert_eq!(viewer_limit(u64::MAX), 128 << 20);
    }

    /// The whole limit as hex (two digits a byte) plus the reply's envelope
    /// stays under the plugin protocol's frame.
    #[test]
    fn hex_of_the_whole_limit_fits_the_plugin_frame() {
        const { assert!(2 * MAX_VIEWER_BYTES + (1 << 20) < 512 << 20) };
    }

    fn args(key: Vec<(String, serde_json::Value)>, column: &str, max_bytes: u64) -> CellValueArgs {
        CellValueArgs {
            request_id: "r1".into(),
            connection_id: "c1".into(),
            database: String::new(),
            table: ObjectRef {
                kind: "table".into(),
                schema: None,
                name: "t".into(),
            },
            key,
            column: column.into(),
            types: vec![],
            max_bytes,
        }
    }

    #[test]
    fn a_request_needs_a_key_and_a_column() {
        assert!(matches!(
            cell_request(&args(vec![], "c", 1 << 20)),
            Err(CommandError::BadRequest(_))
        ));
        assert!(matches!(
            cell_request(&args(vec![("id".into(), json!(1))], "", 1 << 20)),
            Err(CommandError::BadRequest(_))
        ));
        let r = cell_request(&args(vec![("id".into(), json!(1))], "c", 5)).unwrap();
        assert_eq!(r.max_bytes, 1 << 20);
        assert_eq!(r.key, vec![("id".to_string(), json!(1))]);
        assert_eq!(r.column, "c");
        // The UI's shape: snake_case, `database` and `types` optional.
        let a: CellValueArgs = serde_json::from_value(json!({
            "request_id": "r", "connection_id": "c",
            "table": {"kind": "table", "schema": null, "name": "t"},
            "key": [["id", 1]], "column": "b", "max_bytes": 67108864
        }))
        .unwrap();
        assert_eq!(cell_request(&a).unwrap().max_bytes, 64 << 20);
    }

    #[test]
    fn files_load_as_hex_or_utf8_text() {
        let dir = std::env::temp_dir().join(format!("dbine-p05b-cells-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("b.bin");
        std::fs::write(&bin, [0x00, 0xAB]).unwrap();
        assert_eq!(
            read_value(&bin, true).unwrap(),
            ValueFile {
                value: "0x00AB".into(),
                size: 2
            }
        );
        let text = dir.join("t.txt");
        std::fs::write(&text, "ñ").unwrap();
        assert_eq!(
            read_value(&text, false).unwrap(),
            ValueFile {
                value: "ñ".into(),
                size: 2
            }
        );
        let bad = dir.join("bad.txt");
        std::fs::write(&bad, [0xFF]).unwrap();
        assert!(matches!(
            read_value(&bad, false),
            Err(CommandError::BadRequest(_))
        ));
        assert!(matches!(
            read_value(&dir, true),
            Err(CommandError::BadRequest(_))
        ));
        // Past the load limit (a sparse file: nothing is written).
        let big = dir.join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(LOAD_MAX_BYTES + 1)
            .unwrap();
        assert!(matches!(
            read_value(&big, true),
            Err(CommandError::BadRequest(_))
        ));
        assert!(matches!(
            read_value(&dir.join("missing"), true),
            Err(CommandError::BadRequest(_) | CommandError::Internal(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
