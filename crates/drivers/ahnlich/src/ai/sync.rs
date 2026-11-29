//! Schema sync ("Comparar esquemas") for the AI proxy's stores, as commands.
//!
//! What the proxy changes in a store that exists: its predicate indexes and
//! its algorithm indexes (the store's `algorithm_indexes` option), in place,
//! as the DB does ([`crate::sync::index_changes`]). Its models and whether
//! it keeps its inputs (`STOREORIGINAL`) are fixed when it's made: a change
//! is left as it is, with a warning, never by dropping its entries (a
//! migration copies them into a new store).

use super::adsl;
use super::edit::{plan, table_ddl};
use crate::sync::{index_changes, Indexes};
use dbine_driver::{DdlParts, Result, SyncScript, TableChange, TableSchema};

pub fn sync_script(changes: &[TableChange]) -> Result<SyncScript> {
    let (mut drops, mut alters, mut creates, mut warnings) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for ch in changes {
        match ch {
            TableChange::Create { table } => creates.push(table_ddl(
                table,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )?),
            TableChange::Drop { table } => {
                warnings.push(format!(
                    "Se borra el almacén {} con todas sus entradas.",
                    table.name
                ));
                drops.push(table_ddl(
                    table,
                    DdlParts {
                        drop: true,
                        ..Default::default()
                    },
                )?);
            }
            TableChange::Alter { old, new } => alter(old, new, &mut alters, &mut warnings)?,
        }
    }
    Ok(SyncScript {
        statements: [drops, alters, creates].concat(),
        warnings,
    })
}

fn alter(
    old: &TableSchema,
    new: &TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let (o, n) = (plan(old)?, plan(new)?);
    // Each warning a whole sentence (the UI translates whole messages).
    let store = &n.store;
    if o.query_model != n.query_model {
        let (a, b) = (
            adsl::model_name(o.query_model),
            adsl::model_name(n.query_model),
        );
        warnings.push(format!(
            "{store}: el modelo de consulta ({a} → {b}) se fija al crearlo. Hay que crear el almacén de nuevo y volver a cargar sus entradas; se deja como está."
        ));
    }
    if o.index_model != n.index_model {
        let (a, b) = (
            adsl::model_name(o.index_model),
            adsl::model_name(n.index_model),
        );
        warnings.push(format!(
            "{store}: el modelo de índice ({a} → {b}) se fija al crearlo. Hay que crear el almacén de nuevo y volver a cargar sus entradas; se deja como está."
        ));
    }
    match (o.store_original, n.store_original) {
        (true, false) => warnings.push(format!(
            "{store}: guarda sus entradas originales (STOREORIGINAL), y eso se fija al crearlo. Hay que crear el almacén de nuevo, sin STOREORIGINAL, y volver a cargar sus entradas; se deja como está."
        )),
        (false, true) => warnings.push(format!(
            "{store}: no guarda sus entradas originales (se creó sin STOREORIGINAL), y eso se fija al crearlo. Hay que crear el almacén de nuevo, con STOREORIGINAL, y volver a cargar sus entradas; se deja como está."
        )),
        _ => {}
    }
    index_changes(
        Indexes {
            predicates: &o.predicates,
            algorithms: &o.non_linear_indices,
        },
        Indexes {
            predicates: &n.predicates,
            algorithms: &n.non_linear_indices,
        },
        (n.store.clone(), n.schema.clone()),
        out,
        warnings,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::edit::{ALGORITHM_INDEXES, INDEX_MODEL, QUERY_MODEL, STORE_ORIGINAL};
    use dbine_driver::{kinds, ColumnDef, IndexDef, TableSchema};

    fn store(preds: &[&str], algorithms: &str, model: &str, original: bool) -> TableSchema {
        let mut t = TableSchema {
            kind: kinds::COLLECTION.into(),
            schema: Some("public".into()),
            name: "docs".into(),
            columns: vec![ColumnDef {
                name: "key".into(),
                data_type: "string".into(),
                ..Default::default()
            }],
            indexes: preds
                .iter()
                .map(|p| IndexDef {
                    name: p.to_string(),
                    columns: vec![p.to_string()],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        t.options.insert(QUERY_MODEL.into(), model.into());
        t.options.insert(INDEX_MODEL.into(), model.into());
        t.options
            .insert(STORE_ORIGINAL.into(), original.to_string());
        if !algorithms.is_empty() {
            t.options
                .insert(ALGORITHM_INDEXES.into(), algorithms.into());
        }
        t
    }

    #[test]
    fn indexes_change_in_place_models_are_a_warning() {
        let old = store(&["lang", "autor"], "kdtree, hnsw", "all-minilm-l6-v2", true);
        let new = store(
            &["lang", "tema"],
            "hnsw {distance: cosine}",
            "all-minilm-l6-v2",
            true,
        );
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert_eq!(
            s.statements,
            [
                "DROPPREDINDEX IF EXISTS (autor) IN docs",
                "CREATEPREDINDEX (tema) IN docs",
                "DROPNONLINEARALGORITHMINDEX IF EXISTS (kdtree, hnsw) IN docs",
                "CREATENONLINEARALGORITHMINDEX (hnsw {distance: cosine}) IN docs",
            ]
        );
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
        assert!(s.warnings[0].contains("hnsw"), "{:?}", s.warnings);
        // The models and keeping the inputs are fixed when the store is made.
        let old = store(&[], "", "all-minilm-l6-v2", true);
        let new = store(&[], "", "bge-base-en-v1.5", false);
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert!(s.statements.is_empty(), "{:?}", s.statements);
        // Both models, and the inputs, each a whole sentence.
        let fixed = "se fija al crearlo. Hay que crear el almacén de nuevo y volver a cargar sus entradas; se deja como está.";
        assert_eq!(
            s.warnings,
            [
                format!("docs: el modelo de consulta (all-minilm-l6-v2 → bge-base-en-v1.5) {fixed}"),
                format!("docs: el modelo de índice (all-minilm-l6-v2 → bge-base-en-v1.5) {fixed}"),
                "docs: guarda sus entradas originales (STOREORIGINAL), y eso se fija al crearlo. Hay que crear el almacén de nuevo, sin STOREORIGINAL, y volver a cargar sus entradas; se deja como está.".to_string(),
            ]
        );
        let s = sync_script(&[TableChange::Alter {
            old: store(&[], "", "all-minilm-l6-v2", false),
            new: store(&[], "", "all-minilm-l6-v2", true),
        }])
        .unwrap();
        assert_eq!(
            s.warnings,
            ["docs: no guarda sus entradas originales (se creó sin STOREORIGINAL), y eso se fija al crearlo. Hay que crear el almacén de nuevo, con STOREORIGINAL, y volver a cargar sus entradas; se deja como está."]
        );
        // Create and drop.
        let t = store(&["lang"], "kdtree", "all-minilm-l6-v2", true);
        let s = sync_script(&[
            TableChange::Create { table: t.clone() },
            TableChange::Drop { table: t },
        ])
        .unwrap();
        assert_eq!(
            s.statements,
            [
                "DROPSTORE docs",
                "CREATESTORE docs QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang) NONLINEARALGORITHMINDEX (kdtree) STOREORIGINAL",
            ]
        );
        assert!(s.warnings[0].contains("docs"));
    }
}
