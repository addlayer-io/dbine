//! "Renombrar…" in console syntax. Pinecone renames neither indexes nor
//! namespaces nor metadata fields. What API 2026-07 has is the namespace
//! alias (`POST /namespace-aliases` on an index's host): another name that
//! reaches a namespace in every request. Renaming a database (a namespace)
//! makes that alias in each index; the old name keeps working, and the tree
//! lists the alias as a database of its own.

use crate::index::seg;
use dbine_driver::rename::{DatabaseObject, RenameRequest, RenameSpec, RenameTarget};
use dbine_driver::{kinds, Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::J;

pub const NOTE: &str = "Pinecone no renombra namespaces: DBine crea en cada índice un alias de namespace (API 2026-07) con el nombre nuevo, que apunta al namespace. El nombre viejo sigue funcionando, y el alias se borra sin tocar los registros.";

pub fn spec() -> RenameSpec {
    RenameSpec {
        databases: true,
        database_from: None,
        database_note: Some(NOTE.into()),
        // The app hands the indexes over: one alias in each.
        database_moves: true,
        note: Some(
            "Pinecone no renombra índices ni campos de la metadata; los namespaces se renombran con un alias."
                .into(),
        ),
        ..Default::default()
    }
}

pub fn script(req: &RenameRequest) -> Result<SyncScript> {
    Err(Error::Unsupported(
        match &req.target {
            RenameTarget::Column { .. } => {
                "Pinecone no renombra campos de la metadata: cada registro guarda sus propias claves, y hay que reescribir cada uno."
            }
            _ => {
                "Pinecone no renombra índices. Para tenerlo con otro nombre, hacé un backup y restauralo en un índice nuevo (pestaña Backups), o copialo con «Clonar tabla», y borrá el viejo."
            }
        }
        .into(),
    ))
}

pub fn database_script(
    database: &str,
    new_name: &str,
    objects: &[DatabaseObject],
) -> Result<SyncScript> {
    let target = crate::namespaces::api_name(&crate::namespace_of(Some(database))).to_string();
    let new = new_name.trim();
    if new.is_empty()
        || new == crate::index::DEFAULT_NAMESPACE
        || new == target
        || new.chars().any(char::is_control)
    {
        return Err(Error::Query(format!(
            "«{new}» no sirve como nombre nuevo del namespace: no puede estar vacío, ser __default__ ni el mismo."
        )));
    }
    let mut indexes: Vec<&str> = Vec::new();
    for o in objects.iter().filter(|o| o.kind == kinds::COLLECTION) {
        if !indexes.contains(&o.name.as_str()) {
            indexes.push(&o.name);
        }
    }
    if indexes.is_empty() {
        return Err(Error::Query(
            "No hay índices en el proyecto: un alias de namespace se crea en un índice.".into(),
        ));
    }
    let body = J::Obj(vec![
        ("name".into(), J::Str(new.into())),
        ("target_namespace".into(), J::Str(target.clone())),
    ])
    .pretty();
    Ok(SyncScript {
        statements: indexes
            .iter()
            .map(|i| format!("POST /indexes/{}/namespace-aliases\n{body}", seg(i)))
            .collect(),
        warnings: vec![
            format!(
                "«{new}» queda como alias de «{target}» en cada índice: el nombre viejo sigue funcionando."
            ),
            "Un índice que no tenga alias de namespace (los de API anteriores a 2026-07) rechaza su pedido; los demás quedan con el alias."
                .into(),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ObjectRef;

    fn index(name: &str) -> DatabaseObject {
        DatabaseObject {
            kind: kinds::COLLECTION.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn databases_only_by_alias() {
        let s = spec();
        assert!(s.databases && s.database_moves);
        assert!(s.kinds.is_empty() && !s.columns && !s.indexes && !s.schemas);
        assert!(s
            .database_note
            .as_deref()
            .is_some_and(|n| n.contains("alias")));
    }

    #[test]
    fn a_namespace_gets_an_alias_in_every_index() {
        let s = database_script("en", "english", &[index("movies"), index("articles")]).unwrap();
        assert_eq!(s.statements.len(), 2);
        let (line, body) = s.statements[0].split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/movies/namespace-aliases");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"name":"english","target_namespace":"en"}"#
        );
        assert!(s.statements[1].starts_with("POST /indexes/articles/namespace-aliases\n"));
        assert!(!s.warnings.is_empty());
        // The default one is __default__ in the API.
        let s = database_script("__default__", "main", &[index("movies")]).unwrap();
        assert!(s.statements[0].contains(r#""target_namespace": "__default__""#));
        for (from, to) in [("en", ""), ("en", "__default__"), ("en", "en")] {
            assert!(
                database_script(from, to, &[index("movies")]).is_err(),
                "{to:?}"
            );
        }
        assert!(database_script("en", "english", &[]).is_err());
    }

    #[test]
    fn indexes_and_fields_are_refused_with_the_way_out() {
        let req = |target| RenameRequest {
            target,
            new_name: "new".into(),
            table: None,
            definition: None,
        };
        let o = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "movies".into(),
        };
        let e = script(&req(RenameTarget::Object {
            object: o.clone(),
            parent: None,
        }))
        .unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.contains("backup")),
            "{e:?}"
        );
        let e = script(&req(RenameTarget::Column {
            table: o,
            column: "genre".into(),
        }))
        .unwrap_err();
        assert!(
            matches!(e, Error::Unsupported(ref m) if m.contains("metadata")),
            "{e:?}"
        );
    }
}
