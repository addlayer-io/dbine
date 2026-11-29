//! The explorer's pages of objects (`Session::list_objects_page`). Ahnlich
//! lists the stores of one schema at a time (`ListStores`), whole, without
//! paging or a name filter, so a folder reads only its own schema and the
//! page is cut from that list in the tree's order.

use dbine_driver::objects::{page_of, ObjectPage, ObjectQuery};
use dbine_driver::{kinds, DbObject};

/// A store in the tree.
pub fn object(schema: &str, name: String) -> DbObject {
    DbObject {
        kind: kinds::COLLECTION.into(),
        schema: Some(schema.to_string()),
        name,
        parent: None,
    }
}

/// The schemas `q` needs read, out of the tree's.
pub fn schemas_for(q: &ObjectQuery, known: &[String]) -> Vec<String> {
    let wants_stores = q.kind.as_deref().is_none_or(|k| k == kinds::COLLECTION)
        && !q.not_kinds.iter().any(|k| k == kinds::COLLECTION);
    if !wants_stores || q.no_schema {
        return Vec::new();
    }
    match q.schema.as_deref() {
        // A schema the connection doesn't name is still read: a jump or a
        // lookup may ask for it.
        Some(s) => vec![s.to_string()],
        None => known.to_vec(),
    }
}

impl crate::AhnlichSession {
    pub(crate) async fn objects_page(&self, q: &ObjectQuery) -> dbine_driver::Result<ObjectPage> {
        let mut all = Vec::new();
        for schema in &schemas_for(q, &self.schemas) {
            for st in self.stores_of(schema).await? {
                all.push(object(schema, st.name));
            }
        }
        Ok(page_of(&all, q))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q() -> ObjectQuery {
        ObjectQuery::default()
    }

    #[test]
    fn each_folder_reads_its_schema() {
        let known = vec!["public".to_string(), "analytics".to_string()];
        assert_eq!(schemas_for(&q(), &known), ["public", "analytics"]);
        let one = ObjectQuery {
            schema: Some("analytics".into()),
            kind: Some(kinds::COLLECTION.into()),
            ..q()
        };
        assert_eq!(schemas_for(&one, &known), ["analytics"]);
        let other = ObjectQuery {
            schema: Some("tenant_9".into()),
            ..q()
        };
        assert_eq!(schemas_for(&other, &known), ["tenant_9"]);
        // Other kinds, "Otros", and objects without a schema: none.
        for none in [
            ObjectQuery {
                kind: Some(kinds::VIEW.into()),
                ..q()
            },
            ObjectQuery {
                not_kinds: vec![kinds::COLLECTION.into()],
                ..q()
            },
            ObjectQuery {
                no_schema: true,
                ..q()
            },
        ] {
            assert!(schemas_for(&none, &known).is_empty());
        }
    }

    #[test]
    fn pages_in_the_tree_s_order() {
        let all: Vec<DbObject> = ["beta", "Alpha", "gamma"]
            .into_iter()
            .map(|n| object("public", n.to_string()))
            .collect();
        let p = page_of(&all, &ObjectQuery { limit: 2, ..q() });
        let names: Vec<&str> = p.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta"]);
        let next = page_of(
            &all,
            &ObjectQuery {
                limit: 2,
                after: p.next.clone(),
                ..q()
            },
        );
        assert_eq!(next.objects.len(), 1);
        assert_eq!(next.next, None);
        let found = page_of(
            &all,
            &ObjectQuery {
                pattern: Some("AM".into()),
                ..q()
            },
        );
        assert_eq!(found.objects[0].name, "gamma");
        assert_eq!(found.objects[0].schema.as_deref(), Some("public"));
    }
}
