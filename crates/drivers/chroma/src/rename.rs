//! "Renombrar…" in console syntax: a collection, in place, with one `PUT
//! /collections/<c>` and its `new_name` (its id, records and indexes stay).
//! A metadata key has no rename in Chroma (every record keeps its own
//! keys), nor a database: those are refused with what to do instead.

use crate::ddl::check_name;
use crate::paths::seg;
use dbine_driver::rename::{Fold, ReferenceStyle, RenameRequest, RenameSpec, RenameTarget};
use dbine_driver::{kinds, Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::J;

pub const NOTE: &str = "Chroma cambia el nombre de una colección en un solo paso: quien la busca por el nombre viejo deja de encontrarla en ese momento; su id, sus registros y sus índices no cambian.";

pub fn spec() -> RenameSpec {
    RenameSpec {
        kinds: vec![kinds::COLLECTION.into()],
        columns: false,
        indexes: false,
        constraints: false,
        schemas: false,
        tracked: Vec::new(),
        references: ReferenceStyle::None,
        fold: Fold::None,
        transactional: false,
        note: Some(NOTE.into()),
        ..Default::default()
    }
}

pub fn script(req: &RenameRequest) -> Result<SyncScript> {
    match &req.target {
        RenameTarget::Object { object, .. } if object.kind == kinds::COLLECTION => {
            let new = req.new_name.as_str();
            check_name(new)?;
            let body = J::Obj(vec![("new_name".into(), J::Str(new.to_string()))]);
            Ok(SyncScript {
                statements: vec![format!(
                    "PUT /collections/{}\n{}",
                    seg(&object.name),
                    body.pretty()
                )],
                warnings: vec![format!(
                    "Los clientes que usan «{}» dejan de encontrar la colección hasta que usen «{new}»; los que la nombran por su id siguen andando.",
                    object.name
                )],
            })
        }
        RenameTarget::Column { .. } => Err(Error::Unsupported(
            "Chroma no renombra claves de los metadatos: cada registro guarda las suyas. Hay que reescribirlas registro por registro, con un update que ponga la clave nueva y la vieja en null.".into(),
        )),
        _ => Err(Error::Unsupported(
            "Chroma solo renombra colecciones.".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ObjectRef;

    fn request(target: RenameTarget, new: &str) -> RenameRequest {
        RenameRequest {
            target,
            new_name: new.into(),
            table: None,
            definition: None,
        }
    }

    fn collection(name: &str) -> RenameTarget {
        RenameTarget::Object {
            object: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: name.into(),
            },
            parent: None,
        }
    }

    #[test]
    fn collections_only() {
        let s = spec();
        assert_eq!(s.kinds, [kinds::COLLECTION]);
        assert!(!s.columns && !s.indexes && !s.constraints && !s.schemas && !s.databases);
        assert!(s.note.is_some() && !s.transactional);
    }

    #[test]
    fn a_collection_in_one_put() {
        let s = script(&request(collection("old docs"), "docs.v2")).unwrap();
        assert_eq!(s.statements.len(), 1);
        let (line, body) = s.statements[0].split_once('\n').unwrap();
        assert_eq!(line, "PUT /collections/old%20docs");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"new_name":"docs.v2"}"#
        );
        assert_eq!(s.warnings.len(), 1);
        // Chroma's rule for names.
        for bad in ["", "ab", "a..b", "_ab", "con espacio"] {
            assert!(script(&request(collection("old"), bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn keys_and_the_rest_are_refused_with_the_way_out() {
        let key = RenameTarget::Column {
            table: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: "docs".into(),
            },
            column: "genre".into(),
        };
        match script(&request(key, "kind")) {
            Err(Error::Unsupported(m)) => assert!(m.contains("update"), "{m}"),
            other => panic!("{other:?}"),
        }
        let schema = RenameTarget::Schema {
            database: None,
            schema: "x".into(),
        };
        assert!(matches!(
            script(&request(schema, "y")),
            Err(Error::Unsupported(m)) if m.starts_with("Chroma ")
        ));
    }
}
