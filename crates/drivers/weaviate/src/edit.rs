//! Grid edits and inserts as console requests (what the results grid, the
//! copy and data compare's sync script run):
//!
//! - **Insert:** `POST /v1/batch/objects` with [`INSERT_BATCH`] objects per
//!   request. A batch writes an object whole by its id, so an id that exists
//!   is replaced (an upsert).
//! - **Update:** per object, `PATCH /v1/objects/<C>/<id>`: only the
//!   properties and vectors given change; a property set to null is
//!   removed, as Weaviate does. A vector can't be removed that way (Weaviate
//!   keeps it): that is refused with the reason.
//! - **Delete:** `DELETE /v1/batch/objects` with the ids.
//!
//! A tenant's objects carry its name (`tenant`). A row's columns go where
//! the browse took them from ([`Slot`]): `id` is the object's UUID, vector
//! columns are vectors (the column type's mark says which; without types
//! only `vector` is, the default vector), `properties.<name>` is the
//! property a result renamed, the ranking and `_additional.*` columns are
//! left out, and every other column is a property. With the columns' types,
//! each value is written as its property's data type takes it (Weaviate
//! refuses `"5"` for an `int`).

use crate::class::split_tenant;
use crate::rows::RANKS;
use dbine_driver::{vector, Error, ObjectRef, Result, ResultColumn, RowChange};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// Objects per batch request of an insert script.
pub const INSERT_BATCH: usize = 100;
/// Ids per batch delete.
pub const DELETE_BATCH: usize = 1_000;

/// Where a column's value goes in an object.
#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Id,
    /// A property, with its data type when known.
    Prop {
        name: String,
        ty: Option<String>,
    },
    /// A vector by its name (`""`: the default one).
    Vector {
        name: String,
        multi: bool,
    },
    /// Not the object's: a ranking or `_additional` column.
    Skip,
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
    if name.starts_with("_additional.") {
        return Slot::Skip;
    }
    if let Some(p) = name.strip_prefix("properties.") {
        return Slot::Prop {
            name: p.to_string(),
            ty: ty.map(|c| c.type_name.trim().to_string()).filter(|t| {
                !t.is_empty() && !t.starts_with("vector") && !t.starts_with("multivector")
            }),
        };
    }
    if let Some(c) = ty {
        let t = c.type_name.trim();
        if c.vector.is_some() {
            return Slot::Vector {
                name: vector_name(name),
                multi: false,
            };
        }
        if t.starts_with("multivector") {
            return Slot::Vector {
                name: vector_name(name),
                multi: true,
            };
        }
        // The ranks results give (`float` is no data type of Weaviate's).
        if t == "float" && RANKS.contains(&name) {
            return Slot::Skip;
        }
        return Slot::Prop {
            name: name.to_string(),
            ty: (!t.is_empty()).then(|| t.to_string()),
        };
    }
    if name == "vector" {
        return Slot::Vector {
            name: String::new(),
            multi: false,
        };
    }
    Slot::Prop {
        name: name.to_string(),
        ty: None,
    }
}

/// The slots of `columns`, typed by `types` (by name) when given.
pub fn slots(columns: &[String], types: &[ResultColumn]) -> Vec<Slot> {
    columns
        .iter()
        .map(|c| slot(c, types.iter().find(|t| &t.name == c)))
        .collect()
}

/// An object id: a UUID in any spelling, written as Weaviate writes it; a
/// whole number from 0 up (another engine's integer key, a data compare's
/// row) is the UUID that holds it (`1` is
/// `00000000-0000-0000-0000-000000000001`), the same object every time.
pub fn object_id(v: &Value) -> Result<String> {
    let text = match v {
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    };
    if let Ok(u) = uuid::Uuid::try_parse(&text) {
        return Ok(u.hyphenated().to_string());
    }
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = text.parse::<u128>() {
            return Ok(uuid::Uuid::from_u128(n).hyphenated().to_string());
        }
    }
    Err(Error::Query(format!(
        "«{text}» no es un id de Weaviate: tiene que ser un UUID o un entero desde 0."
    )))
}

/// A number as short JSON: whole numbers without a fraction.
pub fn number(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        J::Num((x as i64).into())
    } else {
        serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
    }
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// One element of a primitive type as Weaviate takes it.
fn scalar(column: &str, base: &str, v: &Value) -> Result<J> {
    // Each type's own sentence.
    let shown = text_of(v);
    let not_int = || Error::Query(format!("«{column}» es int: «{shown}» no es un entero."));
    let not_number = || Error::Query(format!("«{column}» es number: «{shown}» no es un número."));
    let not_bool = || {
        Error::Query(format!(
            "«{column}» es boolean: «{shown}» no es true ni false."
        ))
    };
    let not_date = || Error::Query(format!("«{column}» es date: «{shown}» no es una fecha."));
    let not_uuid = || Error::Query(format!("«{column}» es uuid: «{shown}» no es un UUID."));
    Ok(match base {
        "int" => match v {
            Value::Number(n) if n.as_i64().is_some() => J::Num(n.clone()),
            Value::Number(n) if n.as_f64().is_some_and(|f| f.fract() == 0.0) => {
                number(n.as_f64().unwrap_or_default())
            }
            Value::String(s) => J::Num(s.trim().parse::<i64>().map_err(|_| not_int())?.into()),
            _ => return Err(not_int()),
        },
        "number" => {
            let n = match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            }
            .filter(|n| n.is_finite())
            .ok_or_else(not_number)?;
            number(n)
        }
        "boolean" => J::Bool(match v {
            Value::Bool(b) => *b,
            Value::String(s) => s.trim().parse::<bool>().map_err(|_| not_bool())?,
            _ => return Err(not_bool()),
        }),
        "date" => J::Str(crate::browse::rfc3339(&text_of(v)).ok_or_else(not_date)?),
        "uuid" => J::Str(object_id(v).map_err(|_| not_uuid())?),
        // text, blob: as written.
        _ => J::Str(text_of(v)),
    })
}

/// A cross-reference as its beacons: as given, or a UUID (or a list of
/// them) to an object of the property's first collection.
fn references(column: &str, targets: &str, v: &Value) -> Result<J> {
    let first = targets.split(',').next().unwrap_or_default().trim();
    let beacon = |id: &str| -> Result<J> {
        let id = object_id(&Value::String(id.to_string()))?;
        Ok(J::Obj(vec![(
            "beacon".into(),
            J::Str(format!("weaviate://localhost/{first}/{id}")),
        )]))
    };
    let bad = || {
        Error::Query(format!(
            "«{column}» es una referencia: se escribe como el UUID del objeto o como [{{\"beacon\": \"weaviate://localhost/{first}/<id>\"}}]."
        ))
    };
    match J::from_cell(v) {
        J::Str(s) => Ok(J::Arr(vec![beacon(&s).map_err(|_| bad())?])),
        J::Arr(items) => items
            .into_iter()
            .map(|i| match i {
                J::Str(s) => beacon(&s).map_err(|_| bad()),
                o @ J::Obj(_) if o.get("beacon").is_some() => Ok(o),
                _ => Err(bad()),
            })
            .collect::<Result<Vec<_>>>()
            .map(J::Arr),
        _ => Err(bad()),
    }
}

/// A property's value as Weaviate takes it for its data type `ty`.
/// `None`: null.
pub fn prop_value(column: &str, ty: Option<&str>, v: &Value) -> Result<Option<J>> {
    if v.is_null() {
        return Ok(None);
    }
    let Some(ty) = ty else {
        return Ok(Some(J::from_cell(v)));
    };
    if ty.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        return references(column, ty, v).map(Some);
    }
    if let Some(base) = ty.strip_suffix("[]").filter(|b| *b != "object") {
        let items = match v {
            Value::Array(a) => a.clone(),
            Value::String(s) => match serde_json::from_str::<Value>(s.trim()) {
                Ok(Value::Array(a)) => a,
                _ => {
                    return Err(Error::Query(format!(
                        "«{column}» es {ty}: se escribe como una lista JSON, por ejemplo [\"a\", \"b\"]."
                    )))
                }
            },
            other => vec![other.clone()],
        };
        return items
            .iter()
            .map(|x| scalar(column, base, x))
            .collect::<Result<Vec<_>>>()
            .map(|a| Some(J::Arr(a)));
    }
    match ty {
        "object" | "object[]" | "geoCoordinates" | "phoneNumber" => Ok(Some(J::from_cell(v))),
        base => scalar(column, base, v).map(Some),
    }
}

/// A vector value as Weaviate takes it, or why not. `None`: null.
pub fn vector_value(column: &str, v: &Value, multi: bool) -> Result<Option<J>> {
    if v.is_null() {
        return Ok(None);
    }
    if !multi {
        return match vector::parse_value(v) {
            Some(nums) => Ok(Some(J::Arr(nums.into_iter().map(number).collect()))),
            None => Err(Error::Query(format!(
                "«{column}»: un vector se escribe como una lista de números, por ejemplo [0.1, 0.2]."
            ))),
        };
    }
    let bad = || {
        Error::Query(format!(
            "«{column}»: varios vectores por objeto se escriben como una lista de listas, por ejemplo [[0.1, 0.2], [0.3, 0.4]]."
        ))
    };
    let j = J::from_cell(v);
    let lists = j.as_arr().ok_or_else(bad)?;
    let mut out = Vec::with_capacity(lists.len());
    for l in lists {
        let nums: Option<Vec<J>> = l
            .as_arr()
            .ok_or_else(bad)?
            .iter()
            .map(|x| match x {
                J::Num(n) => n
                    .as_f64()
                    .and_then(serde_json::Number::from_f64)
                    .map(J::Num),
                _ => None,
            })
            .collect();
        out.push(J::Arr(nums.ok_or_else(bad)?));
    }
    Ok(Some(J::Arr(out)))
}

/// The collection and tenant a target names.
pub fn target_of(target: &ObjectRef) -> Result<(String, Option<String>)> {
    let (class, tenant) = if target.kind == crate::TENANT {
        let (c, t) = split_tenant(target.name.trim());
        (c.to_string(), t.map(str::to_string))
    } else {
        (target.name.trim().to_string(), None)
    };
    if class.is_empty() {
        return Err(Error::Query("Falta la colección de destino.".into()));
    }
    Ok((class, tenant))
}

/// The head of an object: its collection and tenant.
fn head(class: &str, tenant: Option<&str>) -> Obj {
    let mut o: Obj = vec![("class".into(), J::Str(class.into()))];
    if let Some(t) = tenant {
        o.push(("tenant".into(), J::Str(t.into())));
    }
    o
}

/// A row's properties, named vectors and default vector, from its values;
/// `nulls`: keep the properties set to null (a `PATCH` removes them).
fn parts(
    slots: &[Slot],
    columns: &[String],
    row: &[Value],
    nulls: bool,
) -> Result<(Option<String>, Obj, Obj, Option<J>)> {
    let (mut id, mut props, mut vectors, mut default) = (None, Obj::new(), Obj::new(), None);
    for ((s, c), v) in slots.iter().zip(columns).zip(row) {
        match s {
            Slot::Id if !v.is_null() => id = Some(object_id(v)?),
            Slot::Id | Slot::Skip => {}
            Slot::Prop { name, ty } => match prop_value(c, ty.as_deref(), v)? {
                Some(x) => props.push((name.clone(), x)),
                None if nulls => props.push((name.clone(), J::Null)),
                None => {}
            },
            Slot::Vector { name, multi } => match vector_value(c, v, *multi)? {
                Some(x) if name.is_empty() => default = Some(x),
                Some(x) => vectors.push((name.clone(), x)),
                None if nulls => {
                    return Err(Error::Unsupported(format!(
                        "Weaviate no borra un vector de un objeto («{c}»): hay que reemplazar el objeto entero (PUT /v1/objects/<colección>/<id>) sin ese vector"
                    )))
                }
                None => {}
            },
        }
    }
    Ok((id, props, vectors, default))
}

/// Rows as batches of [`INSERT_BATCH`] objects each. A row without an id
/// gets a new UUID (said in a comment).
pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let (class, tenant) = target_of(target)?;
    let slots = slots(columns, types);
    let mut generated = false;
    let mut reqs = Vec::new();
    for chunk in rows.chunks(INSERT_BATCH) {
        let mut objects = Vec::new();
        for row in chunk {
            let (id, props, vectors, default) = parts(&slots, columns, row, false)?;
            let id = id.unwrap_or_else(|| {
                generated = true;
                uuid::Uuid::new_v4().to_string()
            });
            let mut o = head(&class, tenant.as_deref());
            o.push(("id".into(), J::Str(id)));
            if !props.is_empty() {
                o.push(("properties".into(), J::Obj(props)));
            }
            if !vectors.is_empty() {
                o.push(("vectors".into(), J::Obj(vectors)));
            }
            if let Some(d) = default {
                o.push(("vector".into(), d));
            }
            objects.push(format!("  {}", J::Obj(o).compact()));
        }
        reqs.push(format!(
            "POST /v1/batch/objects\n{{\"objects\": [\n{}\n]}}",
            objects.join(",\n")
        ));
    }
    let mut out = reqs.join("\n\n");
    if generated {
        out.insert_str(
            0,
            "# Las filas sin id reciben un UUID nuevo como id del objeto.\n",
        );
    }
    Ok(out)
}

/// The id of a change's row, from its key; `missing` says why it's needed.
fn key_id(key: &[(String, Value)], missing: &str) -> Result<String> {
    match key.iter().find(|(c, v)| c == "id" && !v.is_null()) {
        Some((_, v)) => object_id(v),
        None => Err(Error::Unsupported(missing.to_string())),
    }
}

fn tenant_query(tenant: Option<&str>) -> String {
    tenant.map(|t| format!("?tenant={t}")).unwrap_or_default()
}

/// Edited rows: per object, a `PATCH` of the properties and vectors set.
pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let (class, tenant) = target_of(target)?;
    let mut reqs = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let id = key_id(
            &ch.key,
            "para actualizar un objeto de Weaviate hace falta su id",
        )?;
        let columns: Vec<String> = ch.set.iter().map(|(c, _)| c.clone()).collect();
        let values: Vec<Value> = ch.set.iter().map(|(_, v)| v.clone()).collect();
        let slots = slots(&columns, types);
        let (new_id, props, vectors, default) = parts(&slots, &columns, &values, true)?;
        if new_id.is_some_and(|n| n != id) {
            return Err(Error::Unsupported(
                "Weaviate no cambia el id de un objeto: insertalo con el id nuevo y borrá el original".into(),
            ));
        }
        if props.is_empty() && vectors.is_empty() && default.is_none() {
            continue;
        }
        let mut body = head(&class, tenant.as_deref());
        if !props.is_empty() {
            body.push(("properties".into(), J::Obj(props)));
        }
        if !vectors.is_empty() {
            body.push(("vectors".into(), J::Obj(vectors)));
        }
        if let Some(d) = default {
            body.push(("vector".into(), d));
        }
        reqs.push(format!(
            "PATCH /v1/objects/{class}/{id}{}\n{}",
            tenant_query(tenant.as_deref()),
            J::Obj(body).compact()
        ));
    }
    Ok(reqs.join("\n\n"))
}

/// The objects with these keys, deleted by id ([`DELETE_BATCH`] per
/// request).
pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let (class, tenant) = target_of(target)?;
    let ids: Vec<J> = keys
        .iter()
        .map(|k| key_id(k, "para borrar un objeto de Weaviate hace falta su id").map(J::Str))
        .collect::<Result<_>>()?;
    Ok(ids
        .chunks(DELETE_BATCH)
        .map(|c| {
            let body = J::Obj(vec![(
                "match".into(),
                J::Obj(vec![
                    ("class".into(), J::Str(class.clone())),
                    (
                        "where".into(),
                        J::Obj(vec![
                            ("path".into(), J::Arr(vec![J::Str("id".into())])),
                            ("operator".into(), J::Str("ContainsAny".into())),
                            ("valueTextArray".into(), J::Arr(c.to_vec())),
                        ]),
                    ),
                ]),
            )]);
            format!(
                "DELETE /v1/batch/objects{}\n{}",
                tenant_query(tenant.as_deref()),
                body.compact()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::{self, Unit};
    use dbine_driver::{VectorElement, VectorMeta};
    use serde_json::json;

    fn coll(name: &str) -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn tenant(name: &str) -> ObjectRef {
        ObjectRef {
            kind: "tenant".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn cols(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    /// The script's requests, as the console reads them.
    fn requests(script: &str) -> Vec<(String, String, J)> {
        console::parse_located(script)
            .unwrap()
            .into_iter()
            .map(|l| match l.unit {
                Unit::Rest(r) => {
                    let body = r.body.as_deref().map(|b| J::parse(b).unwrap());
                    (r.method, r.path, body.unwrap_or(J::Null))
                }
                other => panic!("not a request: {other:?}"),
            })
            .collect()
    }

    fn typed() -> Vec<ResultColumn> {
        vec![
            ResultColumn::new("id", "uuid"),
            ResultColumn::new("distance", "float"),
            ResultColumn::new("title", "text"),
            ResultColumn::new("n", "int"),
            ResultColumn::new("price", "number"),
            ResultColumn::new("ok", "boolean"),
            ResultColumn::new("when", "date"),
            ResultColumn::new("tags", "text[]"),
            ResultColumn::new("nums", "int[]"),
            ResultColumn::new("meta", "object"),
            ResultColumn::new("by", "Author"),
            ResultColumn::new("text", "vector(3)")
                .with_vector(VectorMeta::dense(Some(3), VectorElement::F32)),
            ResultColumn::new("colbert", "multivector(2)"),
            ResultColumn::new("vector", "vector(2)")
                .with_vector(VectorMeta::dense(Some(2), VectorElement::F32)),
            ResultColumn::new("_additional.creationTimeUnix", "text"),
        ]
    }

    const U1: &str = "00000000-0000-0000-0000-000000000001";

    #[test]
    fn ids_are_uuids() {
        assert_eq!(object_id(&json!(U1)).unwrap(), U1);
        assert_eq!(
            object_id(&json!("5C56C79369F34FBF87E6C4BF54C28C26")).unwrap(),
            "5c56c793-69f3-4fbf-87e6-c4bf54c28c26"
        );
        // A whole number is the UUID that holds it (another engine's
        // integer key, a data compare's row): the same object each time.
        assert_eq!(object_id(&json!(1)).unwrap(), U1);
        assert_eq!(
            object_id(&json!("255")).unwrap(),
            "00000000-0000-0000-0000-0000000000ff"
        );
        assert_eq!(
            object_id(&json!(u64::MAX)).unwrap(),
            "00000000-0000-0000-ffff-ffffffffffff"
        );
        for bad in [
            json!(-1),
            json!(1.5),
            json!("abc"),
            json!(null),
            json!(""),
            json!("1e3"),
        ] {
            let e = object_id(&bad).unwrap_err().to_string();
            assert!(e.contains("UUID"), "{bad}: {e}");
        }
    }

    #[test]
    fn columns_go_where_the_browse_took_them_from() {
        let t = typed();
        let s = slots(
            &cols(&[
                "id",
                "distance",
                "title",
                "text",
                "colbert",
                "vector",
                "properties.vector",
                "_additional.creationTimeUnix",
            ]),
            &t,
        );
        assert_eq!(s[0], Slot::Id);
        assert_eq!(s[1], Slot::Skip);
        assert_eq!(
            s[2],
            Slot::Prop {
                name: "title".into(),
                ty: Some("text".into())
            }
        );
        assert_eq!(
            s[3],
            Slot::Vector {
                name: "text".into(),
                multi: false
            }
        );
        assert_eq!(
            s[4],
            Slot::Vector {
                name: "colbert".into(),
                multi: true
            }
        );
        assert_eq!(
            s[5],
            Slot::Vector {
                name: "".into(),
                multi: false
            }
        );
        assert_eq!(
            s[6],
            Slot::Prop {
                name: "vector".into(),
                ty: None
            }
        );
        assert_eq!(s[7], Slot::Skip);
        // Untyped: only `vector` is a vector, and `score` a property.
        let s = slots(&cols(&["text", "vector", "score"]), &[]);
        assert!(matches!(&s[0], Slot::Prop { name, ty: None } if name == "text"));
        assert!(matches!(&s[1], Slot::Vector { name, .. } if name.is_empty()));
        assert!(matches!(&s[2], Slot::Prop { name, .. } if name == "score"));
    }

    #[test]
    fn inserts_are_batches_with_each_value_typed() {
        let script = insert_script(
            &coll("Article"),
            &cols(&[
                "id", "distance", "title", "n", "price", "ok", "when", "tags", "nums", "meta", "by",
                "text", "colbert", "vector",
            ]),
            &typed(),
            &[
                vec![
                    json!(U1),
                    json!(0.5),
                    json!("[uno]"),
                    json!("5"),
                    json!(3),
                    json!("true"),
                    json!("2024-01-31 10:00:00"),
                    json!("[\"x\",\"y\"]"),
                    json!("[1,\"2\"]"),
                    json!("{\"a\":1}"),
                    json!("00000000-0000-0000-0000-0000000000a1"),
                    json!([0.5, 1.0, -2.0]),
                    json!("[[1,0],[0,1]]"),
                    json!("[0.25,0.75]"),
                ],
                vec![
                    json!("00000000-0000-0000-0000-000000000002"),
                    json!(null),
                    json!("dos"),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!(null),
                    json!("[{\"beacon\":\"weaviate://localhost/Author/00000000-0000-0000-0000-0000000000a2\"}]"),
                    json!(null),
                    json!(null),
                    json!(null),
                ],
            ],
        )
        .unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 1);
        let (m, p, body) = &reqs[0];
        assert_eq!((m.as_str(), p.as_str()), ("POST", "/v1/batch/objects"));
        let objects = body.get("objects").and_then(J::as_arr).unwrap();
        assert_eq!(
            objects[0].compact(),
            concat!(
                r#"{"class":"Article","id":"00000000-0000-0000-0000-000000000001","properties":{"title":"[uno]","n":5,"price":3,"ok":true,"#,
                r#""when":"2024-01-31T10:00:00Z","tags":["x","y"],"nums":[1,2],"meta":{"a":1},"#,
                r#""by":[{"beacon":"weaviate://localhost/Author/00000000-0000-0000-0000-0000000000a1"}]},"#,
                r#""vectors":{"text":[0.5,1,-2],"colbert":[[1.0,0.0],[0.0,1.0]]},"vector":[0.25,0.75]}"#
            )
        );
        assert_eq!(
            objects[1].compact(),
            r#"{"class":"Article","id":"00000000-0000-0000-0000-000000000002","properties":{"title":"dos","by":[{"beacon":"weaviate://localhost/Author/00000000-0000-0000-0000-0000000000a2"}]}}"#
        );
    }

    #[test]
    fn inserts_batch_go_to_the_tenant_and_give_new_ids_a_uuid() {
        let rows: Vec<Vec<Value>> = (0..250)
            .map(|i| {
                vec![
                    json!(format!("00000000-0000-0000-0000-{i:012}")),
                    json!("x"),
                ]
            })
            .collect();
        let script =
            insert_script(&tenant("Article/acme"), &cols(&["id", "a"]), &[], &rows).unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 3);
        let last = reqs[2].2.get("objects").and_then(J::as_arr).unwrap();
        assert_eq!(last.len(), 50);
        assert_eq!(last[0].get("tenant").and_then(J::as_str), Some("acme"));
        assert_eq!(last[0].get("class").and_then(J::as_str), Some("Article"));
        assert!(!script.starts_with('#'));
        let script = insert_script(&coll("A"), &cols(&["a"]), &[], &[vec![json!(1)]]).unwrap();
        assert!(script.starts_with("# "), "{script}");
        let reqs = requests(&script);
        let id = reqs[0].2.get("objects").and_then(J::as_arr).unwrap()[0]
            .get("id")
            .and_then(J::as_str)
            .unwrap()
            .to_string();
        assert!(uuid::Uuid::try_parse(&id).is_ok(), "{id}");
        // A bad id, value or vector is an error, before anything runs.
        assert!(insert_script(&coll("A"), &cols(&["id"]), &[], &[vec![json!("x")]]).is_err());
        let e = insert_script(
            &coll("A"),
            &cols(&["id", "n"]),
            &typed(),
            &[vec![json!(U1), json!("cinco")]],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("«n»") && e.contains("entero"), "{e}");
        let e = insert_script(
            &coll("A"),
            &cols(&["id", "text"]),
            &typed(),
            &[vec![json!(U1), json!("hola")]],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("«text»"), "{e}");
        assert!(insert_script(&coll(" "), &cols(&["id"]), &[], &[vec![json!(U1)]]).is_err());
    }

    #[test]
    fn updates_patch_what_changed() {
        let changes = vec![
            RowChange {
                key: vec![("id".into(), json!(U1))],
                set: vec![
                    ("title".into(), json!("nuevo")),
                    ("n".into(), json!(null)),
                    ("text".into(), json!([1, 2, 3])),
                    ("vector".into(), json!("[0.5,0.5]")),
                    ("distance".into(), json!(0.1)),
                ],
                ..Default::default()
            },
            RowChange {
                key: vec![("id".into(), json!(U1))],
                ..Default::default()
            },
        ];
        let script = update_script(&tenant("Article/acme"), &changes, &typed()).unwrap();
        let reqs = requests(&script);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "PATCH");
        assert_eq!(reqs[0].1, format!("/v1/objects/Article/{U1}?tenant=acme"));
        assert_eq!(
            reqs[0].2.compact(),
            r#"{"class":"Article","tenant":"acme","properties":{"title":"nuevo","n":null},"vectors":{"text":[1,2,3]},"vector":[0.5,0.5]}"#
        );
        // Refused with the reason: no id, a new id, a vector removed.
        let no_id = RowChange {
            key: vec![("title".into(), json!("a"))],
            set: vec![("title".into(), json!("b"))],
            ..Default::default()
        };
        assert!(matches!(
            update_script(&coll("A"), &[no_id], &[]),
            Err(Error::Unsupported(_))
        ));
        let new_id = RowChange {
            key: vec![("id".into(), json!(U1))],
            set: vec![("id".into(), json!("00000000-0000-0000-0000-000000000009"))],
            ..Default::default()
        };
        assert!(update_script(&coll("A"), &[new_id], &[]).is_err());
        let no_vector = RowChange {
            key: vec![("id".into(), json!(U1))],
            set: vec![("text".into(), json!(null))],
            ..Default::default()
        };
        let e = update_script(&coll("A"), &[no_vector], &typed()).unwrap_err();
        assert!(
            matches!(&e, Error::Unsupported(m) if m.contains("vector")),
            "{e:?}"
        );
        // The id given again, unchanged, is fine.
        let same = RowChange {
            key: vec![("id".into(), json!(U1))],
            set: vec![
                ("id".into(), json!(U1.to_uppercase())),
                ("a".into(), json!(2)),
            ],
            ..Default::default()
        };
        assert_eq!(
            requests(&update_script(&coll("A"), &[same], &[]).unwrap()).len(),
            1
        );
    }

    #[test]
    fn deletes_go_by_id_in_batches() {
        let keys: Vec<Vec<(String, Value)>> = (0..1500)
            .map(|i| {
                vec![(
                    "id".to_string(),
                    json!(format!("00000000-0000-0000-0000-{i:012}")),
                )]
            })
            .collect();
        let reqs = requests(&delete_script(&tenant("Article/acme"), &keys).unwrap());
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, "DELETE");
        assert_eq!(reqs[0].1, "/v1/batch/objects?tenant=acme");
        let m = reqs[0].2.get("match").unwrap();
        assert_eq!(m.get("class").and_then(J::as_str), Some("Article"));
        assert_eq!(
            m.at(&["where", "operator"]).and_then(J::as_str),
            Some("ContainsAny")
        );
        assert_eq!(
            m.at(&["where", "valueTextArray"])
                .and_then(J::as_arr)
                .unwrap()
                .len(),
            1000
        );
        assert!(matches!(
            delete_script(&coll("A"), &[vec![("title".into(), json!("x"))]]),
            Err(Error::Unsupported(_))
        ));
    }
}
