//! Dependencies (`Session::dependents`, `references`, `lineage_graph`):
//! what LanceDB records between tables. A shallow clone (`CREATE TABLE …
//! CLONE`) reads its source's files: its manifest keeps the source's
//! location as a base path, so the clone depends on the source and dropping
//! or pruning the source breaks it. There is no code naming tables (no
//! views, routines or foreign keys): every edge is LanceDB's own record.

use crate::query::lance_err;
use crate::LanceSession;
use dbine_driver::dependencies::{
    ExternalRef, LineageEdge, LineageGraph, LineageJob, LineageScope, GRAPH_OBJECTS,
};
use dbine_driver::{
    kinds, Confidence, DependencyReport, DependencyTarget, Dependent, ObjectRef, Relation, Result,
};

/// A table's location and the base paths its manifest reads files from.
#[derive(Debug, Clone)]
pub struct Located {
    pub name: String,
    pub uri: String,
    pub bases: Vec<String>,
}

/// A location as LanceDB writes it in one place or another.
pub fn same_place(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.strip_prefix("file://")
            .unwrap_or(s)
            .trim_end_matches('/')
            .to_string()
    };
    norm(a) == norm(b)
}

fn object(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::TABLE.into(),
        schema: None,
        name: name.into(),
    }
}

fn dependent(name: &str, detail: String) -> Dependent {
    Dependent {
        kind: kinds::TABLE.into(),
        schema: None,
        name: name.into(),
        parent: None,
        relation: Relation::Code,
        confidence: Confidence::Confirmed,
        detail: Some(detail),
        mentions: Vec::new(),
    }
}

/// The clones of `target` among `all`.
pub fn dependents(target: &str, all: &[Located]) -> DependencyReport {
    let mut r = DependencyReport::default();
    let Some(t) = all.iter().find(|l| l.name == target) else {
        return r;
    };
    for l in all.iter().filter(|l| l.name != target) {
        if l.bases.iter().any(|b| same_place(b, &t.uri)) {
            r.items.push(dependent(
                &l.name,
                format!("copia superficial de {target}: lee sus archivos"),
            ));
        }
    }
    r.items.sort_by_key(|d| d.name.to_lowercase());
    r
}

/// The source of `target`, a shallow clone: a table of `all`, or a
/// location outside the namespace.
pub fn references(target: &str, all: &[Located]) -> DependencyReport {
    let mut r = DependencyReport::default();
    let Some(t) = all.iter().find(|l| l.name == target) else {
        return r;
    };
    for b in &t.bases {
        match all
            .iter()
            .find(|l| l.name != target && same_place(b, &l.uri))
        {
            Some(src) => r.items.push(dependent(
                &src.name,
                format!("{target} es una copia superficial de esta tabla"),
            )),
            None if !same_place(b, &t.uri) => r.external.push(ExternalRef {
                system: Some("LanceDB".into()),
                server: None,
                database: None,
                schema: None,
                name: Some(b.clone()),
                detail: Some("los archivos de los que es copia superficial".into()),
                mentions: Vec::new(),
            }),
            None => {}
        }
    }
    r
}

/// Every table, with an edge from each source to its clones; the tables'
/// jobs when `scope.jobs`.
pub fn graph(all: &[Located], scope: &LineageScope) -> LineageGraph {
    let mut g = LineageGraph::default();
    let wants = scope.kinds.is_empty() || scope.kinds.iter().any(|k| k == kinds::TABLE);
    if !wants {
        return g;
    }
    let mut names: Vec<&str> = all.iter().map(|l| l.name.as_str()).collect();
    names.sort_by_key(|n| n.to_lowercase());
    let limit = if scope.limit == 0 {
        GRAPH_OBJECTS
    } else {
        scope.limit
    } as usize;
    g.truncated = names.len() > limit;
    names.truncate(limit);
    for clone in all.iter().filter(|l| names.contains(&l.name.as_str())) {
        for b in &clone.bases {
            if let Some(src) = all
                .iter()
                .find(|l| l.name != clone.name && same_place(b, &l.uri))
                .filter(|s| names.contains(&s.name.as_str()))
            {
                g.edges.push(LineageEdge {
                    from: object(&src.name),
                    to: object(&clone.name),
                    relation: Relation::Code,
                    confidence: Confidence::Confirmed,
                    detail: Some("copia superficial".into()),
                    mentions: Vec::new(),
                });
            }
        }
    }
    if scope.jobs {
        for n in &names {
            for k in crate::jobs::KINDS {
                let id = crate::jobs::job_id(k, n);
                if let Ok(uses) = crate::jobs::references(&id) {
                    g.jobs.push(LineageJob {
                        name: id.clone(),
                        id,
                        kind: crate::jobs::KIND.into(),
                        group: Some(n.to_string()),
                        uses: uses.items,
                        external: Vec::new(),
                    });
                }
            }
        }
    }
    g.objects = names.iter().map(|n| object(n)).collect();
    g
}

impl LanceSession {
    /// Every table's location and base paths.
    pub(crate) async fn located(&self) -> Result<Vec<Located>> {
        let mut names = self.table_names().await?;
        names.sort_by_key(|n| n.to_lowercase());
        let mut out = Vec::new();
        for name in names {
            let t = self.open(&name).await?;
            let uri = t.uri().await.map_err(lance_err)?;
            let bases = match t.as_native() {
                Some(n) => n
                    .manifest()
                    .await
                    .map_err(lance_err)?
                    .base_paths
                    .values()
                    .map(|b| b.path.clone())
                    .collect(),
                None => Vec::new(),
            };
            out.push(Located { name, uri, bases });
        }
        Ok(out)
    }

    pub(crate) async fn what_depends(&self, target: &DependencyTarget) -> Result<DependencyReport> {
        if target.column.is_some() {
            return Ok(DependencyReport::default());
        }
        let real = self.open(&target.object.name).await?.name().to_string();
        Ok(dependents(&real, &self.located().await?))
    }

    pub(crate) async fn what_it_uses(&self, target: &DependencyTarget) -> Result<DependencyReport> {
        if target.column.is_some() {
            return Ok(DependencyReport::default());
        }
        let real = self.open(&target.object.name).await?.name().to_string();
        Ok(references(&real, &self.located().await?))
    }

    pub(crate) async fn lineage(&self, scope: &LineageScope) -> Result<LineageGraph> {
        Ok(graph(&self.located().await?, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(name: &str, bases: &[&str]) -> Located {
        Located {
            name: name.into(),
            uri: format!("/db/{name}.lance"),
            bases: bases.iter().map(|b| b.to_string()).collect(),
        }
    }

    #[test]
    fn a_clone_reads_its_source() {
        let all = [
            at("docs", &[]),
            at("copy", &["file:///db/docs.lance/"]),
            at("far", &["s3://bucket/other.lance"]),
        ];
        let d = dependents("docs", &all);
        assert_eq!(d.items.len(), 1);
        assert_eq!(d.items[0].name, "copy");
        let r = references("copy", &all);
        assert_eq!(r.items[0].name, "docs");
        let r = references("far", &all);
        assert!(r.items.is_empty());
        assert_eq!(
            r.external[0].name.as_deref(),
            Some("s3://bucket/other.lance")
        );
        let g = graph(&all, &LineageScope::default());
        assert_eq!(g.objects.len(), 3);
        assert_eq!(g.edges.len(), 1);
        assert_eq!(g.edges[0].from.name, "docs");
        let g = graph(
            &all,
            &LineageScope {
                jobs: true,
                ..Default::default()
            },
        );
        assert_eq!(g.jobs.len(), 12);
    }
}
