//! Schema sync ("Comparar esquemas") for collections, in console syntax.
//!
//! What Weaviate changes in place:
//!
//! - a new property: `POST /v1/schema/<C>/properties`;
//! - a property's inverted index turned off: `DELETE
//!   /v1/schema/<C>/properties/<p>/index/<filterable|searchable|rangeFilters>`;
//! - the rest, in one `PUT /v1/schema/<C>` with the whole new definition:
//!   descriptions, a new named vector, a vector index's mutable settings (`ef`,
//!   the dynamic `ef`, `flatSearchCutoff`, the quantization…), the inverted
//!   index (BM25, stop words), replication and the tenants' automatic
//!   creation and activation.
//!
//! What it can't change in a collection that exists (a property's type,
//! tokenization or nested properties, an index turned on, a property or a
//! vector removed, a vector's index type, distance, `maxConnections`,
//! `efConstruction`, vectorizer or multivector setting, multi-tenancy, the
//! shards) makes the script drop the collection and create it again, with a
//! warning: its objects are lost (a migration copies them).

use crate::ddl::{class_json, class_name, table_ddl};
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
                    "Se borra la colección {} con todos sus objetos.",
                    class_name(&table.name)?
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

/// `v` with its objects' keys sorted, at any depth: two definitions
/// compare by content.
fn sorted(v: &J) -> J {
    match v {
        J::Obj(o) => {
            let mut o: Obj = o.iter().map(|(k, x)| (k.clone(), sorted(x))).collect();
            o.sort_by(|a, b| a.0.cmp(&b.0));
            J::Obj(o)
        }
        J::Arr(a) => J::Arr(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// A class to compare: keys sorted, its properties by name (their order
/// is the server's, not something a sync changes).
fn canonical(class: &J) -> J {
    let mut c = sorted(class);
    if let J::Obj(o) = &mut c {
        if let Some((_, J::Arr(props))) = o.iter_mut().find(|(k, _)| k == "properties") {
            props.sort_by_key(|p| p.get("name").map(J::text).unwrap_or_default());
        }
    }
    c
}

fn get<'a>(v: &'a J, path: &[&str]) -> Option<&'a J> {
    v.at(path)
}

fn same(a: Option<&J>, b: Option<&J>) -> bool {
    a.map(sorted) == b.map(sorted)
}

fn list(v: &J, key: &str) -> Vec<J> {
    v.get(key)
        .and_then(J::as_arr)
        .map(<[J]>::to_vec)
        .unwrap_or_default()
}

fn named<'a>(items: &'a [J], name: &str) -> Option<&'a J> {
    items
        .iter()
        .find(|p| p.get("name").and_then(J::as_str) == Some(name))
}

fn on(v: Option<&J>) -> bool {
    v.and_then(J::as_bool).unwrap_or(false)
}

/// The inverted indexes a property can lose in place: its flag and the
/// index's name in the `DELETE`.
const DROPPABLE: &[(&str, &str)] = &[
    ("indexFilterable", "filterable"),
    ("indexSearchable", "searchable"),
    ("indexRangeFilters", "rangeFilters"),
];

/// A vector's settings Weaviate fixes when it's created.
/// What can't change in place in a vector (`name`, `""` for the default
/// one): each change found, as its own sentence.
fn vector_fixed(name: &str, old: &J, new: &J, why: &mut Vec<String>) {
    let changed = |path: &[&str]| {
        let (a, b) = (get(old, path), get(new, path));
        // Unset on one side: the server keeps what it has.
        a.is_some() && b.is_some() && !same(a, b)
    };
    let default = name.is_empty();
    if changed(&["vectorIndexType"]) {
        why.push(if default {
            "Cambia el tipo de índice del vector por defecto.".to_string()
        } else {
            format!("Cambia el tipo de índice del vector «{name}».")
        });
    }
    if changed(&["vectorIndexConfig", "distance"]) {
        why.push(if default {
            "Cambia la distancia del vector por defecto.".to_string()
        } else {
            format!("Cambia la distancia del vector «{name}».")
        });
    }
    if changed(&["vectorIndexConfig", "maxConnections"]) {
        why.push(if default {
            "Cambia el maxConnections del vector por defecto.".to_string()
        } else {
            format!("Cambia el maxConnections del vector «{name}».")
        });
    }
    if changed(&["vectorIndexConfig", "efConstruction"]) {
        why.push(if default {
            "Cambia el efConstruction del vector por defecto.".to_string()
        } else {
            format!("Cambia el efConstruction del vector «{name}».")
        });
    }
    if changed(&["vectorIndexConfig", "multivector", "enabled"]) {
        why.push(if default {
            "Cambia si el vector por defecto guarda varios vectores por objeto.".to_string()
        } else {
            format!("Cambia si el vector «{name}» guarda varios vectores por objeto.")
        });
    }
    if changed(&["vectorizer"]) {
        why.push(if default {
            "Cambia el vectorizador del vector por defecto.".to_string()
        } else {
            format!("Cambia el vectorizador del vector «{name}».")
        });
    }
}

fn alter(
    old: &TableSchema,
    new: &TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let (old_c, _) = class_json(old)?;
    let (new_c, notes) = class_json(new)?;
    let name = class_name(&new.name)?;
    let mut why: Vec<String> = Vec::new();
    // Properties.
    let (old_p, new_p) = (list(&old_c, "properties"), list(&new_c, "properties"));
    let mut added = Vec::new();
    let mut index_drops = Vec::new();
    for p in &old_p {
        let pname = p.get("name").map(J::text).unwrap_or_default();
        let Some(q) = named(&new_p, &pname) else {
            why.push(format!("Se quita la propiedad «{pname}»."));
            continue;
        };
        let changed = |key: &str| q.get(key).is_some() && !same(p.get(key), q.get(key));
        if changed("dataType") {
            why.push(format!("Cambia el tipo de la propiedad «{pname}»."));
        }
        if changed("tokenization") {
            why.push(format!("Cambia la tokenización de la propiedad «{pname}»."));
        }
        if changed("nestedProperties") {
            why.push(format!(
                "Cambian las propiedades anidadas de la propiedad «{pname}»."
            ));
        }
        for (flag, index) in DROPPABLE {
            match (
                p.get(flag).map(|v| on(Some(v))),
                q.get(flag).map(|v| on(Some(v))),
            ) {
                (Some(true), Some(false)) => index_drops.push(format!(
                    "DELETE /v1/schema/{name}/properties/{pname}/index/{index}"
                )),
                (Some(false) | None, Some(true)) => {
                    why.push(format!("Se enciende {flag} en la propiedad «{pname}»."));
                }
                _ => {}
            }
        }
    }
    for q in &new_p {
        let pname = q.get("name").map(J::text).unwrap_or_default();
        if named(&old_p, &pname).is_none() {
            added.push(format!("POST /v1/schema/{name}/properties\n{}", q.pretty()));
        }
    }
    // Vectors.
    let has_default =
        |c: &J| c.get("vectorIndexConfig").is_some() || c.get("vectorIndexType").is_some();
    if has_default(&old_c) != has_default(&new_c) {
        why.push("Cambia el vector por defecto: un vector sin nombre y uno con nombre no se cambian uno por otro.".into());
    } else if has_default(&old_c) {
        vector_fixed("", &old_c, &new_c, &mut why);
    }
    let vectors = |c: &J| -> Obj {
        c.get("vectorConfig")
            .and_then(J::as_obj)
            .cloned()
            .unwrap_or_default()
    };
    let (old_v, new_v) = (vectors(&old_c), vectors(&new_c));
    for (vname, v) in &old_v {
        match new_v.iter().find(|(n, _)| n == vname) {
            None => why.push(format!("Se quita el vector «{vname}».")),
            Some((_, w)) => vector_fixed(vname, v, w, &mut why),
        }
    }
    // The collection.
    for (path, sentence) in [
        (
            &["multiTenancyConfig", "enabled"][..],
            "Cambia la multi-tenancy de la colección.",
        ),
        (
            &["shardingConfig"][..],
            "Cambian los shards de la colección.",
        ),
    ] {
        let (a, b) = (get(&old_c, path), get(&new_c, path));
        if b.is_some() && !same(a, b) && !(a.is_none() && b.is_some_and(|x| *x == J::Bool(false))) {
            why.push(sentence.to_string());
        }
    }
    if !why.is_empty() {
        // The reasons, each a sentence of its own on its line.
        let head = format!(
            "Weaviate no puede cambiar esto en una colección que existe: el script borra {name} y la crea de nuevo, y se pierden sus objetos."
        );
        warnings.push(
            std::iter::once(head)
                .chain(why)
                .collect::<Vec<_>>()
                .join("\n"),
        );
        out.push(table_ddl(
            new,
            DdlParts {
                drop: true,
                create: true,
                ..Default::default()
            },
        )?);
        return Ok(());
    }
    warnings.extend(notes);
    out.extend(added.iter().cloned());
    out.extend(index_drops.iter().cloned());
    // Everything else, if anything else changed: the whole new definition.
    let mut expected = old_c.clone();
    if let J::Obj(o) = &mut expected {
        if let Some((_, J::Arr(props))) = o.iter_mut().find(|(k, _)| k == "properties") {
            for q in &new_p {
                let pname = q.get("name").map(J::text).unwrap_or_default();
                match props
                    .iter_mut()
                    .find(|p| p.get("name").and_then(J::as_str) == Some(pname.as_str()))
                {
                    Some(p) => {
                        // Its indexes as they are after the drops.
                        if let J::Obj(po) = p {
                            for (flag, _) in DROPPABLE {
                                if let Some(v) = q.get(flag) {
                                    match po.iter_mut().find(|(k, _)| k == flag) {
                                        Some(slot) => slot.1 = v.clone(),
                                        None => po.push((flag.to_string(), v.clone())),
                                    }
                                }
                            }
                        }
                    }
                    None => props.push(q.clone()),
                }
            }
        }
    }
    if canonical(&expected) != canonical(&new_c) {
        out.push(format!("PUT /v1/schema/{name}\n{}", new_c.pretty()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::{parse, tests::ARTICLE};
    use crate::ddl::table_schema;
    use dbine_driver::TableChange;

    fn article() -> TableSchema {
        table_schema(&parse(&J::parse(ARTICLE).unwrap()), &|_| None)
    }

    fn sync(old: TableSchema, new: TableSchema) -> SyncScript {
        sync_script(&[TableChange::Alter { old, new }]).unwrap()
    }

    #[test]
    fn nothing_changed_nothing_to_do() {
        let s = sync(article(), article());
        assert!(s.statements.is_empty(), "{:?}", s.statements);
        assert!(s.warnings.is_empty());
    }

    #[test]
    fn what_weaviate_changes_in_place() {
        let mut new = article();
        new.comment = Some("otra".into());
        let mut extra = new.columns[1].clone();
        extra.name = "subtitle".into();
        extra.options.remove("index_searchable");
        new.columns.insert(2, extra);
        // Turn off an index title has.
        new.columns[1]
            .options
            .insert("index_filterable".into(), "false".into());
        // A new named vector, a mutable setting of another.
        let mut v = new.columns.last().unwrap().clone();
        v.name = "audio".into();
        new.columns.push(v);
        let text_ix = new.indexes.iter_mut().find(|i| i.name == "text").unwrap();
        text_ix
            .vector
            .as_mut()
            .unwrap()
            .params
            .insert("quantization".into(), "bq".into());
        let s = sync(article(), new);
        // The new vector has no index row: Weaviate's defaults, said.
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
        assert!(s.warnings[0].contains("«audio»"), "{:?}", s.warnings);
        assert_eq!(s.statements.len(), 3, "{:#?}", s.statements);
        assert!(s.statements[0].starts_with("POST /v1/schema/Article/properties\n{"));
        assert!(s.statements[0].contains("\"subtitle\""));
        assert_eq!(
            s.statements[1],
            "DELETE /v1/schema/Article/properties/title/index/filterable"
        );
        let (head, body) = s.statements[2].split_once('\n').unwrap();
        assert_eq!(head, "PUT /v1/schema/Article");
        let body = J::parse(body).unwrap();
        assert_eq!(body.get("description").and_then(J::as_str), Some("otra"));
        assert!(body.at(&["vectorConfig", "audio"]).is_some());
        assert_eq!(
            body.at(&["vectorConfig", "text", "vectorIndexConfig", "bq", "enabled"])
                .and_then(J::as_bool),
            Some(true)
        );
        // Only a property added: no PUT.
        let mut new = article();
        let mut extra = new.columns[2].clone();
        extra.name = "count2".into();
        new.columns.insert(3, extra);
        let s = sync(article(), new);
        assert_eq!(s.statements.len(), 1, "{:#?}", s.statements);
    }

    #[test]
    fn what_needs_the_collection_made_again_says_so() {
        for change in [
            |t: &mut TableSchema| t.columns[2].data_type = "text".into(),
            |t: &mut TableSchema| {
                t.columns.remove(3);
            },
            |t: &mut TableSchema| {
                t.columns[1]
                    .options
                    .insert("tokenization".into(), "field".into());
            },
            |t: &mut TableSchema| {
                let ix = t.indexes.iter_mut().find(|i| i.name == "text").unwrap();
                ix.vector.as_mut().unwrap().metric = Some("l2".into());
            },
            |t: &mut TableSchema| {
                let ix = t.indexes.iter_mut().find(|i| i.name == "image").unwrap();
                ix.vector.as_mut().unwrap().algorithm = Some("hnsw".into());
            },
            |t: &mut TableSchema| {
                let at = t.columns.iter().position(|c| c.name == "image").unwrap();
                t.columns.remove(at);
                t.indexes.retain(|i| i.name != "image");
            },
            |t: &mut TableSchema| {
                t.options.insert("multi_tenancy".into(), "true".into());
            },
            |t: &mut TableSchema| {
                t.columns[2]
                    .options
                    .insert("index_range_filters".into(), "true".into());
            },
        ] {
            let mut new = article();
            change(&mut new);
            let s = sync(article(), new);
            assert_eq!(s.statements.len(), 1, "{:#?}", s.statements);
            assert!(
                s.statements[0].starts_with("DELETE /v1/schema/Article\n\nPOST /v1/schema\n"),
                "{}",
                s.statements[0]
            );
            // One sentence per line: what happens, then each reason.
            let w = s
                .warnings
                .iter()
                .find(|w| w.contains("se pierden sus objetos"))
                .unwrap_or_else(|| panic!("{:?}", s.warnings));
            let lines: Vec<&str> = w.lines().collect();
            assert!(lines.len() >= 2, "{w}");
            assert!(
                lines[0].starts_with("Weaviate no puede cambiar esto en una colección que existe:"),
                "{w}"
            );
            assert!(
                lines[1..]
                    .iter()
                    .all(|l| l.ends_with('.') && l.starts_with(|c: char| c.is_uppercase())),
                "{w}"
            );
        }
        // Two of them, word for word.
        let mut new = article();
        new.options.insert("multi_tenancy".into(), "true".into());
        let ix = new.indexes.iter_mut().find(|i| i.name == "text").unwrap();
        ix.vector.as_mut().unwrap().metric = Some("l2".into());
        let s = sync(article(), new);
        let w = s
            .warnings
            .iter()
            .find(|w| w.contains("se pierden"))
            .unwrap();
        assert!(
            w.ends_with("\nCambia la distancia del vector «text».\nCambia la multi-tenancy de la colección."),
            "{w}"
        );
    }

    #[test]
    fn creates_and_drops() {
        let s = sync_script(&[
            TableChange::Create { table: article() },
            TableChange::Drop { table: article() },
        ])
        .unwrap();
        assert_eq!(s.statements.len(), 2);
        assert_eq!(s.statements[0], "DELETE /v1/schema/Article");
        assert!(s.statements[1].starts_with("POST /v1/schema\n"));
        assert!(s.warnings[0].contains("todos sus objetos"));
    }
}
