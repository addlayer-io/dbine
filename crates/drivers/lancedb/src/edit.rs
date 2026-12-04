//! The grid's edits as LanceDB SQL: `INSERT … VALUES`, `UPDATE … SET … WHERE`
//! and `DELETE … WHERE` by key, with each value written as the literal its
//! column takes. A vector is an array literal (`[0.1, 0.2]`), which LanceDB
//! casts to the column's fixed-size list; a binary is `X'…'`; a struct is
//! `named_struct(…)`.

use crate::types;
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{ObjectRef, ResultColumn, RowChange};
use lancedb::arrow::arrow_schema::DataType;
use serde_json::Value;

fn q(name: &str) -> String {
    quote_ident(Quote::Double, name)
}

fn string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// A number as a float literal (`1.0`, `2.5e-7`).
fn float(n: f64) -> String {
    let s = format!("{n:?}");
    if s.contains(['.', 'e', 'E']) || s.contains("inf") || s.contains("NaN") {
        s
    } else {
        format!("{s}.0")
    }
}

/// The type a column's type text names, when it reads as one.
fn type_of(c: Option<&ResultColumn>) -> Option<DataType> {
    c.and_then(|c| types::parse_type(&c.type_name).ok())
}

/// `v` as a LanceDB SQL literal for a column of type `t` (`None`: unknown).
pub fn literal(v: &Value, t: Option<&DataType>) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => (if *b { "TRUE" } else { "FALSE" }).into(),
        Value::Number(n) => match t {
            Some(DataType::Float16 | DataType::Float32 | DataType::Float64) => {
                n.as_f64().map(float).unwrap_or_else(|| n.to_string())
            }
            _ => n.to_string(),
        },
        Value::String(s) => match t {
            Some(DataType::Binary | DataType::LargeBinary | DataType::FixedSizeBinary(_)) => {
                match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    Some(hex) if hex.chars().all(|c| c.is_ascii_hexdigit()) => {
                        format!("X'{hex}'")
                    }
                    _ => string(s),
                }
            }
            // A vector or list cell as the grid holds it: its JSON text.
            Some(DataType::FixedSizeList(..) | DataType::List(_) | DataType::LargeList(_))
                if s.trim_start().starts_with('[') =>
            {
                match serde_json::from_str::<Value>(s) {
                    Ok(parsed) => literal(&parsed, t),
                    Err(_) => string(s),
                }
            }
            Some(DataType::Struct(_)) if s.trim_start().starts_with('{') => {
                match serde_json::from_str::<Value>(s) {
                    Ok(parsed) => literal(&parsed, t),
                    Err(_) => string(s),
                }
            }
            _ => string(s),
        },
        Value::Array(items) => {
            let item_type = match t {
                Some(
                    DataType::FixedSizeList(f, _) | DataType::List(f) | DataType::LargeList(f),
                ) => Some(f.data_type().clone()),
                // A vector by default (the grid's vectors come as arrays).
                _ => Some(DataType::Float32),
            };
            let parts: Vec<String> = items
                .iter()
                .map(|i| literal(i, item_type.as_ref()))
                .collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(o) => {
            let fields = match t {
                Some(DataType::Struct(f)) => Some(f.clone()),
                _ => None,
            };
            let parts: Vec<String> = o
                .iter()
                .map(|(k, v)| {
                    let ft = fields
                        .as_ref()
                        .and_then(|f| f.iter().find(|x| x.name() == k))
                        .map(|f| f.data_type().clone());
                    format!("{}, {}", string(k), literal(v, ft.as_ref()))
                })
                .collect();
            format!("named_struct({})", parts.join(", "))
        }
    }
}

/// INSERT statements, 100 rows each.
pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> String {
    let name = q(&target.name);
    let cols: Vec<String> = columns.iter().map(|c| q(c)).collect();
    let col_types: Vec<Option<DataType>> = columns
        .iter()
        .map(|c| type_of(types.iter().find(|t| &t.name == c)))
        .collect();
    let head = format!("INSERT INTO {name} ({}) VALUES", cols.join(", "));
    rows.chunks(100)
        .map(|chunk| {
            let tuples: Vec<String> = chunk
                .iter()
                .map(|r| {
                    let vals: Vec<String> = r
                        .iter()
                        .enumerate()
                        .map(|(i, v)| literal(v, col_types.get(i).and_then(|t| t.as_ref())))
                        .collect();
                    format!("({})", vals.join(", "))
                })
                .collect();
            format!("{head}\n  {};", tuples.join(",\n  "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn condition(key: &[(String, Value)], types: &[ResultColumn]) -> String {
    key.iter()
        .map(|(k, v)| {
            if v.is_null() {
                format!("{} IS NULL", q(k))
            } else {
                let t = type_of(types.iter().find(|t| &t.name == k));
                format!("{} = {}", q(k), literal(v, t.as_ref()))
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// A key value of `col` as [`update_script`] writes it in its `WHERE`
/// (typed by `types`: a binary key as `X'…'`); the value viewer reads a
/// cell by it.
pub fn key_literal(types: &[ResultColumn], col: &str, v: &Value) -> String {
    let t = type_of(types.iter().find(|t| t.name == col));
    literal(v, t.as_ref())
}

/// `UPDATE … SET … WHERE <key>` per changed row.
pub fn update_script(target: &ObjectRef, changes: &[RowChange], types: &[ResultColumn]) -> String {
    let name = q(&target.name);
    changes
        .iter()
        .filter(|c| !c.set.is_empty())
        .map(|c| {
            let set: Vec<String> = c
                .set
                .iter()
                .map(|(k, v)| {
                    let t = type_of(types.iter().find(|t| &t.name == k));
                    format!("{} = {}", q(k), literal(v, t.as_ref()))
                })
                .collect();
            if c.key.is_empty() {
                format!("UPDATE {name} SET {};", set.join(", "))
            } else {
                format!(
                    "UPDATE {name} SET {} WHERE {};",
                    set.join(", "),
                    condition(&c.key, types)
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `DELETE … WHERE <key>` per row; a key without columns is skipped (it
/// would delete the whole table).
pub fn delete_script(
    target: &ObjectRef,
    keys: &[Vec<(String, Value)>],
    types: &[ResultColumn],
) -> String {
    let name = q(&target.name);
    keys.iter()
        .filter(|k| !k.is_empty())
        .map(|k| format!("DELETE FROM {name} WHERE {};", condition(k, types)))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(name: &str) -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn col(name: &str, ty: &str) -> ResultColumn {
        ResultColumn::new(name, ty)
    }

    #[test]
    fn literals_take_the_columns_type() {
        let v3 = types::parse_type("FLOAT[3]").unwrap();
        assert_eq!(
            literal(&json!([1, 2.5, -3e-7]), Some(&v3)),
            "[1.0, 2.5, -3e-7]"
        );
        assert_eq!(literal(&json!("[1,2,3]"), Some(&v3)), "[1.0, 2.0, 3.0]");
        let bits = types::parse_type("UTINYINT[2]").unwrap();
        assert_eq!(literal(&json!([1, 255]), Some(&bits)), "[1, 255]");
        assert_eq!(literal(&json!([0.5, 1]), None), "[0.5, 1.0]");
        assert_eq!(literal(&json!("it's"), None), "'it''s'");
        assert_eq!(
            literal(&json!("0x01FF"), Some(&DataType::Binary)),
            "X'01FF'"
        );
        assert_eq!(literal(&json!("0x01FF"), Some(&DataType::Utf8)), "'0x01FF'");
        assert_eq!(literal(&json!(3), Some(&DataType::Float64)), "3.0");
        assert_eq!(literal(&json!(3), Some(&DataType::Int64)), "3");
        let st = types::parse_type("STRUCT(a INT, b VARCHAR)").unwrap();
        assert_eq!(
            literal(&json!("{\"a\": 1, \"b\": \"x\"}"), Some(&st)),
            "named_struct('a', 1, 'b', 'x')"
        );
        assert_eq!(literal(&Value::Null, Some(&v3)), "NULL");
    }

    #[test]
    fn scripts_write_vectors_as_arrays() {
        let types = [col("id", "BIGINT"), col("vec", "FLOAT[2]")];
        assert_eq!(
            insert_script(
                &t("My T"),
                &["id".into(), "vec".into()],
                &types,
                &[vec![json!(1), json!([0.5, 1])], vec![json!(2), Value::Null]]
            ),
            "INSERT INTO \"My T\" (\"id\", \"vec\") VALUES\n  (1, [0.5, 1.0]),\n  (2, NULL);"
        );
        let change = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![("vec".into(), json!([1, 0]))],
            row: vec![],
            ..Default::default()
        };
        assert_eq!(
            update_script(&t("docs"), &[change], &types),
            "UPDATE \"docs\" SET \"vec\" = [1.0, 0.0] WHERE \"id\" = 1;"
        );
        assert_eq!(
            delete_script(&t("docs"), &[vec![("id".into(), json!(1))], vec![]], &types),
            "DELETE FROM \"docs\" WHERE \"id\" = 1;"
        );
    }
}
