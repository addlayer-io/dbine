//! The explorer's objects. Milvus lists a database's collections
//! (`collections/list`) and aliases (`aliases/list`) whole, without paging
//! or a name filter, so a page reads only the list its folder needs and is
//! cut from it in the tree's order (`objects::page_of`). Partitions are
//! listed per collection (`partitions/list`), only for their own folder and
//! only the ones a user made: `_default` and a partition key's
//! `_default_<n>` are Milvus's.

use crate::{collection, named, MilvusSession, ALIAS, PARTITION};
use dbine_driver::objects::{page_of, ObjectPage, ObjectQuery};
use dbine_driver::{kinds, DbObject, Result};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Which lists `q` needs: `(collections, aliases, partitions)`.
pub fn needs(q: &ObjectQuery) -> (bool, bool, bool) {
    let wants = |kind: &str| {
        q.kind.as_deref().is_none_or(|k| k == kind) && !q.not_kinds.iter().any(|k| k == kind)
    };
    (
        wants(kinds::COLLECTION),
        wants(ALIAS),
        // Partitions take one request per collection: only for their folder.
        q.kind.as_deref() == Some(PARTITION),
    )
}

pub fn object(kind: &str, name: String, parent: Option<String>) -> DbObject {
    DbObject {
        kind: kind.into(),
        schema: None,
        name,
        parent,
    }
}

impl MilvusSession {
    /// The objects of `q`'s kinds.
    async fn objects_of(
        &self,
        collections: bool,
        aliases: bool,
        partitions: bool,
    ) -> Result<Vec<DbObject>> {
        let mut out = Vec::new();
        let names = if collections || partitions {
            self.names("collections/list", &J::Obj(Obj::new())).await?
        } else {
            Vec::new()
        };
        if collections {
            out.extend(
                names
                    .iter()
                    .map(|n| object(kinds::COLLECTION, n.clone(), None)),
            );
        }
        if aliases {
            out.extend(
                self.names("aliases/list", &J::Obj(Obj::new()))
                    .await?
                    .into_iter()
                    .map(|a| object(ALIAS, a, None)),
            );
        }
        if partitions {
            for c in &names {
                let Ok(list) = self.names("partitions/list", &named(c)).await else {
                    // Dropped since it was listed.
                    continue;
                };
                out.extend(
                    list.into_iter()
                        .filter(|p| collection::user_partition(p))
                        .map(|p| object(PARTITION, p, Some(c.clone()))),
                );
            }
        }
        Ok(out)
    }

    pub(crate) async fn all_objects(&self) -> Result<Vec<DbObject>> {
        let mut out = self.objects_of(true, true, true).await?;
        out.sort_by_key(|o| o.name.to_lowercase());
        Ok(out)
    }

    pub(crate) async fn objects_page(&self, q: &ObjectQuery) -> Result<ObjectPage> {
        let (c, a, p) = needs(q);
        let all = self.objects_of(c, a, p).await?;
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
    fn each_folder_reads_its_list() {
        assert_eq!(needs(&q(Some(kinds::COLLECTION))), (true, false, false));
        assert_eq!(needs(&q(Some(ALIAS))), (false, true, false));
        assert_eq!(needs(&q(Some(PARTITION))), (false, false, true));
        // A search over every kind leaves the partitions out.
        assert_eq!(needs(&q(None)), (true, true, false));
        let others = ObjectQuery {
            not_kinds: vec![kinds::COLLECTION.into(), ALIAS.into(), PARTITION.into()],
            ..Default::default()
        };
        assert_eq!(needs(&others), (false, false, false));
    }

    #[test]
    fn pages_in_the_trees_order() {
        let all = vec![
            object(kinds::COLLECTION, "beta".into(), None),
            object(kinds::COLLECTION, "Alpha".into(), None),
            object(ALIAS, "live".into(), None),
        ];
        let p = page_of(
            &all,
            &ObjectQuery {
                limit: 1,
                ..q(None)
            },
        );
        assert_eq!(p.objects[0].name, "Alpha");
        assert!(p.next.is_some());
    }
}
