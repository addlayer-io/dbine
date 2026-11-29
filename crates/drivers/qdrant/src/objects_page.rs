//! The explorer's pages of objects (`Session::list_objects_page`). Qdrant
//! lists its collections (`GET /collections`) and its aliases (`GET
//! /aliases`) whole, without paging or a name filter, so a page reads only
//! the list its folder needs (the collections' folder never reads the
//! aliases) and is cut from it in the tree's order.

use crate::ALIAS;
use dbine_driver::objects::{page_of, ObjectPage, ObjectQuery};
use dbine_driver::{kinds, DbObject};
use dbine_driver_elasticsearch::json::J;

/// Which lists `q` needs: `(collections, aliases)`.
pub fn needs(q: &ObjectQuery) -> (bool, bool) {
    let wants = |kind: &str| {
        q.kind.as_deref().is_none_or(|k| k == kind) && !q.not_kinds.iter().any(|k| k == kind)
    };
    (wants(kinds::COLLECTION), wants(ALIAS))
}

fn object(kind: &str, name: String) -> DbObject {
    DbObject {
        kind: kind.into(),
        schema: None,
        name,
        parent: None,
    }
}

/// The page, from the lists read (`None`: not needed).
pub fn page(collections: Option<&J>, aliases: Option<&J>, q: &ObjectQuery) -> ObjectPage {
    let names = |list: Option<&J>, key: &str, field: &str| -> Vec<String> {
        list.and_then(|l| l.get(key))
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|x| x.get(field).map(J::text))
            .collect()
    };
    let mut all: Vec<DbObject> = names(collections, "collections", "name")
        .into_iter()
        .map(|n| object(kinds::COLLECTION, n))
        .collect();
    all.extend(
        names(aliases, "aliases", "alias_name")
            .into_iter()
            .map(|n| object(ALIAS, n)),
    );
    page_of(&all, q)
}

impl crate::QdrantSession {
    pub(crate) async fn objects_page(&self, q: &ObjectQuery) -> dbine_driver::Result<ObjectPage> {
        let (c, a) = needs(q);
        let collections = if c {
            Some(self.get("/collections").await?)
        } else {
            None
        };
        let aliases = if a {
            Some(self.get("/aliases").await?)
        } else {
            None
        };
        Ok(page(collections.as_ref(), aliases.as_ref(), q))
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

    fn lists() -> (J, J) {
        (
            J::parse(r#"{"collections":[{"name":"beta"},{"name":"Alpha"},{"name":"gamma"}]}"#)
                .unwrap(),
            J::parse(r#"{"aliases":[{"alias_name":"live","collection_name":"beta"}]}"#).unwrap(),
        )
    }

    #[test]
    fn each_folder_reads_its_list() {
        assert_eq!(needs(&q(Some(kinds::COLLECTION))), (true, false));
        assert_eq!(needs(&q(Some(ALIAS))), (false, true));
        assert_eq!(needs(&q(None)), (true, true));
        assert_eq!(needs(&q(Some("view"))), (false, false));
        // "Otros": every kind but the declared ones.
        let others = ObjectQuery {
            not_kinds: vec![kinds::COLLECTION.into(), ALIAS.into()],
            ..Default::default()
        };
        assert_eq!(needs(&others), (false, false));
    }

    #[test]
    fn pages_in_the_trees_order() {
        let (c, a) = lists();
        let p = page(
            Some(&c),
            None,
            &ObjectQuery {
                limit: 2,
                ..q(Some(kinds::COLLECTION))
            },
        );
        let names: Vec<&str> = p.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta"]);
        let next = page(
            Some(&c),
            None,
            &ObjectQuery {
                limit: 2,
                after: p.next.clone(),
                ..q(Some(kinds::COLLECTION))
            },
        );
        assert_eq!(next.objects.len(), 1);
        assert_eq!(next.next, None);
        // A search and a lookup, over both kinds.
        let found = page(
            Some(&c),
            Some(&a),
            &ObjectQuery {
                pattern: Some("L".into()),
                ..q(None)
            },
        );
        let names: Vec<(&str, &str)> = found
            .objects
            .iter()
            .map(|o| (o.kind.as_str(), o.name.as_str()))
            .collect();
        assert_eq!(names, [(kinds::COLLECTION, "Alpha"), (ALIAS, "live")]);
        let one = page(
            Some(&c),
            Some(&a),
            &ObjectQuery {
                name: Some("ALPHA".into()),
                ..q(None)
            },
        );
        assert_eq!(one.objects.len(), 1);
        assert!(page(None, None, &q(Some("view"))).objects.is_empty());
    }
}
