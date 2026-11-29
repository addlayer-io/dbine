//! Schema sync ("Comparar esquemas") as LanceDB SQL.
//!
//! Lance changes a table in place: it adds a column (of nulls), drops one,
//! changes a column's type (casting the values) and lets a column take
//! nulls; indexes are dropped and made again. What it can't do is left as
//! it is, with a warning: a new column can't be NOT NULL (the rows already
//! there have no value), and an unenforced primary key, once set, doesn't
//! change.

use crate::ddl::{index_text, table_ddl};
use crate::types;
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{vector, DdlParts, IndexDef, Result, SyncScript, TableChange, TableSchema};

fn q(name: &str) -> String {
    quote_ident(Quote::Double, name)
}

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
                    "Se borra la tabla {} con todas sus filas y versiones.",
                    table.name
                ));
                drops.push(format!("DROP TABLE {};", q(&table.name)));
            }
            TableChange::Alter { old, new } => alter(old, new, &mut alters, &mut warnings)?,
        }
    }
    Ok(SyncScript {
        statements: [drops, alters, creates].concat(),
        warnings,
    })
}

/// The same type, written either way (`bigint` and `BIGINT`, `float[3]`
/// and `FLOAT[3]`).
fn same_type(a: &str, b: &str) -> bool {
    match (types::parse_type(a), types::parse_type(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}

fn same_index(a: &IndexDef, b: &IndexDef) -> bool {
    let kind = |i: &IndexDef| {
        i.kind
            .clone()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };
    a.columns == b.columns
        && vector::same_index(&a.vector, &b.vector)
        && (a.vector.is_some() || (kind(a) == kind(b) && a.options == b.options))
}

fn alter(
    old: &TableSchema,
    new: &TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let t = q(&new.name);
    let pk_new: Vec<String> = new
        .primary_key
        .as_ref()
        .map(|k| k.columns.clone())
        .unwrap_or_default();
    // Indexes that go away (or change) first: a column they cover may go.
    let mut index_creates = Vec::new();
    for o in &old.indexes {
        match new.indexes.iter().find(|n| n.name == o.name) {
            None => out.push(format!("DROP INDEX {} ON {t};", q(&o.name))),
            Some(n) if !same_index(o, n) => {
                out.push(format!("DROP INDEX {} ON {t};", q(&o.name)));
                index_creates.push(index_text(&new.name, n)?);
            }
            Some(_) => {}
        }
    }
    for n in &new.indexes {
        if !old.indexes.iter().any(|o| o.name == n.name) {
            index_creates.push(index_text(&new.name, n)?);
        }
    }
    for c in &old.columns {
        if !new.columns.iter().any(|n| n.name == c.name) {
            warnings.push(format!(
                "Se borra la columna {}.{} con sus valores.",
                new.name, c.name
            ));
            out.push(format!("ALTER TABLE {t} DROP COLUMN {};", q(&c.name)));
        }
    }
    for n in &new.columns {
        let ty = types::parse_type(&n.data_type)
            .map(|d| types::type_text(&d))
            .map_err(|e| dbine_driver::Error::Query(format!("{}: {e}", n.name)))?;
        match old.columns.iter().find(|o| o.name == n.name) {
            None => {
                if !n.nullable || pk_new.contains(&n.name) {
                    warnings.push(format!(
                        "{}.{}: LanceDB agrega la columna aceptando nulos (las filas que ya están no tienen valor).",
                        new.name, n.name
                    ));
                }
                out.push(format!("ALTER TABLE {t} ADD COLUMN {} {ty};", q(&n.name)));
            }
            Some(o) => {
                if !same_type(&o.data_type, &n.data_type) {
                    warnings.push(format!(
                        "{}.{}: LanceDB convierte los valores de {} a {ty}; falla si alguno no entra en el tipo nuevo.",
                        new.name, n.name, o.data_type
                    ));
                    out.push(format!(
                        "ALTER TABLE {t} ALTER COLUMN {} TYPE {ty};",
                        q(&n.name)
                    ));
                }
                if !o.nullable && n.nullable {
                    out.push(format!(
                        "ALTER TABLE {t} ALTER COLUMN {} DROP NOT NULL;",
                        q(&n.name)
                    ));
                } else if o.nullable && !n.nullable {
                    warnings.push(format!(
                        "{}.{}: LanceDB no deja de aceptar nulos en una columna que ya existe; queda aceptándolos.",
                        new.name, n.name
                    ));
                }
            }
        }
    }
    let pk_old: Vec<String> = old
        .primary_key
        .as_ref()
        .map(|k| k.columns.clone())
        .unwrap_or_default();
    if pk_old != pk_new {
        if pk_old.is_empty() && pk_new.len() == 1 {
            out.push(format!(
                "ALTER TABLE {t} SET UNENFORCED PRIMARY KEY ({});",
                q(&pk_new[0])
            ));
        } else {
            warnings.push(format!(
                "{}: LanceDB no cambia ni quita una clave primaria ya puesta, ni tiene claves de varias columnas; queda como está.",
                new.name
            ));
        }
    }
    out.extend(index_creates);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, KeyDef, VectorIndex};

    fn col(n: &str, t: &str, null: bool) -> ColumnDef {
        ColumnDef {
            name: n.into(),
            data_type: t.into(),
            nullable: null,
            ..Default::default()
        }
    }

    fn vidx(metric: &str) -> IndexDef {
        IndexDef {
            name: "v_idx".into(),
            columns: vec!["vec".into()],
            kind: Some("ivf_pq".into()),
            vector: Some(VectorIndex {
                algorithm: Some("ivf_pq".into()),
                metric: Some(metric.into()),
                params: Default::default(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn columns_change_in_place_and_indexes_are_made_again() {
        let old = TableSchema {
            name: "docs".into(),
            columns: vec![
                col("id", "BIGINT", false),
                col("n", "INT", false),
                col("gone", "VARCHAR", true),
                col("vec", "FLOAT[3]", true),
            ],
            indexes: vec![vidx("cosine")],
            ..Default::default()
        };
        let new = TableSchema {
            name: "docs".into(),
            columns: vec![
                col("id", "bigint", false),
                col("n", "BIGINT", true),
                col("vec", "float[3]", true),
                col("added", "DOUBLE", false),
            ],
            primary_key: Some(KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            indexes: vec![vidx("l2")],
            ..Default::default()
        };
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert_eq!(
            s.statements,
            [
                "DROP INDEX \"v_idx\" ON \"docs\";",
                "ALTER TABLE \"docs\" DROP COLUMN \"gone\";",
                "ALTER TABLE \"docs\" ALTER COLUMN \"n\" TYPE BIGINT;",
                "ALTER TABLE \"docs\" ALTER COLUMN \"n\" DROP NOT NULL;",
                "ALTER TABLE \"docs\" ADD COLUMN \"added\" DOUBLE;",
                "ALTER TABLE \"docs\" SET UNENFORCED PRIMARY KEY (\"id\");",
                "CREATE INDEX \"v_idx\" ON \"docs\" (\"vec\") USING IVF_PQ WITH (metric = 'l2');",
            ]
        );
        assert_eq!(s.warnings.len(), 3, "{:?}", s.warnings);
        for st in &s.statements {
            assert!(crate::stmt::parse(st).is_ok(), "{st}");
        }
    }

    #[test]
    fn creates_and_drops() {
        let t = TableSchema {
            name: "t".into(),
            columns: vec![col("id", "INT", false)],
            ..Default::default()
        };
        let s = sync_script(&[
            TableChange::Drop { table: t.clone() },
            TableChange::Create { table: t },
        ])
        .unwrap();
        assert_eq!(
            s.statements,
            [
                "DROP TABLE \"t\";",
                "CREATE TABLE \"t\" (\n    \"id\" INT NOT NULL\n);"
            ]
        );
        assert_eq!(s.warnings.len(), 1);
    }
}
