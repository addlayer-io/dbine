//! Schema sync ("Comparar esquemas") for stores, as commands.
//!
//! What Ahnlich changes in a store that exists: its predicate indexes
//! (`CREATEPREDINDEX`, `DROPPREDINDEX`) and its non-linear indexes
//! (`CREATENONLINEARALGORITHMINDEX`, `DROPNONLINEARALGORITHMINDEX`; an HNSW
//! whose settings change is dropped and made again: the entries don't
//! change). The value's fields have no schema: nothing to sync. The
//! dimension is fixed when the store is made: a change is left as it is,
//! with a warning, never by dropping data (a migration copies the entries
//! into a new store).

use crate::ddl::{plan, table_ddl};
use crate::dsl::{self, Command};
use crate::proto::algorithm::nonlinear::{
    non_linear_index::Index, NonLinearAlgorithm, NonLinearIndex,
};
use crate::proto::db::query as q;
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

fn algorithm(i: &NonLinearIndex) -> NonLinearAlgorithm {
    match i.index {
        Some(Index::Hnsw(_)) => NonLinearAlgorithm::Hnsw,
        _ => NonLinearAlgorithm::KdTree,
    }
}

fn alter(
    old: &TableSchema,
    new: &TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let (o, n) = (plan(old)?.create, plan(new)?.create);
    if o.dimension != n.dimension {
        warnings.push(format!(
            "{}: la dimensión de un almacén se fija al crearlo ({} → {}). Hay que crearlo de nuevo y volver a cargar sus entradas; se deja como está.",
            n.store, o.dimension, n.dimension
        ));
    }
    index_changes(
        Indexes {
            predicates: &o.create_predicates,
            algorithms: &o.non_linear_indices,
        },
        Indexes {
            predicates: &n.create_predicates,
            algorithms: &n.non_linear_indices,
        },
        (n.store.clone(), n.schema.clone()),
        out,
        warnings,
    );
    Ok(())
}

/// A store's indexes, as a sync compares them.
pub struct Indexes<'a> {
    pub predicates: &'a [String],
    pub algorithms: &'a [NonLinearIndex],
}

/// The commands that turn `o`'s indexes into `n`'s, in place (the same on
/// the DB and the AI proxy): predicate indexes by field, algorithm indexes
/// by algorithm, a changed one dropped and made again, said.
pub fn index_changes(
    o: Indexes<'_>,
    n: Indexes<'_>,
    (store, schema): (String, Option<String>),
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    // Predicate indexes, by field.
    let dropped: Vec<String> = o
        .predicates
        .iter()
        .filter(|p| !n.predicates.contains(p))
        .cloned()
        .collect();
    if !dropped.is_empty() {
        out.push(dsl::text_of(&Command::DropPredIndex(q::DropPredIndex {
            store: store.clone(),
            predicates: dropped,
            error_if_not_exists: false,
            schema: schema.clone(),
        })));
    }
    let added: Vec<String> = n
        .predicates
        .iter()
        .filter(|p| !o.predicates.contains(p))
        .cloned()
        .collect();
    if !added.is_empty() {
        out.push(dsl::text_of(&Command::CreatePredIndex(
            q::CreatePredIndex {
                store: store.clone(),
                predicates: added,
                schema: schema.clone(),
            },
        )));
    }
    // Non-linear indexes, by algorithm: a changed one is made again.
    let mut drop = Vec::new();
    let mut create = Vec::new();
    for oi in o.algorithms {
        match n
            .algorithms
            .iter()
            .find(|ni| algorithm(ni) == algorithm(oi))
        {
            Some(ni) if dsl::index(ni) == dsl::index(oi) => {}
            Some(ni) => {
                warnings.push(format!(
                    "{store}: el índice {} cambia ({} → {}): se borra y se crea de nuevo (las entradas no cambian; mientras se construye, las búsquedas con él no lo usan).",
                    dsl::index(oi).split(' ').next().unwrap_or_default(),
                    dsl::index(oi),
                    dsl::index(ni)
                ));
                drop.push(algorithm(oi) as i32);
                create.push(*ni);
            }
            None => drop.push(algorithm(oi) as i32),
        }
    }
    for ni in n.algorithms {
        if !o.algorithms.iter().any(|oi| algorithm(oi) == algorithm(ni)) {
            create.push(*ni);
        }
    }
    if !drop.is_empty() {
        out.push(dsl::text_of(&Command::DropNonLinearAlgorithmIndex(
            q::DropNonLinearAlgorithmIndex {
                store: store.clone(),
                non_linear_indices: drop,
                error_if_not_exists: false,
                schema: schema.clone(),
            },
        )));
    }
    if !create.is_empty() {
        create.sort_by_key(|i| algorithm(i) == NonLinearAlgorithm::Hnsw);
        out.push(dsl::text_of(&Command::CreateNonLinearAlgorithmIndex(
            q::CreateNonLinearAlgorithmIndex {
                store,
                non_linear_indices: create,
                schema,
            },
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::vector::VectorIndex;
    use dbine_driver::{kinds, ColumnDef, IndexDef};

    fn table(dims: u32, predicates: &[&str], vector: &[(&str, Option<&str>, &str)]) -> TableSchema {
        let mut indexes: Vec<IndexDef> = predicates
            .iter()
            .map(|p| IndexDef {
                name: p.to_string(),
                columns: vec![p.to_string()],
                ..Default::default()
            })
            .collect();
        for (alg, m, ef) in vector {
            indexes.push(IndexDef {
                name: alg.to_string(),
                columns: vec!["key".into()],
                vector: Some(VectorIndex {
                    algorithm: Some(alg.to_string()),
                    metric: m.map(str::to_string),
                    params: [("ef_construction".to_string(), ef.to_string())]
                        .into_iter()
                        .collect(),
                }),
                ..Default::default()
            });
        }
        TableSchema {
            kind: kinds::COLLECTION.into(),
            schema: Some("s".into()),
            name: "docs".into(),
            columns: vec![ColumnDef {
                name: "key".into(),
                data_type: format!("vector({dims})"),
                ..Default::default()
            }],
            indexes,
            ..Default::default()
        }
    }

    #[test]
    fn indexes_change_in_place_the_dimension_doesn_t() {
        let old = table(
            3,
            &["a", "b"],
            &[("kdtree", None, "100"), ("hnsw", Some("cosine"), "100")],
        );
        let new = table(4, &["b", "c"], &[("hnsw", Some("cosine"), "200")]);
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert_eq!(
            s.statements,
            [
                "DROPPREDINDEX IF EXISTS (a) IN docs SCHEMA s",
                "CREATEPREDINDEX (c) IN docs SCHEMA s",
                "DROPNONLINEARALGORITHMINDEX IF EXISTS (kdtree, hnsw) IN docs SCHEMA s",
                "CREATENONLINEARALGORITHMINDEX (hnsw {distance: cosine, ef_construction: 200}) IN docs SCHEMA s",
            ]
        );
        assert_eq!(s.warnings.len(), 2);
        assert!(s.warnings[0].contains("dimensión"), "{}", s.warnings[0]);
        assert!(
            s.warnings[1].contains("se borra y se crea de nuevo"),
            "{}",
            s.warnings[1]
        );
        // The same store: nothing.
        let same = table(3, &["a"], &[("kdtree", None, "100")]);
        let s = sync_script(&[TableChange::Alter {
            old: same.clone(),
            new: same,
        }])
        .unwrap();
        assert!(s.statements.is_empty() && s.warnings.is_empty());
    }

    #[test]
    fn stores_made_and_dropped() {
        let t = table(3, &["a"], &[]);
        let s = sync_script(&[
            TableChange::Drop { table: t.clone() },
            TableChange::Create { table: t },
        ])
        .unwrap();
        assert_eq!(s.statements[0], "DROPSTORE docs SCHEMA s");
        assert!(
            s.statements[1].ends_with("CREATESTORE docs DIMENSION 3 PREDICATES (a) SCHEMA s"),
            "{}",
            s.statements[1]
        );
        assert!(s.warnings[0].contains("todas sus entradas"));
    }
}
