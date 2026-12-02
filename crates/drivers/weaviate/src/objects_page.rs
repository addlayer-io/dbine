//! The explorer's pages of objects (`Session::list_objects_page`). Weaviate
//! lists its collections whole (`GET /v1/schema`) and each collection's
//! tenants whole (`GET /v1/schema/<C>/tenants`), without paging or a name
//! filter, and the aliases whole (`GET /v1/aliases`), so a page reads only
//! what its folder needs (the collections' folder never reads a tenant) and
//! is cut from it in the tree's order.

use crate::class::{tenant_name, Class};
use crate::{ALIAS, TENANT};
use dbine_driver::objects::{page_of, ObjectPage, ObjectQuery};
use dbine_driver::{kinds, DbObject};

/// Which lists `q` needs: `(collections, tenants, aliases)`.
pub fn needs(q: &ObjectQuery) -> (bool, bool, bool) {
    let wants = |kind: &str| {
        q.kind.as_deref().is_none_or(|k| k == kind) && !q.not_kinds.iter().any(|k| k == kind)
    };
    (wants(kinds::COLLECTION), wants(TENANT), wants(ALIAS))
}

fn object(kind: &str, name: String) -> DbObject {
    DbObject {
        kind: kind.into(),
        schema: None,
        name,
        parent: None,
    }
}

/// Every object of the tree: the collections (when `collections`), then
/// each collection's tenants (`tenants`: per collection, its tenants'
/// names), then the aliases (`(alias, collection)`).
pub fn objects(
    classes: &[Class],
    collections: bool,
    tenants: &[(String, Vec<String>)],
    aliases: &[(String, String)],
) -> Vec<DbObject> {
    let mut all: Vec<DbObject> = if collections {
        classes
            .iter()
            .map(|c| object(kinds::COLLECTION, c.name.clone()))
            .collect()
    } else {
        Vec::new()
    };
    for (class, names) in tenants {
        all.extend(names.iter().map(|t| object(TENANT, tenant_name(class, t))));
    }
    all.extend(aliases.iter().map(|(a, _)| object(ALIAS, a.clone())));
    all
}

/// The page, from what was read.
pub fn page(
    classes: &[Class],
    collections: bool,
    tenants: &[(String, Vec<String>)],
    aliases: &[(String, String)],
    q: &ObjectQuery,
) -> ObjectPage {
    page_of(&objects(classes, collections, tenants, aliases), q)
}

impl crate::WeaviateSession {
    /// Each collection with tenants and its tenants' names.
    pub(crate) async fn all_tenants(
        &self,
        classes: &[Class],
    ) -> dbine_driver::Result<Vec<(String, Vec<String>)>> {
        let mut out = Vec::new();
        for c in classes.iter().filter(|c| c.multi_tenancy) {
            let list = self.tenants_of(&c.name).await?;
            out.push((
                c.name.clone(),
                list.iter()
                    .filter_map(|t| t.get("name").map(|n| n.text()))
                    .collect(),
            ));
        }
        Ok(out)
    }

    pub(crate) async fn objects_page(&self, q: &ObjectQuery) -> dbine_driver::Result<ObjectPage> {
        let (c, t, a) = needs(q);
        if !c && !t && !a {
            return Ok(ObjectPage {
                objects: Vec::new(),
                next: None,
            });
        }
        let classes = self.refresh_classes().await?;
        let tenants = if t {
            self.all_tenants(&classes).await?
        } else {
            Vec::new()
        };
        let aliases = if a {
            self.refresh_aliases().await.to_vec()
        } else {
            Vec::new()
        };
        Ok(page(&classes, c, &tenants, &aliases, q))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::parse;
    use dbine_driver_elasticsearch::json::J;

    fn q(kind: Option<&str>) -> ObjectQuery {
        ObjectQuery {
            kind: kind.map(str::to_string),
            ..Default::default()
        }
    }

    fn classes() -> Vec<Class> {
        ["beta", "Alpha", "Gamma"]
            .iter()
            .map(|n| parse(&J::parse(&format!(r#"{{"class":"{n}"}}"#)).unwrap()))
            .collect()
    }

    #[test]
    fn each_folder_reads_its_list() {
        assert_eq!(needs(&q(Some(kinds::COLLECTION))), (true, false, false));
        assert_eq!(needs(&q(Some(TENANT))), (false, true, false));
        assert_eq!(needs(&q(Some(ALIAS))), (false, false, true));
        assert_eq!(needs(&q(None)), (true, true, true));
        assert_eq!(needs(&q(Some("view"))), (false, false, false));
        let others = ObjectQuery {
            not_kinds: vec![kinds::COLLECTION.into(), TENANT.into(), ALIAS.into()],
            ..Default::default()
        };
        assert_eq!(needs(&others), (false, false, false));
    }

    #[test]
    fn pages_in_the_trees_order() {
        let tenants = vec![(
            "Gamma".to_string(),
            vec!["t2".to_string(), "t1".to_string()],
        )];
        let p = page(
            &classes(),
            true,
            &[],
            &[],
            &ObjectQuery {
                limit: 2,
                ..q(Some(kinds::COLLECTION))
            },
        );
        let names: Vec<&str> = p.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta"]);
        assert!(p.next.is_some());
        // The tenants' folder: each as Collection/tenant.
        let p = page(&classes(), false, &tenants, &[], &q(Some(TENANT)));
        let got: Vec<(&str, &str)> = p
            .objects
            .iter()
            .map(|o| (o.kind.as_str(), o.name.as_str()))
            .collect();
        assert_eq!(got, [(TENANT, "Gamma/t1"), (TENANT, "Gamma/t2")]);
        // The aliases' folder.
        let aliases = vec![("Live".to_string(), "Gamma".to_string())];
        let p = page(&classes(), false, &[], &aliases, &q(Some(ALIAS)));
        assert_eq!(p.objects.len(), 1);
        assert_eq!(
            (p.objects[0].kind.as_str(), p.objects[0].name.as_str()),
            (ALIAS, "Live")
        );
        // A search over every kind.
        let found = page(
            &classes(),
            true,
            &tenants,
            &aliases,
            &ObjectQuery {
                pattern: Some("t1".into()),
                ..q(None)
            },
        );
        assert_eq!(found.objects.len(), 1);
        assert_eq!(found.objects[0].name, "Gamma/t1");
    }
}
