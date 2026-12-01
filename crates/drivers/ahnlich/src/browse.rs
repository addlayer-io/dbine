//! The data grid's column filters and sort on the browse command
//! (`LISTSTOREENTRIES <store> LIMIT n`, and a `GETPRED` or `GETSIMN`).
//!
//! - **Filters** become the command's `WHERE`, every column's condition
//!   joined with `AND` (and with a condition the command had): `=` and `!=`,
//!   `IN` and `NOT IN` on a value's field. Ahnlich's values are text, so a
//!   number or a boolean is compared as its text. A field that's missing
//!   satisfies `!=` and `NOT IN`, as the server decides. Ahnlich can't ask
//!   whether an entry has a field, compare greater or smaller, or find a
//!   piece of a text, so those filters, and SQL ones, are refused with the
//!   reason (the grid filters the rows it loaded). The key is a vector:
//!   it's found by `GETKEY` or by similarity, never by a condition.
//! - **Sort**: Ahnlich returns entries in its own order (`LISTSTOREENTRIES`
//!   pages by an internal id, `GETSIMN` by similarity); it has no other, so
//!   the grid sorts the rows it loaded.

use crate::dsl::{self, Command};
use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};
use crate::proto::predicates::{
    predicate::Kind as Pk, Equals, In, NotEquals, NotIn, PredicateCondition,
};
use crate::rows;
use dbine_driver::{ColumnFilter, Error, FilterOp, Result, SortKey};
use serde_json::Value;

/// A filter value as Ahnlich's text.
fn value_of(v: &Value) -> MetadataValue {
    let text = match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    MetadataValue {
        value: Some(Mv::RawString(text)),
    }
}

fn first(f: &ColumnFilter) -> Result<&Value> {
    f.values
        .first()
        .ok_or_else(|| Error::Query(format!("el filtro de «{}» necesita un valor", f.column)))
}

fn values(f: &ColumnFilter) -> Result<Vec<MetadataValue>> {
    if f.values.is_empty() {
        return Err(Error::Query(format!(
            "el filtro de «{}» necesita al menos un valor",
            f.column
        )));
    }
    Ok(f.values.iter().map(value_of).collect())
}

/// A filter Ahnlich can't run, said in one whole sentence (the grid
/// applies it instead).
fn refused(message: &'static str) -> Error {
    Error::Unsupported(message.into())
}

/// One column's filter as a condition; `None`: no condition (every entry
/// passes).
fn condition(f: &ColumnFilter) -> Result<Option<PredicateCondition>> {
    if f.column == rows::KEY {
        return match f.op {
            // Every entry has its key.
            FilterOp::NotNull => Ok(None),
            _ => Err(refused(
                "Ahnlich no compara el vector de una entrada en una condición (se busca con GETKEY o por similitud con GETSIMN): el filtro se aplica en la grilla",
            )),
        };
    }
    if f.column == rows::SIMILARITY {
        return Err(refused(
            "la similitud la calcula cada búsqueda, no es un campo de la entrada: el filtro se aplica en la grilla",
        ));
    }
    let key = rows::key_of(&f.column).to_string();
    let p = match f.op {
        FilterOp::Eq => Pk::Equals(Equals {
            key,
            value: Some(value_of(first(f)?)),
        }),
        FilterOp::Ne => Pk::NotEquals(NotEquals {
            key,
            value: Some(value_of(first(f)?)),
        }),
        FilterOp::In => Pk::In(In {
            key,
            values: values(f)?,
        }),
        FilterOp::NotIn => Pk::NotIn(NotIn {
            key,
            values: values(f)?,
        }),
        FilterOp::IsEmpty => Pk::Equals(Equals {
            key,
            value: Some(value_of(&Value::String(String::new()))),
        }),
        FilterOp::IsTrue => Pk::Equals(Equals {
            key,
            value: Some(value_of(&Value::String("true".into()))),
        }),
        FilterOp::IsFalse => Pk::Equals(Equals {
            key,
            value: Some(value_of(&Value::String("false".into()))),
        }),
        FilterOp::IsNull
        | FilterOp::NotNull
        | FilterOp::NotEmpty
        | FilterOp::TrueOrNull
        | FilterOp::FalseOrNull => {
            return Err(refused(
                "Ahnlich no pregunta si una entrada tiene un campo, solo compara su valor: el filtro se aplica en la grilla",
            ))
        }
        FilterOp::Gt | FilterOp::Ge | FilterOp::Lt | FilterOp::Le => {
            return Err(refused(
                "Ahnlich compara los valores enteros, sin mayor ni menor (sus valores son texto): el filtro se aplica en la grilla",
            ))
        }
        FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith => {
            return Err(refused(
                "Ahnlich compara los valores enteros, no busca un texto dentro de otro: el filtro se aplica en la grilla",
            ))
        }
        FilterOp::Sql | FilterOp::SqlRight => {
            return Err(refused("Ahnlich no toma condiciones SQL: el filtro se aplica en la grilla"))
        }
    };
    Ok(Some(dsl::predicate(p)))
}

/// The browse command with the grid's filters as its `WHERE` (joined with
/// a condition it already had).
pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let mut cmd = dsl::parse(browse.trim()).map_err(|_| {
        Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
    })?;
    let slot = match &mut cmd {
        Command::ListStoreEntries(r) => &mut r.condition,
        Command::GetPred(r) => &mut r.condition,
        Command::GetSimN(r) => &mut r.condition,
        _ => {
            return Err(Error::Unsupported(
                "solo LISTSTOREENTRIES, GETPRED y GETSIMN toman condiciones: el filtro se aplica en la grilla".into(),
            ))
        }
    };
    let mut all: Vec<PredicateCondition> = slot.take().into_iter().collect();
    for f in filters {
        all.extend(condition(f)?);
    }
    *slot = dsl::all_of(all);
    Ok(dsl::text_of(&cmd))
}

/// The filters as one condition (`None` without any), for a command
/// written whole (the vector search's `GETSIMN`).
pub fn where_of(filters: &[ColumnFilter]) -> Result<Option<PredicateCondition>> {
    let mut all = Vec::new();
    for f in filters {
        all.extend(condition(f)?);
    }
    Ok(dsl::all_of(all))
}

/// Ahnlich has no order but its own.
pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(query.to_string());
    }
    Err(Error::Unsupported(
        "Ahnlich devuelve las entradas en su propio orden (por similitud en GETSIMN) y no ordena por un campo: se ordenan las filas cargadas".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn f(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    #[test]
    fn filters_are_the_where_of_the_browse() {
        let browse = "LISTSTOREENTRIES docs LIMIT 200";
        assert_eq!(filtered_browse(browse, &[]).unwrap(), browse);
        let text = filtered_browse(
            browse,
            &[
                f("lang", FilterOp::Eq, vec![json!("es")]),
                f("n", FilterOp::Ne, vec![json!(3)]),
                f("tag", FilterOp::In, vec![json!("a, b"), json!(true)]),
                f("metadata.key", FilterOp::NotIn, vec![json!("x")]),
                f("key", FilterOp::NotNull, vec![]),
            ],
        )
        .unwrap();
        assert_eq!(
            text,
            r#"LISTSTOREENTRIES docs LIMIT 200 WHERE ((lang = es) AND (n != 3) AND (tag IN ("a, b", true)) AND (key NOT IN (x)))"#
        );
        // It reads back, in its schema too, joined with what it had.
        assert!(
            matches!(dsl::parse(&text).unwrap(), Command::ListStoreEntries(r) if r.condition.is_some())
        );
        let text = filtered_browse(
            "LISTSTOREENTRIES docs LIMIT 5 WHERE (a = b) SCHEMA s",
            &[f("c", FilterOp::IsTrue, vec![])],
        )
        .unwrap();
        assert_eq!(
            text,
            "LISTSTOREENTRIES docs LIMIT 5 WHERE ((a = b) AND (c = true)) SCHEMA s"
        );
        // A search keeps its own order and takes the filter too.
        let text = filtered_browse(
            "GETSIMN 3 WITH [1, 2] USING cosinesimilarity IN docs",
            &[f("lang", FilterOp::Eq, vec![json!("es")])],
        )
        .unwrap();
        assert_eq!(
            text,
            "GETSIMN 3 WITH [1, 2] USING cosinesimilarity IN docs WHERE (lang = es)"
        );
        let text = filtered_browse(
            "LISTSTOREENTRIES d LIMIT 1",
            &[f("e", FilterOp::IsEmpty, vec![])],
        )
        .unwrap();
        assert_eq!(text, r#"LISTSTOREENTRIES d LIMIT 1 WHERE (e = "")"#);
    }

    #[test]
    fn what_ahnlich_can_t_filter_says_why() {
        let browse = "LISTSTOREENTRIES docs LIMIT 200";
        for (filter, says) in [
            (f("key", FilterOp::Eq, vec![json!("[1,2]")]), "GETKEY"),
            (f("similarity", FilterOp::Gt, vec![json!(0.5)]), "similitud"),
            (f("n", FilterOp::Gt, vec![json!(1)]), "mayor"),
            (f("t", FilterOp::Contains, vec![json!("x")]), "dentro"),
            (f("t", FilterOp::IsNull, vec![]), "tiene un campo"),
            (f("t", FilterOp::Sql, vec![]), "SQL"),
        ] {
            match filtered_browse(browse, &[filter]) {
                Err(Error::Unsupported(m)) => assert!(m.contains(says), "{m}"),
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(
            filtered_browse("LISTSTORES", &[f("a", FilterOp::Eq, vec![json!(1)])]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            filtered_browse(browse, &[f("a", FilterOp::In, vec![])]),
            Err(Error::Query(_))
        ));
    }

    #[test]
    fn the_order_is_ahnlich_s_own() {
        assert_eq!(
            sorted_browse("LISTSTOREENTRIES d LIMIT 1", &[]).unwrap(),
            "LISTSTOREENTRIES d LIMIT 1"
        );
        let e = sorted_browse(
            "LISTSTOREENTRIES d LIMIT 1",
            &[SortKey {
                column: "title".into(),
                descending: false,
            }],
        );
        assert!(matches!(e, Err(Error::Unsupported(m)) if m.contains("propio orden")));
    }
}
