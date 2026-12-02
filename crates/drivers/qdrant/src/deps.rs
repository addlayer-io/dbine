//! Dependencies (`Session::dependents`, `references`, `lineage_graph`):
//! what Qdrant records between its objects. An alias names one collection
//! (`GET /aliases`), so a collection is used by its aliases and an alias
//! uses its collection; a payload field is used by the payload index on it
//! (`payload_schema`). There is no code that names objects, nor foreign
//! keys: every edge is the server's own record.

use crate::ALIAS;
use dbine_driver::dependencies::{LineageEdge, LineageGraph, LineageScope, GRAPH_OBJECTS};
use dbine_driver::{
    kinds, Confidence, DependencyReport, DependencyTarget, Dependent, ObjectRef, Relation,
};
use dbine_driver_elasticsearch::json::J;

/// `(alias, collection)` of `GET /aliases`.
pub fn aliases(list: &J) -> Vec<(String, String)> {
    list.get("aliases")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|a| {
            Some((
                a.get("alias_name")?.as_str()?.to_string(),
                a.get("collection_name")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

fn object(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

fn confirmed(kind: &str, name: &str, relation: Relation, detail: &str) -> Dependent {
    Dependent {
        kind: kind.into(),
        schema: None,
        name: name.into(),
        parent: None,
        relation,
        confidence: Confidence::Confirmed,
        detail: Some(detail.into()),
        mentions: Vec::new(),
    }
}

/// What depends on `target`: a collection's aliases; a payload field's
/// index (`info`: the collection's `GET /collections/<c>`).
pub fn dependents(
    target: &DependencyTarget,
    aliases: &[(String, String)],
    info: Option<&J>,
) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if o.kind == ALIAS {
        return r;
    }
    match &target.column {
        Some(field) => {
            if let Some(idx) = info.and_then(|i| i.at(&["payload_schema", field])) {
                r.items.push(confirmed(
                    kinds::COLLECTION,
                    &o.name,
                    Relation::Index,
                    &format!(
                        "índice de payload {} sobre {field}",
                        idx.get("data_type").map(J::text).unwrap_or_default()
                    ),
                ));
            }
        }
        None => {
            let mut mine: Vec<&String> = aliases
                .iter()
                .filter(|(_, c)| *c == o.name)
                .map(|(a, _)| a)
                .collect();
            mine.sort_by_key(|a| a.to_lowercase());
            for a in mine {
                r.items.push(confirmed(
                    ALIAS,
                    a,
                    Relation::Code,
                    &format!("alias de {}", o.name),
                ));
            }
        }
    }
    r
}

/// What `target` uses: an alias, its collection.
pub fn references(target: &DependencyTarget, aliases: &[(String, String)]) -> DependencyReport {
    let mut r = DependencyReport::default();
    if target.object.kind == ALIAS {
        if let Some((_, c)) = aliases.iter().find(|(a, _)| *a == target.object.name) {
            r.items.push(confirmed(
                kinds::COLLECTION,
                c,
                Relation::Code,
                &format!("{} es un alias de esta colección", target.object.name),
            ));
        }
    }
    r
}

/// Every collection and alias, with an edge from each collection to its
/// aliases.
pub fn graph(
    collections: &[String],
    aliases: &[(String, String)],
    scope: &LineageScope,
) -> LineageGraph {
    let mut g = LineageGraph::default();
    let wants = |kind: &str| scope.kinds.is_empty() || scope.kinds.iter().any(|k| k == kind);
    let mut all: Vec<ObjectRef> = Vec::new();
    if wants(kinds::COLLECTION) {
        all.extend(collections.iter().map(|c| object(kinds::COLLECTION, c)));
    }
    if wants(ALIAS) {
        all.extend(aliases.iter().map(|(a, _)| object(ALIAS, a)));
    }
    all.sort_by_key(|o| o.name.to_lowercase());
    let limit = if scope.limit == 0 {
        GRAPH_OBJECTS
    } else {
        scope.limit
    } as usize;
    g.truncated = all.len() > limit;
    all.truncate(limit);
    let has = |kind: &str, name: &str| all.iter().any(|o| o.kind == kind && o.name == name);
    for (a, c) in aliases {
        if has(kinds::COLLECTION, c) && has(ALIAS, a) {
            g.edges.push(LineageEdge {
                from: object(kinds::COLLECTION, c),
                to: object(ALIAS, a),
                relation: Relation::Code,
                confidence: Confidence::Confirmed,
                detail: Some("alias".into()),
                mentions: Vec::new(),
            });
        }
    }
    if scope.jobs {
        for o in all.iter().filter(|o| o.kind == kinds::COLLECTION) {
            if let Ok(uses) = crate::jobs::references(&crate::jobs::job_id(&o.name)) {
                g.jobs.push(dbine_driver::dependencies::LineageJob {
                    id: crate::jobs::job_id(&o.name),
                    name: format!("Optimizador de {}", o.name),
                    kind: crate::jobs::KIND.into(),
                    group: Some(o.name.clone()),
                    uses: uses.items,
                    external: Vec::new(),
                });
            }
        }
    }
    g.objects = all;
    g
}

impl crate::QdrantSession {
    pub(crate) async fn alias_list(&self) -> dbine_driver::Result<Vec<(String, String)>> {
        Ok(aliases(&self.get("/aliases").await?))
    }

    pub(crate) async fn what_depends(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        let info = match (&target.column, target.object.kind == ALIAS) {
            (Some(_), false) => Some(self.collection_info(&target.object.name).await?),
            _ => None,
        };
        Ok(dependents(target, &self.alias_list().await?, info.as_ref()))
    }

    pub(crate) async fn what_it_uses(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        Ok(references(target, &self.alias_list().await?))
    }

    pub(crate) async fn lineage(&self, scope: &LineageScope) -> dbine_driver::Result<LineageGraph> {
        let list = self.get("/collections").await?;
        let collections: Vec<String> = list
            .get("collections")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|c| c.get("name").map(J::text))
            .collect();
        Ok(graph(&collections, &self.alias_list().await?, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(kind: &str, name: &str, column: Option<&str>) -> DependencyTarget {
        DependencyTarget {
            object: ObjectRef {
                kind: kind.into(),
                schema: None,
                name: name.into(),
            },
            column: column.map(str::to_string),
        }
    }

    fn list() -> Vec<(String, String)> {
        aliases(&J::parse(r#"{"aliases":[{"alias_name":"live","collection_name":"demo"},{"alias_name":"old","collection_name":"demo"},{"alias_name":"x","collection_name":"other"}]}"#).unwrap())
    }

    #[test]
    fn a_collection_is_used_by_its_aliases() {
        let a = list();
        assert_eq!(a[0], ("live".to_string(), "demo".to_string()));
        let r = dependents(&target(kinds::COLLECTION, "demo", None), &a, None);
        let names: Vec<(&str, &str)> = r
            .items
            .iter()
            .map(|d| (d.kind.as_str(), d.name.as_str()))
            .collect();
        assert_eq!(names, [(ALIAS, "live"), (ALIAS, "old")]);
        assert!(r
            .items
            .iter()
            .all(|d| d.confidence == Confidence::Confirmed && d.relation == Relation::Code));
        // Nothing uses an alias.
        assert!(dependents(&target(ALIAS, "live", None), &a, None)
            .items
            .is_empty());
    }

    #[test]
    fn a_field_is_used_by_its_index() {
        let info =
            J::parse(r#"{"payload_schema":{"city":{"data_type":"keyword","points":3}}}"#).unwrap();
        let r = dependents(
            &target(kinds::COLLECTION, "demo", Some("city")),
            &list(),
            Some(&info),
        );
        assert_eq!(r.items.len(), 1);
        let d = &r.items[0];
        assert_eq!(
            (d.kind.as_str(), d.name.as_str(), d.relation),
            (kinds::COLLECTION, "demo", Relation::Index)
        );
        assert_eq!(
            d.detail.as_deref(),
            Some("índice de payload keyword sobre city")
        );
        assert!(dependents(
            &target(kinds::COLLECTION, "demo", Some("n")),
            &list(),
            Some(&info)
        )
        .items
        .is_empty());
    }

    #[test]
    fn an_alias_uses_its_collection() {
        let r = references(&target(ALIAS, "live", None), &list());
        assert_eq!(r.items.len(), 1);
        assert_eq!(
            (r.items[0].kind.as_str(), r.items[0].name.as_str()),
            (kinds::COLLECTION, "demo")
        );
        assert_eq!(r.items[0].confidence, Confidence::Confirmed);
        assert!(
            references(&target(kinds::COLLECTION, "demo", None), &list())
                .items
                .is_empty()
        );
        assert!(references(&target(ALIAS, "gone", None), &list())
            .items
            .is_empty());
    }

    #[test]
    fn the_lineage() {
        let cols = [
            "demo".to_string(),
            "other".to_string(),
            "lonely".to_string(),
        ];
        let g = graph(&cols, &list(), &LineageScope::default());
        assert_eq!(g.objects.len(), 6);
        assert_eq!(g.edges.len(), 3);
        let e = &g.edges[0];
        assert_eq!(
            (e.from.name.as_str(), e.from.kind.as_str()),
            ("demo", kinds::COLLECTION)
        );
        assert_eq!((e.to.name.as_str(), e.to.kind.as_str()), ("live", ALIAS));
        assert!(!g.truncated);
        // Only collections: no alias nodes, no edges.
        let only = LineageScope {
            kinds: vec![kinds::COLLECTION.into()],
            ..Default::default()
        };
        let g = graph(&cols, &list(), &only);
        assert_eq!((g.objects.len(), g.edges.len()), (3, 0));
        // A limit.
        let small = LineageScope {
            limit: 2,
            ..Default::default()
        };
        let g = graph(&cols, &list(), &small);
        assert!(g.truncated && g.objects.len() == 2);
        let has = |o: &ObjectRef| {
            g.objects
                .iter()
                .any(|n| n.kind == o.kind && n.name == o.name)
        };
        assert!(g.edges.iter().all(|e| has(&e.from) && has(&e.to)));
        assert!(g.jobs.is_empty());
        // With the jobs: each collection's optimizer, and what it works on.
        let jobs = LineageScope {
            jobs: true,
            ..Default::default()
        };
        let g = graph(&cols, &list(), &jobs);
        assert_eq!(g.jobs.len(), 3);
        assert_eq!(g.jobs[0].id, "optimizer:demo");
        assert_eq!(g.jobs[0].uses[0].name, "demo");
    }
}
