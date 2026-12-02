//! Schema sync ("Comparar esquemas") for labels, as native requests.
//!
//! A label's schema is its indexes (see `ddl`): the sync creates the ones
//! that are new, drops the ones that are gone, and drops and makes again
//! one whose settings changed (HelixDB keeps one index per family, label
//! and property, and a definition can't change in place). Each drop and
//! each create is its own request: HelixDB answers `index_busy` to a
//! create in the same request as the drop of that index.
//!
//! Properties aren't declared, so a column added or removed changes
//! nothing on the server, except a vector column, which gets its index.

use crate::ddl::{self, same_slot};
use crate::native::Entity;
use dbine_driver::{DdlParts, Result, SyncScript, TableChange};

/// Whether a script has anything to run (and isn't only comments).
fn runnable(text: &str) -> bool {
    crate::console::parse_located(text).is_ok_and(|u| !u.is_empty())
}

pub fn sync_script(changes: &[TableChange]) -> Result<SyncScript> {
    let (mut drops, mut creates, mut warnings) = (Vec::new(), Vec::new(), Vec::new());
    for ch in changes {
        match ch {
            TableChange::Create { table } => {
                let text = ddl::table_ddl(
                    table,
                    DdlParts {
                        create: true,
                        indexes: true,
                        ..Default::default()
                    },
                )?;
                if runnable(&text) {
                    creates.push(text);
                }
            }
            TableChange::Drop { table } => {
                let entity = Entity::of_kind(&table.kind);
                warnings.push(match entity {
                    Entity::Node => format!(
                        "Se borran los nodos de la etiqueta {}, con sus aristas, y sus índices.",
                        table.name
                    ),
                    Entity::Edge => format!(
                        "Se borran las aristas de la etiqueta {} y sus índices.",
                        table.name
                    ),
                });
                let (indexes, _) = ddl::indexes_of(table)?;
                drops.push(ddl::drop_elements(entity, &table.name));
                drops.extend(indexes.iter().map(ddl::drop_request));
            }
            TableChange::Alter { old, new } => {
                let (before, _) = ddl::indexes_of(old)?;
                let (after, notes) = ddl::indexes_of(new)?;
                warnings.extend(notes);
                let mut make = Vec::new();
                for o in &before {
                    match after.iter().find(|n| same_slot(o, n)) {
                        None => drops.push(ddl::drop_request(o)),
                        Some(n) if n != o => {
                            warnings.push(format!(
                                "El índice {} cambia: HelixDB lo borra y lo construye de nuevo con los elementos que ya tiene.",
                                o.name()
                            ));
                            drops.push(ddl::drop_request(o));
                            make.push(n.clone());
                        }
                        Some(_) => {}
                    }
                }
                make.extend(
                    after
                        .iter()
                        .filter(|n| !before.iter().any(|o| same_slot(o, n)))
                        .cloned(),
                );
                if !make.is_empty() {
                    creates.push(ddl::create_request(&make, false));
                }
            }
        }
    }
    Ok(SyncScript {
        statements: [drops, creates].concat(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, IndexDef, TableSchema, VectorIndex};

    fn table(columns: &[(&str, &str)], indexes: Vec<IndexDef>) -> TableSchema {
        TableSchema {
            kind: crate::LABEL.into(),
            name: "Doc".into(),
            columns: columns
                .iter()
                .map(|(n, t)| ColumnDef {
                    name: n.to_string(),
                    data_type: t.to_string(),
                    ..Default::default()
                })
                .collect(),
            indexes,
            ..Default::default()
        }
    }

    fn vix(column: &str, metric: &str) -> IndexDef {
        IndexDef {
            name: format!("node_vector:Doc:{column}"),
            columns: vec![column.into()],
            vector: Some(VectorIndex {
                algorithm: Some("hnsw".into()),
                metric: Some(metric.into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn eq(column: &str, unique: bool) -> IndexDef {
        IndexDef {
            name: format!("node_eq:Doc:{column}"),
            columns: vec![column.into()],
            unique,
            kind: Some("equality".into()),
            ..Default::default()
        }
    }

    #[test]
    fn creates_and_drops_labels() {
        let t = table(&[("emb", "vector(3)")], vec![vix("emb", "cosine")]);
        let s = sync_script(&[TableChange::Create { table: t.clone() }]).unwrap();
        assert_eq!(s.statements.len(), 1);
        assert!(s.statements[0].contains(r#""create_index""#));
        let s = sync_script(&[TableChange::Drop { table: t }]).unwrap();
        // The elements, then the index.
        assert_eq!(s.statements.len(), 2);
        assert_eq!(s.warnings.len(), 1);
    }

    #[test]
    fn index_changes() {
        let old = table(
            &[("emb", "vector(3)"), ("title", "string"), ("n", "integer")],
            vec![vix("emb", "cosine"), eq("title", false), eq("n", false)],
        );
        let new = table(
            &[
                ("emb", "vector(3)"),
                ("title", "string"),
                ("n", "integer"),
                ("img", "vector(2)"),
            ],
            vec![vix("emb", "l2"), eq("title", true)],
        );
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        let joined = s.statements.join("\n---\n");
        // n's index dropped; emb's and title's dropped and made again; img's
        // made (a vector without an index gets one).
        let drops = s
            .statements
            .iter()
            .filter(|x| x.contains(r#""drop_index""#))
            .count();
        let creates = s
            .statements
            .iter()
            .filter(|x| x.contains(r#""create_index""#))
            .count();
        assert_eq!(drops, 3, "{joined}");
        assert_eq!(creates, 1, "{joined}");
        let create = s
            .statements
            .iter()
            .find(|x| x.contains("create_index"))
            .unwrap();
        assert_eq!(create.matches(r#""create_index""#).count(), 3, "{create}");
        // Drops come before the creates.
        let last_drop = s
            .statements
            .iter()
            .rposition(|x| x.contains("drop_index"))
            .unwrap();
        let first_create = s
            .statements
            .iter()
            .position(|x| x.contains("create_index"))
            .unwrap();
        assert!(last_drop < first_create);
        assert!(s.warnings.len() >= 2, "{:?}", s.warnings);
    }

    #[test]
    fn nothing_to_do() {
        let t = table(&[("emb", "vector(3)")], vec![vix("emb", "cosine")]);
        let s = sync_script(&[TableChange::Alter {
            old: t.clone(),
            new: t,
        }])
        .unwrap();
        assert!(s.statements.is_empty(), "{:?}", s.statements);
    }
}
