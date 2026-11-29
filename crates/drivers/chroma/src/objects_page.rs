//! The explorer's pages of objects (`Session::list_objects_page`). Chroma
//! pages its collections (`limit` and `offset`) but not by name, and has no
//! name filter, so a folder or a search reads the database's list and is
//! cut from it in the tree's order; a lookup by name asks for that
//! collection alone (`GET …/collections/<name>`), and only a miss (another
//! spelling of the name) reads the list. A folder of another kind reads
//! nothing: a database has only collections.

use dbine_driver::objects::{page_of, ObjectPage, ObjectQuery};
use dbine_driver::{kinds, DbObject};

/// Whether `q` can match a collection.
pub fn wants_collections(q: &ObjectQuery) -> bool {
    q.schema.is_none()
        && q.kind.as_deref().is_none_or(|k| k == kinds::COLLECTION)
        && !q.not_kinds.iter().any(|k| k == kinds::COLLECTION)
}

pub fn object(name: String) -> DbObject {
    DbObject {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name,
        parent: None,
    }
}

impl crate::ChromaSession {
    pub(crate) async fn objects_page(&self, q: &ObjectQuery) -> dbine_driver::Result<ObjectPage> {
        if !wants_collections(q) {
            return Ok(ObjectPage::default());
        }
        if let Some(name) = q.name.as_deref().filter(|n| !n.is_empty()) {
            match self.info(name).await {
                Ok(i) => return Ok(page_of(&[object(i.name.clone())], q)),
                Err(e) if crate::schema::gone(&e) => {}
                Err(e) => return Err(e),
            }
        }
        let all: Vec<DbObject> = crate::schema::collection_names(self)
            .await?
            .into_iter()
            .map(object)
            .collect();
        Ok(page_of(&all, q))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(kind: Option<&str>) -> ObjectQuery {
        ObjectQuery {
            kind: kind.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn only_a_collections_folder_reads_the_list() {
        assert!(wants_collections(&q(Some(kinds::COLLECTION))));
        assert!(wants_collections(&q(None)));
        assert!(!wants_collections(&q(Some("view"))));
        let others = ObjectQuery {
            not_kinds: vec![kinds::COLLECTION.into()],
            ..Default::default()
        };
        assert!(!wants_collections(&others));
        // A schema: Chroma has none.
        let in_schema = ObjectQuery {
            schema: Some("public".into()),
            ..q(None)
        };
        assert!(!wants_collections(&in_schema));
    }
}
