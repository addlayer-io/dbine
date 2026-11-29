//! "Renombrar…" in console syntax. An alias is renamed in place, in one
//! atomic `POST /collections/aliases` with `rename_alias`. A collection has
//! no rename in Qdrant's API, nor a payload field (every point keeps its
//! own keys): those are refused with what to do instead.

use crate::ALIAS;
use dbine_driver::rename::{Fold, ReferenceStyle, RenameRequest, RenameSpec, RenameTarget};
use dbine_driver::{Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::J;

pub const NOTE: &str = "Qdrant renombra alias en un solo paso atómico: las búsquedas que usan el nombre viejo dejan de encontrarlo en ese momento. Las colecciones y los campos del payload no se renombran.";

pub fn spec() -> RenameSpec {
    RenameSpec {
        kinds: vec![ALIAS.into()],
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

/// Qdrant's rule for collection and alias names.
fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains(['/', ':']) || name.chars().any(char::is_control) {
        return Err(Error::Query(format!(
            "El nombre «{name}» no es válido: Qdrant no acepta nombres vacíos ni con «/» o «:»."
        )));
    }
    Ok(())
}

pub fn script(req: &RenameRequest) -> Result<SyncScript> {
    match &req.target {
        RenameTarget::Object { object, .. } if object.kind == ALIAS => {
            let new = req.new_name.as_str();
            check_name(new)?;
            let rename = J::Obj(vec![
                ("old_alias_name".into(), J::Str(object.name.clone())),
                ("new_alias_name".into(), J::Str(new.to_string())),
            ]);
            let body = J::Obj(vec![(
                "actions".into(),
                J::Arr(vec![J::Obj(vec![("rename_alias".into(), rename)])]),
            )]);
            Ok(SyncScript {
                statements: vec![format!("POST /collections/aliases\n{}", body.pretty())],
                warnings: vec![format!(
                    "Los clientes que usan «{}» dejan de encontrar la colección hasta que usen «{new}».",
                    object.name
                )],
            })
        }
        RenameTarget::Object { .. } => Err(Error::Unsupported(
            "Qdrant no renombra colecciones. Para usarla con otro nombre, creá un alias (POST /collections/aliases con create_alias); para moverla, copiala a una colección nueva y borrá la vieja."
                .into(),
        )),
        RenameTarget::Column { .. } => Err(Error::Unsupported(
            "Qdrant no renombra campos del payload: cada punto guarda sus propias claves, y hay que reescribir el payload de cada uno.".into(),
        )),
        _ => Err(Error::Unsupported("Qdrant solo renombra alias.".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{kinds, ObjectRef};

    fn request(target: RenameTarget, new: &str) -> RenameRequest {
        RenameRequest {
            target,
            new_name: new.into(),
            table: None,
            definition: None,
        }
    }

    fn object(kind: &str, name: &str) -> RenameTarget {
        RenameTarget::Object {
            object: ObjectRef {
                kind: kind.into(),
                schema: None,
                name: name.into(),
            },
            parent: None,
        }
    }

    #[test]
    fn aliases_only() {
        let s = spec();
        assert_eq!(s.kinds, [ALIAS]);
        assert!(!s.columns && !s.indexes && !s.constraints && !s.schemas && !s.databases);
        assert!(s.note.is_some());
    }

    #[test]
    fn an_alias_in_one_step() {
        let s = script(&request(object(ALIAS, "live"), "live \"v2\"")).unwrap();
        assert_eq!(s.statements.len(), 1);
        let (line, body) = s.statements[0].split_once('\n').unwrap();
        assert_eq!(line, "POST /collections/aliases");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"actions":[{"rename_alias":{"old_alias_name":"live","new_alias_name":"live \"v2\""}}]}"#
        );
        assert!(!s.warnings.is_empty());
        for bad in ["", "a/b", "a:b"] {
            assert!(
                script(&request(object(ALIAS, "live"), bad)).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn collections_and_fields_are_refused_with_the_way_out() {
        let e = script(&request(object(kinds::COLLECTION, "demo"), "new")).unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.contains("alias")),
            "{e:?}"
        );
        let field = RenameTarget::Column {
            table: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: "demo".into(),
            },
            column: "city".into(),
        };
        assert!(matches!(
            script(&request(field, "town")),
            Err(Error::Unsupported(_))
        ));
    }
}
