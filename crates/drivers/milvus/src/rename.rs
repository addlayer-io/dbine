//! "Renombrar…" in console syntax:
//!
//! - a collection with `collections/rename`, in its database or into
//!   another one (`<base>.<nombre>`: `newDbName`; Milvus names have no
//!   dots), its aliases following it in the same database;
//! - an alias, which Milvus doesn't rename: the new one is made for the
//!   same collection, then the old one dropped (the collection answers to
//!   both meanwhile).
//!
//! Fields, indexes and databases aren't renamed: refused with what to do
//! instead.

use crate::{ALIAS, PREFIX};
use dbine_driver::rename::{Fold, ReferenceStyle, RenameRequest, RenameSpec, RenameTarget};
use dbine_driver::{kinds, Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::{Obj, J};

pub const NOTE: &str = "Milvus renombra una colección en un paso (collections/rename), también a otra base escribiendo <base>.<nombre>; sus alias la siguen dentro de la misma base. Un alias no se renombra: se crea el nuevo para la misma colección y se borra el viejo. Los campos, los índices y las bases no se renombran.";

pub fn spec() -> RenameSpec {
    RenameSpec {
        kinds: vec![kinds::COLLECTION.into(), ALIAS.into()],
        columns: false,
        indexes: false,
        constraints: false,
        schemas: false,
        tracked: vec![ALIAS.into()],
        references: ReferenceStyle::None,
        fold: Fold::None,
        transactional: false,
        note: Some(NOTE.into()),
        ..Default::default()
    }
}

/// Milvus's rule for collection and alias names.
fn check_name(name: &str) -> Result<()> {
    let mut c = name.chars();
    let ok = c
        .next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
        && name.len() <= 255;
    if !ok {
        return Err(Error::Query(format!(
            "El nombre «{name}» no es válido en Milvus: letras, dígitos y _, sin empezar con un dígito, hasta 255 caracteres."
        )));
    }
    Ok(())
}

fn request(endpoint: &str, body: Obj) -> String {
    format!("POST {PREFIX}/{endpoint}\n{}", J::Obj(body).pretty())
}

fn s(v: &str) -> J {
    J::Str(v.into())
}

/// The collection an alias's definition (`aliases/create`) names.
fn alias_collection(definition: &str) -> Option<String> {
    let (_, body) = definition.split_once('\n')?;
    J::parse(body.trim())
        .ok()?
        .get("collectionName")
        .map(J::text)
        .filter(|c| !c.is_empty())
}

pub fn script(req: &RenameRequest) -> Result<SyncScript> {
    let new = req.new_name.trim();
    match &req.target {
        RenameTarget::Object { object, .. } if object.kind == kinds::COLLECTION => {
            let (db, name) = match new.split_once('.') {
                Some((d, n)) => (Some(d), n),
                None => (None, new),
            };
            check_name(name)?;
            let mut body: Obj = vec![
                ("collectionName".into(), s(&object.name)),
                ("newCollectionName".into(), s(name)),
            ];
            let mut warnings = vec![format!(
                "Los clientes que usan «{}» dejan de encontrar la colección hasta que usen el nombre nuevo.",
                object.name
            )];
            if let Some(d) = db {
                check_name(d)?;
                body.push(("newDbName".into(), s(d)));
                warnings.push(format!(
                    "Pasa a la base «{d}»: Milvus pide borrar antes sus alias, que no se mudan con ella."
                ));
            }
            Ok(SyncScript {
                statements: vec![request("collections/rename", body)],
                warnings,
            })
        }
        RenameTarget::Object { object, .. } if object.kind == ALIAS => {
            check_name(new)?;
            let Some(collection) = req.definition.as_deref().and_then(alias_collection) else {
                return Err(Error::Query(format!(
                    "No se pudo leer a qué colección apunta «{}»: Milvus no renombra alias, se crea uno nuevo con aliases/create y se borra el viejo con aliases/drop.",
                    object.name
                )));
            };
            Ok(SyncScript {
                statements: vec![
                    request(
                        "aliases/create",
                        vec![("aliasName".into(), s(new)), ("collectionName".into(), s(&collection))],
                    ),
                    request("aliases/drop", vec![("aliasName".into(), s(&object.name))]),
                ],
                warnings: vec![format!(
                    "Milvus no renombra alias: se crea «{new}» para «{collection}» y después se borra «{}», que deja de responder.",
                    object.name
                )],
            })
        }
        RenameTarget::Object { .. } => Err(Error::Unsupported(
            "Milvus renombra colecciones y alias; una partición no se renombra.".into(),
        )),
        RenameTarget::Column { .. } => Err(Error::Unsupported(
            "Milvus no renombra campos: hay que crear la colección de nuevo con el nombre nuevo y copiar sus entidades.".into(),
        )),
        RenameTarget::Index { .. } => Err(Error::Unsupported(
            "Milvus no renombra índices: se borra (indexes/drop) y se crea con el nombre nuevo (indexes/create), y mientras se arma la colección busca sin él.".into(),
        )),
        _ => Err(Error::Unsupported(
            "Milvus renombra solo colecciones y alias.".into(),
        )),
    }
}

pub const NO_DATABASE: &str = "Milvus no renombra bases de datos: creá la nueva (databases/create) y pasá cada colección con collections/rename y newDbName (antes hay que borrar sus alias).";

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ObjectRef;

    fn request(kind: &str, name: &str, new: &str, definition: Option<&str>) -> RenameRequest {
        RenameRequest {
            target: RenameTarget::Object {
                object: ObjectRef {
                    kind: kind.into(),
                    schema: None,
                    name: name.into(),
                },
                parent: None,
            },
            new_name: new.into(),
            table: None,
            definition: definition.map(str::to_string),
        }
    }

    fn bodies(s: &SyncScript) -> Vec<String> {
        s.statements
            .iter()
            .map(|t| {
                let (l, b) = t.split_once('\n').unwrap();
                format!("{l} {}", J::parse(b).unwrap().compact())
            })
            .collect()
    }

    #[test]
    fn a_collection_here_or_into_another_database() {
        let s = script(&request("collection", "docs", "docs2", None)).unwrap();
        assert_eq!(
            bodies(&s),
            [
                r#"POST /v2/vectordb/collections/rename {"collectionName":"docs","newCollectionName":"docs2"}"#
            ]
        );
        let s = script(&request("collection", "docs", "ventas.docs", None)).unwrap();
        assert_eq!(
            bodies(&s),
            [
                r#"POST /v2/vectordb/collections/rename {"collectionName":"docs","newCollectionName":"docs","newDbName":"ventas"}"#
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("alias")));
        assert!(script(&request("collection", "docs", "1docs", None)).is_err());
        assert!(script(&request("collection", "docs", "a.b.c", None)).is_err());
    }

    #[test]
    fn an_alias_is_made_again_and_the_old_one_dropped() {
        let def = crate::collection::alias_definition("viejo", "docs");
        let s = script(&request("alias", "viejo", "nuevo", Some(&def))).unwrap();
        assert_eq!(
            bodies(&s),
            [
                r#"POST /v2/vectordb/aliases/create {"aliasName":"nuevo","collectionName":"docs"}"#,
                r#"POST /v2/vectordb/aliases/drop {"aliasName":"viejo"}"#
            ]
        );
        assert!(script(&request("alias", "viejo", "nuevo", None)).is_err());
    }

    #[test]
    fn what_milvus_doesnt_rename_says_why() {
        let col = RenameRequest {
            target: RenameTarget::Column {
                table: ObjectRef {
                    kind: "collection".into(),
                    schema: None,
                    name: "docs".into(),
                },
                column: "title".into(),
            },
            new_name: "t".into(),
            table: None,
            definition: None,
        };
        let e = script(&col).unwrap_err().to_string();
        assert!(e.contains("no renombra campos"), "{e}");
        assert!(script(&request("partition", "p", "q", None)).is_err());
    }
}
