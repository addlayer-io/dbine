//! "Renombrar…" in console syntax, through aliases (`/v1/aliases`, Weaviate
//! 1.32 on). An alias is renamed by making the new one on the same
//! collection, then dropping the old one: in between both names work, so no
//! client finds nothing. A collection has no rename in Weaviate's API, nor
//! a property: those are refused with what to do instead (an alias gives a
//! collection another name).

use crate::ddl::class_name;
use crate::ALIAS;
use dbine_driver::rename::{Fold, ReferenceStyle, RenameRequest, RenameSpec, RenameTarget};
use dbine_driver::{Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::J;

pub const NOTE: &str = "Weaviate renombra un alias creando el nuevo sobre la misma colección y borrando el viejo: mientras tanto valen los dos. Las colecciones y sus propiedades no se renombran; a una colección se le da otro nombre con un alias.";

pub fn spec() -> RenameSpec {
    RenameSpec {
        kinds: vec![ALIAS.into()],
        columns: false,
        indexes: false,
        constraints: false,
        schemas: false,
        tracked: Vec::new(),
        references: ReferenceStyle::None,
        // Weaviate writes the first letter of a name in capitals.
        fold: Fold::None,
        transactional: false,
        note: Some(NOTE.into()),
        ..Default::default()
    }
}

/// The collection an alias's definition (`POST /v1/aliases` and its body)
/// points at.
fn target_of(definition: Option<&str>) -> Option<String> {
    let (_, body) = definition?.split_once('\n')?;
    J::parse(body.trim())
        .ok()?
        .get("class")?
        .as_str()
        .map(str::to_string)
}

fn body(alias: &str, class: &str) -> String {
    J::Obj(vec![
        ("alias".into(), J::Str(alias.to_string())),
        ("class".into(), J::Str(class.to_string())),
    ])
    .pretty()
}

pub fn script(req: &RenameRequest) -> Result<SyncScript> {
    match &req.target {
        RenameTarget::Object { object, .. } if object.kind == ALIAS => {
            let new = class_name(&req.new_name).map_err(|_| {
                Error::Query(format!(
                    "El nombre «{}» no es válido para un alias de Weaviate: letras, números y _, empezando por una letra.",
                    req.new_name
                ))
            })?;
            let class = target_of(req.definition.as_deref()).ok_or_else(|| {
                Error::Query(format!(
                    "No se pudo leer a qué colección apunta el alias «{}».",
                    object.name
                ))
            })?;
            let mut warnings = vec![format!(
                "Los clientes que usan «{}» dejan de encontrar la colección {class} cuando termina; los que usan «{new}» la encuentran desde el primer paso.",
                object.name
            )];
            if new != req.new_name {
                warnings.push(format!(
                    "Weaviate escribe la primera letra en mayúscula: el alias queda como «{new}»."
                ));
            }
            Ok(SyncScript {
                statements: vec![
                    format!("POST /v1/aliases\n{}", body(&new, &class)),
                    format!("DELETE /v1/aliases/{}", object.name),
                ],
                warnings,
            })
        }
        RenameTarget::Object { object, .. } => Err(Error::Unsupported(format!(
            "Weaviate no renombra colecciones. Para usar «{}» con otro nombre, creale un alias: POST /v1/aliases con {{\"alias\": \"<nombre>\", \"class\": \"{}\"}}. Para moverla, copiala a una colección nueva y borrá la vieja.",
            object.name, object.name
        ))),
        RenameTarget::Column { .. } => Err(Error::Unsupported(
            "Weaviate no renombra propiedades: hay que crear una nueva, copiarle los valores objeto por objeto y dejar de usar la vieja (Weaviate tampoco borra propiedades).".into(),
        )),
        _ => Err(Error::Unsupported("Weaviate solo renombra alias.".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{kinds, ObjectRef};

    fn request(target: RenameTarget, new: &str, definition: Option<&str>) -> RenameRequest {
        RenameRequest {
            target,
            new_name: new.into(),
            table: None,
            definition: definition.map(str::to_string),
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

    const LIVE: &str = "POST /v1/aliases\n{\n  \"alias\": \"Live\",\n  \"class\": \"Article\"\n}";

    #[test]
    fn aliases_only() {
        let s = spec();
        assert_eq!(s.kinds, [ALIAS]);
        assert!(!s.columns && !s.indexes && !s.constraints && !s.schemas && !s.databases);
        assert!(!s.transactional && s.note.is_some());
    }

    #[test]
    fn an_alias_is_made_again_then_the_old_one_dropped() {
        let s = script(&request(object(ALIAS, "Live"), "Current", Some(LIVE))).unwrap();
        assert_eq!(s.statements.len(), 2);
        let (line, body) = s.statements[0].split_once('\n').unwrap();
        assert_eq!(line, "POST /v1/aliases");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"alias":"Current","class":"Article"}"#
        );
        assert_eq!(s.statements[1], "DELETE /v1/aliases/Live");
        assert_eq!(s.warnings.len(), 1);
        // Weaviate's capital first letter, said.
        let s = script(&request(object(ALIAS, "Live"), "current", Some(LIVE))).unwrap();
        assert!(s.statements[0].contains("\"Current\""));
        assert_eq!(s.warnings.len(), 2);
        for bad in ["", "a-b", "_x", "a b"] {
            assert!(
                script(&request(object(ALIAS, "Live"), bad, Some(LIVE))).is_err(),
                "{bad:?}"
            );
        }
        assert!(script(&request(object(ALIAS, "Live"), "New", None)).is_err());
    }

    #[test]
    fn collections_and_properties_are_refused_with_the_way_out() {
        let e = script(&request(object(kinds::COLLECTION, "Article"), "News", None)).unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.contains("/v1/aliases")),
            "{e:?}"
        );
        let prop = RenameTarget::Column {
            table: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: "Article".into(),
            },
            column: "title".into(),
        };
        assert!(matches!(
            script(&request(prop, "headline", None)),
            Err(Error::Unsupported(_))
        ));
    }
}
