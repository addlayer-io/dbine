//! Grid edits and inserts as console requests (what the results grid, the
//! copy and data compare's sync script run):
//!
//! - **Insert:** `entities/insert` with [`INSERT_BATCH`] entities per
//!   request; a null value is left out (the field's default or null).
//! - **Update:** per entity, `entities/upsert` with `partialUpdate`: only
//!   the fields given change (Milvus 2.6 and later). The primary key can't
//!   change: insert the entity with the new key and delete the old one.
//! - **Delete:** `entities/delete` with a filter on the primary key,
//!   [`DELETE_BATCH`] keys per request.
//!
//! Each value goes as its field takes it (see [`crate::values`]), by the
//! column's type when the script has them (`*_typed`): a binary vector's
//! 0/1 per dimension becomes its bytes, a sparse vector Milvus's dict, a
//! big integer key a number. Without types a value goes as JSON (text
//! holding an object or a list becomes it) and a key of digits is a
//! number. `$meta.<key>` is the dynamic key a browse renamed; `distance`
//! (a search's score) is never written.

use crate::collection::Field;
use crate::ddl::{field_type, req};
use crate::values;
use dbine_driver::{Error, ObjectRef, Result, ResultColumn, RowChange};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// Entities per insert request.
pub const INSERT_BATCH: usize = 100;
/// Keys per delete request.
pub const DELETE_BATCH: usize = 1_000;

fn collection(target: &ObjectRef) -> Result<String> {
    let name = target.name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta la colección de destino.".into()));
    }
    Ok(name.to_string())
}

/// The key an entity's column is written under: `$meta.<key>` is the
/// dynamic key; `None` for `distance`, which isn't data.
pub fn key_of(column: &str) -> Option<&str> {
    if column == "distance" {
        return None;
    }
    Some(column.strip_prefix("$meta.").unwrap_or(column))
}

/// Column `name`'s field, from its type when known.
pub fn field_for(name: &str, ty: Option<&ResultColumn>) -> Option<Field> {
    let c = ty?;
    let mut f = field_type(&c.type_name, &mut Vec::new(), name)?;
    f.name = name.to_string();
    Some(f)
}

/// A value as Milvus takes it, typed by `f` when known. `None`: null.
pub fn value(v: &Value, f: Option<&Field>) -> Result<Option<J>> {
    match f {
        Some(f) => values::to_milvus(v, f),
        None if v.is_null() => Ok(None),
        None => Ok(Some(J::from_cell(v))),
    }
}

fn type_of<'a>(types: &'a [ResultColumn], name: &str) -> Option<&'a ResultColumn> {
    types.iter().find(|t| t.name == name)
}

/// A key value in a filter, typed by `f` when known; without a type a
/// string of digits is a number (big keys reach the grid as text).
fn key_literal(v: &Value, f: Option<&Field>) -> Result<String> {
    match (v, f) {
        (_, Some(f)) => values::literal(v, Some(f)),
        (Value::String(s), None)
            if !s.trim().is_empty()
                && s.trim()
                    .strip_prefix('-')
                    .unwrap_or(s.trim())
                    .bytes()
                    .all(|b| b.is_ascii_digit()) =>
        {
            Ok(s.trim().to_string())
        }
        (v, None) => values::literal(v, None),
    }
}

/// Rows as inserts of [`INSERT_BATCH`] entities each.
pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let name = collection(target)?;
    let fields: Vec<(Option<&str>, Option<Field>)> = columns
        .iter()
        .map(|c| (key_of(c), field_for(c, type_of(types, c))))
        .collect();
    let mut reqs = Vec::new();
    for chunk in rows.chunks(INSERT_BATCH) {
        let mut entities = Vec::new();
        for row in chunk {
            let mut e = Obj::new();
            for ((key, f), v) in fields.iter().zip(row) {
                let Some(key) = key else { continue };
                if let Some(j) = value(v, f.as_ref())? {
                    e.push((key.to_string(), j));
                }
            }
            entities.push(format!("  {}", J::Obj(e).compact()));
        }
        reqs.push(format!(
            "POST {}/entities/insert\n{{\"collectionName\": {}, \"data\": [\n{}\n]}}",
            crate::PREFIX,
            J::Str(name.clone()).compact(),
            entities.join(",\n")
        ));
    }
    Ok(reqs.join("\n\n"))
}

/// The key of a change's row: its single column and value.
fn key_pair<'a>(key: &'a [(String, Value)], refusal: &str) -> Result<(&'a str, &'a Value)> {
    let keyed: Vec<&(String, Value)> = key.iter().filter(|(_, v)| !v.is_null()).collect();
    match keyed.as_slice() {
        [(c, v)] => Ok((c.as_str(), v)),
        _ => Err(Error::Unsupported(refusal.into())),
    }
}

/// Edited rows: one partial upsert per entity, with its key and the fields
/// that changed.
pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let name = collection(target)?;
    let mut reqs = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let (pk, kv) = key_pair(
            &ch.key,
            "para actualizar una entidad de Milvus hace falta su clave primaria (un solo campo)",
        )?;
        let pk_field = field_for(pk, type_of(types, pk));
        let key = value(kv, pk_field.as_ref())?.unwrap_or(J::Null);
        let mut e: Obj = vec![(pk.to_string(), key.clone())];
        for (c, v) in &ch.set {
            let Some(k) = key_of(c) else { continue };
            let f = field_for(c, type_of(types, c));
            if k == pk {
                if value(v, f.as_ref())?.as_ref() != Some(&key) {
                    return Err(Error::Unsupported(
                        "Milvus no cambia la clave primaria de una entidad: insertala con la clave nueva y borrá la original".into(),
                    ));
                }
                continue;
            }
            e.push((k.to_string(), value(v, f.as_ref())?.unwrap_or(J::Null)));
        }
        if e.len() == 1 {
            continue;
        }
        let body = J::Obj(vec![
            ("collectionName".into(), J::Str(name.clone())),
            ("partialUpdate".into(), J::Bool(true)),
            ("data".into(), J::Arr(vec![J::Obj(e)])),
        ]);
        reqs.push(format!(
            "POST {}/entities/upsert\n{}",
            crate::PREFIX,
            body.compact()
        ));
    }
    Ok(reqs.join("\n\n"))
}

/// The entities with these keys, deleted by a filter on the primary key
/// ([`DELETE_BATCH`] per request).
pub fn delete_script(
    target: &ObjectRef,
    keys: &[Vec<(String, Value)>],
    types: &[ResultColumn],
) -> Result<String> {
    let name = collection(target)?;
    let mut pk: Option<String> = None;
    let mut literals = Vec::new();
    for k in keys {
        let (c, v) = key_pair(
            k,
            "para borrar una entidad de Milvus hace falta su clave primaria (un solo campo)",
        )?;
        match &pk {
            Some(p) if p != c => {
                return Err(Error::Unsupported(
                    "Milvus borra entidades por su clave primaria: todas las filas tienen que traer la misma".into(),
                ))
            }
            Some(_) => {}
            None => pk = Some(c.to_string()),
        }
        literals.push(key_literal(v, field_for(c, type_of(types, c)).as_ref())?);
    }
    let Some(pk) = pk else {
        return Ok(String::new());
    };
    let field = crate::browse::identifier(&pk);
    Ok(literals
        .chunks(DELETE_BATCH)
        .map(|chunk| {
            req(
                "entities/delete",
                J::Obj(vec![
                    ("collectionName".into(), J::Str(name.clone())),
                    (
                        "filter".into(),
                        J::Str(format!("{field} in [{}]", chunk.join(", "))),
                    ),
                ]),
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::vector::{VectorElement, VectorMeta};
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "docs".into(),
        }
    }

    fn ty(name: &str, t: &str) -> ResultColumn {
        ResultColumn {
            name: name.into(),
            type_name: t.into(),
            vector: None,
        }
    }

    fn types() -> Vec<ResultColumn> {
        vec![
            ty("id", "Int64"),
            ty("title", "VarChar(200)"),
            ty("meta", "JSON"),
            ty("extra", "VarChar"),
            ResultColumn {
                name: "bin".into(),
                type_name: "BinaryVector(16)".into(),
                vector: Some(VectorMeta::dense(Some(16), VectorElement::Bit)),
            },
            ty("sp", "SparseFloatVector"),
            ty("emb", "FloatVector(2)"),
        ]
    }

    #[test]
    fn inserts_by_type() {
        let cols: Vec<String> = [
            "id",
            "title",
            "meta",
            "$meta.extra",
            "bin",
            "sp",
            "emb",
            "distance",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut tys = types();
        tys.push(ty("$meta.extra", "VarChar"));
        let rows = vec![
            vec![
                json!("9007199254740993"),
                json!("12"),
                json!(r#"{"k":1}"#),
                json!("dyn"),
                json!("[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1]"),
                json!("{1:0.5}/4"),
                json!("[0.5,1]"),
                json!(0.9),
            ],
            vec![
                json!(2),
                Value::Null,
                Value::Null,
                Value::Null,
                json!([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                json!(r#"{"3":1}"#),
                json!([1, 2]),
                Value::Null,
            ],
        ];
        let text = insert_script(&target(), &cols, &tys, &rows).unwrap();
        assert_eq!(
            text,
            "POST /v2/vectordb/entities/insert\n{\"collectionName\": \"docs\", \"data\": [\n  {\"id\":9007199254740993,\"title\":\"12\",\"meta\":{\"k\":1},\"extra\":\"dyn\",\"bin\":[128,1],\"sp\":{\"0\":0.5},\"emb\":[0.5,1]},\n  {\"id\":2,\"bin\":[0,0],\"sp\":{\"3\":1.0},\"emb\":[1,2]}\n]}"
        );
        // Without types, JSON as it looks.
        let text = insert_script(
            &target(),
            &["id".into(), "meta".into()],
            &[],
            &[vec![json!(1), json!(r#"{"k":1}"#)]],
        )
        .unwrap();
        assert!(text.contains(r#"{"id":1,"meta":{"k":1}}"#), "{text}");
        // Batches.
        let many: Vec<Vec<Value>> = (0..250).map(|i| vec![json!(i)]).collect();
        let text = insert_script(&target(), &["id".into()], &[], &many).unwrap();
        assert_eq!(text.matches("entities/insert").count(), 3);
        let bad = insert_script(&target(), &["emb".into()], &types(), &[vec![json!("x")]]);
        assert!(bad.is_err());
    }

    #[test]
    fn updates_are_partial_upserts_by_key() {
        let ch = RowChange {
            key: vec![("id".into(), json!("9007199254740993"))],
            set: vec![
                ("title".into(), json!("nuevo")),
                ("$meta.extra".into(), Value::Null),
                ("emb".into(), json!("[1,2]")),
            ],
            row: vec![],
            ..Default::default()
        };
        let text = update_script(&target(), &[ch], &types()).unwrap();
        assert_eq!(
            text,
            r#"POST /v2/vectordb/entities/upsert
{"collectionName":"docs","partialUpdate":true,"data":[{"id":9007199254740993,"title":"nuevo","extra":null,"emb":[1,2]}]}"#
        );
        // The key itself doesn't change.
        let moved = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![("id".into(), json!(2))],
            row: vec![],
            ..Default::default()
        };
        let e = update_script(&target(), &[moved], &types()).unwrap_err();
        assert!(e.to_string().contains("clave primaria"), "{e}");
        let same = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![("id".into(), json!("1")), ("title".into(), json!("x"))],
            row: vec![],
            ..Default::default()
        };
        assert!(update_script(&target(), &[same], &types()).is_ok());
        let no_key = RowChange {
            key: vec![("a".into(), json!(1)), ("b".into(), json!(2))],
            set: vec![("title".into(), json!("x"))],
            row: vec![],
            ..Default::default()
        };
        assert!(update_script(&target(), &[no_key], &types()).is_err());
    }

    #[test]
    fn deletes_by_key() {
        let keys = vec![
            vec![("id".to_string(), json!("9007199254740993"))],
            vec![("id".to_string(), json!(2))],
        ];
        let text = delete_script(&target(), &keys, &types()).unwrap();
        assert_eq!(
            text,
            "POST /v2/vectordb/entities/delete\n{\n  \"collectionName\": \"docs\",\n  \"filter\": \"id in [9007199254740993, 2]\"\n}"
        );
        // A VarChar key of digits stays text when the type says so.
        let text = delete_script(
            &target(),
            &[vec![("pk".to_string(), json!("470792084070598333"))]],
            &[ty("pk", "VarChar(36)")],
        )
        .unwrap();
        assert!(text.contains(r#"pk in [\"470792084070598333\"]"#), "{text}");
        // Without types, digits are a number and text is quoted.
        let text = delete_script(
            &target(),
            &[
                vec![("id".to_string(), json!("12"))],
                vec![("id".to_string(), json!("a\"b"))],
            ],
            &[],
        )
        .unwrap();
        assert!(text.contains(r#"id in [12, \"a\\\"b\"]"#), "{text}");
        let many: Vec<Vec<(String, Value)>> = (0..2500)
            .map(|i| vec![("id".to_string(), json!(i))])
            .collect();
        assert_eq!(
            delete_script(&target(), &many, &[])
                .unwrap()
                .matches("entities/delete")
                .count(),
            3
        );
    }
}
