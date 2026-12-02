//! Dependencies (`Session::dependents`, `references`, `lineage_graph`):
//! what Milvus records between its objects. An alias names one collection
//! (`collections/describe`'s `aliases`, `aliases/describe`), so a
//! collection is used by its aliases and an alias uses its collection. In
//! a collection, a function (BM25, a text embedding…) makes its output
//! fields from its input fields, and an index is on one field. There is no
//! code that names objects, nor foreign keys: every edge is the server's
//! own record.

use crate::collection::{Collection, Index};
use crate::ALIAS;
use dbine_driver::dependencies::{LineageEdge, LineageGraph, LineageScope, GRAPH_OBJECTS};
use dbine_driver::{
    kinds, Confidence, DependencyReport, DependencyTarget, Dependent, ObjectRef, Relation,
};
use dbine_driver_elasticsearch::json::J;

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

/// `(name, type, inputs, outputs)` of each function of a collection.
pub fn functions(c: &Collection) -> Vec<(String, String, Vec<String>, Vec<String>)> {
    let names = |f: &J, key: &str| -> Vec<String> {
        f.get(key)
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(J::text)
            .collect()
    };
    c.functions
        .iter()
        .map(|f| {
            (
                f.get("name").map(J::text).unwrap_or_default(),
                f.get("type").map(J::text).unwrap_or_default(),
                names(f, "inputFieldNames"),
                names(f, "outputFieldNames"),
            )
        })
        .collect()
}

/// What depends on `target`: a collection's aliases; a field's index and
/// the functions that read it.
pub fn dependents(
    target: &DependencyTarget,
    c: Option<&Collection>,
    indexes: &[Index],
) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if o.kind != kinds::COLLECTION {
        return r;
    }
    let Some(c) = c else { return r };
    match &target.column {
        None => {
            let mut mine = c.aliases.clone();
            mine.sort_by_key(|a| a.to_lowercase());
            for a in mine {
                r.items.push(confirmed(
                    ALIAS,
                    &a,
                    Relation::Code,
                    format!("alias de {}", o.name),
                ));
            }
        }
        Some(field) => {
            for i in indexes.iter().filter(|i| i.field == *field) {
                r.items.push(confirmed(
                    kinds::COLLECTION,
                    &o.name,
                    Relation::Index,
                    format!("índice {} ({}) sobre {field}", i.name, i.index_type),
                ));
            }
            for (name, ty, inputs, outputs) in functions(c) {
                if inputs.iter().any(|x| x == field) {
                    r.items.push(confirmed(
                        kinds::COLLECTION,
                        &o.name,
                        Relation::Code,
                        format!(
                            "la función {name} ({ty}) arma {} a partir de {field}",
                            outputs.join(", ")
                        ),
                    ));
                }
            }
        }
    }
    r
}

/// What `target` uses: an alias, its collection; a function's output
/// field, the fields it's made from.
pub fn references(
    target: &DependencyTarget,
    alias_of: Option<&str>,
    c: Option<&Collection>,
) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if o.kind == ALIAS {
        if let Some(coll) = alias_of {
            r.items.push(confirmed(
                kinds::COLLECTION,
                coll,
                Relation::Code,
                format!("{} es un alias de esta colección", o.name),
            ));
        }
        return r;
    }
    if let (Some(field), Some(c)) = (&target.column, c) {
        for (name, ty, inputs, outputs) in functions(c) {
            if outputs.iter().any(|x| x == field) {
                r.items.push(confirmed(
                    kinds::COLLECTION,
                    &o.name,
                    Relation::Code,
                    format!(
                        "{field} sale de la función {name} ({ty}) sobre {}",
                        inputs.join(", ")
                    ),
                ));
            }
        }
    }
    r
}

/// Every collection and alias, with an edge from each collection to its
/// aliases; `collections`: each with its aliases.
pub fn graph(collections: &[(String, Vec<String>)], scope: &LineageScope) -> LineageGraph {
    let mut g = LineageGraph::default();
    let wants = |kind: &str| scope.kinds.is_empty() || scope.kinds.iter().any(|k| k == kind);
    let mut all: Vec<ObjectRef> = Vec::new();
    if wants(kinds::COLLECTION) {
        all.extend(
            collections
                .iter()
                .map(|(c, _)| object(kinds::COLLECTION, c)),
        );
    }
    if wants(ALIAS) {
        all.extend(
            collections
                .iter()
                .flat_map(|(_, a)| a.iter().map(|a| object(ALIAS, a))),
        );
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
    for (c, aliases) in collections {
        for a in aliases {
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
    }
    if scope.jobs {
        for o in all.iter().filter(|o| o.kind == kinds::COLLECTION) {
            let t = DependencyTarget {
                object: o.clone(),
                column: None,
            };
            for j in crate::jobs::dependents(&t).jobs {
                if let Ok(uses) = crate::jobs::references(&j.id, None) {
                    g.jobs.push(dbine_driver::dependencies::LineageJob {
                        id: j.id,
                        name: j.name,
                        kind: j.kind,
                        group: j.group,
                        uses: uses.items,
                        external: Vec::new(),
                    });
                }
            }
        }
    }
    g.objects = all;
    g
}

impl crate::MilvusSession {
    pub(crate) async fn what_depends(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        if target.object.kind != kinds::COLLECTION {
            return Ok(DependencyReport::default());
        }
        let c = self.describe(&target.object.name).await?;
        let indexes = match target.column {
            Some(_) => self.indexes(&c.name).await?,
            None => Vec::new(),
        };
        Ok(dependents(target, Some(&c), &indexes))
    }

    pub(crate) async fn what_it_uses(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        if target.object.kind == ALIAS {
            let d = self
                .data(
                    "aliases/describe",
                    &J::Obj(vec![(
                        "aliasName".into(),
                        J::Str(target.object.name.clone()),
                    )]),
                )
                .await?;
            let coll = d.get("collectionName").map(J::text);
            return Ok(references(target, coll.as_deref(), None));
        }
        if target.object.kind == kinds::COLLECTION && target.column.is_some() {
            let c = self.describe(&target.object.name).await?;
            return Ok(references(target, None, Some(&c)));
        }
        Ok(DependencyReport::default())
    }

    pub(crate) async fn lineage(&self, scope: &LineageScope) -> dbine_driver::Result<LineageGraph> {
        let names = self.collection_names().await?;
        let mut collections = Vec::new();
        for n in names {
            let aliases = self
                .describe(&n)
                .await
                .map(|c| c.aliases)
                .unwrap_or_default();
            collections.push((n, aliases));
        }
        Ok(graph(&collections, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(kind: &str, name: &str, column: Option<&str>) -> DependencyTarget {
        DependencyTarget {
            object: object(kind, name),
            column: column.map(str::to_string),
        }
    }

    fn docs() -> Collection {
        let mut c = Collection::parse(
            "docs",
            &J::parse(r#"{"collectionName":"docs","fields":[{"name":"id","type":"Int64","primaryKey":true},{"name":"text","type":"VarChar"},{"name":"sp","type":"SparseFloatVector","isFunctionOutput":true}]}"#).unwrap(),
        );
        c.aliases = vec!["vivo".into(), "Actual".into()];
        c.functions = vec![J::parse(
            r#"{"name":"bm25","type":"BM25","inputFieldNames":["text"],"outputFieldNames":["sp"]}"#,
        )
        .unwrap()];
        c
    }

    #[test]
    fn aliases_indexes_and_functions() {
        let c = docs();
        let ix = vec![Index {
            name: "text_idx".into(),
            field: "text".into(),
            index_type: "INVERTED".into(),
            ..Default::default()
        }];
        let r = dependents(&target("collection", "docs", None), Some(&c), &[]);
        let names: Vec<&str> = r.items.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Actual", "vivo"]);
        assert!(r.items.iter().all(|d| d.kind == ALIAS));
        let r = dependents(&target("collection", "docs", Some("text")), Some(&c), &ix);
        assert_eq!(r.items.len(), 2);
        assert_eq!(r.items[0].relation, Relation::Index);
        assert!(r.items[1]
            .detail
            .as_deref()
            .unwrap()
            .contains("bm25 (BM25) arma sp"));
        let r = references(&target("collection", "docs", Some("sp")), None, Some(&c));
        assert!(r.items[0].detail.as_deref().unwrap().contains("sobre text"));
        let r = references(&target(ALIAS, "vivo", None), Some("docs"), None);
        assert_eq!(
            (r.items[0].kind.as_str(), r.items[0].name.as_str()),
            ("collection", "docs")
        );
        assert!(dependents(&target(ALIAS, "vivo", None), Some(&c), &[])
            .items
            .is_empty());
    }

    #[test]
    fn the_graph() {
        let cols = vec![
            ("docs".to_string(), vec!["vivo".to_string()]),
            ("otra".to_string(), vec![]),
        ];
        let g = graph(&cols, &LineageScope::default());
        assert_eq!(g.objects.len(), 3);
        assert_eq!(g.edges.len(), 1);
        assert_eq!(g.edges[0].to.name, "vivo");
        let g = graph(
            &cols,
            &LineageScope {
                jobs: true,
                ..Default::default()
            },
        );
        assert_eq!(g.jobs.len(), 8);
    }
}
