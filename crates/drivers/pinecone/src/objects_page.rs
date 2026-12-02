//! The explorer's pages of objects (`Session::list_objects_page`).
//! Pinecone lists its indexes whole (`GET /indexes`, no paging or name
//! filter), so a page is cut from that list in the tree's order; the
//! namespace of the tab doesn't change it (every index is in every
//! namespace).

use dbine_driver::objects::{page_of, ObjectPage, ObjectQuery};
use dbine_driver::{kinds, DbObject};

/// An index in the tree.
pub fn object(name: &str) -> DbObject {
    DbObject {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.to_string(),
        parent: None,
    }
}

/// Whether `q` asks for indexes.
pub fn wants(q: &ObjectQuery) -> bool {
    q.kind.as_deref().is_none_or(|k| k == kinds::COLLECTION)
        && !q.not_kinds.iter().any(|k| k == kinds::COLLECTION)
}

/// The page, from the index names.
pub fn page(names: &[String], q: &ObjectQuery) -> ObjectPage {
    let all: Vec<DbObject> = names.iter().map(|n| object(n)).collect();
    page_of(&all, q)
}

impl crate::PineconeSession {
    pub(crate) async fn objects_page(&self, q: &ObjectQuery) -> dbine_driver::Result<ObjectPage> {
        if !wants(q) {
            return Ok(ObjectPage::default());
        }
        let names: Vec<String> = self
            .list_indexes()
            .await?
            .iter()
            .map(|i| i.name.clone())
            .collect();
        Ok(page(&names, q))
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
    fn pages_of_indexes_in_the_trees_order() {
        assert!(wants(&q(Some(kinds::COLLECTION))));
        assert!(wants(&q(None)));
        assert!(!wants(&q(Some("view"))));
        assert!(!wants(&ObjectQuery {
            not_kinds: vec![kinds::COLLECTION.into()],
            ..Default::default()
        }));
        let names: Vec<String> = ["gamma", "alpha", "beta"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let p = page(
            &names,
            &ObjectQuery {
                limit: 2,
                ..q(Some(kinds::COLLECTION))
            },
        );
        let got: Vec<&str> = p.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(got, ["alpha", "beta"]);
        let next = page(
            &names,
            &ObjectQuery {
                limit: 2,
                after: p.next.clone(),
                ..q(Some(kinds::COLLECTION))
            },
        );
        assert_eq!(next.objects.len(), 1);
        assert_eq!(next.next, None);
        let found = page(
            &names,
            &ObjectQuery {
                pattern: Some("ET".into()),
                ..q(None)
            },
        );
        assert_eq!(found.objects.len(), 1);
        let one = page(
            &names,
            &ObjectQuery {
                name: Some("GAMMA".into()),
                ..q(None)
            },
        );
        assert_eq!(one.objects[0].name, "gamma");
    }
}
