//! Grid edits and inserts as console requests (what the results grid, the
//! copy and data compare's sync script run):
//!
//! - **Insert:** `POST /indexes/<index>/vectors/upsert` with
//!   [`UPSERT_BATCH`] records per request. An upsert: a record whose id
//!   exists is replaced whole.
//! - **Update:** per record, `POST …/vectors/update` with its id, the
//!   metadata keys that changed (`setMetadata`) and its vectors. Pinecone's
//!   update sets keys but never removes one, nor a sparse vector: a key or a
//!   sparse vector set to null rewrites the record whole (an upsert), from
//!   the row the grid had.
//! - **Delete:** `POST …/vectors/delete` with the ids ([`DELETE_BATCH`] per
//!   request).
//!
//! The requests name no namespace: they run in the tab's (see `route`).
//! Where a column goes ([`Slot`]): `id` is the record's id (text), `values`
//! its dense vector, `sparse_values` its sparse one (a column typed as a
//! vector of either kind too, so another engine's `embedding` column is the
//! record's `values`), `metadata.<key>` the key a result renamed, and any
//! other column a metadata key. Metadata takes text, numbers, booleans and
//! lists of text; anything else (an object, a list of numbers) goes as its
//! JSON text, and a null leaves the key out.

use crate::index::{seg, ID, SCORE, SPARSE, VALUES};
use dbine_driver::{vector, Error, ObjectRef, Result, ResultColumn, RowChange};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// Records per upsert request of an insert script.
pub const UPSERT_BATCH: usize = 100;
/// Ids per delete request (Pinecone's limit).
pub const DELETE_BATCH: usize = 1_000;
/// Pinecone's longest record id, in bytes.
pub const MAX_ID: usize = 512;

/// Where a column's value goes in a record.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Id,
    Metadata(String),
    Values,
    Sparse,
}

/// Where column `name` goes, by its type when known (`ty`).
pub fn slot(name: &str, ty: Option<&ResultColumn>) -> Slot {
    match name {
        ID => return Slot::Id,
        VALUES => return Slot::Values,
        SPARSE => return Slot::Sparse,
        _ => {}
    }
    if let Some(key) = name.strip_prefix("metadata.") {
        return Slot::Metadata(key.to_string());
    }
    if let Some(c) = ty {
        let t = c.type_name.trim().to_ascii_lowercase();
        match &c.vector {
            Some(m) if m.sparse => return Slot::Sparse,
            Some(_) => return Slot::Values,
            None if t.starts_with("sparse") => return Slot::Sparse,
            None if t.starts_with("vector(") || t.starts_with("vector ") || t == "vector" => {
                return Slot::Values
            }
            None => {}
        }
    }
    Slot::Metadata(name.to_string())
}

/// The slots of `columns`, typed by `types` (by name) when given.
pub fn slots(columns: &[String], types: &[ResultColumn]) -> Vec<Slot> {
    columns
        .iter()
        .map(|c| slot(c, types.iter().find(|t| &t.name == c)))
        .collect()
}

/// A record id: text, at most [`MAX_ID`] bytes (a number is its text).
pub fn record_id(v: &Value) -> Result<J> {
    let text = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => {
            return Err(Error::Query(format!(
                "«{other}» no es un id de registro de Pinecone: tiene que ser un texto."
            )))
        }
    };
    if text.is_empty() || text.len() > MAX_ID {
        return Err(Error::Query(format!(
            "El id de un registro de Pinecone tiene entre 1 y {MAX_ID} bytes: «{}».",
            dbine_driver_elasticsearch::http::clip(&text, 40)
        )));
    }
    Ok(J::Str(text))
}

/// A dense vector as Pinecone takes it, or why not. `None`: null.
pub fn dense_value(column: &str, v: &Value) -> Result<Option<J>> {
    if v.is_null() {
        return Ok(None);
    }
    match vector::parse_value(v) {
        Some(nums) => Ok(Some(J::Arr(nums.into_iter().map(number).collect()))),
        None => Err(Error::Query(format!(
            "«{column}»: un vector se escribe como una lista de números, por ejemplo [0.1, 0.2]."
        ))),
    }
}

/// A sparse vector as Pinecone takes it, or why not. `None`: null.
pub fn sparse_value(column: &str, v: &Value) -> Result<Option<J>> {
    if v.is_null() {
        return Ok(None);
    }
    let j = match v {
        // pgvector's text isn't JSON: it stays a string.
        Value::String(s) => J::parse(s.trim()).unwrap_or_else(|_| J::Str(s.clone())),
        other => J::from_cell(other),
    };
    sparse_of(&j).map(Some).ok_or_else(|| {
        Error::Query(format!(
            "«{column}»: un vector disperso se escribe {{\"indices\": […], \"values\": […]}}."
        ))
    })
}

/// A sparse vector as Pinecone takes it, `{"indices": […], "values": […]}`
/// with indices from 0: its own form, or another engine's. pgvector's
/// `sparsevec` text (`{1:0.5,3:2}/5`) numbers positions from 1; Oracle's
/// SPARSE vector (`[5,[0,2],[0.5,2]]`) from 0; a dense vector gives its
/// non-zero positions. `None` when `j` is none of these.
pub fn sparse_of(j: &J) -> Option<J> {
    let pairs = match j {
        J::Obj(_) => {
            let ok = |k: &str| j.get(k).and_then(J::as_arr).is_some();
            return (ok("indices") && ok("values")).then(|| j.clone());
        }
        J::Str(s) => pg_sparse(s)?,
        J::Arr(parts) => oracle_sparse(parts).or_else(|| dense_pairs(parts))?,
        _ => return None,
    };
    let (indices, values): (Vec<J>, Vec<J>) = pairs
        .into_iter()
        .map(|(i, x)| (J::Num(i.into()), number(x)))
        .unzip();
    Some(J::Obj(vec![
        ("indices".into(), J::Arr(indices)),
        ("values".into(), J::Arr(values)),
    ]))
}

/// pgvector's `sparsevec` text (`{1:0.5,3:2}/5`) as `(index from 0, value)`
/// pairs; `None` when it isn't one.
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

/// Oracle's SPARSE vector (`[5,[0,2],[0.5,2]]`) as `(index, value)` pairs.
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

/// A dense vector's non-zero positions.
fn dense_pairs(parts: &[J]) -> Option<Vec<(u32, f64)>> {
    let mut out = Vec::new();
    for (i, x) in parts.iter().enumerate() {
        let x = match x {
            J::Num(n) => n.as_f64().filter(|x| x.is_finite())?,
            _ => return None,
        };
        if x != 0.0 {
            out.push((u32::try_from(i).ok()?, x));
        }
    }
    Some(out)
}

/// A number as short JSON: whole numbers without a fraction.
pub fn number(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        J::Num((x as i64).into())
    } else {
        serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
    }
}

/// A metadata value as Pinecone keeps it (`None`: null, the key is left
/// out).
pub fn metadata_value(v: &J) -> Option<J> {
    match v {
        J::Null => None,
        J::Bool(_) | J::Num(_) | J::Str(_) => Some(v.clone()),
        J::Arr(a) if a.iter().all(|x| matches!(x, J::Str(_))) => Some(v.clone()),
        other => Some(J::Str(other.compact())),
    }
}

/// A record as an upsert takes it.
pub fn record_json(id: J, metadata: Obj, values: Option<J>, sparse: Option<J>) -> J {
    let mut r: Obj = vec![("id".into(), id)];
    if let Some(v) = values {
        r.push(("values".into(), v));
    }
    if let Some(s) = sparse {
        r.push(("sparseValues".into(), s));
    }
    if !metadata.is_empty() {
        r.push(("metadata".into(), J::Obj(metadata)));
    }
    J::Obj(r)
}

fn index_path(target: &ObjectRef) -> Result<String> {
    let name = target.name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta el índice de destino.".into()));
    }
    Ok(format!("/indexes/{}", seg(name)))
}

/// One row's parts: its id (`None` when the row has none), metadata and
/// vectors. Null metadata values and vectors are left out; `skip_score`:
/// a result's `score` column isn't metadata.
type Parts = (Option<J>, Obj, Option<J>, Option<J>);

fn parts(slots: &[Slot], columns: &[String], row: &[Value], skip_score: bool) -> Result<Parts> {
    let (mut id, mut metadata, mut values, mut sparse) = (None, Obj::new(), None, None);
    for ((s, c), v) in slots.iter().zip(columns).zip(row) {
        match s {
            Slot::Id if !v.is_null() => id = Some(record_id(v)?),
            Slot::Id => {}
            Slot::Metadata(k) if skip_score && k == SCORE && c == SCORE => {}
            Slot::Metadata(k) => {
                if let Some(x) = metadata_value(&J::from_cell(v)) {
                    metadata.push((k.clone(), x));
                }
            }
            Slot::Values => values = dense_value(c, v)?.or(values),
            Slot::Sparse => sparse = sparse_value(c, v)?.or(sparse),
        }
    }
    Ok((id, metadata, values, sparse))
}

fn upsert_request(path: &str, records: Vec<J>) -> String {
    let lines: Vec<String> = records
        .iter()
        .map(|r| format!("  {}", r.compact()))
        .collect();
    format!(
        "POST {path}/vectors/upsert\n{{\"vectors\": [\n{}\n]}}",
        lines.join(",\n")
    )
}

/// Rows as upserts of [`UPSERT_BATCH`] records each. A row without an id
/// gets a new UUID (said in a comment).
pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let path = index_path(target)?;
    let slots = slots(columns, types);
    let mut generated = false;
    let mut reqs = Vec::new();
    for chunk in rows.chunks(UPSERT_BATCH) {
        let mut records = Vec::new();
        for row in chunk {
            let (id, metadata, values, sparse) = parts(&slots, columns, row, false)?;
            let id = id.unwrap_or_else(|| {
                generated = true;
                J::Str(uuid::Uuid::new_v4().to_string())
            });
            records.push(record_json(id, metadata, values, sparse));
        }
        reqs.push(upsert_request(&path, records));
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

/// Why an update without the record's id can't run.
const UPDATE_NEEDS_ID: &str = "Para actualizar un registro de Pinecone hace falta su id.";
/// Why a delete without the record's id can't run.
const DELETE_NEEDS_ID: &str = "Para borrar un registro de Pinecone hace falta su id.";

/// The id of a change's row, from its key; `missing`, the whole sentence
/// that says why without it.
fn key_id(key: &[(String, Value)], missing: &str) -> Result<J> {
    match key.iter().find(|(c, v)| c == ID && !v.is_null()) {
        Some((_, v)) => record_id(v),
        None => Err(Error::Unsupported(missing.into())),
    }
}

/// Edited rows: per record, an update of its keys and vectors, or the
/// record written again whole when a key or its sparse vector goes.
pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let path = index_path(target)?;
    let mut reqs = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let id = key_id(&ch.key, UPDATE_NEEDS_ID)?;
        let (mut set, mut values, mut sparse, mut whole) = (Obj::new(), None, None, false);
        for (c, v) in &ch.set {
            match slot(c, types.iter().find(|t| &t.name == c)) {
                Slot::Id => {
                    if record_id(v)? != id {
                        return Err(Error::Unsupported(
                            "Pinecone no cambia el id de un registro: insertalo con el id nuevo y borrá el original".into(),
                        ));
                    }
                }
                Slot::Metadata(k) => match metadata_value(&J::from_cell(v)) {
                    Some(x) => set.push((k, x)),
                    None => whole = true,
                },
                Slot::Values => match dense_value(c, v)? {
                    Some(x) => values = Some(x),
                    None => {
                        return Err(Error::Query(format!(
                            "«{c}»: un registro de Pinecone no se queda sin su vector denso; borralo si ya no va."
                        )))
                    }
                },
                Slot::Sparse => match sparse_value(c, v)? {
                    Some(x) => sparse = Some(x),
                    None => whole = true,
                },
            }
        }
        if whole {
            let row = ch.new_row();
            if row.is_empty() {
                return Err(Error::Unsupported(
                    "Pinecone no quita un campo de la metadata ni el vector disperso con update: hace falta el registro entero para escribirlo de nuevo".into(),
                ));
            }
            let cols: Vec<String> = row.iter().map(|(c, _)| c.clone()).collect();
            let vals: Vec<Value> = row.iter().map(|(_, v)| v.clone()).collect();
            let (_, metadata, values, sparse) = parts(&slots(&cols, types), &cols, &vals, true)?;
            reqs.push(format!(
                "# Pinecone no quita un campo con update: el registro {} se escribe entero.\n{}",
                id.text().replace(['\n', '\r'], " "),
                upsert_request(&path, vec![record_json(id, metadata, values, sparse)])
            ));
            continue;
        }
        let mut body: Obj = vec![("id".into(), id)];
        if let Some(v) = values {
            body.push(("values".into(), v));
        }
        if let Some(s) = sparse {
            body.push(("sparseValues".into(), s));
        }
        if !set.is_empty() {
            body.push(("setMetadata".into(), J::Obj(set)));
        }
        reqs.push(format!(
            "POST {path}/vectors/update\n{}",
            J::Obj(body).compact()
        ));
    }
    Ok(reqs.join("\n\n"))
}

/// The records with these keys, deleted by id.
pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let path = index_path(target)?;
    let ids: Vec<J> = keys
        .iter()
        .map(|k| key_id(k, DELETE_NEEDS_ID))
        .collect::<Result<_>>()?;
    Ok(ids
        .chunks(DELETE_BATCH)
        .map(|c| {
            let body = J::Obj(vec![("ids".into(), J::Arr(c.to_vec()))]);
            format!("POST {path}/vectors/delete\n{}", body.compact())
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
            name: "movies".into(),
        }
    }

    fn typed(name: &str, ty: &str, vector: Option<VectorMeta>) -> ResultColumn {
        ResultColumn {
            name: name.into(),
            type_name: ty.into(),
            vector,
        }
    }

    /// The requests of a script: (head, body).
    fn requests(script: &str) -> Vec<(String, J)> {
        script
            .split("\n\n")
            .map(|r| {
                let r: String = r
                    .lines()
                    .filter(|l| !l.starts_with('#'))
                    .collect::<Vec<_>>()
                    .join("\n");
                let (head, body) = r.split_once('\n').unwrap();
                (head.to_string(), J::parse(body).unwrap())
            })
            .collect()
    }

    #[test]
    fn columns_go_to_their_place() {
        assert_eq!(slot("id", None), Slot::Id);
        assert_eq!(slot("values", None), Slot::Values);
        assert_eq!(slot("sparse_values", None), Slot::Sparse);
        assert_eq!(slot("genre", None), Slot::Metadata("genre".into()));
        assert_eq!(
            slot("metadata.values", None),
            Slot::Metadata("values".into())
        );
        let dense = typed(
            "embedding",
            "vector(3)",
            Some(VectorMeta::dense(Some(3), VectorElement::F32)),
        );
        assert_eq!(slot("embedding", Some(&dense)), Slot::Values);
        let sparse = typed(
            "bm25",
            "sparsevec(10)",
            Some(VectorMeta::sparse(Some(10), VectorElement::F32)),
        );
        assert_eq!(slot("bm25", Some(&sparse)), Slot::Sparse);
        assert_eq!(
            slot("emb", Some(&typed("emb", "vector(768)", None))),
            Slot::Values
        );
        assert_eq!(
            slot("t", Some(&typed("t", "string", None))),
            Slot::Metadata("t".into())
        );
    }

    #[test]
    fn values_as_pinecone_takes_them() {
        assert_eq!(record_id(&json!("a#1")).unwrap(), J::Str("a#1".into()));
        assert_eq!(record_id(&json!(42)).unwrap(), J::Str("42".into()));
        assert!(record_id(&json!("")).is_err());
        assert!(record_id(&json!("x".repeat(513))).is_err());
        assert!(record_id(&json!(true)).is_err());
        assert_eq!(
            dense_value("v", &json!([1, 0.5]))
                .unwrap()
                .unwrap()
                .compact(),
            "[1,0.5]"
        );
        assert_eq!(
            dense_value("v", &json!("[1, 2]"))
                .unwrap()
                .unwrap()
                .compact(),
            "[1,2]"
        );
        assert_eq!(dense_value("v", &Value::Null).unwrap(), None);
        assert!(dense_value("v", &json!("hola")).is_err());
        // Sparse: its own form, pgvector's (from 1), Oracle's, a dense one.
        let s = |v: Value| sparse_value("s", &v).unwrap().unwrap().compact();
        assert_eq!(
            s(json!("{\"indices\":[1,5],\"values\":[0.5,0.25]}")),
            r#"{"indices":[1,5],"values":[0.5,0.25]}"#
        );
        assert_eq!(
            s(json!("{1:0.5,3:2}/5")),
            r#"{"indices":[0,2],"values":[0.5,2]}"#
        );
        assert_eq!(
            s(json!("[5,[0,2],[0.5,2]]")),
            r#"{"indices":[0,2],"values":[0.5,2]}"#
        );
        assert_eq!(
            s(json!([0, 0.5, 0, 2])),
            r#"{"indices":[1,3],"values":[0.5,2]}"#
        );
        assert!(sparse_value("s", &json!("nada")).is_err());
        assert_eq!(sparse_value("s", &Value::Null).unwrap(), None);
        // Metadata: flat values; lists of text; the rest as JSON text.
        let m = |v: Value| metadata_value(&J::from_cell(&v));
        assert_eq!(m(json!("t")), Some(J::Str("t".into())));
        assert_eq!(m(json!(2.5)).unwrap().compact(), "2.5");
        assert_eq!(m(json!(true)), Some(J::Bool(true)));
        assert_eq!(m(json!("[\"a\",\"b\"]")).unwrap().compact(), r#"["a","b"]"#);
        assert_eq!(m(json!([1, 2])), Some(J::Str("[1,2]".into())));
        assert_eq!(m(json!({"a": 1})), Some(J::Str(r#"{"a":1}"#.into())));
        assert_eq!(m(Value::Null), None);
    }

    #[test]
    fn inserts_are_upserts_in_batches() {
        let cols: Vec<String> = ["id", "genre", "values", "sparse_values"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let rows: Vec<Vec<Value>> = (0..UPSERT_BATCH + 1)
            .map(|i| {
                vec![
                    json!(format!("r{i}")),
                    if i == 0 { Value::Null } else { json!("drama") },
                    json!([i, 0]),
                    if i == 0 {
                        json!("{1:0.5}/3")
                    } else {
                        Value::Null
                    },
                ]
            })
            .collect();
        let script = insert_script(&target(), &cols, &[], &rows).unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, "POST /indexes/movies/vectors/upsert");
        let first = &reqs[0].1.get("vectors").unwrap().as_arr().unwrap()[0];
        assert_eq!(
            first.compact(),
            r#"{"id":"r0","values":[0,0],"sparseValues":{"indices":[0],"values":[0.5]}}"#
        );
        let second = &reqs[0].1.get("vectors").unwrap().as_arr().unwrap()[1];
        assert_eq!(
            second.compact(),
            r#"{"id":"r1","values":[1,0],"metadata":{"genre":"drama"}}"#
        );
        assert_eq!(reqs[1].1.get("vectors").unwrap().as_arr().unwrap().len(), 1);
        assert!(reqs[0].1.get("namespace").is_none());
        // Without an id: a new one, said.
        let script = insert_script(
            &target(),
            &cols[1..3],
            &[],
            &[vec![json!("x"), json!([1, 1])]],
        )
        .unwrap();
        assert!(script.starts_with("# "), "{script}");
        let id = requests(&script)[0]
            .1
            .at(&["vectors"])
            .unwrap()
            .as_arr()
            .unwrap()[0]
            .get("id")
            .unwrap()
            .text();
        assert_eq!(id.len(), 36);
    }

    #[test]
    fn updates_set_keys_and_vectors_or_rewrite_the_record() {
        let ch = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![
                ("genre".into(), json!("x")),
                ("values".into(), json!([1, 2])),
            ],
            row: vec![],
            ..Default::default()
        };
        let reqs = requests(&update_script(&target(), &[ch], &[]).unwrap());
        assert_eq!(reqs[0].0, "POST /indexes/movies/vectors/update");
        assert_eq!(
            reqs[0].1.compact(),
            r#"{"id":"a","values":[1,2],"setMetadata":{"genre":"x"}}"#
        );
        // A key set to null: the whole record again, without it.
        let ch = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![("year".into(), Value::Null)],
            row: vec![
                ("id".into(), json!("a")),
                ("score".into(), json!(0.5)),
                ("genre".into(), json!("x")),
                ("year".into(), json!(2020)),
                ("values".into(), json!("[1,2]")),
            ],
            ..Default::default()
        };
        let script = update_script(&target(), &[ch], &[]).unwrap();
        assert!(script.starts_with("# "), "{script}");
        let reqs = requests(&script);
        assert_eq!(reqs[0].0, "POST /indexes/movies/vectors/upsert");
        assert_eq!(
            reqs[0].1.compact(),
            r#"{"vectors":[{"id":"a","values":[1,2],"metadata":{"genre":"x"}}]}"#
        );
        // What can't be.
        let no_row = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![("year".into(), Value::Null)],
            row: vec![],
            ..Default::default()
        };
        assert!(matches!(
            update_script(&target(), &[no_row], &[]),
            Err(Error::Unsupported(_))
        ));
        let renamed = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![("id".into(), json!("b"))],
            row: vec![],
            ..Default::default()
        };
        assert!(matches!(
            update_script(&target(), &[renamed], &[]),
            Err(Error::Unsupported(_))
        ));
        let no_vector = RowChange {
            key: vec![("id".into(), json!("a"))],
            set: vec![("values".into(), Value::Null)],
            row: vec![],
            ..Default::default()
        };
        assert!(matches!(
            update_script(&target(), &[no_vector], &[]),
            Err(Error::Query(_))
        ));
        let no_id = RowChange {
            key: vec![("genre".into(), json!("x"))],
            set: vec![("genre".into(), json!("y"))],
            row: vec![],
            ..Default::default()
        };
        assert!(matches!(
            update_script(&target(), &[no_id], &[]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn deletes_go_by_id() {
        let keys: Vec<Vec<(String, Value)>> = (0..DELETE_BATCH + 1)
            .map(|i| vec![("id".into(), json!(format!("r{i}")))])
            .collect();
        let reqs = requests(&delete_script(&target(), &keys).unwrap());
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, "POST /indexes/movies/vectors/delete");
        assert_eq!(
            reqs[1].1.compact(),
            format!(r#"{{"ids":["r{DELETE_BATCH}"]}}"#)
        );
        assert!(delete_script(&target(), &[vec![("genre".into(), json!("x"))]]).is_err());
    }

    #[test]
    fn a_change_without_its_id_says_why_in_a_whole_sentence() {
        let t = ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "m".into(),
        };
        let change = RowChange {
            key: vec![("genre".into(), serde_json::json!("x"))],
            set: vec![("genre".into(), serde_json::json!("y"))],
            row: vec![],
            ..Default::default()
        };
        let e = update_script(&t, &[change], &[]).unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m == UPDATE_NEEDS_ID),
            "{e:?}"
        );
        let e = delete_script(&t, &[vec![("genre".into(), serde_json::json!("x"))]]).unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m == DELETE_NEEDS_ID),
            "{e:?}"
        );
    }
}
