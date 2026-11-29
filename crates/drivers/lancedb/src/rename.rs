//! "Renombrar…" in console syntax: a column with `ALTER TABLE … RENAME
//! COLUMN`, everywhere; a table with `ALTER TABLE … RENAME TO`, which only
//! LanceDB Cloud and Enterprise do (in a folder or a bucket the console
//! refuses it and says how to copy the table instead). Indexes have no
//! rename in LanceDB. Nothing names a table or a column in code (no views,
//! no routines), so there's nothing to rewrite around it.

use dbine_driver::rename::{Fold, ReferenceStyle, RenameRequest, RenameSpec, RenameTarget};
use dbine_driver::{kinds, Error, Result, SyncScript};

pub const NOTE: &str = "LanceDB renombra columnas en una carpeta, un bucket, LanceDB Cloud y Enterprise; las tablas, solo en LanceDB Cloud y Enterprise. Ningún objeto de la base las nombra: no hay nada que reescribir, pero los programas que usan el nombre viejo dejan de encontrarlas.";

pub fn spec() -> RenameSpec {
    RenameSpec {
        kinds: vec![kinds::TABLE.into()],
        columns: true,
        indexes: false,
        constraints: false,
        schemas: false,
        tracked: Vec::new(),
        references: ReferenceStyle::None,
        fold: Fold::None,
        transactional: false,
        note: Some(NOTE.into()),
        ..Default::default()
    }
}

fn q(name: &str) -> String {
    dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, name)
}

pub fn script(req: &RenameRequest) -> Result<SyncScript> {
    let new = req.new_name.as_str();
    if new.trim().is_empty() {
        return Err(Error::Query("Falta el nombre nuevo.".into()));
    }
    match &req.target {
        RenameTarget::Column { table, column } => Ok(SyncScript {
            statements: vec![format!(
                "ALTER TABLE {} RENAME COLUMN {} TO {}",
                q(&table.name),
                q(column),
                q(new)
            )],
            warnings: vec![format!(
                "Las consultas y los programas que leen «{column}» de «{}» dejan de encontrarla.",
                table.name
            )],
        }),
        RenameTarget::Object { object, .. } if object.kind == kinds::TABLE => Ok(SyncScript {
            statements: vec![format!("ALTER TABLE {} RENAME TO {}", q(&object.name), q(new))],
            warnings: vec![
                "Solo LanceDB Cloud y Enterprise renombran tablas: en una carpeta o un bucket, LanceDB lo rechaza.".into(),
                format!(
                    "Los programas que usan «{}» dejan de encontrar la tabla hasta que usen «{new}».",
                    object.name
                ),
            ],
        }),
        RenameTarget::Index { .. } => Err(Error::Unsupported(
            "LanceDB no renombra índices: se borra (DROP INDEX … ON …) y se crea con el nombre nuevo.".into(),
        )),
        _ => Err(Error::Unsupported(
            "LanceDB renombra tablas y columnas, nada más.".into(),
        )),
    }
}
