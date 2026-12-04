//! The grid's edits as console commands: `add` for new rows, `update` for
//! changed ones (a vector replaced, fields set), `remove_ids` for deleted
//! ones. The id is the key; `vector` is the vector; any other column is a
//! field of the sidecar.

use crate::console::quote;
use crate::rows::field_key;
use dbine_driver::{Error, ObjectRef, Result, RowChange};
use serde_json::{Map, Value};

fn is_id(c: &str) -> bool {
    c.eq_ignore_ascii_case("id")
}

fn is_vector(c: &str) -> bool {
    c.eq_ignore_ascii_case("vector")
}

/// A vector cell as the console takes it: a JSON array of numbers.
fn vector_value(v: &Value) -> Result<Value> {
    dbine_driver::vector::parse_value(v)
        .map(|nums| Value::Array(nums.into_iter().map(dbine_driver::json_f64).collect()))
        .ok_or_else(|| {
            Error::Query(
                "Un vector de Faiss es una lista de números, por ejemplo [0.1, 0.2, 0.3].".into(),
            )
        })
}

fn id_value(v: &Value) -> Result<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .ok_or_else(|| Error::Query("Un id de Faiss es un número entero de 64 bits.".into()))
}

/// A field's value as the sidecar keeps it: JSON text of an object or a
/// list goes back to being one.
fn field_value(v: &Value) -> Value {
    if let Value::String(s) = v {
        let t = s.trim_start();
        if t.starts_with('{') || t.starts_with('[') {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                return parsed;
            }
        }
    }
    v.clone()
}

pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    rows: &[Vec<Value>],
) -> Result<String> {
    // Without a vector column there is nothing Faiss can store.
    let vi = columns.iter().position(|c| is_vector(c)).ok_or_else(|| {
        Error::Unsupported(
            "Faiss guarda vectores: las filas nuevas necesitan la columna «vector».".into(),
        )
    })?;
    let ii = columns.iter().position(|c| is_id(c));
    let mut vectors = Vec::with_capacity(rows.len());
    let mut ids = Vec::new();
    let mut fields = Vec::with_capacity(rows.len());
    let mut any_field = false;
    for row in rows {
        let v = row.get(vi).unwrap_or(&Value::Null);
        if v.is_null() {
            return Err(Error::Query(
                "Faiss guarda vectores: cada fila nueva necesita su «vector».".into(),
            ));
        }
        vectors.push(vector_value(v)?);
        if let Some(ii) = ii {
            match row.get(ii) {
                Some(Value::Null) | None => {}
                Some(v) => ids.push(Value::from(id_value(v)?)),
            }
        }
        let mut m = Map::new();
        for (c, v) in columns.iter().zip(row) {
            if is_id(c) || is_vector(c) || v.is_null() {
                continue;
            }
            m.insert(field_key(c).to_string(), field_value(v));
        }
        any_field |= !m.is_empty();
        fields.push(Value::Object(m));
    }
    if !ids.is_empty() && ids.len() != rows.len() {
        return Err(Error::Query(
            "O todas las filas nuevas traen su id, o ninguna (el índice les da los suyos).".into(),
        ));
    }
    let mut body = Map::new();
    if !ids.is_empty() {
        body.insert("ids".into(), Value::Array(ids));
    }
    body.insert("vectors".into(), Value::Array(vectors));
    if any_field {
        body.insert("fields".into(), Value::Array(fields));
    }
    Ok(format!(
        "add {} {}",
        quote(&target.name),
        Value::Object(body)
    ))
}

pub fn update_script(target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
    let mut out = Vec::new();
    for ch in changes {
        let id = ch
            .key
            .iter()
            .find(|(c, _)| is_id(c))
            .map(|(_, v)| id_value(v))
            .transpose()?
            .ok_or_else(|| {
                Error::Query("Para cambiar un vector de Faiss hace falta su id.".into())
            })?;
        let mut body = Map::new();
        body.insert("ids".into(), Value::Array(vec![Value::from(id)]));
        let mut fields = Map::new();
        for (c, v) in &ch.set {
            if is_id(c) {
                return Err(Error::Query(
                    "Faiss no cambia el id de un vector: hay que agregarlo con el id nuevo y borrar el viejo.".into(),
                ));
            }
            if is_vector(c) {
                body.insert("vectors".into(), Value::Array(vec![vector_value(v)?]));
            } else {
                fields.insert(field_key(c).to_string(), field_value(v));
            }
        }
        if !fields.is_empty() {
            body.insert("fields".into(), Value::Array(vec![Value::Object(fields)]));
        }
        out.push(format!(
            "update {} {}",
            quote(&target.name),
            Value::Object(body)
        ));
    }
    Ok(out.join("\n\n"))
}

pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let mut ids = Vec::with_capacity(keys.len());
    for k in keys {
        let id = k
            .iter()
            .find(|(c, _)| is_id(c))
            .map(|(_, v)| id_value(v))
            .transpose()?
            .ok_or_else(|| {
                Error::Query("Para borrar un vector de Faiss hace falta su id.".into())
            })?;
        ids.push(Value::from(id));
    }
    let mut body = Map::new();
    body.insert("ids".into(), Value::Array(ids));
    Ok(format!(
        "remove_ids {} {}",
        quote(&target.name),
        Value::Object(body)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "docs".into(),
        }
    }

    /// The command and its body, whatever the order of the body's keys.
    fn split(cmd: &str) -> (String, Value) {
        let (head, body) = cmd.split_at(cmd.find('{').unwrap());
        (head.trim().to_string(), serde_json::from_str(body).unwrap())
    }

    #[test]
    fn rows_become_add_with_their_ids_vectors_and_fields() {
        let s = insert_script(
            &t(),
            &[
                "id".into(),
                "vector".into(),
                "title".into(),
                "fields.id".into(),
            ],
            &[vec![
                Value::from(7),
                Value::from("[1,2]"),
                Value::from("a"),
                Value::from(1),
            ]],
        )
        .unwrap();
        assert_eq!(
            split(&s),
            (
                "add docs".into(),
                serde_json::json!({"ids": [7], "vectors": [[1.0, 2.0]], "fields": [{"title": "a", "id": 1}]})
            )
        );
        let s = insert_script(&t(), &["vector".into()], &[vec![Value::from("[1,2]")]]).unwrap();
        assert_eq!(
            split(&s),
            (
                "add docs".into(),
                serde_json::json!({"vectors": [[1.0, 2.0]]})
            )
        );
        assert!(insert_script(&t(), &["id".into()], &[vec![Value::from(1)]]).is_err());
    }

    #[test]
    fn changes_become_update_and_deletes_remove_ids() {
        let ch = RowChange {
            key: vec![("id".into(), Value::from(3))],
            set: vec![
                ("vector".into(), Value::from("[0,1]")),
                ("t".into(), Value::Null),
            ],
            row: Vec::new(),
            ..Default::default()
        };
        assert_eq!(
            split(&update_script(&t(), &[ch]).unwrap()),
            (
                "update docs".into(),
                serde_json::json!({"ids": [3], "vectors": [[0.0, 1.0]], "fields": [{"t": null}]})
            )
        );
        assert_eq!(
            split(
                &delete_script(
                    &t(),
                    &[
                        vec![("id".into(), Value::from(3))],
                        vec![("id".into(), Value::from(4))]
                    ]
                )
                .unwrap()
            ),
            ("remove_ids docs".into(), serde_json::json!({"ids": [3, 4]}))
        );
    }
}
