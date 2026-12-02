//! Dependencies (`Session::dependents`, `references`, `lineage_graph`):
//! the edges between labels. An edge label's elements join nodes of some
//! labels (`$from`) to nodes of others (`$to`): the edge label uses those
//! node labels, as a table with foreign keys uses the tables they point
//! at. A property is used by the indexes on it. HelixDB records no other
//! link between labels, and has no code that names them.
//!
//! The ends are read from the data, scoped to the question: a node label's
//! dependents group only its own nodes' edges by label (`out_e`, `in_e`),
//! an edge label's references group only its edges by each end's label.

use crate::catalog::Index;
use crate::native::{self, obj, s, Entity};
use crate::HelixSession;
use dbine_driver::dependencies::{LineageEdge, LineageGraph, LineageScope, GRAPH_OBJECTS};
use dbine_driver::{
    Confidence, DependencyReport, DependencyTarget, Dependent, ObjectRef, Relation, Result,
};
use dbine_driver_elasticsearch::json::J;

/// An edge label and the node labels at its ends: `(edge, from, to)`.
pub type Ends = Vec<(String, Vec<String>, Vec<String>)>;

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

/// What uses `target`: a node label's edge labels; a property's indexes.
pub fn dependents(target: &DependencyTarget, ends: &Ends, indexes: &[Index]) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if let Some(column) = &target.column {
        for i in indexes
            .iter()
            .filter(|i| &i.property == column && i.label == o.name)
        {
            r.items
                .push(confirmed(&o.kind, &o.name, Relation::Index, i.name()));
        }
        return r;
    }
    if o.kind == crate::EDGE {
        return r;
    }
    for (edge, from, to) in ends {
        let mut how = Vec::new();
        if from.contains(&o.name) {
            how.push(format!("{edge}.$from → {}.$id", o.name));
        }
        if to.contains(&o.name) {
            how.push(format!("{edge}.$to → {}.$id", o.name));
        }
        if !how.is_empty() {
            r.items.push(confirmed(
                crate::EDGE,
                edge,
                Relation::ForeignKey,
                how.join(", "),
            ));
        }
    }
    r
}

/// What `target` uses: an edge label, the node labels at its ends.
pub fn references(target: &DependencyTarget, ends: &Ends) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if o.kind != crate::EDGE || target.column.is_some() {
        return r;
    }
    for (edge, from, to) in ends.iter().filter(|(e, _, _)| *e == o.name) {
        for (end, labels) in [("$from", from), ("$to", to)] {
            for l in labels {
                r.items.push(confirmed(
                    crate::LABEL,
                    l,
                    Relation::ForeignKey,
                    format!("{edge}.{end} → {l}.$id"),
                ));
            }
        }
    }
    r
}

/// Every label, with an edge from each node label to the edge labels
/// that join its nodes.
pub fn graph(counts: &[(Entity, String, u64)], ends: &Ends, scope: &LineageScope) -> LineageGraph {
    let mut g = LineageGraph::default();
    let wants = |kind: &str| scope.kinds.is_empty() || scope.kinds.iter().any(|k| k == kind);
    let mut all: Vec<ObjectRef> = counts
        .iter()
        .filter(|(e, _, _)| wants(e.kind()))
        .map(|(e, name, _)| object(e.kind(), name))
        .collect();
    all.sort_by_key(|o| (o.kind.clone(), o.name.to_lowercase()));
    let limit = if scope.limit == 0 {
        GRAPH_OBJECTS
    } else {
        scope.limit
    } as usize;
    g.truncated = all.len() > limit;
    all.truncate(limit);
    let has = |kind: &str, name: &str| all.iter().any(|o| o.kind == kind && o.name == name);
    for (edge, from, to) in ends {
        if !has(crate::EDGE, edge) {
            continue;
        }
        for (end, labels) in [("$from", from), ("$to", to)] {
            for l in labels.iter().filter(|l| has(crate::LABEL, l)) {
                let e = LineageEdge {
                    from: object(crate::LABEL, l),
                    to: object(crate::EDGE, edge),
                    relation: Relation::ForeignKey,
                    confidence: Confidence::Confirmed,
                    detail: Some(end.into()),
                    mentions: Vec::new(),
                };
                let same = |a: &ObjectRef, b: &ObjectRef| a.kind == b.kind && a.name == b.name;
                if !g
                    .edges
                    .iter()
                    .any(|x| same(&x.from, &e.from) && same(&x.to, &e.to))
                {
                    g.edges.push(e);
                }
            }
        }
    }
    g.objects = all;
    g
}

/// The edge labels that leave (`out_e`) and reach (`in_e`) the nodes of a
/// label, from one read grouping each by `$label`.
fn touching_request(label: &str) -> J {
    let group = |op: &str| {
        obj([(
            "group_count",
            obj([
                (
                    "input",
                    native::step(op, native::of_label(Entity::Node, label), vec![]),
                ),
                ("property", s("$label")),
            ]),
        )])
    };
    native::request(
        false,
        "dbine_dependents",
        vec![("out", group("out_e")), ("in", group("in_e"))],
    )
}

fn labels_in(answer: &J, key: &str) -> Vec<String> {
    answer
        .get(key)
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|g| g.get("$label").map(J::text))
        .collect()
}

impl HelixSession {
    pub(crate) async fn what_depends(&self, target: &DependencyTarget) -> Result<DependencyReport> {
        let o = &target.object;
        let entity = Entity::of_kind(&o.kind);
        if target.column.is_some() {
            let (_, indexes) = self.shape(entity, &o.name).await?;
            return Ok(dependents(target, &Vec::new(), &indexes));
        }
        if entity == Entity::Edge {
            return Ok(DependencyReport::default());
        }
        let answer = self.api.query(&touching_request(&o.name)).await?;
        let mut ends: Ends = Vec::new();
        for e in labels_in(&answer, "out") {
            ends.push((e, vec![o.name.clone()], Vec::new()));
        }
        for e in labels_in(&answer, "in") {
            match ends.iter_mut().find(|(x, _, _)| *x == e) {
                Some((_, _, to)) => to.push(o.name.clone()),
                None => ends.push((e, Vec::new(), vec![o.name.clone()])),
            }
        }
        ends.sort_by_key(|(e, _, _)| e.to_lowercase());
        Ok(dependents(target, &ends, &[]))
    }

    pub(crate) async fn what_it_uses(&self, target: &DependencyTarget) -> Result<DependencyReport> {
        if target.object.kind != crate::EDGE || target.column.is_some() {
            return Ok(DependencyReport::default());
        }
        let (from, to) = crate::schema::edge_ends(&self.api, &target.object.name).await?;
        Ok(references(
            target,
            &vec![(target.object.name.clone(), from, to)],
        ))
    }

    pub(crate) async fn lineage(&self, scope: &LineageScope) -> Result<LineageGraph> {
        let counts = crate::schema::label_counts(&self.api).await?;
        let mut ends: Ends = Vec::new();
        for (e, name, _) in &counts {
            if *e == Entity::Edge {
                let (from, to) = crate::schema::edge_ends(&self.api, name).await?;
                ends.push((name.clone(), from, to));
            }
        }
        Ok(graph(&counts, &ends, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::IndexKind;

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

    fn ends() -> Ends {
        vec![
            ("CITES".into(), vec!["Doc".into()], vec!["Doc".into()]),
            ("WROTE".into(), vec!["User".into()], vec!["Doc".into()]),
        ]
    }

    fn names(r: &DependencyReport) -> Vec<(String, String)> {
        r.items
            .iter()
            .map(|d| (d.kind.clone(), d.name.clone()))
            .collect()
    }

    #[test]
    fn a_node_label_is_used_by_its_edges() {
        let r = dependents(&target(crate::LABEL, "Doc", None), &ends(), &[]);
        assert_eq!(
            names(&r),
            [
                ("edge".to_string(), "CITES".to_string()),
                ("edge".to_string(), "WROTE".to_string())
            ]
        );
        assert!(r.items.iter().all(|d| d.relation == Relation::ForeignKey));
        assert_eq!(
            r.items[0].detail.as_deref(),
            Some("CITES.$from → Doc.$id, CITES.$to → Doc.$id")
        );
        assert!(
            dependents(&target(crate::EDGE, "CITES", None), &ends(), &[])
                .items
                .is_empty()
        );
    }

    #[test]
    fn a_property_is_used_by_its_indexes() {
        let idx = Index {
            entity: Entity::Node,
            label: "Doc".into(),
            property: "emb".into(),
            kind: IndexKind::Vector {
                dims: 3,
                metric: None,
                tenant: None,
            },
        };
        let r = dependents(&target(crate::LABEL, "Doc", Some("emb")), &ends(), &[idx]);
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.items[0].relation, Relation::Index);
        assert_eq!(r.items[0].detail.as_deref(), Some("node_vector:Doc:emb"));
    }

    #[test]
    fn an_edge_label_uses_its_ends() {
        let r = references(&target(crate::EDGE, "WROTE", None), &ends());
        assert_eq!(
            names(&r),
            [
                ("label".to_string(), "User".to_string()),
                ("label".to_string(), "Doc".to_string())
            ]
        );
        assert_eq!(r.items[0].detail.as_deref(), Some("WROTE.$from → User.$id"));
        assert!(references(&target(crate::LABEL, "Doc", None), &ends())
            .items
            .is_empty());
    }

    #[test]
    fn the_lineage_graph() {
        let counts = vec![
            (Entity::Node, "Doc".to_string(), 3),
            (Entity::Node, "User".to_string(), 1),
            (Entity::Edge, "CITES".to_string(), 2),
            (Entity::Edge, "WROTE".to_string(), 1),
        ];
        let g = graph(&counts, &ends(), &LineageScope::default());
        assert_eq!(g.objects.len(), 4);
        let edges: Vec<(String, String)> = g
            .edges
            .iter()
            .map(|e| (e.from.name.clone(), e.to.name.clone()))
            .collect();
        assert_eq!(
            edges,
            [
                ("Doc".to_string(), "CITES".to_string()),
                ("User".to_string(), "WROTE".to_string()),
                ("Doc".to_string(), "WROTE".to_string())
            ]
        );
        // Only node labels: no edge has both ends.
        let only = LineageScope {
            kinds: vec![crate::LABEL.into()],
            ..Default::default()
        };
        assert!(graph(&counts, &ends(), &only).edges.is_empty());
    }
}
