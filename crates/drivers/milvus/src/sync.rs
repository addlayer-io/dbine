//! Schema sync ("Comparar esquemas") for collections, in console syntax.
//!
//! What Milvus changes in a collection that exists: it adds a field (one
//! that takes nulls or has a default: the entities there get it empty),
//! drops a field, changes a `VarChar`'s `max_length` and an `Array`'s
//! `max_capacity` (`collections/fields/alter_properties`), turns the
//! dynamic field on, sets and drops properties, and drops and creates
//! indexes. A vector index only changes with the collection released, so
//! the script releases it first and loads it again at the end; so does a
//! change of `mmap.enabled`.
//!
//! What it can't change is left as it is, with a warning, never by
//! dropping data: a field's type, dimension, element, key role, partition
//! or clustering key, nullability, default or analyzer; the primary key and
//! `autoID`; turning the dynamic field off; the shards, partitions and
//! consistency; the functions. Those need the collection made again and its
//! entities loaded back (a migration does that).

use crate::collection::Field;
use crate::ddl::{named, plan, req, table_ddl, Plan};
use dbine_driver::{DdlParts, Result, SyncScript, TableChange, TableSchema};
use dbine_driver_elasticsearch::json::{Obj, J};

pub fn sync_script(changes: &[TableChange]) -> Result<SyncScript> {
    let (mut drops, mut alters, mut creates, mut warnings) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for ch in changes {
        match ch {
            TableChange::Create { table } => creates.push(table_ddl(
                table,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )?),
            TableChange::Drop { table } => {
                warnings.push(format!(
                    "Se borra la colección {} con todas sus entidades.",
                    table.name
                ));
                drops.push(table_ddl(
                    table,
                    DdlParts {
                        drop: true,
                        ..Default::default()
                    },
                )?);
            }
            TableChange::Alter { old, new } => alter(old, new, &mut alters, &mut warnings)?,
        }
    }
    Ok(SyncScript {
        statements: [drops, alters, creates].concat(),
        warnings,
    })
}

fn get<'a>(o: &'a Obj, key: &str) -> Option<&'a J> {
    o.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// `j` with every object's keys sorted, to compare.
fn canonical(j: &J) -> J {
    match j {
        J::Obj(o) => {
            let mut o: Obj = o.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
            o.sort_by(|a, b| a.0.cmp(&b.0));
            J::Obj(o)
        }
        J::Arr(a) => J::Arr(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// A field without what can change in place, to compare the rest.
fn fixed(f: &Field) -> Field {
    let mut f = f.clone();
    f.params
        .retain(|(k, _)| !matches!(k.as_str(), "max_length" | "max_capacity"));
    f.params.sort();
    f.description.clear();
    f
}

fn body(collection: &str, extra: Vec<(&str, J)>) -> J {
    let mut o: Obj = vec![("collectionName".into(), J::Str(collection.into()))];
    o.extend(extra.into_iter().map(|(k, v)| (k.to_string(), v)));
    J::Obj(o)
}

fn index_key(j: &J) -> String {
    j.get("indexName")
        .or_else(|| j.get("fieldName"))
        .map(J::text)
        .unwrap_or_default()
}

fn alter(
    old: &TableSchema,
    new: &TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let (op, np): (Plan, Plan) = (plan(old)?, plan(new)?);
    let name = np.name.clone();
    let mut adds = Vec::new();
    let mut field_alters = Vec::new();
    let mut field_drops = Vec::new();

    // Fields.
    for nf in &np.fields {
        match op.field(&nf.name) {
            None if nf.primary => warnings.push(format!(
                "{name}: la clave primaria «{}» no se cambia en una colección existente. Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está.",
                nf.name
            )),
            None if !nf.nullable && nf.default.is_none() => warnings.push(format!(
                "{name}: Milvus agrega solo campos que aceptan nulos o tienen un valor por defecto («{}»). Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está.",
                nf.name
            )),
            None => {
                let mut f = nf.clone();
                f.partition_key = false;
                f.clustering_key = false;
                if nf.partition_key || nf.clustering_key {
                    warnings.push(format!(
                "{name}: «{}» se agrega sin ser clave de partición ni de clustering (solo se fijan al crear la colección). Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está.",
                        nf.name
            ));
                }
                adds.push(req(
                    "collections/fields/add",
                    body(&name, vec![("schema", crate::collection::field_json(&f))]),
                ));
            }
            Some(of) if fixed(of) != fixed(nf) => warnings.push(format!(
                "{name}: el tipo, la dimensión, la nulabilidad, el valor por defecto o el rol de «{}» no cambian en una colección existente. Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está.",
                nf.name
            )),
            Some(of) => {
                let mut params = Obj::new();
                for k in ["max_length", "max_capacity"] {
                    if let Some(v) = nf.param(k).filter(|v| of.param(k) != Some(*v)) {
                        params.push((k.to_string(), crate::collection::param_json(v)));
                    }
                }
                if !params.is_empty() {
                    field_alters.push(req(
                        "collections/fields/alter_properties",
                        body(
                            &name,
                            vec![
                                ("fieldName", J::Str(nf.name.clone())),
                                ("fieldParams", J::Obj(params)),
                            ],
                        ),
                    ));
                }
                if of.description != nf.description {
                    warnings.push(format!(
                        "{name}: la descripción de «{}» no cambia en una colección existente; se deja como está.",
                        nf.name
                    ));
                }
            }
        }
    }
    for of in &op.fields {
        if np.field(&of.name).is_some() {
            continue;
        }
        if of.primary {
            warnings.push(format!(
                "{name}: la clave primaria «{}» no se quita. Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está.",
                of.name
            ));
            continue;
        }
        warnings.push(format!(
            "{name}: se borra el campo «{}» con sus valores (hace falta Milvus 3.0: un servidor 2.x no borra campos, y ahí hay que crear la colección de nuevo).",
            of.name
        ));
        field_drops.push(req(
            "collections/fields/drop",
            body(&name, vec![("fieldName", J::Str(of.name.clone()))]),
        ));
    }

    // The collection's settings.
    let mut props = Obj::new();
    match (op.dynamic.unwrap_or(false), np.dynamic.unwrap_or(false)) {
        (false, true) => props.push(("dynamicfield.enabled".into(), J::Str("true".into()))),
        (true, false) => warnings.push(format!(
            "{name}: el campo dinámico no se apaga en una colección existente. Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está."
        )),
        _ => {}
    }
    if op.auto_id != np.auto_id {
        warnings.push(format!(
            "{name}: autoID se fija al crear la colección. Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está."
        ));
    }
    for k in ["shardsNum", "partitionsNum", "consistencyLevel"] {
        if let Some(v) = get(&np.params, k) {
            if get(&op.params, k) != Some(v) {
                warnings.push(format!(
                "{name}: «{k}» se fija al crear la colección. Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está."
            ));
            }
        }
    }
    if canonical(&J::Arr(op.functions.clone())) != canonical(&J::Arr(np.functions.clone())) {
        warnings.push(format!(
            "{name}: las funciones no cambian en una colección existente. Hay que crear la colección de nuevo y volver a cargar sus entidades; se deja como está."
        ));
    }
    if op.description != np.description {
        warnings.push(format!(
            "{name}: la descripción de la colección no cambia en una colección existente; se deja como está."
        ));
    }
    let all = |p: &Plan| -> Obj {
        let mut o = p.create_properties.clone();
        o.extend(p.properties.clone());
        o.into_iter().map(|(k, v)| (k, J::Str(v.text()))).collect()
    };
    let (oprops, nprops) = (all(&op), all(&np));
    let mut released = false;
    for (k, v) in &nprops {
        if get(&oprops, k) != Some(v) {
            released |= k == "mmap.enabled";
            props.push((k.clone(), v.clone()));
        }
    }
    let gone: Vec<J> = oprops
        .iter()
        .filter(|(k, _)| get(&nprops, k).is_none())
        .map(|(k, _)| {
            released |= k == "mmap.enabled";
            J::Str(k.clone())
        })
        .collect();

    // Indexes, by name.
    let mut index_drops = Vec::new();
    let mut index_creates = Vec::new();
    let is_vector = |p: &Plan, j: &J| {
        j.get("fieldName")
            .map(J::text)
            .and_then(|f| p.field(&f).map(Field::is_vector))
            .unwrap_or(false)
    };
    for oi in &op.indexes {
        let key = index_key(oi);
        match np.indexes.iter().find(|n| index_key(n) == key) {
            Some(ni) if canonical(ni) == canonical(oi) => {}
            found => {
                if found.is_some() {
                    warnings.push(format!(
                        "{name}: el índice «{key}» cambia: se borra y se crea de nuevo (las entidades no cambian; mientras se construye, las búsquedas sobre ese campo no lo usan)."
                    ));
                }
                released |= is_vector(&op, oi);
                index_drops.push(req(
                    "indexes/drop",
                    body(&name, vec![("indexName", J::Str(key))]),
                ));
            }
        }
    }
    for ni in &np.indexes {
        let key = index_key(ni);
        let same = op
            .indexes
            .iter()
            .any(|o| index_key(o) == key && canonical(o) == canonical(ni));
        if !same {
            released |= is_vector(&np, ni)
                && op
                    .field(&ni.get("fieldName").map(J::text).unwrap_or_default())
                    .is_some();
            index_creates.push(ni.clone());
        }
    }

    let mut steps = Vec::new();
    if released {
        warnings.push(format!(
            "{name}: la colección se libera para cambiar sus índices vectoriales o su mmap y se vuelve a cargar al final (mientras tanto no responde consultas)."
        ));
        steps.push(req("collections/release", named(&name)));
    }
    steps.extend(adds);
    steps.extend(field_alters);
    steps.extend(index_drops);
    if !index_creates.is_empty() {
        steps.push(req(
            "indexes/create",
            body(&name, vec![("indexParams", J::Arr(index_creates))]),
        ));
    }
    if !props.is_empty() {
        steps.push(req(
            "collections/alter_properties",
            body(&name, vec![("properties", J::Obj(props))]),
        ));
    }
    if !gone.is_empty() {
        steps.push(req(
            "collections/drop_properties",
            body(&name, vec![("propertyKeys", J::Arr(gone))]),
        ));
    }
    steps.extend(field_drops);
    if released {
        steps.push(req("collections/load", named(&name)));
    }
    out.extend(steps);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, IndexDef, KeyDef, VectorIndex};

    fn col(name: &str, ty: &str, nullable: bool) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            nullable,
            ..Default::default()
        }
    }

    fn vix(col: &str, alg: &str, metric: &str, m: &str) -> IndexDef {
        IndexDef {
            name: col.into(),
            columns: vec![col.into()],
            vector: Some(VectorIndex {
                algorithm: Some(alg.into()),
                metric: Some(metric.into()),
                params: [("m".to_string(), m.to_string())].into_iter().collect(),
            }),
            ..Default::default()
        }
    }

    fn base() -> TableSchema {
        TableSchema {
            kind: "collection".into(),
            name: "docs".into(),
            columns: vec![
                col("id", "Int64", false),
                col("title", "VarChar(100)", false),
                col("old", "Int32", true),
                col("emb", "FloatVector(4)", false),
            ],
            primary_key: Some(KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            indexes: vec![vix("emb", "hnsw", "cosine", "16")],
            ..Default::default()
        }
    }

    fn lines(s: &SyncScript) -> Vec<String> {
        s.statements
            .iter()
            .map(|r| r.lines().next().unwrap().to_string())
            .collect()
    }

    #[test]
    fn what_changes_in_place() {
        let old = base();
        let mut new = base();
        new.columns[1].data_type = "VarChar(200)".into();
        new.columns.remove(2);
        new.columns.push(col("added", "Int64", true));
        new.indexes[0] = vix("emb", "hnsw", "cosine", "32");
        new.indexes.push(IndexDef {
            name: "title_idx".into(),
            columns: vec!["title".into()],
            kind: Some("INVERTED".into()),
            ..Default::default()
        });
        new.options
            .insert("enableDynamicField".into(), "true".into());
        new.options
            .insert("collection.ttl.seconds".into(), "60".into());
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert_eq!(
            lines(&s),
            [
                "POST /v2/vectordb/collections/release",
                "POST /v2/vectordb/collections/fields/add",
                "POST /v2/vectordb/collections/fields/alter_properties",
                "POST /v2/vectordb/indexes/drop",
                "POST /v2/vectordb/indexes/create",
                "POST /v2/vectordb/collections/alter_properties",
                "POST /v2/vectordb/collections/fields/drop",
                "POST /v2/vectordb/collections/load",
            ]
        );
        let body = |i: usize| {
            J::parse(s.statements[i].split_once('\n').unwrap().1)
                .unwrap()
                .compact()
        };
        assert_eq!(
            body(1),
            r#"{"collectionName":"docs","schema":{"fieldName":"added","dataType":"Int64","nullable":true}}"#
        );
        assert_eq!(
            body(2),
            r#"{"collectionName":"docs","fieldName":"title","fieldParams":{"max_length":200}}"#
        );
        assert!(
            body(4).contains(r#""M":32"#) && body(4).contains("title_idx"),
            "{}",
            body(4)
        );
        assert_eq!(
            body(5),
            r#"{"collectionName":"docs","properties":{"dynamicfield.enabled":"true","collection.ttl.seconds":"60"}}"#
        );
        // Dropping a field needs Milvus 3.0: the warning says so.
        assert!(
            s.warnings
                .iter()
                .any(|w| w.contains("«old»") && w.contains("Milvus 3.0")),
            "{:?}",
            s.warnings
        );
        assert!(
            s.warnings.iter().any(|w| w.contains("se libera")),
            "{:?}",
            s.warnings
        );
    }

    #[test]
    fn what_needs_the_collection_made_again_only_warns() {
        let old = base();
        let mut new = base();
        new.columns[3].data_type = "FloatVector(8)".into();
        new.columns[2].nullable = false;
        new.columns.push(col("strict", "Int64", false));
        new.options.insert("shardsNum".into(), "4".into());
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert!(s.statements.is_empty(), "{:?}", s.statements);
        assert_eq!(s.warnings.len(), 4, "{:?}", s.warnings);
        assert!(s.warnings.iter().all(|w| w.contains("se deja como está")));
        // A scalar index alone doesn't release the collection.
        let old = base();
        let mut new = base();
        new.indexes.push(IndexDef {
            name: "title_idx".into(),
            columns: vec!["title".into()],
            kind: Some("INVERTED".into()),
            ..Default::default()
        });
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert_eq!(lines(&s), ["POST /v2/vectordb/indexes/create"]);
        // Nothing different: nothing to do.
        let s = sync_script(&[TableChange::Alter {
            old: base(),
            new: base(),
        }])
        .unwrap();
        assert!(s.statements.is_empty() && s.warnings.is_empty());
    }

    #[test]
    fn creates_and_drops() {
        let s = sync_script(&[
            TableChange::Create { table: base() },
            TableChange::Drop { table: base() },
        ])
        .unwrap();
        assert_eq!(
            lines(&s),
            [
                "POST /v2/vectordb/collections/drop",
                "POST /v2/vectordb/collections/create",
            ]
        );
        assert!(s.statements[1].contains("indexes/create"));
        assert_eq!(s.warnings.len(), 1);
    }
}
