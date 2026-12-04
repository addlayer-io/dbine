//! The grid's edits as native writes: `add_n` / `add_e` for new rows,
//! `set_property` and `remove_property` by `$id` for changes, `drop` by
//! `$id` for deletes.
//!
//! HelixDB numbers each new element itself, so an insert leaves `$id` out;
//! an edge needs `$from` and `$to`, the ids of its nodes. A label is fixed
//! at creation and an edge can't move to other nodes: changing `$label`,
//! `$from` or `$to` is refused with the way to do it.

use crate::native::{self, obj, s, Entity};
use crate::value::{self, As};
use dbine_driver::{Error, ObjectRef, Result, ResultColumn, RowChange};
use dbine_driver_elasticsearch::json::J;
use serde_json::Value;

/// Rows per insert request.
pub const INSERT_BATCH: usize = 100;
/// Ids per delete request.
pub const DELETE_BATCH: usize = 1_000;

/// How a column's cells are written, from its type.
pub fn how(name: &str, types: &[ResultColumn]) -> As {
    match types.iter().find(|t| t.name == name) {
        Some(t) if t.vector.is_some() => As::Vector,
        Some(t) if t.type_name == "string" => As::Text,
        // A date from another engine's typed cells: HelixDB's date-time.
        Some(t) if is_date_type(&t.type_name) => As::DateTime,
        _ => As::Plain,
    }
}

/// A type name that holds dates and times (`timestamp`, `datetime2`,
/// `date`, `TIMESTAMP WITH TIME ZONE`…).
pub fn is_date_type(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("timestamp") || n.starts_with("datetime") || n == "date" || n == "date_time"
}

/// An element id from a cell: a number, or its decimal text (ids past
/// 2^53 travel as text).
pub fn id_of(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn need_id(column: &str, v: &Value) -> Result<u64> {
    id_of(v).ok_or_else(|| {
        Error::Query(format!(
            "{column} tiene que ser el id de un nodo (un entero sin signo), y llegó {v}."
        ))
    })
}

/// A native write, its entries one per line.
pub fn script_text(name: &str, entries: Vec<(String, J)>) -> String {
    let returns = J::Arr(entries.iter().map(|(n, _)| s(n)).collect());
    let lines: Vec<String> = entries
        .iter()
        .map(|(n, root)| obj([("query", obj([("name", s(n)), ("root", root.clone())]))]).compact())
        .collect();
    format!(
        "POST /v2/query\n{{\"request_type\":\"write\",\"query_name\":{},\"query\":{{\"write\":{{\"entries\":[\n{}\n],\"returns\":{}}}}}}}",
        s(name).compact(),
        lines.join(",\n"),
        returns.compact()
    )
}

/// The properties of a new element: every column but the system names,
/// nulls left out.
fn properties(columns: &[String], types: &[ResultColumn], row: &[Value]) -> Result<J> {
    let mut out = Vec::new();
    for (c, v) in columns.iter().zip(row) {
        if c.starts_with('$') || v.is_null() {
            continue;
        }
        out.push(J::Arr(vec![s(c), value::input(v, how(c, types))?]));
    }
    Ok(J::Arr(out))
}

fn cell<'a>(columns: &[String], row: &'a [Value], name: &str) -> Option<&'a Value> {
    columns
        .iter()
        .position(|c| c == name)
        .and_then(|i| row.get(i))
        .filter(|v| !v.is_null())
}

pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let entity = Entity::of_kind(&target.kind);
    let mut scripts = Vec::new();
    for (b, batch) in rows.chunks(INSERT_BATCH).enumerate() {
        let mut entries = Vec::new();
        for (i, row) in batch.iter().enumerate() {
            let n = b * INSERT_BATCH + i + 1;
            let props = properties(columns, types, row)?;
            let root = match entity {
                Entity::Node => obj([(
                    "add_n",
                    obj([("label", s(&target.name)), ("properties", props)]),
                )]),
                Entity::Edge => {
                    let (Some(from), Some(to)) =
                        (cell(columns, row, "$from"), cell(columns, row, "$to"))
                    else {
                        return Err(Error::Query(
                            "Una arista nueva necesita $from y $to: los ids de los nodos que une."
                                .into(),
                        ));
                    };
                    let (from, to) = (need_id("$from", from)?, need_id("$to", to)?);
                    obj([(
                        "add_e",
                        obj([
                            ("input", native::by_ids(Entity::Node, &[from])),
                            ("label", s(&target.name)),
                            ("to", obj([("ids", J::Arr(vec![native::n(to)]))])),
                            ("properties", props),
                        ]),
                    )])
                }
            };
            let prefix = if entity == Entity::Node { "n" } else { "e" };
            entries.push((format!("{prefix}{n}"), root));
        }
        scripts.push(script_text("dbine_insert", entries));
    }
    Ok(scripts.join("\n\n"))
}

/// The `$id` of a changed or deleted row's key.
fn key_id(key: &[(String, Value)]) -> Result<u64> {
    let v = key
        .iter()
        .find(|(k, _)| k == "$id")
        .map(|(_, v)| v)
        .ok_or_else(|| {
            Error::Query(
                "HelixDB identifica cada nodo y cada arista por su $id, y la fila no lo trae: agregá la columna $id a la consulta."
                    .into(),
            )
        })?;
    need_id("$id", v)
}

pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let entity = Entity::of_kind(&target.kind);
    let mut entries = Vec::new();
    for (i, change) in changes.iter().enumerate() {
        let id = key_id(&change.key)?;
        let mut node = native::by_ids(entity, &[id]);
        for (column, v) in &change.set {
            match column.as_str() {
                "$id" => {
                    return Err(Error::Query(
                        "HelixDB numera cada elemento y su $id no cambia: insertá uno nuevo y borrá el original."
                            .into(),
                    ))
                }
                "$label" => {
                    return Err(Error::Query(
                        "HelixDB fija la etiqueta al crear el elemento: insertá uno nuevo con la otra etiqueta y borrá el original."
                            .into(),
                    ))
                }
                "$from" | "$to" => {
                    return Err(Error::Query(
                        "Una arista de HelixDB no cambia de nodos: insertá una nueva entre los nodos que quieras y borrá la original."
                            .into(),
                    ))
                }
                c if c.starts_with('$') => continue,
                _ => {}
            }
            node = if v.is_null() {
                native::step("remove_property", node, vec![("name", s(column))])
            } else {
                native::step(
                    "set_property",
                    node,
                    vec![
                        ("name", s(column)),
                        ("value", value::input(v, how(column, types))?),
                    ],
                )
            };
        }
        entries.push((format!("u{}", i + 1), node));
    }
    Ok(script_text("dbine_update", entries))
}

pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let entity = Entity::of_kind(&target.kind);
    let ids = keys.iter().map(|k| key_id(k)).collect::<Result<Vec<_>>>()?;
    let scripts: Vec<String> = ids
        .chunks(DELETE_BATCH)
        .map(|batch| {
            let root = obj([("drop", obj([("input", native::by_ids(entity, batch))]))]);
            script_text("dbine_delete", vec![("d".to_string(), root)])
        })
        .collect();
    Ok(scripts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::vector::{VectorElement, VectorMeta};
    use serde_json::json;

    fn label(kind: &str, name: &str) -> ObjectRef {
        ObjectRef {
            kind: kind.into(),
            schema: None,
            name: name.into(),
        }
    }

    fn vector_type() -> ResultColumn {
        ResultColumn {
            name: "embedding".into(),
            type_name: "vector(2)".into(),
            vector: Some(VectorMeta::dense(Some(2), VectorElement::F32)),
        }
    }

    /// The bodies of a script's requests.
    fn bodies(script: &str) -> Vec<J> {
        crate::console::parse_located(script)
            .unwrap()
            .into_iter()
            .map(|l| match l.unit {
                crate::console::Unit::Rest(r) => {
                    assert_eq!(r.path, "/v2/query");
                    J::parse(r.body.as_deref().unwrap()).unwrap()
                }
                other => panic!("a request, not {other:?}"),
            })
            .collect()
    }

    fn roots(body: &J) -> Vec<String> {
        native::entries(body)
            .into_iter()
            .map(|(_, r)| r.compact())
            .collect()
    }

    #[test]
    fn nodes_are_added_without_their_id() {
        let script = insert_script(
            &label(crate::LABEL, "Doc"),
            &[
                "$id".into(),
                "$label".into(),
                "title".into(),
                "n".into(),
                "embedding".into(),
            ],
            &[
                ResultColumn::new("$id", "id"),
                ResultColumn::new("$label", "string"),
                ResultColumn::new("title", "string"),
                ResultColumn::new("n", "integer"),
                vector_type(),
            ],
            &[
                vec![
                    json!(null),
                    json!("Doc"),
                    json!("uno"),
                    json!(1),
                    json!("[0.5,1]"),
                ],
                vec![
                    json!(7),
                    json!("Doc"),
                    json!(null),
                    json!(2.5),
                    json!([1, 2]),
                ],
            ],
        )
        .unwrap();
        let b = bodies(&script);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].get("request_type").and_then(J::as_str), Some("write"));
        assert_eq!(
            roots(&b[0]),
            vec![
                r#"{"add_n":{"label":"Doc","properties":[["title",{"value":{"string":"uno"}}],["n",{"value":{"i64":1}}],["embedding",{"value":{"f32_array":[0.5,1.0]}}]]}}"#,
                r#"{"add_n":{"label":"Doc","properties":[["n",{"value":{"f64":2.5}}],["embedding",{"value":{"f32_array":[1.0,2.0]}}]]}}"#,
            ]
        );
        assert_eq!(native::returns(&b[0]), vec!["n1", "n2"]);
    }

    #[test]
    fn edges_need_their_ends() {
        let script = insert_script(
            &label(crate::EDGE, "CITES"),
            &["$from".into(), "$to".into(), "w".into()],
            &[],
            &[vec![json!(0), json!("18446744073709551615"), json!(0.5)]],
        )
        .unwrap();
        assert_eq!(
            roots(&bodies(&script)[0]),
            vec![
                r#"{"add_e":{"input":{"nodes":{"reference":{"ids":[0]}}},"label":"CITES","to":{"ids":[18446744073709551615]},"properties":[["w",{"value":{"f64":0.5}}]]}}"#
            ]
        );
        let e = insert_script(
            &label(crate::EDGE, "CITES"),
            &["w".into()],
            &[],
            &[vec![json!(1)]],
        )
        .unwrap_err();
        assert!(e.to_string().contains("$from"), "{e}");
    }

    #[test]
    fn inserts_go_in_batches() {
        let rows: Vec<Vec<Value>> = (0..INSERT_BATCH + 1).map(|i| vec![json!(i)]).collect();
        let script = insert_script(&label(crate::LABEL, "Doc"), &["n".into()], &[], &rows).unwrap();
        let b = bodies(&script);
        assert_eq!(b.len(), 2);
        assert_eq!(roots(&b[1]).len(), 1);
    }

    #[test]
    fn updates_set_and_remove_by_id() {
        let changes = [RowChange {
            key: vec![("$id".into(), json!(3))],
            set: vec![
                ("title".into(), json!("dos")),
                ("old".into(), json!(null)),
                ("embedding".into(), json!([0.25, 0.5])),
            ],
            row: vec![],
            ..Default::default()
        }];
        let script =
            update_script(&label(crate::LABEL, "Doc"), &changes, &[vector_type()]).unwrap();
        assert_eq!(
            roots(&bodies(&script)[0]),
            vec![
                r#"{"set_property":{"input":{"remove_property":{"input":{"set_property":{"input":{"nodes":{"reference":{"ids":[3]}}},"name":"title","value":{"value":{"string":"dos"}}}},"name":"old"}},"name":"embedding","value":{"value":{"f32_array":[0.25,0.5]}}}}"#
            ]
        );
    }

    #[test]
    fn what_an_update_cannot_change() {
        let change = |col: &str| RowChange {
            key: vec![("$id".into(), json!(3))],
            set: vec![(col.into(), json!(1))],
            row: vec![],
            ..Default::default()
        };
        for col in ["$id", "$label", "$from", "$to"] {
            let e = update_script(&label(crate::EDGE, "CITES"), &[change(col)], &[]).unwrap_err();
            assert!(matches!(e, Error::Query(_)), "{col}: {e:?}");
        }
        let no_key = RowChange {
            key: vec![("title".into(), json!("x"))],
            set: vec![("n".into(), json!(1))],
            row: vec![],
            ..Default::default()
        };
        let e = update_script(&label(crate::LABEL, "Doc"), &[no_key], &[]).unwrap_err();
        assert!(e.to_string().contains("$id"), "{e}");
    }

    #[test]
    fn deletes_by_id() {
        let keys = vec![
            vec![("$id".to_string(), json!(1))],
            vec![("$id".to_string(), json!("2"))],
        ];
        let script = delete_script(&label(crate::LABEL, "Doc"), &keys).unwrap();
        assert_eq!(
            roots(&bodies(&script)[0]),
            vec![r#"{"drop":{"input":{"nodes":{"reference":{"ids":[1,2]}}}}}"#]
        );
        let script = delete_script(&label(crate::EDGE, "CITES"), &keys).unwrap();
        assert_eq!(
            roots(&bodies(&script)[0]),
            vec![r#"{"drop":{"input":{"edges":{"reference":{"ids":[1,2]}}}}}"#]
        );
    }

    #[test]
    fn columns_are_written_by_their_type() {
        assert_eq!(how("embedding", &[vector_type()]), As::Vector);
        assert_eq!(how("title", &[vector_type()]), As::Plain);
        assert_eq!(how("t", &[ResultColumn::new("t", "string")]), As::Text);
        assert_eq!(
            how("t", &[ResultColumn::new("t", "timestamptz")]),
            As::DateTime
        );
        assert_eq!(how("t", &[ResultColumn::new("t", "integer")]), As::Plain);
    }
}
