//! The connection form and what it points at: one index file, or a folder
//! whose index files (`.faiss`, `.index`) are the tree.

use dbine_driver::{ConnectionConfig, Error, Field, Result};
use std::path::PathBuf;

/// The extensions of the files a folder lists as indexes.
pub const EXTENSIONS: &[&str] = &["faiss", "index"];

pub fn fields() -> Vec<Field> {
    vec![
        // The picker chooses a folder; one index file is typed.
        Field::file("Carpeta o archivo del índice")
            .directory()
            .placeholder("/ruta/a/mis-indices o /ruta/a/docs.faiss")
            .help("Una carpeta con índices de Faiss (archivos .faiss o .index, cada uno un índice del árbol) o la ruta de un solo índice. Los campos de cada vector, si los hay, van en un archivo .jsonl o .json con el mismo nombre al lado."),
        Field::read_only(),
    ]
}

/// The path the form gives, `~` expanded.
pub fn path(cfg: &ConnectionConfig) -> Result<PathBuf> {
    let raw = cfg.host.trim();
    if raw.is_empty() {
        return Err(Error::Connect(
            "Falta la carpeta o el archivo del índice.".into(),
        ));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return Ok(PathBuf::from(home).join(rest));
        }
    }
    Ok(PathBuf::from(raw))
}
