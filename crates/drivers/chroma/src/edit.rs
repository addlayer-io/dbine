//! Grid edits and inserts as console requests (what the results grid, the
//! copy and data compare's sync script run):
//!
//! - **Insert:** `POST /collections/<c>/add` with [`ADD_BATCH`] records per
//!   request. Chroma skips an id it already has (it doesn't overwrite it).
//! - **Update:** per record, `POST /collections/<c>/update`: only the
//!   metadata keys given change, and one set to null is removed, as Chroma
//!   does; the document, uri and embedding are replaced.
//! - **Delete:** `POST /collections/<c>/delete` with the ids.
//!
//! A row's columns go where the browse took them from ([`Slot`]): `id`,
//! `document`, `uri` and `embedding` are the record's own fields,
//! `metadata.<key>` is the metadata key a browse renamed, `distance` and
//! `score` come from the query and aren't stored, and every other column is
//! a metadata key (a sparse vector when its type says so).

use crate::paths::seg;
use crate::rows::{is_sparse, RESERVED};
use dbine_driver::{vector, Error, ObjectRef, Result, ResultColumn, RowChange};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// Records per `add` request of an insert script.
pub const ADD_BATCH: usize = 100;
/// Ids per delete request.
pub const DELETE_BATCH: usize = 1_000;

/// Where a column's value goes in a record.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Id,
    Document,
    Uri,
    Embedding,
    Metadata {
        key: String,
        sparse: bool,
    },
    /// What a query computes (`distance`, `score`).
    Computed,
}

/// Where column `name` goes, by its type when known (`ty`).
pub fn slot(name: &str, ty: Option<&ResultColumn>) -> Slot {
    match name {
        "id" => return Slot::Id,
        "document" => return Slot::Document,
        "uri" => return Slot::Uri,
        "embedding" => return Slot::Embedding,
        "distance" | "score" => return Slot::Computed,
        _ => {}
    }
    let key = name
        .strip_prefix("metadata.")
        .filter(|k| RESERVED.contains(k))
        .unwrap_or(name);
    let sparse = ty.is_some_and(|c| {
        c.vector.as_ref().is_some_and(|m| m.sparse) || crate::ddl::is_sparse_type(&c.type_name)
    });
    Slot::Metadata {
        key: key.to_string(),
        sparse,
    }
}

/// The slots of `columns`, typed by `types` (by name) when given.
pub fn slots(columns: &[String], types: &[ResultColumn]) -> Vec<Slot> {
    columns
        .iter()
        .map(|c| slot(c, types.iter().find(|t| &t.name == c)))
        .collect()
}

/// A record id: Chroma's are text; a number is written as text.
pub fn record_id(v: &Value) -> Result<J> {
    let id = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    if id.is_empty() {
        return Err(Error::Query(format!(
            "«{}» no es un id de registro de Chroma: tiene que ser un texto.",
            match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }
        )));
    }
    Ok(J::Str(id))
}

/// An embedding as Chroma takes it: a list of numbers.
pub fn embedding(column: &str, v: &Value) -> Result<J> {
    if v.is_null() {
        return Err(Error::Query(format!(
            "«{column}»: Chroma necesita el embedding de cada registro, como una lista de números."
        )));
    }
    match vector::parse_value(v) {
        Some(nums) => Ok(J::Arr(nums.into_iter().map(number).collect())),
        None => Err(Error::Query(format!(
            "«{column}»: un embedding se escribe como una lista de números, por ejemplo [0.1, 0.2]."
        ))),
    }
}

/// A number as short JSON: whole numbers without a fraction.
fn number(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        J::Num((x as i64).into())
    } else {
        serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
    }
}

/// A sparse vector as Chroma takes it (`{"#type": "sparse_vector",
/// "indices": […], "values": […]}`, indices from 0): its own form, or
/// another engine's. pgvector's `sparsevec` text (`{1:0.5,3:2}/5`) numbers
/// positions from 1, so its `{1:0.5}` is index 0; Oracle's SPARSE vector
/// (`[5,[0,2],[0.5,2]]`) numbers them from 0. `None` when `j` is none of
/// these.
pub fn sparse_vector(j: &J) -> Option<J> {
    let tagged = |indices: J, values: J| {
        J::Obj(vec![
            ("#type".into(), J::Str("sparse_vector".into())),
            ("indices".into(), indices),
            ("values".into(), values),
        ])
    };
    let pairs = match j {
        J::Obj(_) if is_sparse(j) => {
            let (i, v) = (j.get("indices")?, j.get("values")?);
            return Some(tagged(i.clone(), v.clone()));
        }
        J::Str(s) => pg_sparse(s)?,
        J::Arr(parts) => oracle_sparse(parts)?,
        _ => return None,
    };
    let (indices, values): (Vec<J>, Vec<J>) = pairs
        .into_iter()
        .map(|(i, x)| Some((J::Num(i.into()), J::Num(serde_json::Number::from_f64(x)?))))
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .unzip();
    Some(tagged(J::Arr(indices), J::Arr(values)))
}

/// pgvector's `sparsevec` text (`{1:0.5,3:2}/5`) as `(index from 0, value)`
/// pairs; `None` when it isn't one (a position of 0 or past the
/// dimensions, a value that isn't a finite number).
fn pg_sparse(text: &str) -> Option<Vec<(u32, f64)>> {
    let (body, dims) = text.trim().rsplit_once('/')?;
    let dims: u64 = dims.trim().parse().ok()?;
    let inner = body.trim().strip_prefix('{')?.strip_suffix('}')?;
    inner
        .split(',')
        .filter(|e| !e.trim().is_empty())
        .map(|e| {
            let (i, x) = e.split_once(':')?;
            let i: u64 = i.trim().parse().ok().filter(|i| (1..=dims).contains(i))?;
            let x: f64 = x.trim().parse().ok().filter(|x: &f64| x.is_finite())?;
            Some((u32::try_from(i - 1).ok()?, x))
        })
        .collect()
}

/// Oracle's SPARSE vector (`[5,[0,2],[0.5,2]]`: the dimensions, the
/// indices from 0, their values) as `(index, value)` pairs; `None` when it
/// isn't one.
fn oracle_sparse(parts: &[J]) -> Option<Vec<(u32, f64)>> {
    let [J::Num(dims), J::Arr(at), J::Arr(values)] = parts else {
        return None;
    };
    let dims = dims.as_u64()?;
    if at.len() != values.len() {
        return None;
    }
    at.iter()
        .zip(values)
        .map(|(i, x)| {
            let i = match i {
                J::Num(n) => n.as_u64().filter(|i| *i < dims)?,
                _ => return None,
            };
            let x = match x {
                J::Num(n) => n.as_f64().filter(|x| x.is_finite())?,
                _ => return None,
            };
            Some((u32::try_from(i).ok()?, x))
        })
        .collect()
}

/// A metadata value as Chroma takes it: a scalar, a list (a cell holding
/// JSON text is the list again), or a sparse vector.
pub fn metadata_value(column: &str, v: &Value, sparse: bool) -> Result<J> {
    let j = J::from_cell(v);
    if sparse {
        return sparse_vector(&j).ok_or_else(|| {
            Error::Query(format!(
                "«{column}»: un vector disperso se escribe {{\"indices\": […], \"values\": […]}}."
            ))
        });
    }
    match &j {
        J::Obj(_) => sparse_vector(&j).filter(|_| is_sparse(&j)).ok_or_else(|| {
            Error::Query(format!(
                "«{column}»: Chroma guarda en los metadatos textos, números, booleanos y listas de uno de ellos, no objetos."
            ))
        }),
        J::Arr(items) if items.iter().any(|i| !i.is_scalar()) => Err(Error::Query(format!(
            "«{column}»: una lista de los metadatos de Chroma tiene solo textos, números o booleanos."
        ))),
        _ => Ok(j),
    }
}

/// A document or uri: text.
pub fn text_of_value(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::String(s) => J::Str(s.clone()),
        other => J::Str(other.to_string()),
    }
}

fn collection_path(target: &ObjectRef) -> Result<String> {
    let name = target.name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta la colección de destino.".into()));
    }
    Ok(format!("/collections/{}", seg(name)))
}

/// A request body with one field per line (`ids`, `embeddings`…), so a
/// long script still reads record by record.
pub fn body(fields: &[(&str, J)]) -> String {
    let lines: Vec<String> = fields
        .iter()
        .map(|(k, v)| format!("  \"{k}\": {}", v.compact()))
        .collect();
    format!("{{\n{}\n}}", lines.join(",\n"))
}

/// Rows as `add` requests of [`ADD_BATCH`] records each. A row without an
/// id gets a new UUID (said in a comment); every row needs its embedding.
pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let path = collection_path(target)?;
    let slots = slots(columns, types);
    if !slots.contains(&Slot::Embedding) {
        return Err(Error::Unsupported(
            "Chroma necesita el embedding de cada registro: sin la columna «embedding» no se insertan filas".into(),
        ));
    }
    let has = |s: &Slot| slots.contains(s);
    let has_meta = slots.iter().any(|s| matches!(s, Slot::Metadata { .. }));
    let mut generated = false;
    let mut reqs = Vec::new();
    for chunk in rows.chunks(ADD_BATCH) {
        let (mut ids, mut embeddings, mut documents, mut uris, mut metas) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for row in chunk {
            let (mut id, mut meta) = (None, Obj::new());
            let (mut document, mut uri, mut emb) = (J::Null, J::Null, None);
            for ((s, c), v) in slots.iter().zip(columns).zip(row) {
                match s {
                    Slot::Id if !v.is_null() => id = Some(record_id(v)?),
                    Slot::Id | Slot::Computed => {}
                    Slot::Document => document = text_of_value(v),
                    Slot::Uri => uri = text_of_value(v),
                    Slot::Embedding => emb = Some(embedding(c, v)?),
                    Slot::Metadata { .. } if v.is_null() => {}
                    Slot::Metadata { key, sparse } => {
                        meta.push((key.clone(), metadata_value(c, v, *sparse)?))
                    }
                }
            }
            ids.push(id.unwrap_or_else(|| {
                generated = true;
                J::Str(uuid::Uuid::new_v4().to_string())
            }));
            embeddings.push(emb.unwrap_or(J::Null));
            documents.push(document);
            uris.push(uri);
            metas.push(if meta.is_empty() {
                J::Null
            } else {
                J::Obj(meta)
            });
        }
        let mut fields = vec![("ids", J::Arr(ids)), ("embeddings", J::Arr(embeddings))];
        if has(&Slot::Document) {
            fields.push(("documents", J::Arr(documents)));
        }
        if has(&Slot::Uri) {
            fields.push(("uris", J::Arr(uris)));
        }
        if has_meta {
            fields.push(("metadatas", J::Arr(metas)));
        }
        reqs.push(format!("POST {path}/add\n{}", body(&fields)));
    }
    let mut out = reqs.join("\n\n");
    if generated {
        out.insert_str(
            0,
            "# Las filas sin id reciben un UUID nuevo como id del registro.\n",
        );
    }
    Ok(out)
}

/// What an update or a delete answers when a row has no id.
pub const NO_ID_TO_UPDATE: &str = "Para actualizar un registro de Chroma hace falta su id.";
pub const NO_ID_TO_DELETE: &str = "Para borrar un registro de Chroma hace falta su id.";

/// The id of a change's row, from its key; `missing`: the refusal without
/// one.
fn key_id(key: &[(String, Value)], missing: &str) -> Result<J> {
    match key.iter().find(|(c, v)| c == "id" && !v.is_null()) {
        Some((_, v)) => record_id(v),
        None => Err(Error::Unsupported(missing.into())),
    }
}

/// Edited rows: one `update` per record, with the metadata keys, document,
/// uri and embedding it changes.
pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let path = collection_path(target)?;
    let mut reqs = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let id = key_id(&ch.key, NO_ID_TO_UPDATE)?;
        let mut meta = Obj::new();
        let mut fields: Vec<(&str, J)> = vec![("ids", J::Arr(vec![id.clone()]))];
        for (c, v) in &ch.set {
            let field = match slot(c, types.iter().find(|t| &t.name == c)) {
                Slot::Id => {
                    if record_id(v)? != id {
                        return Err(Error::Unsupported(
                            "Chroma no cambia el id de un registro: insertalo con el id nuevo y borrá el original".into(),
                        ));
                    }
                    continue;
                }
                Slot::Computed => {
                    return Err(Error::Unsupported(format!(
                        "«{c}» la calcula la consulta: no se guarda en el registro"
                    )))
                }
                Slot::Metadata { key, .. } if v.is_null() => {
                    // Chroma removes a key set to null.
                    meta.push((key, J::Null));
                    continue;
                }
                Slot::Metadata { key, sparse } => {
                    meta.push((key, metadata_value(c, v, sparse)?));
                    continue;
                }
                Slot::Document | Slot::Uri if v.is_null() => {
                    return Err(Error::Unsupported(format!(
                        "Chroma no quita «{c}» de un registro, solo lo reemplaza: escribí un texto vacío"
                    )))
                }
                Slot::Embedding if v.is_null() => {
                    return Err(Error::Unsupported(
                        "Chroma necesita el embedding de cada registro: no se puede dejar vacío".into(),
                    ))
                }
                Slot::Document => ("documents", text_of_value(v)),
                Slot::Uri => ("uris", text_of_value(v)),
                Slot::Embedding => ("embeddings", embedding(c, v)?),
            };
            fields.retain(|(k, _)| *k != field.0);
            fields.push((field.0, J::Arr(vec![field.1])));
        }
        if !meta.is_empty() {
            fields.push(("metadatas", J::Arr(vec![J::Obj(meta)])));
        }
        if fields.len() > 1 {
            reqs.push(format!("POST {path}/update\n{}", body(&fields)));
        }
    }
    Ok(reqs.join("\n\n"))
}

/// The records with these keys, deleted by id ([`DELETE_BATCH`] per
/// request).
pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let path = collection_path(target)?;
    let ids: Vec<J> = keys
        .iter()
        .map(|k| key_id(k, NO_ID_TO_DELETE))
        .collect::<Result<_>>()?;
    Ok(ids
        .chunks(DELETE_BATCH)
        .map(|c| {
            format!(
                "POST {path}/delete\n{}",
                body(&[("ids", J::Arr(c.to_vec()))])
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{VectorElement, VectorMeta};
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "docs".into(),
        }
    }

    fn cols(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn typed(name: &str, vector: Option<VectorMeta>, type_name: &str) -> ResultColumn {
        ResultColumn {
            name: name.into(),
            type_name: type_name.into(),
            vector,
        }
    }

    /// A request's head line and its body.
    fn parts(req: &str) -> (&str, J) {
        let (head, body) = req.split_once('\n').unwrap();
        (head, J::parse(body).unwrap())
    }

    #[test]
    fn where_columns_go() {
        assert_eq!(slot("id", None), Slot::Id);
        assert_eq!(slot("document", None), Slot::Document);
        assert_eq!(slot("uri", None), Slot::Uri);
        assert_eq!(slot("embedding", None), Slot::Embedding);
        assert_eq!(slot("distance", None), Slot::Computed);
        assert_eq!(slot("score", None), Slot::Computed);
        assert_eq!(
            slot("metadata.id", None),
            Slot::Metadata {
                key: "id".into(),
                sparse: false
            }
        );
        assert_eq!(
            slot("title", None),
            Slot::Metadata {
                key: "title".into(),
                sparse: false
            }
        );
        let sp = typed(
            "bm25",
            Some(VectorMeta::sparse(None, VectorElement::F32)),
            "sparse_vector",
        );
        assert_eq!(
            slot("bm25", Some(&sp)),
            Slot::Metadata {
                key: "bm25".into(),
                sparse: true
            }
        );
        assert_eq!(
            slot("bm25", Some(&typed("bm25", None, "sparse_vector"))),
            Slot::Metadata {
                key: "bm25".into(),
                sparse: true
            }
        );
    }

    #[test]
    fn values_as_chroma_takes_them() {
        assert_eq!(record_id(&json!("a")).unwrap(), J::Str("a".into()));
        assert_eq!(record_id(&json!(7)).unwrap(), J::Str("7".into()));
        assert!(record_id(&json!("")).is_err());
        assert!(record_id(&json!([1])).is_err());
        assert_eq!(
            embedding("embedding", &json!("[0.5, 1, -2]"))
                .unwrap()
                .compact(),
            "[0.5,1,-2]"
        );
        assert_eq!(
            embedding("embedding", &json!([1, 2])).unwrap().compact(),
            "[1,2]"
        );
        let e = embedding("embedding", &Value::Null)
            .unwrap_err()
            .to_string();
        assert!(e.contains("embedding"), "{e}");
        assert!(embedding("embedding", &json!("x")).is_err());
        // Metadata: scalars, lists from their text, sparse vectors tagged.
        assert_eq!(
            metadata_value("n", &json!(3), false).unwrap().compact(),
            "3"
        );
        assert_eq!(
            metadata_value("tags", &json!("[\"a\",\"b\"]"), false)
                .unwrap()
                .compact(),
            r#"["a","b"]"#
        );
        assert_eq!(
            metadata_value("t", &json!("hola"), false)
                .unwrap()
                .compact(),
            r#""hola""#
        );
        assert_eq!(
            metadata_value("sp", &json!(r#"{"indices":[1,4],"values":[0.5,2]}"#), true)
                .unwrap()
                .compact(),
            r##"{"#type":"sparse_vector","indices":[1,4],"values":[0.5,2]}"##
        );
        assert!(metadata_value("sp", &json!("nope"), true).is_err());
        // A nested object isn't a metadata value.
        assert!(metadata_value("o", &json!(r#"{"a":1}"#), false).is_err());
    }

    #[test]
    fn sparse_vectors_from_other_engines() {
        let pg = sparse_vector(&J::Str("{1:0.5,3:2}/5".into())).unwrap();
        assert_eq!(
            pg.compact(),
            r##"{"#type":"sparse_vector","indices":[0,2],"values":[0.5,2.0]}"##
        );
        let oracle = sparse_vector(&J::parse("[5,[0,2],[0.5,2]]").unwrap()).unwrap();
        assert_eq!(
            oracle.compact(),
            r##"{"#type":"sparse_vector","indices":[0,2],"values":[0.5,2.0]}"##
        );
        assert!(sparse_vector(&J::Str("{9:1}/5".into())).is_none());
        assert!(sparse_vector(&J::parse("[1,2]").unwrap()).is_none());
    }

    #[test]
    fn inserts_are_adds_of_whole_records() {
        let columns = cols(&[
            "id",
            "document",
            "title",
            "n",
            "metadata.id",
            "distance",
            "embedding",
        ]);
        let script = insert_script(
            &target(),
            &columns,
            &[],
            &[
                vec![
                    json!("a"),
                    json!("uno"),
                    json!("x"),
                    json!(1),
                    json!("sku"),
                    json!(0.1),
                    json!("[1,2]"),
                ],
                vec![
                    json!("b"),
                    Value::Null,
                    Value::Null,
                    json!(2),
                    Value::Null,
                    Value::Null,
                    json!([3, 4]),
                ],
            ],
        )
        .unwrap();
        let (head, body) = parts(&script);
        assert_eq!(head, "POST /collections/docs/add");
        assert_eq!(body.get("ids").unwrap().compact(), r#"["a","b"]"#);
        assert_eq!(body.get("embeddings").unwrap().compact(), "[[1,2],[3,4]]");
        assert_eq!(body.get("documents").unwrap().compact(), r#"["uno",null]"#);
        assert_eq!(
            body.get("metadatas").unwrap().compact(),
            r#"[{"title":"x","n":1,"id":"sku"},{"n":2}]"#
        );
        assert!(body.get("uris").is_none());
        assert!(!script.contains("distance"));
        // One field per line.
        assert!(script.contains("\n  \"ids\": [\"a\",\"b\"],\n"), "{script}");

        // A record without metadata: null; without an id: a new UUID.
        let script = insert_script(
            &target(),
            &cols(&["id", "uri", "embedding"]),
            &[],
            &[vec![Value::Null, json!("s3://x"), json!([1, 2])]],
        )
        .unwrap();
        assert!(script.starts_with("# "), "{script}");
        let body = J::parse(script.split_once("add\n").unwrap().1).unwrap();
        let id = body.at(&["ids"]).and_then(J::as_arr).unwrap()[0].text();
        assert!(crate::paths::is_uuid(&id), "{id}");
        assert_eq!(body.get("uris").unwrap().compact(), r#"["s3://x"]"#);
        assert!(body.get("metadatas").is_none());

        // Batches of ADD_BATCH; and every record needs its embedding.
        let rows: Vec<Vec<Value>> = (0..ADD_BATCH + 1)
            .map(|i| vec![json!(format!("r{i}")), json!([i, 0])])
            .collect();
        let script = insert_script(&target(), &cols(&["id", "embedding"]), &[], &rows).unwrap();
        assert_eq!(script.matches("POST /collections/docs/add").count(), 2);
        let e = insert_script(
            &target(),
            &cols(&["id", "embedding"]),
            &[],
            &[vec![json!("a"), Value::Null]],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("embedding"), "{e}");
        // Without the column at all, Chroma can't insert: Unsupported, so
        // data compare says why instead of failing row by row.
        let e = insert_script(
            &target(),
            &cols(&["id", "title"]),
            &[],
            &[vec![json!("a"), json!("x")]],
        )
        .unwrap_err();
        assert!(
            matches!(&e, Error::Unsupported(m) if m.contains("embedding")),
            "{e:?}"
        );
    }

    #[test]
    fn a_typed_sparse_column_is_written_as_a_sparse_vector() {
        let types = [typed(
            "bm25",
            Some(VectorMeta::sparse(None, VectorElement::F32)),
            "sparse_vector",
        )];
        let script = insert_script(
            &target(),
            &cols(&["id", "embedding", "bm25"]),
            &types,
            &[vec![
                json!("a"),
                json!([1, 2]),
                json!(r#"{"indices":[3],"values":[0.5]}"#),
            ]],
        )
        .unwrap();
        let (_, body) = parts(&script);
        assert_eq!(
            body.get("metadatas").unwrap().compact(),
            r##"[{"bm25":{"#type":"sparse_vector","indices":[3],"values":[0.5]}}]"##
        );
    }

    fn change(key: &str, set: Vec<(&str, Value)>) -> RowChange {
        RowChange {
            key: vec![("id".into(), json!(key))],
            set: set.into_iter().map(|(c, v)| (c.to_string(), v)).collect(),
            row: vec![],
            ..Default::default()
        }
    }

    #[test]
    fn updates_change_what_was_edited() {
        let script = update_script(
            &target(),
            &[
                change(
                    "a",
                    vec![
                        ("title", json!("z")),
                        ("n", Value::Null),
                        ("document", json!("nuevo")),
                        ("embedding", json!("[1,2]")),
                        ("uri", json!("s3://y")),
                    ],
                ),
                change("b", vec![("metadata.document", json!(5))]),
                change("c", vec![]),
            ],
            &[],
        )
        .unwrap();
        let reqs: Vec<&str> = script.split("\n\n").collect();
        assert_eq!(reqs.len(), 2);
        let (head, body) = parts(reqs[0]);
        assert_eq!(head, "POST /collections/docs/update");
        assert_eq!(body.get("ids").unwrap().compact(), r#"["a"]"#);
        assert_eq!(
            body.get("metadatas").unwrap().compact(),
            r#"[{"title":"z","n":null}]"#
        );
        assert_eq!(body.get("documents").unwrap().compact(), r#"["nuevo"]"#);
        assert_eq!(body.get("embeddings").unwrap().compact(), "[[1,2]]");
        assert_eq!(body.get("uris").unwrap().compact(), r#"["s3://y"]"#);
        let (_, body) = parts(reqs[1]);
        assert_eq!(
            body.get("metadatas").unwrap().compact(),
            r#"[{"document":5}]"#
        );
        assert!(body.get("documents").is_none());
    }

    #[test]
    fn what_chroma_cant_change_is_refused_with_the_reason() {
        for (col, v) in [
            ("document", Value::Null),
            ("uri", Value::Null),
            ("embedding", Value::Null),
            ("id", json!("other")),
            ("distance", json!(0.5)),
        ] {
            let e = update_script(&target(), &[change("a", vec![(col, v.clone())])], &[]);
            assert!(matches!(e, Err(Error::Unsupported(_))), "{col}: {e:?}");
        }
        // The same id is no change.
        assert!(update_script(&target(), &[change("a", vec![("id", json!("a"))])], &[]).is_ok());
        let no_key = RowChange {
            key: vec![],
            set: vec![("title".into(), json!("x"))],
            row: vec![],
            ..Default::default()
        };
        // Each refusal for want of the id is its own whole sentence.
        match update_script(&target(), &[no_key], &[]) {
            Err(Error::Unsupported(m)) => assert_eq!(m, NO_ID_TO_UPDATE),
            other => panic!("{other:?}"),
        }
        match delete_script(&target(), &[vec![]]) {
            Err(Error::Unsupported(m)) => assert_eq!(m, NO_ID_TO_DELETE),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn deletes_go_by_id_in_batches() {
        let keys: Vec<Vec<(String, Value)>> = (0..DELETE_BATCH + 2)
            .map(|i| vec![("id".to_string(), json!(format!("r{i}")))])
            .collect();
        let script = delete_script(&target(), &keys).unwrap();
        let reqs: Vec<&str> = script.split("\n\n").collect();
        assert_eq!(reqs.len(), 2);
        let (head, body) = parts(reqs[1]);
        assert_eq!(head, "POST /collections/docs/delete");
        assert_eq!(body.get("ids").unwrap().compact(), r#"["r1000","r1001"]"#);
        assert!(delete_script(&target(), &[vec![]]).is_err());
    }
}
