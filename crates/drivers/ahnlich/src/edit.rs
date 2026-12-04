//! Grid edits and inserts as commands (what the results grid, the copy and
//! data compare's sync script run). An entry is its key, a vector, and its
//! value, a map of text fields:
//!
//! - **Insert:** `SET` with [`SET_BATCH`] entries per command. A row needs
//!   its vector: it's the entry's key.
//! - **Update:** Ahnlich replaces an entry's value whole, so the change is
//!   written from the whole row with the edit applied: `SET` of the key with
//!   every field (a field set to null is left out, and so removed). A
//!   changed vector is a new key: `SET` of the new one, then `DELKEY` of
//!   the old one.
//! - **Delete:** `DELKEY` with the vectors ([`DELETE_BATCH`] per command).
//!
//! Columns: `key` is the vector; `similarity` is what a search computed,
//! never written; `metadata.<key>` is a field named `key` or `similarity`;
//! every other column is a field. Without a `key` column, the first column
//! typed as a dense vector is the key. Values are text: a number or a
//! boolean goes as its text, a list or an object as its JSON; a column of
//! type `image` or `audio` takes `0x…` hex as its bytes.

use crate::dsl;
use crate::proto::keyval::{DbStoreEntry, StoreKey, StoreValue};
use crate::proto::metadata::{metadata_value::Value as Mv, MetadataValue};
use crate::rows;
use dbine_driver::{vector, Error, ObjectRef, Result, ResultColumn, RowChange};
use serde_json::Value;
use std::collections::BTreeMap;

/// Entries per `SET` of an insert script.
pub const SET_BATCH: usize = 100;
/// Vectors per `DELKEY`.
pub const DELETE_BATCH: usize = 1_000;

/// Where a column's value goes in an entry.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Key,
    /// A search's result, not the entry's.
    Similarity,
    /// A field of the value (`image`/`audio`: its bytes).
    Value {
        key: String,
        binary: Option<bool>,
    },
}

/// A column type that holds a dense vector, as this or another engine
/// spells it.
pub fn is_vector_type(t: &str) -> bool {
    let t = t.trim().to_ascii_lowercase();
    let head = t.split(['(', ' ', '<']).next().unwrap_or_default();
    matches!(
        head,
        "vector"
            | "halfvec"
            | "dense_vector"
            | "knn_vector"
            | "real_vector"
            | "half_vector"
            | "float_vector"
            | "f32_blob"
            | "f64_blob"
            | "f16_blob"
            | "fb16_blob"
            | "f8_blob"
            | "vector32"
            | "vector64"
    )
}

fn dense(ty: Option<&ResultColumn>) -> bool {
    ty.is_some_and(|c| match &c.vector {
        Some(m) => !m.sparse,
        None => is_vector_type(&c.type_name),
    })
}

/// The slots of `columns`, typed by `types` (by name) when given.
pub fn slots(columns: &[String], types: &[ResultColumn]) -> Vec<Slot> {
    let ty = |c: &str| types.iter().find(|t| t.name == c);
    let named_key = columns.iter().any(|c| c == rows::KEY);
    let mut key_taken = named_key;
    columns
        .iter()
        .map(|c| {
            if c == rows::KEY {
                return Slot::Key;
            }
            if c == rows::SIMILARITY {
                return Slot::Similarity;
            }
            if !key_taken && dense(ty(c)) {
                key_taken = true;
                return Slot::Key;
            }
            let binary = ty(c).and_then(|t| match t.type_name.trim() {
                "image" => Some(true),
                "audio" => Some(false),
                _ => None,
            });
            Slot::Value {
                key: rows::key_of(c).to_string(),
                binary,
            }
        })
        .collect()
}

/// A key vector, or why not.
pub fn key_of(column: &str, v: &Value) -> Result<StoreKey> {
    let nums = vector::parse_value(v).filter(|n| !n.is_empty()).ok_or_else(|| {
        Error::Query(format!(
            "«{column}»: el vector de una entrada se escribe como una lista de números, por ejemplo [0.1, 0.2]."
        ))
    })?;
    let key: Vec<f32> = nums.iter().map(|x| *x as f32).collect();
    if key.iter().any(|x| !x.is_finite()) {
        return Err(Error::Query(format!(
            "«{column}»: un número del vector no entra en 32 bits."
        )));
    }
    Ok(StoreKey { key })
}

/// `0x…` as bytes (the grid's binary text, whole).
fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    if h.len() % 2 != 0 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok())
        .collect()
}

/// A cell as a field's value (`None`: null, no field).
pub fn value_of(v: &Value, binary: Option<bool>) -> Option<MetadataValue> {
    let value = match v {
        Value::Null => return None,
        Value::String(s) => match (binary, hex_bytes(s)) {
            (Some(true), Some(b)) => Mv::Image(b),
            (Some(false), Some(b)) => Mv::Audio(b),
            _ => Mv::RawString(s.clone()),
        },
        Value::Bool(_) | Value::Number(_) => Mv::RawString(v.to_string()),
        other => Mv::RawString(other.to_string()),
    };
    Some(MetadataValue { value: Some(value) })
}

/// The store a script writes to.
fn store_of(target: &ObjectRef) -> Result<(String, Option<String>)> {
    let (name, schema) = crate::target(target);
    if name.trim().is_empty() {
        return Err(Error::Query("Falta el almacén de destino.".into()));
    }
    Ok((name.to_string(), schema.map(str::to_string)))
}

/// One row as an entry: its key (`None` when the row has none) and value.
pub fn entry(
    slots: &[Slot],
    columns: &[String],
    row: &[Value],
) -> Result<(Option<StoreKey>, StoreValue)> {
    let (mut key, mut value) = (None, BTreeMap::new());
    for ((s, c), v) in slots.iter().zip(columns).zip(row) {
        match s {
            Slot::Key if !v.is_null() => key = Some(key_of(c, v)?),
            Slot::Key | Slot::Similarity => {}
            Slot::Value { key: k, binary } => {
                if let Some(x) = value_of(v, *binary) {
                    value.insert(k.clone(), x);
                }
            }
        }
    }
    Ok((key, StoreValue { value }))
}

/// Rows as `SET`s of [`SET_BATCH`] entries each.
pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let (store, schema) = store_of(target)?;
    let slots = slots(columns, types);
    if !slots.contains(&Slot::Key) {
        // Not this data's fault: these columns can't make an entry.
        return Err(Error::Unsupported(
            "falta la columna key: en Ahnlich el vector es la clave de cada entrada".into(),
        ));
    }
    let mut out = Vec::new();
    for (n, chunk) in rows.chunks(SET_BATCH).enumerate() {
        let mut entries = Vec::with_capacity(chunk.len());
        for (i, row) in chunk.iter().enumerate() {
            let at = n * SET_BATCH + i + 1;
            let (key, value) =
                entry(&slots, columns, row).map_err(|e| Error::Query(format!("Fila {at}: {e}")))?;
            let Some(key) = key else {
                return Err(Error::Query(format!(
                    "Fila {at}: falta el vector (key), la clave de la entrada."
                )));
            };
            entries.push(DbStoreEntry {
                key: Some(key),
                value: Some(value),
            });
        }
        out.push(dsl::set_text(&entries, &store, schema.as_deref()));
    }
    Ok(out.join("\n"))
}

/// The key of a change's row: in its key, else in the whole row.
fn old_key(ch: &RowChange, types: &[ResultColumn]) -> Result<StoreKey> {
    let find = |cells: &[(String, Value)]| -> Option<(String, Value)> {
        let names: Vec<String> = cells.iter().map(|(c, _)| c.clone()).collect();
        let s = slots(&names, types);
        cells
            .iter()
            .zip(s)
            .find(|(_, s)| *s == Slot::Key)
            .map(|((c, v), _)| (c.clone(), v.clone()))
            .filter(|(_, v)| !v.is_null())
    };
    match find(&ch.key).or_else(|| find(&ch.row)) {
        Some((c, v)) => key_of(&c, &v),
        None => Err(Error::Unsupported(
            "Ahnlich identifica cada entrada por su vector: hace falta la columna key".into(),
        )),
    }
}

/// Edited rows: each entry written again whole (`SET`), and the old key
/// dropped when the vector changed.
pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let (store, schema) = store_of(target)?;
    let mut out = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let old = old_key(ch, types)?;
        let row = ch.new_row();
        if row.is_empty() {
            return Err(Error::Unsupported(
                "Ahnlich reemplaza el valor entero de una entrada: hace falta la fila completa para editarla".into(),
            ));
        }
        let names: Vec<String> = row.iter().map(|(c, _)| c.clone()).collect();
        let cells: Vec<Value> = row.iter().map(|(_, v)| v.clone()).collect();
        let (key, value) = entry(&slots(&names, types), &names, &cells)?;
        let Some(key) = key else {
            return Err(Error::Query(
                "Una entrada de Ahnlich no queda sin vector: es su clave.".into(),
            ));
        };
        let moved = key != old;
        out.push(dsl::set_text(
            &[DbStoreEntry {
                key: Some(key),
                value: Some(value),
            }],
            &store,
            schema.as_deref(),
        ));
        if moved {
            out.push(format!(
                "DELKEY ({}) {}",
                dsl::vector(&old.key),
                dsl::in_store(&store, schema.as_deref())
            ));
        }
    }
    Ok(out.join("\n"))
}

/// The value viewer's read of one entry: `GETKEY` with its vector, written
/// as [`delete_script`]'s `DELKEY` writes it.
pub fn cell_command(
    target: &ObjectRef,
    key: &[(String, Value)],
    types: &[ResultColumn],
) -> Result<String> {
    let (store, schema) = store_of(target)?;
    let k = old_key(
        &RowChange {
            key: key.to_vec(),
            set: Vec::new(),
            row: Vec::new(),
            ..Default::default()
        },
        types,
    )?;
    Ok(format!(
        "GETKEY ({}) {}",
        dsl::vector(&k.key),
        dsl::in_store(&store, schema.as_deref())
    ))
}

/// The entries with these keys, deleted ([`DELETE_BATCH`] per command).
pub fn delete_script(
    target: &ObjectRef,
    keys: &[Vec<(String, Value)>],
    types: &[ResultColumn],
) -> Result<String> {
    let (store, schema) = store_of(target)?;
    let vectors: Vec<StoreKey> = keys
        .iter()
        .map(|k| {
            old_key(
                &RowChange {
                    key: k.clone(),
                    set: Vec::new(),
                    row: Vec::new(),
                    ..Default::default()
                },
                types,
            )
        })
        .collect::<Result<_>>()?;
    Ok(vectors
        .chunks(DELETE_BATCH)
        .map(|c| {
            let list: Vec<String> = c.iter().map(|k| dsl::vector(&k.key)).collect();
            format!(
                "DELKEY ({}) {}",
                list.join(", "),
                dsl::in_store(&store, schema.as_deref())
            )
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{parse, Command};
    use dbine_driver::{kinds, VectorElement, VectorMeta};
    use serde_json::json;

    fn target(schema: Option<&str>) -> ObjectRef {
        ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: schema.map(str::to_string),
            name: "docs".into(),
        }
    }

    fn cols(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn rows_are_sets_with_their_vector_as_the_key() {
        let script = insert_script(
            &target(Some("public")),
            &cols(&[
                "key",
                "similarity",
                "title",
                "n",
                "ok",
                "tags",
                "metadata.key",
                "none",
            ]),
            &[],
            &[vec![
                json!([0.1, -2.5]),
                json!(0.9),
                json!("hola, mundo"),
                json!(3),
                json!(true),
                json!(["a"]),
                json!("k"),
                Value::Null,
            ]],
        )
        .unwrap();
        assert_eq!(
            script,
            r#"SET (([0.1, -2.5], {key: k, n: 3, ok: true, tags: "[\"a\"]", title: "hola, mundo"})) IN docs"#
        );
        match parse(&script).unwrap() {
            Command::Set(r) => {
                let v = &r.inputs[0].value.as_ref().unwrap().value;
                assert_eq!(v.len(), 5);
                assert_eq!(v["title"].value, Some(Mv::RawString("hola, mundo".into())));
            }
            other => panic!("{other:?}"),
        }
        // In batches of SET_BATCH, in its schema; a key as text too.
        let rows: Vec<Vec<Value>> = (0..SET_BATCH + 1)
            .map(|i| vec![json!(format!("[{i}, 1]"))])
            .collect();
        let script = insert_script(&target(Some("s")), &cols(&["key"]), &[], &rows).unwrap();
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[1].ends_with("IN docs SCHEMA s"), "{}", lines[1]);
        // Without a vector: refused, with the row.
        let e = insert_script(
            &target(None),
            &cols(&["key", "a"]),
            &[],
            &[vec![json!([1]), json!("x")], vec![Value::Null, json!("y")]],
        )
        .unwrap_err();
        assert!(e.to_string().contains("Fila 2"), "{e}");
        assert!(matches!(
            insert_script(&target(None), &cols(&["a"]), &[], &[vec![json!("x")]]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn another_engine_s_vector_column_is_the_key() {
        let types = vec![
            ResultColumn::new("id", "integer"),
            ResultColumn::new("embedding", "vector(2)")
                .with_vector(VectorMeta::dense(Some(2), VectorElement::F32)),
            ResultColumn::new("img", "image"),
            ResultColumn::new("other", "halfvec(2)"),
        ];
        let script = insert_script(
            &target(None),
            &cols(&["id", "embedding", "img", "other"]),
            &types,
            &[vec![
                json!(7),
                json!([1, 2]),
                json!("0x00FF"),
                json!("[3,4]"),
            ]],
        )
        .unwrap();
        // The second vector stays a field, as text.
        assert_eq!(
            script,
            "SET (([1, 2], {id: 7, img: /x00ff, other: \"[3,4]\"})) IN docs"
        );
    }

    #[test]
    fn an_edit_writes_the_entry_again_whole() {
        let row = vec![
            ("key".to_string(), json!([1, 2])),
            ("similarity".to_string(), json!(0.5)),
            ("title".to_string(), json!("a")),
            ("lang".to_string(), json!("es")),
        ];
        let change = RowChange {
            key: vec![("key".into(), json!([1, 2]))],
            set: vec![("title".into(), json!("b")), ("lang".into(), Value::Null)],
            row: row.clone(),
            ..Default::default()
        };
        assert_eq!(
            update_script(&target(None), &[change], &[]).unwrap(),
            "SET (([1, 2], {title: b})) IN docs"
        );
        // A new vector: the new key, then the old one dropped.
        let change = RowChange {
            key: vec![("lang".into(), json!("es"))],
            set: vec![("key".into(), json!([3, 4]))],
            row,
            ..Default::default()
        };
        assert_eq!(
            update_script(&target(Some("s")), &[change], &[]).unwrap(),
            "SET (([3, 4], {lang: es, title: a})) IN docs SCHEMA s\nDELKEY ([1, 2]) IN docs SCHEMA s"
        );
        // Without the whole row, or without the vector: refused.
        let partial = RowChange {
            key: vec![("key".into(), json!([1, 2]))],
            set: vec![("title".into(), json!("b"))],
            row: Vec::new(),
            ..Default::default()
        };
        assert!(matches!(
            update_script(&target(None), &[partial], &[]),
            Err(Error::Unsupported(_))
        ));
        let keyless = RowChange {
            key: vec![("title".into(), json!("a"))],
            set: vec![("title".into(), json!("b"))],
            row: vec![("title".into(), json!("a"))],
            ..Default::default()
        };
        assert!(matches!(
            update_script(&target(None), &[keyless], &[]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn cell_command_quotes_the_key() {
        let key = vec![("key".to_string(), json!([1, 0.5]))];
        assert_eq!(
            cell_command(&target(None), &key, &[]).unwrap(),
            "GETKEY ([1, 0.5]) IN docs"
        );
        assert!(crate::dsl::parse(&cell_command(&target(None), &key, &[]).unwrap()).is_ok());
        // Not a vector: no entry has it as its key.
        assert!(cell_command(&target(None), &[("key".into(), json!("a b\"c\\d;e"))], &[]).is_err());
        assert!(cell_command(&target(None), &[], &[]).is_err());
    }

    #[test]
    fn deletes_go_by_vector() {
        let keys: Vec<Vec<(String, Value)>> = (0..DELETE_BATCH + 1)
            .map(|i| vec![("key".to_string(), json!([i, 0.5]))])
            .collect();
        let script = delete_script(&target(None), &keys, &[]).unwrap();
        let lines: Vec<&str> = script.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("DELKEY ([0, 0.5], [1, 0.5],"),
            "{}",
            &lines[0][..40]
        );
        assert_eq!(lines[1], "DELKEY ([1000, 0.5]) IN docs");
        assert!(
            matches!(parse(lines[0]).unwrap(), Command::DelKey(r) if r.keys.len() == DELETE_BATCH)
        );
        assert!(matches!(
            delete_script(&target(None), &[vec![("title".into(), json!("a"))]], &[]),
            Err(Error::Unsupported(_))
        ));
    }
}
