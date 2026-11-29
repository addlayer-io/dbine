//! Grid edits and inserts as console requests (what the results grid, the
//! copy and data compare's sync script run):
//!
//! - **Insert:** `PUT /collections/<c>/points?wait=true` (an upsert) with
//!   [`UPSERT_BATCH`] points per request.
//! - **Update:** per point, `POST …/points/payload` (`set_payload`: only the
//!   keys given change; one set to null is removed, as Qdrant does) and `PUT …/points/vectors` (`update_vectors`); a
//!   vector set to null is dropped with `POST …/points/vectors/delete`.
//! - **Delete:** `POST …/points/delete` with the ids.
//!
//! A row's columns go where the browse took them from ([`Slot`]): `id` is
//! the point's id (an unsigned integer or a UUID; a digit string is the
//! integer), vector columns are vectors (the column type's mark says which;
//! without types only `vector` is, the default vector), `payload.<key>` is
//! the payload key a browse renamed, and every other column is a payload
//! key. Vectors are written by name, the default unnamed one as `""`:
//! Qdrant takes `{"": […]}` for it, and the session renames it when the
//! collection's only vector is a named one called `vector` (both show as
//! the `vector` column, see [`resolve_default_vector`]).

use crate::collection::seg;
use crate::rows::VectorSpec;
use dbine_driver::{vector, Error, ObjectRef, Result, ResultColumn, RowChange};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// Points per upsert request of an insert script.
pub const UPSERT_BATCH: usize = 100;
/// Ids per delete request.
pub const DELETE_BATCH: usize = 1_000;

/// Where a column's value goes in a point.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Id,
    Payload(String),
    /// A vector by its name (`""`: the default one).
    Vector {
        name: String,
        kind: VectorKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorKind {
    Dense,
    Sparse,
    /// Several vectors per point: a list of lists.
    Multi,
}

/// The vector name a column stands for: `vector` is the default one.
pub fn vector_name(column: &str) -> String {
    if column == "vector" {
        String::new()
    } else {
        column.to_string()
    }
}

/// Where column `name` goes, by its type when known (`ty`).
pub fn slot(name: &str, ty: Option<&ResultColumn>) -> Slot {
    if name == "id" {
        return Slot::Id;
    }
    if let Some(key) = name.strip_prefix("payload.") {
        return Slot::Payload(key.to_string());
    }
    let kind = match ty {
        Some(c) => match &c.vector {
            Some(m) if m.sparse => Some(VectorKind::Sparse),
            Some(_) => Some(VectorKind::Dense),
            None if c.type_name.trim().starts_with("multivector") => Some(VectorKind::Multi),
            None if c.type_name.trim().starts_with("sparse_vector") => Some(VectorKind::Sparse),
            None => None,
        },
        None => None,
    };
    match kind {
        Some(kind) => Slot::Vector {
            name: vector_name(name),
            kind,
        },
        // Without types, only the default vector's column is known.
        None if name == "vector" && ty.is_none_or(|c| c.type_name.trim().is_empty()) => {
            Slot::Vector {
                name: String::new(),
                kind: VectorKind::Dense,
            }
        }
        None => Slot::Payload(name.to_string()),
    }
}

/// The slots of `columns`, typed by `types` (by name) when given.
pub fn slots(columns: &[String], types: &[ResultColumn]) -> Vec<Slot> {
    columns
        .iter()
        .map(|c| slot(c, types.iter().find(|t| &t.name == c)))
        .collect()
}

/// A point id: an unsigned integer, or a UUID (in any spelling, written as
/// Qdrant writes it). A string of digits is the integer (big ids reach the
/// grid as text).
pub fn point_id(v: &Value) -> Result<J> {
    let bad = || {
        Error::Query(format!(
            "«{}» no es un id de punto de Qdrant: tiene que ser un entero sin signo o un UUID.",
            match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }
        ))
    };
    match v {
        Value::Number(n) => n.as_u64().map(|u| J::Num(u.into())).ok_or_else(bad),
        Value::String(s) => {
            let t = s.trim();
            if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
                return t
                    .parse::<u64>()
                    .map(|u| J::Num(u.into()))
                    .map_err(|_| bad());
            }
            // As Qdrant writes it back: lower case, with dashes.
            uuid::Uuid::try_parse(t)
                .map(|u| J::Str(u.hyphenated().to_string()))
                .map_err(|_| bad())
        }
        _ => Err(bad()),
    }
}

/// A vector value as Qdrant takes it, or why not. `None`: null (no vector).
pub fn vector_value(column: &str, v: &Value, kind: VectorKind) -> Result<Option<J>> {
    if v.is_null() {
        return Ok(None);
    }
    match kind {
        VectorKind::Dense => match vector::parse_value(v) {
            Some(nums) => Ok(Some(J::Arr(nums.into_iter().map(number).collect()))),
            None => Err(Error::Query(format!(
                "«{column}»: un vector se escribe como una lista de números, por ejemplo [0.1, 0.2]."
            ))),
        },
        VectorKind::Sparse => match sparse_vector(&J::from_cell(v)) {
            Some(j) => Ok(Some(j)),
            None => Err(Error::Query(format!(
                "«{column}»: un vector disperso se escribe {{\"indices\": […], \"values\": […]}}."
            ))),
        },
        VectorKind::Multi => {
            let j = J::from_cell(v);
            match multi_floats(&j) {
                Some(m) => Ok(Some(m)),
                None => Err(Error::Query(format!(
                    "«{column}»: varios vectores por punto se escriben como una lista de listas, por ejemplo [[0.1, 0.2], [0.3, 0.4]]."
                ))),
            }
        }
    }
}

/// A sparse vector as Qdrant takes it, `{"indices": […], "values": […]}`
/// with indices from 0: its own form, or another engine's. pgvector's
/// `sparsevec` text (`{1:0.5,3:2}/5`) numbers positions from 1, so its
/// `{1:0.5}` is index 0; Oracle's SPARSE vector (`[5,[0,2],[0.5,2]]`)
/// numbers them from 0, as Qdrant does, and so does Milvus's
/// (`{"0": 0.5}`); a dense vector gives its non-zero positions. The
/// dimensions those carry are dropped: Qdrant's sparse vectors have none.
/// `None` when `j` is none of these.
pub fn sparse_vector(j: &J) -> Option<J> {
    let pairs = match j {
        J::Obj(o) => {
            let ok = |k: &str| j.get(k).and_then(J::as_arr).is_some();
            if ok("indices") && ok("values") {
                return Some(j.clone());
            }
            milvus_sparse(o)?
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
    Some(J::Obj(vec![
        ("indices".into(), J::Arr(indices)),
        ("values".into(), J::Arr(values)),
    ]))
}

/// Milvus's sparse vector (`{"0": 0.5, "2": 2}`: positions from 0 as its
/// keys, as Qdrant's indices) as `(index, value)` pairs, by index; `None`
/// when it isn't one.
fn milvus_sparse(o: &[(String, J)]) -> Option<Vec<(u32, f64)>> {
    let mut pairs = o
        .iter()
        .map(|(k, x)| {
            let i = k.trim().parse::<u32>().ok()?;
            let x = match x {
                J::Num(n) => n.as_f64().filter(|x| x.is_finite())?,
                _ => return None,
            };
            Some((i, x))
        })
        .collect::<Option<Vec<_>>>()?;
    pairs.sort_by_key(|(i, _)| *i);
    Some(pairs)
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

/// A list of vectors with every number as a float: Qdrant reads a list of
/// lists of whole numbers (`[[1,0],[0,1]]`) as a sparse vector. `None`
/// when it isn't a list of lists of numbers.
pub fn multi_floats(j: &J) -> Option<J> {
    let lists = j.as_arr()?;
    let mut out = Vec::with_capacity(lists.len());
    for l in lists {
        let nums: Option<Vec<J>> = l
            .as_arr()?
            .iter()
            .map(|x| match x {
                J::Num(n) => n
                    .as_f64()
                    .and_then(serde_json::Number::from_f64)
                    .map(J::Num),
                _ => None,
            })
            .collect();
        out.push(J::Arr(nums?));
    }
    Some(J::Arr(out))
}

/// A number as short JSON: whole numbers without a fraction.
fn number(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        J::Num((x as i64).into())
    } else {
        serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
    }
}

fn collection_path(target: &ObjectRef) -> Result<String> {
    let name = target.name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta la colección de destino.".into()));
    }
    Ok(format!("/collections/{}", seg(name)))
}

/// One row as a point: its id (`None` when the row has none), payload and
/// vectors. Null payload values and vectors are left out.
fn point(slots: &[Slot], columns: &[String], row: &[Value]) -> Result<(Option<J>, Obj, Obj)> {
    let (mut id, mut payload, mut vectors) = (None, Obj::new(), Obj::new());
    for ((s, c), v) in slots.iter().zip(columns).zip(row) {
        match s {
            Slot::Id if !v.is_null() => id = Some(point_id(v)?),
            Slot::Id => {}
            Slot::Payload(_) if v.is_null() => {}
            Slot::Payload(k) => payload.push((k.clone(), J::from_cell(v))),
            Slot::Vector { name, kind } => {
                if let Some(x) = vector_value(c, v, *kind)? {
                    vectors.push((name.clone(), x));
                }
            }
        }
    }
    Ok((id, payload, vectors))
}

/// Rows as upserts of [`UPSERT_BATCH`] points each. A row without an id
/// gets a new UUID (said in a comment).
pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let path = collection_path(target)?;
    let slots = slots(columns, types);
    let mut generated = false;
    let mut reqs = Vec::new();
    for chunk in rows.chunks(UPSERT_BATCH) {
        let mut points = Vec::new();
        for row in chunk {
            let (id, payload, vectors) = point(&slots, columns, row)?;
            let id = id.unwrap_or_else(|| {
                generated = true;
                J::Str(uuid::Uuid::new_v4().to_string())
            });
            let mut p: Obj = vec![("id".into(), id)];
            if !payload.is_empty() {
                p.push(("payload".into(), J::Obj(payload)));
            }
            // Qdrant wants the field, empty when the point has no vector.
            p.push(("vector".into(), J::Obj(vectors)));
            points.push(format!("  {}", J::Obj(p).compact()));
        }
        reqs.push(format!(
            "PUT {path}/points?wait=true\n{{\"points\": [\n{}\n]}}",
            points.join(",\n")
        ));
    }
    let mut out = reqs.join("\n\n");
    if generated {
        out.insert_str(
            0,
            "# Las filas sin id reciben un UUID nuevo como id del punto.\n",
        );
    }
    Ok(out)
}

/// The id of a change's row, from its key.
fn key_id(key: &[(String, Value)], what: &str) -> Result<J> {
    match key.iter().find(|(c, v)| c == "id" && !v.is_null()) {
        Some((_, v)) => point_id(v),
        None => Err(Error::Unsupported(format!(
            "para {what} un punto de Qdrant hace falta su id"
        ))),
    }
}

/// Edited rows: per point, its payload keys (`set_payload`), its vectors
/// (`update_vectors`) and the vectors set to null (`delete_vectors`).
pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let path = collection_path(target)?;
    let mut reqs = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let id = key_id(&ch.key, "actualizar")?;
        let (mut payload, mut vectors, mut dropped) = (Obj::new(), Obj::new(), Vec::new());
        for (c, v) in &ch.set {
            match slot(c, types.iter().find(|t| &t.name == c)) {
                Slot::Id => {
                    if point_id(v)? != id {
                        return Err(Error::Unsupported(
                            "Qdrant no cambia el id de un punto: insertalo con el id nuevo y borrá el original".into(),
                        ));
                    }
                }
                Slot::Payload(k) => payload.push((k, J::from_cell(v))),
                Slot::Vector { name, kind } => match vector_value(c, v, kind)? {
                    Some(x) => vectors.push((name, x)),
                    None => dropped.push(J::Str(name)),
                },
            }
        }
        if !payload.is_empty() {
            let body = J::Obj(vec![
                ("payload".into(), J::Obj(payload)),
                ("points".into(), J::Arr(vec![id.clone()])),
            ]);
            reqs.push(format!(
                "POST {path}/points/payload?wait=true\n{}",
                body.compact()
            ));
        }
        if !vectors.is_empty() {
            let p = J::Obj(vec![
                ("id".into(), id.clone()),
                ("vector".into(), J::Obj(vectors)),
            ]);
            let body = J::Obj(vec![("points".into(), J::Arr(vec![p]))]);
            reqs.push(format!(
                "PUT {path}/points/vectors?wait=true\n{}",
                body.compact()
            ));
        }
        if !dropped.is_empty() {
            let body = J::Obj(vec![
                ("points".into(), J::Arr(vec![id.clone()])),
                ("vector".into(), J::Arr(dropped)),
            ]);
            reqs.push(format!(
                "POST {path}/points/vectors/delete?wait=true\n{}",
                body.compact()
            ));
        }
    }
    Ok(reqs.join("\n\n"))
}

/// The points with these keys, deleted by id ([`DELETE_BATCH`] per request).
pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let path = collection_path(target)?;
    let ids: Vec<J> = keys
        .iter()
        .map(|k| key_id(k, "borrar"))
        .collect::<Result<_>>()?;
    Ok(ids
        .chunks(DELETE_BATCH)
        .map(|c| {
            let body = J::Obj(vec![("points".into(), J::Arr(c.to_vec()))]);
            format!("POST {path}/points/delete?wait=true\n{}", body.compact())
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

/// A write request's body with the default vector (`""`) named `vector`,
/// when the collection has no default vector and one named `vector` (both
/// show as the `vector` column). `None`: nothing to change.
pub fn resolve_default_vector(path: &str, body: &str, specs: &[VectorSpec]) -> Option<String> {
    let named = specs.iter().any(|s| s.name == "vector");
    let default = specs.iter().any(|s| s.name.is_empty());
    if !named || default || !body.contains("\"\"") {
        return None;
    }
    let path = path.split('?').next().unwrap_or(path);
    let mut j = J::parse(body).ok()?;
    let mut changed = false;
    let rename_map = |v: &mut J, changed: &mut bool| {
        if let J::Obj(o) = v {
            for (k, _) in o.iter_mut().filter(|(k, _)| k.is_empty()) {
                *k = "vector".into();
                *changed = true;
            }
        }
    };
    let rename_list = |v: &mut J, changed: &mut bool| {
        if let J::Arr(a) = v {
            for x in a.iter_mut().filter(|x| x.as_str() == Some("")) {
                *x = J::Str("vector".into());
                *changed = true;
            }
        }
    };
    let points = |v: &mut J, changed: &mut bool| {
        if let Some(J::Arr(ps)) = get_mut(v, "points") {
            for p in ps {
                if let Some(vec) = get_mut(p, "vector") {
                    rename_map(vec, changed);
                }
            }
        }
    };
    if path.ends_with("/points") || path.ends_with("/points/vectors") {
        points(&mut j, &mut changed);
    } else if path.ends_with("/points/vectors/delete") {
        if let Some(v) = get_mut(&mut j, "vector") {
            rename_list(v, &mut changed);
        }
    } else if path.ends_with("/points/batch") {
        if let Some(J::Arr(ops)) = get_mut(&mut j, "operations") {
            for op in ops {
                for key in ["upsert", "update_vectors"] {
                    if let Some(o) = get_mut(op, key) {
                        points(o, &mut changed);
                    }
                }
                if let Some(v) = get_mut(op, "delete_vectors").and_then(|d| get_mut(d, "vector")) {
                    rename_list(v, &mut changed);
                }
            }
        }
    }
    changed.then(|| j.compact())
}

fn get_mut<'a>(v: &'a mut J, key: &str) -> Option<&'a mut J> {
    match v {
        J::Obj(o) => o.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{VectorElement, VectorMeta};
    use dbine_driver_elasticsearch::console::{self, Command};
    use serde_json::json;

    fn coll(name: &str) -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn cols(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    /// The script's requests, parsed as the console parses them.
    fn requests(script: &str) -> Vec<(String, String, J)> {
        console::parse(script)
            .unwrap()
            .into_iter()
            .map(|c| match c {
                Command::Http(r) => {
                    let body = r.body.as_deref().map(|b| J::parse(b).unwrap());
                    (r.method, r.path, body.unwrap_or(J::Null))
                }
                Command::Sql(s) => panic!("SQL in a script: {s}"),
            })
            .collect()
    }

    fn typed() -> Vec<ResultColumn> {
        vec![
            ResultColumn::new("id", ""),
            ResultColumn::new("title", "string"),
            ResultColumn::new("text", "vector(3)")
                .with_vector(VectorMeta::dense(Some(3), VectorElement::F32)),
            ResultColumn::new("bm25", "sparse_vector")
                .with_vector(VectorMeta::sparse(None, VectorElement::F32)),
            ResultColumn::new("colbert", "multivector"),
            ResultColumn::new("vector", "vector(2)")
                .with_vector(VectorMeta::dense(Some(2), VectorElement::F32)),
        ]
    }

    #[test]
    fn ids_are_unsigned_integers_or_uuids() {
        assert_eq!(point_id(&json!(7)).unwrap(), J::Num(7u64.into()));
        assert_eq!(
            point_id(&json!("18446744073709551615")).unwrap(),
            J::Num(u64::MAX.into())
        );
        let u = "5c56c793-69f3-4fbf-87e6-c4bf54c28c26";
        assert_eq!(point_id(&json!(u)).unwrap(), J::Str(u.into()));
        // A UUID in any spelling is the one Qdrant writes back.
        assert_eq!(
            point_id(&json!("5C56C79369F34FBF87E6C4BF54C28C26")).unwrap(),
            J::Str(u.into())
        );
        for bad in [
            json!(-1),
            json!(1.5),
            json!("abc"),
            json!(true),
            json!(null),
            json!(""),
        ] {
            let e = point_id(&bad).unwrap_err().to_string();
            assert!(e.contains("entero sin signo o un UUID"), "{bad}: {e}");
        }
    }

    #[test]
    fn columns_go_where_the_browse_took_them_from() {
        let t = typed();
        let s = slots(
            &cols(&[
                "id",
                "title",
                "text",
                "bm25",
                "colbert",
                "vector",
                "payload.id",
            ]),
            &t,
        );
        assert_eq!(s[0], Slot::Id);
        assert_eq!(s[1], Slot::Payload("title".into()));
        assert_eq!(
            s[2],
            Slot::Vector {
                name: "text".into(),
                kind: VectorKind::Dense
            }
        );
        assert_eq!(
            s[3],
            Slot::Vector {
                name: "bm25".into(),
                kind: VectorKind::Sparse
            }
        );
        assert_eq!(
            s[4],
            Slot::Vector {
                name: "colbert".into(),
                kind: VectorKind::Multi
            }
        );
        assert_eq!(
            s[5],
            Slot::Vector {
                name: "".into(),
                kind: VectorKind::Dense
            }
        );
        assert_eq!(s[6], Slot::Payload("id".into()));
        // Untyped: only `vector` is a vector; a typed payload column named
        // `vector` (a renamed one would be `payload.vector`) stays payload.
        let s = slots(&cols(&["text", "vector"]), &[]);
        assert_eq!(s[0], Slot::Payload("text".into()));
        assert!(matches!(&s[1], Slot::Vector { name, .. } if name.is_empty()));
        assert_eq!(
            slot("vector", Some(&ResultColumn::new("vector", "integer"))),
            Slot::Payload("vector".into())
        );
    }

    #[test]
    fn inserts_are_upserts_with_vectors_by_name() {
        let script = insert_script(
            &coll("my docs"),
            &cols(&[
                "id", "title", "tags", "text", "bm25", "colbert", "vector", "n",
            ]),
            &typed(),
            &[
                vec![
                    json!(1),
                    json!("uno"),
                    json!("[\"x\",\"y\"]"),
                    json!([0.5, 1.0, -2.0]),
                    json!("{\"indices\":[3,7],\"values\":[0.5,0.2]}"),
                    json!("[[1,0],[0,1]]"),
                    json!("[0.25,0.75]"),
                    json!(null),
                ],
                vec![
                    json!("5c56c793-69f3-4fbf-87e6-c4bf54c28c26"),
                    json!("dos"),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!(3),
                ],
            ],
        )
        .unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 1);
        let (m, p, body) = &reqs[0];
        assert_eq!(
            (m.as_str(), p.as_str()),
            ("PUT", "/collections/my%20docs/points?wait=true")
        );
        let points = body.get("points").and_then(J::as_arr).unwrap();
        assert_eq!(
            points[0].compact(),
            r#"{"id":1,"payload":{"title":"uno","tags":["x","y"]},"vector":{"text":[0.5,1,-2],"bm25":{"indices":[3,7],"values":[0.5,0.2]},"colbert":[[1.0,0.0],[0.0,1.0]],"":[0.25,0.75]}}"#
        );
        // Nulls are left out: no vector at all (Qdrant still wants the
        // field), a payload key less.
        assert_eq!(
            points[1].compact(),
            r#"{"id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","payload":{"title":"dos","n":3},"vector":{}}"#
        );
    }

    #[test]
    fn inserts_batch_and_give_new_ids_a_uuid() {
        let rows: Vec<Vec<Value>> = (0..250).map(|i| vec![json!(i), json!("x")]).collect();
        let script = insert_script(&coll("c"), &cols(&["id", "a"]), &[], &rows).unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 3);
        assert_eq!(
            reqs[2].2.get("points").and_then(J::as_arr).unwrap().len(),
            50
        );
        assert!(!script.starts_with('#'));
        // Without an id column: each point gets a UUID, and the script says so.
        let script = insert_script(&coll("c"), &cols(&["a"]), &[], &[vec![json!(1)]]).unwrap();
        assert!(script.starts_with("# "), "{script}");
        let reqs = requests(&script);
        let id = reqs[0].2.at(&["points"]).and_then(J::as_arr).unwrap()[0]
            .get("id")
            .and_then(J::as_str)
            .unwrap()
            .to_string();
        assert!(uuid::Uuid::try_parse(&id).is_ok(), "{id}");
        // A bad id or a bad vector is an error, before anything runs.
        assert!(insert_script(&coll("c"), &cols(&["id"]), &[], &[vec![json!("x")]]).is_err());
        let e = insert_script(
            &coll("c"),
            &cols(&["id", "text"]),
            &typed(),
            &[vec![json!(1), json!("hola")]],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("«text»"), "{e}");
        let e = insert_script(
            &coll("c"),
            &cols(&["id", "bm25"]),
            &typed(),
            &[vec![json!(1), json!("[1,2]")]],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("indices"), "{e}");
        assert!(insert_script(&coll(" "), &cols(&["id"]), &[], &[vec![json!(1)]]).is_err());
    }

    /// Other engines' sparse vectors, as Qdrant's: pgvector numbers positions
    /// from 1 (its `{1:0.5}` is index 0), Oracle from 0, as Qdrant does; the
    /// dimensions they carry are dropped.
    #[test]
    fn sparse_vectors_come_from_other_engines_too() {
        let s = |v: Value| sparse_vector(&J::from_cell(&v)).map(|j| j.compact());
        let want = Some(r#"{"indices":[0,2],"values":[0.5,0.25]}"#.to_string());
        assert_eq!(s(json!("{1:0.5,3:0.25}/10")), want);
        assert_eq!(s(json!(" { 1: 0.5 , 3:2.5e-1 } / 10 ")), want);
        assert_eq!(s(json!("[10,[0,2],[0.5,0.25]]")), want);
        assert_eq!(s(json!([10, [0, 2], [0.5, 0.25]])), want);
        assert_eq!(
            s(json!("{10:1}/10")),
            Some(r#"{"indices":[9],"values":[1.0]}"#.into())
        );
        let empty = Some(r#"{"indices":[],"values":[]}"#.to_string());
        assert_eq!(s(json!("{}/10")), empty);
        assert_eq!(s(json!("[10,[],[]]")), empty);
        // Milvus's: `{"position": value}`, positions from 0 as Qdrant's.
        assert_eq!(s(json!({"2": 0.25, "0": 0.5})), want);
        assert_eq!(s(json!("{\"0\": 0.5, \"2\": 0.25}")), want);
        assert_eq!(s(json!({})), empty);
        // Its own form, as it came (as text or as JSON).
        assert_eq!(
            s(json!("{\"indices\":[3,7],\"values\":[0.5,0.2]}")),
            Some(r#"{"indices":[3,7],"values":[0.5,0.2]}"#.into())
        );
        assert_eq!(
            s(json!({"indices": [3], "values": [1]})),
            Some(r#"{"indices":[3],"values":[1]}"#.into())
        );
        // Not a sparse vector: a position past the dimensions (or pgvector's
        // 0), lists of different lengths, a value that isn't a number, a
        // dense vector, text.
        for bad in [
            json!("{0:1}/3"),
            json!("{4:1}/3"),
            json!("{1:x}/3"),
            json!("{1:1}"),
            json!("[3,[3],[1]]"),
            json!("[3,[0,1],[1]]"),
            json!("[3,[-1],[1]]"),
            json!("[3,[0],[\"a\"]]"),
            json!("[1,2]"),
            json!("hola"),
            json!({"indices": [1]}),
            json!({"a": 1}),
            json!({"-1": 1}),
            json!({"1": "x"}),
            json!(5),
        ] {
            assert_eq!(s(bad.clone()), None, "{bad}");
        }
        // The insert script writes them as Qdrant's.
        let script = insert_script(
            &coll("c"),
            &cols(&["id", "bm25"]),
            &typed(),
            &[
                vec![json!(1), json!("{1:0.5,3:0.25}/10")],
                vec![json!(2), json!("[10,[0,2],[0.5,0.25]]")],
            ],
        )
        .unwrap();
        let points = requests(&script)[0].2.get("points").unwrap().compact();
        assert_eq!(
            points,
            r#"[{"id":1,"vector":{"bm25":{"indices":[0,2],"values":[0.5,0.25]}}},{"id":2,"vector":{"bm25":{"indices":[0,2],"values":[0.5,0.25]}}}]"#
        );
    }

    #[test]
    fn updates_set_the_payload_and_the_vectors() {
        let changes = vec![
            RowChange {
                key: vec![("id".into(), json!(7))],
                set: vec![
                    ("title".into(), json!("nuevo")),
                    ("meta".into(), json!("{\"a\":1}")),
                    ("n".into(), json!(null)),
                    ("text".into(), json!([1, 2, 3])),
                    ("bm25".into(), json!(null)),
                    ("vector".into(), json!("[0.5,0.5]")),
                ],
                ..Default::default()
            },
            // Nothing set: nothing to do.
            RowChange {
                key: vec![("id".into(), json!(8))],
                ..Default::default()
            },
            RowChange {
                key: vec![("id".into(), json!("9"))],
                set: vec![("text".into(), json!([0, 0, 1]))],
                ..Default::default()
            },
        ];
        let script = update_script(&coll("c"), &changes, &typed()).unwrap();
        let reqs = requests(&script);
        let lines: Vec<(&str, &str, String)> = reqs
            .iter()
            .map(|(m, p, b)| (m.as_str(), p.as_str(), b.compact()))
            .collect();
        assert_eq!(
            lines,
            [
                (
                    "POST",
                    "/collections/c/points/payload?wait=true",
                    r#"{"payload":{"title":"nuevo","meta":{"a":1},"n":null},"points":[7]}"#
                        .to_string()
                ),
                (
                    "PUT",
                    "/collections/c/points/vectors?wait=true",
                    r#"{"points":[{"id":7,"vector":{"text":[1,2,3],"":[0.5,0.5]}}]}"#.to_string()
                ),
                (
                    "POST",
                    "/collections/c/points/vectors/delete?wait=true",
                    r#"{"points":[7],"vector":["bm25"]}"#.to_string()
                ),
                (
                    "PUT",
                    "/collections/c/points/vectors?wait=true",
                    r#"{"points":[{"id":9,"vector":{"text":[0,0,1]}}]}"#.to_string()
                ),
            ]
        );
        // Without the id, or changing it: refused with the reason.
        let no_id = RowChange {
            key: vec![("title".into(), json!("a"))],
            set: vec![("title".into(), json!("b"))],
            ..Default::default()
        };
        assert!(matches!(
            update_script(&coll("c"), &[no_id], &[]),
            Err(Error::Unsupported(_))
        ));
        let new_id = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![("id".into(), json!(2))],
            ..Default::default()
        };
        let e = update_script(&coll("c"), &[new_id], &[])
            .unwrap_err()
            .to_string();
        assert!(e.contains("id"), "{e}");
        // The id given again, unchanged, is fine.
        let same = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![("id".into(), json!("1")), ("a".into(), json!(2))],
            ..Default::default()
        };
        assert_eq!(
            requests(&update_script(&coll("c"), &[same], &[]).unwrap()).len(),
            1
        );
    }

    #[test]
    fn multivectors_are_written_with_floats() {
        // Qdrant reads `[[1,0],[0,1]]` as a sparse vector: whole numbers go
        // as floats.
        assert_eq!(
            vector_value("c", &json!("[[1,0],[0,1]]"), VectorKind::Multi)
                .unwrap()
                .unwrap()
                .compact(),
            "[[1.0,0.0],[0.0,1.0]]"
        );
        assert_eq!(
            vector_value("c", &json!([[0.5, 2]]), VectorKind::Multi)
                .unwrap()
                .unwrap()
                .compact(),
            "[[0.5,2.0]]"
        );
        assert!(vector_value("c", &json!("[[1,\"a\"]]"), VectorKind::Multi).is_err());
    }

    #[test]
    fn deletes_go_by_id() {
        let keys: Vec<Vec<(String, Value)>> = (0..1500)
            .map(|i| {
                vec![
                    ("id".to_string(), json!(i)),
                    ("title".to_string(), json!("x")),
                ]
            })
            .collect();
        let reqs = requests(&delete_script(&coll("c"), &keys).unwrap());
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, "POST");
        assert_eq!(reqs[0].1, "/collections/c/points/delete?wait=true");
        assert_eq!(
            reqs[0].2.get("points").and_then(J::as_arr).unwrap().len(),
            1000
        );
        assert_eq!(
            reqs[1].2.get("points").and_then(J::as_arr).unwrap()[0],
            J::Num(1000u64.into())
        );
        assert!(matches!(
            delete_script(&coll("c"), &[vec![("title".into(), json!("x"))]]),
            Err(Error::Unsupported(_))
        ));
    }

    fn spec(name: &str) -> VectorSpec {
        VectorSpec {
            name: name.into(),
            dims: Some(2),
            elem: VectorElement::F32,
            sparse: false,
            multi: false,
            distance: None,
        }
    }

    #[test]
    fn the_default_vector_is_named_vector_when_that_is_the_collection_s() {
        let named = [spec("vector"), spec("other")];
        let upsert = r#"{"points":[{"id":1,"vector":{"":[1,2],"other":[3,4]}}]}"#;
        assert_eq!(
            resolve_default_vector("/collections/c/points?wait=true", upsert, &named).unwrap(),
            r#"{"points":[{"id":1,"vector":{"vector":[1,2],"other":[3,4]}}]}"#
        );
        assert_eq!(
            resolve_default_vector(
                "/collections/c/points/vectors/delete",
                r#"{"points":[1],"vector":[""]}"#,
                &named
            )
            .unwrap(),
            r#"{"points":[1],"vector":["vector"]}"#
        );
        let batch = r#"{"operations":[{"upsert":{"points":[{"id":1,"vector":{"":[1,2]}}]}},{"delete_vectors":{"points":[1],"vector":[""]}}]}"#;
        assert_eq!(
            resolve_default_vector("/collections/c/points/batch", batch, &named).unwrap(),
            r#"{"operations":[{"upsert":{"points":[{"id":1,"vector":{"vector":[1,2]}}]}},{"delete_vectors":{"points":[1],"vector":["vector"]}}]}"#
        );
        // The collection has a default vector, or no `vector`: as it is.
        assert!(resolve_default_vector("/collections/c/points", upsert, &[spec("")]).is_none());
        assert!(
            resolve_default_vector("/collections/c/points", upsert, &[spec("other")]).is_none()
        );
        // A payload key "" isn't a vector.
        assert!(resolve_default_vector(
            "/collections/c/points/payload",
            r#"{"payload":{"":1},"points":[1]}"#,
            &named
        )
        .is_none());
    }
}
