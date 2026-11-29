//! Dependencies (`Session::dependents`, `references`, `lineage_graph`):
//! what Weaviate records between its objects, in its schema.
//!
//! - A cross-reference: a property whose data type names collections
//!   (`"dataType": ["Author"]`). The collection that has it uses the ones it
//!   points at, as a foreign key does: it's reported as one
//!   (`database_schema`), so the grid jumps from a reference to its object
//!   and back (see `browse`).
//! - An alias (`GET /v1/aliases`) names one collection: the alias uses it.
//! - A property is used by its inverted indexes (filterable, searchable,
//!   range).
//!
//! There is no code that names objects: every edge is the server's own
//! record.

use crate::class::{references as refs, Class};
use crate::ALIAS;
use dbine_driver::dependencies::{LineageEdge, LineageGraph, LineageScope, GRAPH_OBJECTS};
use dbine_driver::{
    kinds, Confidence, DependencyReport, DependencyTarget, Dependent, ForeignKeyDef, ObjectRef,
    Relation,
};

fn object(kind: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: None,
        name: name.into(),
    }
}

fn confirmed(kind: &str, name: &str, relation: Relation, detail: String) -> Dependent {
    Dependent {
        kind: kind.into(),
        schema: None,
        name: name.into(),
        parent: None,
        relation,
        confidence: Confidence::Confirmed,
        detail: Some(detail),
        mentions: Vec::new(),
    }
}

/// The foreign keys of `class`: one per cross-reference and target, from
/// the property to the target's `id`.
pub fn foreign_keys(class: &Class) -> Vec<ForeignKeyDef> {
    refs(std::slice::from_ref(class))
        .into_iter()
        .map(|(_, prop, target)| ForeignKeyDef {
            name: Some(format!("{prop}→{target}")),
            columns: vec![prop],
            ref_schema: None,
            ref_table: target,
            ref_columns: vec!["id".into()],
            on_delete: None,
            on_update: None,
        })
        .collect()
}

/// What depends on `target`: a collection's aliases and the collections
/// that reference it; a property's inverted indexes; the id, the
/// collections that reference it.
pub fn dependents(
    target: &DependencyTarget,
    classes: &[Class],
    aliases: &[(String, String)],
) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if o.kind != kinds::COLLECTION {
        return r;
    }
    let referrers = || {
        refs(classes)
            .into_iter()
            .filter(|(_, _, t)| *t == o.name)
            .map(|(c, p, _)| {
                confirmed(
                    kinds::COLLECTION,
                    &c,
                    Relation::ForeignKey,
                    format!("la referencia «{p}» de {c} apunta a {}", o.name),
                )
            })
            .collect::<Vec<_>>()
    };
    match target.column.as_deref() {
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
                    format!("alias de {}", o.name),
                ));
            }
            r.items.extend(referrers());
        }
        Some("id") => r.items.extend(referrers()),
        Some(column) => {
            let name = column.strip_prefix("properties.").unwrap_or(column);
            let Some(p) = classes
                .iter()
                .find(|c| c.name == o.name)
                .and_then(|c| c.properties.iter().find(|p| p.name == name))
            else {
                return r;
            };
            let on = |key: &str| {
                p.raw
                    .get(key)
                    .and_then(dbine_driver_elasticsearch::json::J::as_bool)
                    == Some(true)
            };
            // Each index's own sentence.
            let mut push = |detail: String| {
                r.items.push(confirmed(
                    kinds::COLLECTION,
                    &o.name,
                    Relation::Index,
                    detail,
                ))
            };
            if on("indexFilterable") {
                push(format!("{name} tiene un índice filtrable"));
            }
            if on("indexSearchable") {
                push(format!("{name} tiene un índice de búsqueda (BM25)"));
            }
            if on("indexRangeFilters") {
                push(format!("{name} tiene un índice de rangos"));
            }
        }
    }
    r
}

/// What `target` uses: an alias, its collection; a collection (or one of
/// its references), the collections it points at.
pub fn references(
    target: &DependencyTarget,
    classes: &[Class],
    aliases: &[(String, String)],
) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if o.kind == ALIAS {
        if let Some((_, c)) = aliases.iter().find(|(a, _)| *a == o.name) {
            r.items.push(confirmed(
                kinds::COLLECTION,
                c,
                Relation::Code,
                format!("{} es un alias de esta colección", o.name),
            ));
        }
        return r;
    }
    if o.kind != kinds::COLLECTION {
        return r;
    }
    let column = target
        .column
        .as_deref()
        .map(|c| c.strip_prefix("properties.").unwrap_or(c));
    for (c, p, t) in refs(classes) {
        if c == o.name && column.is_none_or(|col| col == p) {
            r.items.push(confirmed(
                kinds::COLLECTION,
                &t,
                Relation::ForeignKey,
                format!("la referencia «{p}» apunta a {t}"),
            ));
        }
    }
    r
}

/// Every collection and alias, with an edge from each collection to its
/// aliases and from each referenced collection to the one that references
/// it.
pub fn graph(
    classes: &[Class],
    aliases: &[(String, String)],
    scope: &LineageScope,
) -> LineageGraph {
    let mut g = LineageGraph::default();
    let wants = |kind: &str| scope.kinds.is_empty() || scope.kinds.iter().any(|k| k == kind);
    let mut all: Vec<ObjectRef> = Vec::new();
    if wants(kinds::COLLECTION) {
        all.extend(classes.iter().map(|c| object(kinds::COLLECTION, &c.name)));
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
    for (c, p, t) in refs(classes) {
        if has(kinds::COLLECTION, &c) && has(kinds::COLLECTION, &t) {
            g.edges.push(LineageEdge {
                from: object(kinds::COLLECTION, &t),
                to: object(kinds::COLLECTION, &c),
                relation: Relation::ForeignKey,
                confidence: Confidence::Confirmed,
                detail: Some(format!("referencia «{p}»")),
                mentions: Vec::new(),
            });
        }
    }
    g.objects = all;
    g
}

impl crate::WeaviateSession {
    pub(crate) async fn what_depends(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        let classes = self.refresh_classes().await?;
        let aliases = self.refresh_aliases().await;
        Ok(dependents(target, &classes, &aliases))
    }

    pub(crate) async fn what_it_uses(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        let classes = self.refresh_classes().await?;
        let aliases = self.refresh_aliases().await;
        Ok(references(target, &classes, &aliases))
    }

    pub(crate) async fn lineage(&self, scope: &LineageScope) -> dbine_driver::Result<LineageGraph> {
        let classes = self.refresh_classes().await?;
        let aliases = self.refresh_aliases().await;
        Ok(graph(&classes, &aliases, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::parse;
    use dbine_driver_elasticsearch::json::J;

    fn classes() -> Vec<Class> {
        [
            r#"{"class":"Author","properties":[{"name":"name","dataType":["text"],"indexFilterable":true,"indexSearchable":true,"indexRangeFilters":false}]}"#,
            r#"{"class":"Book","properties":[{"name":"title","dataType":["text"]},{"name":"by","dataType":["Author"]},{"name":"about","dataType":["Author","Topic"]}]}"#,
            r#"{"class":"Topic","properties":[]}"#,
        ]
        .iter()
        .map(|s| parse(&J::parse(s).unwrap()))
        .collect()
    }

    fn aliases() -> Vec<(String, String)> {
        crate::class::aliases(
            &J::parse(r#"{"aliases":[{"alias":"Writers","class":"Author"},{"alias":"Live","class":"Book"}]}"#).unwrap(),
        )
    }

    fn target(kind: &str, name: &str, column: Option<&str>) -> DependencyTarget {
        DependencyTarget {
            object: object(kind, name),
            column: column.map(str::to_string),
        }
    }

    fn names(r: &DependencyReport) -> Vec<(&str, &str, Relation)> {
        r.items
            .iter()
            .map(|d| (d.kind.as_str(), d.name.as_str(), d.relation))
            .collect()
    }

    #[test]
    fn a_collection_is_used_by_its_aliases_and_its_referrers() {
        let r = dependents(
            &target(kinds::COLLECTION, "Author", None),
            &classes(),
            &aliases(),
        );
        assert_eq!(
            names(&r),
            [
                (ALIAS, "Writers", Relation::Code),
                (kinds::COLLECTION, "Book", Relation::ForeignKey),
                (kinds::COLLECTION, "Book", Relation::ForeignKey),
            ]
        );
        assert_eq!(
            r.items[1].detail.as_deref(),
            Some("la referencia «by» de Book apunta a Author")
        );
        assert!(r
            .items
            .iter()
            .all(|d| d.confidence == Confidence::Confirmed));
        // The id: its referrers only.
        assert_eq!(
            dependents(
                &target(kinds::COLLECTION, "Author", Some("id")),
                &classes(),
                &aliases()
            )
            .items
            .len(),
            2
        );
        // A property: its inverted indexes.
        let r = dependents(
            &target(kinds::COLLECTION, "Author", Some("name")),
            &classes(),
            &aliases(),
        );
        assert_eq!(
            r.items
                .iter()
                .map(|d| d.detail.as_deref().unwrap())
                .collect::<Vec<_>>(),
            [
                "name tiene un índice filtrable",
                "name tiene un índice de búsqueda (BM25)"
            ]
        );
        assert!(
            dependents(&target(ALIAS, "Writers", None), &classes(), &aliases())
                .items
                .is_empty()
        );
    }

    #[test]
    fn what_a_collection_and_an_alias_use() {
        let r = references(
            &target(kinds::COLLECTION, "Book", None),
            &classes(),
            &aliases(),
        );
        assert_eq!(
            names(&r),
            [
                (kinds::COLLECTION, "Author", Relation::ForeignKey),
                (kinds::COLLECTION, "Author", Relation::ForeignKey),
                (kinds::COLLECTION, "Topic", Relation::ForeignKey),
            ]
        );
        let r = references(
            &target(kinds::COLLECTION, "Book", Some("about")),
            &classes(),
            &aliases(),
        );
        assert_eq!(r.items.len(), 2);
        let r = references(&target(ALIAS, "Live", None), &classes(), &aliases());
        assert_eq!(names(&r), [(kinds::COLLECTION, "Book", Relation::Code)]);
        assert!(references(
            &target(kinds::COLLECTION, "Topic", None),
            &classes(),
            &aliases()
        )
        .items
        .is_empty());
    }

    #[test]
    fn references_are_foreign_keys_to_the_id() {
        let fks = foreign_keys(&classes()[1]);
        let got: Vec<(&str, &str, &str)> = fks
            .iter()
            .map(|f| {
                (
                    f.columns[0].as_str(),
                    f.ref_table.as_str(),
                    f.ref_columns[0].as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("by", "Author", "id"),
                ("about", "Author", "id"),
                ("about", "Topic", "id")
            ]
        );
        assert!(foreign_keys(&classes()[0]).is_empty());
    }

    #[test]
    fn the_lineage() {
        let g = graph(&classes(), &aliases(), &LineageScope::default());
        assert_eq!(g.objects.len(), 5);
        let edges: Vec<(&str, &str, Relation)> = g
            .edges
            .iter()
            .map(|e| (e.from.name.as_str(), e.to.name.as_str(), e.relation))
            .collect();
        assert_eq!(
            edges,
            [
                ("Author", "Writers", Relation::Code),
                ("Book", "Live", Relation::Code),
                ("Author", "Book", Relation::ForeignKey),
                ("Author", "Book", Relation::ForeignKey),
                ("Topic", "Book", Relation::ForeignKey),
            ]
        );
        let only = LineageScope {
            kinds: vec![kinds::COLLECTION.into()],
            ..Default::default()
        };
        let g = graph(&classes(), &aliases(), &only);
        assert_eq!((g.objects.len(), g.edges.len()), (3, 3));
        let small = LineageScope {
            limit: 2,
            ..Default::default()
        };
        let g = graph(&classes(), &aliases(), &small);
        assert!(g.truncated && g.objects.len() == 2);
    }
}
