//! Dependencies (`Session::dependents`, `references`, `lineage_graph`):
//! what Pinecone records between an index and the copies it came from or
//! made. There is no code that names objects, nor foreign keys; every edge
//! is the project's own record:
//!
//! - a backup names the index it's of (`GET /backups`: `source_index_name`),
//!   and a restore job the backup and the index it made (`GET
//!   /restore-jobs`), so an index restored from a backup uses that backup,
//!   and through it the index it was taken of;
//! - a pod index made from a collection names it (`source_collection`).
//!
//! Backups and collections aren't objects of the tree: they show as
//! sources outside the index (`external`) and, for the index a backup is
//! of, as what reads it (`external_users`).

use crate::index::IndexInfo;
use crate::PineconeSession;
use dbine_driver::dependencies::{
    ExternalRef, LineageConsumer, LineageEdge, LineageExternal, LineageGraph, LineageJob,
    LineageScope, GRAPH_OBJECTS,
};
use dbine_driver::{
    kinds, Confidence, DependencyReport, DependencyTarget, Dependent, ObjectRef, Relation, Result,
};
use dbine_driver_elasticsearch::json::J;
use std::sync::Arc;

/// What the project records.
#[derive(Default)]
pub struct Facts {
    pub indexes: Vec<Arc<IndexInfo>>,
    /// The `data` of `GET /backups`.
    pub backups: Vec<J>,
    /// The `data` of `GET /restore-jobs`.
    pub restores: Vec<J>,
    /// The `data` of `GET /conversion-jobs` (API 2026-07).
    pub conversions: Vec<J>,
    /// `(index, its schedules)`, for the lineage's jobs.
    pub schedules: Vec<(String, Vec<J>)>,
}

fn text(j: &J, key: &str) -> Option<String> {
    j.get(key)
        .filter(|v| !matches!(v, J::Null))
        .map(J::text)
        .filter(|t| !t.is_empty())
}

fn object(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.into(),
    }
}

fn index_item(name: &str, detail: String) -> Dependent {
    Dependent {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.into(),
        parent: None,
        relation: Relation::Code,
        confidence: Confidence::Confirmed,
        detail: Some(detail),
        mentions: Vec::new(),
    }
}

/// A backup, as a source outside the index.
fn backup_ref(b: &J, detail: &str) -> ExternalRef {
    ExternalRef {
        system: Some("Pinecone".into()),
        name: text(b, "name").or_else(|| text(b, "backup_id")),
        detail: Some(match text(b, "backup_id") {
            Some(id) => format!("{detail} (backup {id})"),
            None => detail.to_string(),
        }),
        ..Default::default()
    }
}

fn collection_ref(name: &str) -> ExternalRef {
    ExternalRef {
        system: Some("Pinecone".into()),
        name: Some(name.into()),
        detail: Some("colección de la que se creó el índice".into()),
        ..Default::default()
    }
}

/// The collection a pod index was made from (`spec.pod.source_collection`,
/// or the 2026-07 shape's `source_collection`).
fn source_collection(i: &IndexInfo) -> Option<String> {
    i.spec()
        .and_then(|s| text(s, "source_collection"))
        .or_else(|| text(&i.raw, "source_collection"))
}

/// The backups an index was restored from: by a restore job, or, in the
/// 2026-07 shape, its `source_backup_id`.
fn restored_from<'a>(index: &IndexInfo, f: &'a Facts) -> Vec<&'a J> {
    let mut ids: Vec<String> = f
        .restores
        .iter()
        .filter(|r| text(r, "target_index_name").as_deref() == Some(index.name.as_str()))
        .filter_map(|r| text(r, "backup_id"))
        .collect();
    ids.extend(text(&index.raw, "source_backup_id"));
    ids.sort();
    ids.dedup();
    f.backups
        .iter()
        .filter(|b| text(b, "backup_id").is_some_and(|id| ids.contains(&id)))
        .collect()
}

/// The conversions that made `index`.
fn converted_into<'a>(index: &str, f: &'a Facts) -> Vec<&'a J> {
    f.conversions
        .iter()
        .filter(|c| text(c, "target_index_name").as_deref() == Some(index))
        .collect()
}

pub fn references(target: &DependencyTarget, f: &Facts) -> DependencyReport {
    let mut r = DependencyReport::default();
    if target.object.kind != kinds::COLLECTION || target.column.is_some() {
        return r;
    }
    let Some(index) = f.indexes.iter().find(|i| i.name == target.object.name) else {
        return r;
    };
    if let Some(c) = source_collection(index) {
        r.external.push(collection_ref(&c));
    }
    for c in converted_into(&index.name, f) {
        if let Some(src) =
            text(c, "source_index_name").filter(|s| f.indexes.iter().any(|i| i.name == *s))
        {
            r.items.push(index_item(
                &src,
                "el índice de documentos se creó convirtiendo este índice".into(),
            ));
        }
    }
    for b in restored_from(index, f) {
        r.external
            .push(backup_ref(b, "backup del que se restauró el índice"));
        if let Some(src) = text(b, "source_index_name") {
            if src != index.name && f.indexes.iter().any(|i| i.name == src) {
                let name =
                    text(b, "name").unwrap_or_else(|| text(b, "backup_id").unwrap_or_default());
                r.items.push(index_item(
                    &src,
                    format!("el índice se restauró del backup «{name}» de este índice"),
                ));
            }
        }
    }
    r
}

pub fn dependents(target: &DependencyTarget, f: &Facts) -> DependencyReport {
    let mut r = DependencyReport::default();
    if target.object.kind != kinds::COLLECTION || target.column.is_some() {
        return r;
    }
    let name = target.object.name.as_str();
    let mine: Vec<&J> = f
        .backups
        .iter()
        .filter(|b| text(b, "source_index_name").as_deref() == Some(name))
        .collect();
    for b in &mine {
        r.external_users.push(backup_ref(b, "backup del índice"));
    }
    let ids: Vec<String> = mine.iter().filter_map(|b| text(b, "backup_id")).collect();
    let mut restored: Vec<String> = f
        .restores
        .iter()
        .filter(|x| text(x, "backup_id").is_some_and(|id| ids.contains(&id)))
        .filter_map(|x| text(x, "target_index_name"))
        .filter(|t| t != name && f.indexes.iter().any(|i| i.name == *t))
        .collect();
    restored.sort();
    restored.dedup();
    for t in restored {
        r.items.push(index_item(
            &t,
            "se restauró de un backup de este índice".into(),
        ));
    }
    for c in f
        .conversions
        .iter()
        .filter(|c| text(c, "source_index_name").as_deref() == Some(name))
    {
        if let Some(t) =
            text(c, "target_index_name").filter(|t| f.indexes.iter().any(|i| i.name == *t))
        {
            r.items.push(index_item(
                &t,
                "se creó convirtiendo este índice en uno de documentos".into(),
            ));
        }
    }
    r
}

pub fn graph(f: &Facts, scope: &LineageScope) -> LineageGraph {
    let mut g = LineageGraph::default();
    let wants = scope.kinds.is_empty() || scope.kinds.iter().any(|k| k == kinds::COLLECTION);
    let mut all: Vec<&Arc<IndexInfo>> = if wants {
        f.indexes.iter().collect()
    } else {
        Vec::new()
    };
    all.sort_by_key(|i| i.name.to_lowercase());
    let limit = if scope.limit == 0 {
        GRAPH_OBJECTS
    } else {
        scope.limit
    } as usize;
    g.truncated = all.len() > limit;
    all.truncate(limit);
    let has = |n: &str| all.iter().any(|i| i.name == n);
    for i in &all {
        for c in converted_into(&i.name, f) {
            if let Some(src) = text(c, "source_index_name").filter(|s| has(s)) {
                g.edges.push(LineageEdge {
                    from: object(&src),
                    to: object(&i.name),
                    relation: Relation::Code,
                    confidence: Confidence::Confirmed,
                    detail: Some("conversión a documentos".into()),
                    mentions: Vec::new(),
                });
            }
        }
        if let Some(c) = source_collection(i) {
            g.external.push(LineageExternal {
                source: collection_ref(&c),
                to: object(&i.name),
            });
        }
        for b in restored_from(i, f) {
            g.external.push(LineageExternal {
                source: backup_ref(b, "backup del que se restauró el índice"),
                to: object(&i.name),
            });
            if let Some(src) = text(b, "source_index_name") {
                if src != i.name && has(&src) {
                    g.edges.push(LineageEdge {
                        from: object(&src),
                        to: object(&i.name),
                        relation: Relation::Code,
                        confidence: Confidence::Confirmed,
                        detail: Some(format!(
                            "backup «{}»",
                            text(b, "name")
                                .or_else(|| text(b, "backup_id"))
                                .unwrap_or_default()
                        )),
                        mentions: Vec::new(),
                    });
                }
            }
        }
    }
    for b in &f.backups {
        if let Some(src) = text(b, "source_index_name").filter(|s| has(s)) {
            g.consumers.push(LineageConsumer {
                consumer: backup_ref(b, "backup del índice"),
                from: object(&src),
            });
        }
    }
    if scope.jobs {
        for (index, list) in &f.schedules {
            if !has(index) {
                continue;
            }
            for s in list {
                let job = crate::jobs::schedule_job(index, s, None, true);
                g.jobs.push(LineageJob {
                    id: job.id,
                    name: job.name,
                    kind: crate::jobs::SCHEDULE_KIND.into(),
                    group: Some(index.clone()),
                    uses: vec![index_item(
                        index,
                        "el programa hace backups de este índice".into(),
                    )],
                    external: Vec::new(),
                });
            }
        }
    }
    g.objects = all.iter().map(|i| object(&i.name)).collect();
    g
}

impl PineconeSession {
    /// What the project records, and what it couldn't read.
    async fn facts(&self, schedules: bool) -> Result<(Facts, Vec<String>)> {
        let indexes = self.list_indexes().await?;
        let mut notes = Vec::new();
        let backups = match self.control_pages("/backups").await {
            Ok(pages) => pages
                .iter()
                .flat_map(|p| {
                    p.get("data")
                        .and_then(J::as_arr)
                        .unwrap_or_default()
                        .to_vec()
                })
                .collect(),
            Err(e) => {
                notes.push(format!("No se pudieron leer los backups del proyecto: {e}"));
                Vec::new()
            }
        };
        let restores = match self.restore_jobs().await {
            Ok(r) => r,
            Err(e) => {
                notes.push(format!("No se pudieron leer las restauraciones: {e}"));
                Vec::new()
            }
        };
        let conversions = match self.conversions().await {
            Ok(c) => c,
            Err(e) => {
                notes.push(format!(
                    "No se pudieron leer las conversiones a documentos: {e}"
                ));
                Vec::new()
            }
        };
        let mut found = Vec::new();
        if schedules {
            for i in indexes
                .iter()
                .filter(|i| crate::jobs::backupable(i))
                .take(crate::jobs::MAX_INDEXES)
            {
                if let Ok(list) = self.schedules_of(&i.name).await {
                    found.push((i.name.clone(), list));
                }
            }
        }
        Ok((
            Facts {
                indexes,
                backups,
                restores,
                conversions,
                schedules: found,
            },
            notes,
        ))
    }

    pub(crate) async fn what_depends(&self, target: &DependencyTarget) -> Result<DependencyReport> {
        let (f, notes) = self.facts(false).await?;
        let mut r = dependents(target, &f);
        if !notes.is_empty() {
            r.note = Some(notes.join(" "));
        }
        Ok(r)
    }

    pub(crate) async fn what_it_uses(&self, target: &DependencyTarget) -> Result<DependencyReport> {
        let (f, notes) = self.facts(false).await?;
        let mut r = references(target, &f);
        if !notes.is_empty() {
            r.note = Some(notes.join(" "));
        }
        Ok(r)
    }

    pub(crate) async fn lineage(&self, scope: &LineageScope) -> Result<LineageGraph> {
        let (f, notes) = self.facts(scope.jobs).await?;
        let mut g = graph(&f, scope);
        g.notes.extend(notes);
        Ok(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock;
    use dbine_driver::{kinds, Confidence, ObjectRef};

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn target(name: &str) -> DependencyTarget {
        DependencyTarget {
            object: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: name.into(),
            },
            column: None,
        }
    }

    fn facts() -> Facts {
        let ix = |s: &str| Arc::new(IndexInfo::parse(&j(s)));
        Facts {
            indexes: vec![
                ix(
                    r#"{"name":"movies","host":"h","dimension":3,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":true,"state":"Ready"}}"#,
                ),
                ix(
                    r#"{"name":"movies-restored","host":"h","dimension":3,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":true,"state":"Ready"}}"#,
                ),
                ix(
                    r#"{"name":"films","host":"h","dimension":3,"metric":"cosine","spec":{"pod":{"environment":"e","pod_type":"p1.x1","source_collection":"films-2026"}},"status":{"ready":true,"state":"Ready"}}"#,
                ),
                ix(
                    r#"{"name":"alone","host":"h","dimension":3,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":true,"state":"Ready"}}"#,
                ),
            ],
            backups: vec![
                j(
                    r#"{"backup_id":"b29","name":"nightly","source_index_name":"movies","status":"Ready"}"#,
                ),
                j(r#"{"backup_id":"b30","source_index_name":"movies","status":"Ready"}"#),
                j(
                    r#"{"backup_id":"b31","name":"of-gone","source_index_name":"gone","status":"Ready"}"#,
                ),
            ],
            restores: vec![j(
                r#"{"restore_job_id":"r1","backup_id":"b29","target_index_name":"movies-restored","status":"Completed"}"#,
            )],
            conversions: vec![j(
                r#"{"conversion_job_id":"cj1","source_index_name":"alone","target_index_name":"movies","status":"Completed"}"#,
            )],
            schedules: vec![(
                "movies".into(),
                vec![j(
                    r#"{"schedule_id":"s1","name":"daily","frequency":"daily","enabled":true}"#,
                )],
            )],
        }
    }

    #[test]
    fn a_restored_index_uses_its_backup_and_the_index_it_was_taken_of() {
        let r = references(&target("movies-restored"), &facts());
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.items[0].name, "movies");
        assert_eq!(r.items[0].confidence, Confidence::Confirmed);
        assert_eq!(r.external.len(), 1);
        assert_eq!(r.external[0].name.as_deref(), Some("nightly"));
        assert_eq!(r.external[0].system.as_deref(), Some("Pinecone"));
        // A pod index uses the collection it was made from.
        let r = references(&target("films"), &facts());
        assert!(r.items.is_empty());
        assert_eq!(r.external[0].name.as_deref(), Some("films-2026"));
        assert!(references(&target("alone"), &facts()).external.is_empty());
        // A document index made by a conversion uses the vector index it came from.
        let r = references(&target("movies"), &facts());
        assert!(r.items.iter().any(|d| d.name == "alone"), "{:?}", r.items);
        assert!(dependents(&target("alone"), &facts())
            .items
            .iter()
            .any(|d| d.name == "movies"));
    }

    #[test]
    fn an_index_is_read_by_its_backups_and_used_by_what_was_restored_from_them() {
        let r = dependents(&target("movies"), &facts());
        let made: Vec<&str> = r.items.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(made, ["movies-restored"]);
        let backups: Vec<Option<&str>> =
            r.external_users.iter().map(|e| e.name.as_deref()).collect();
        assert_eq!(backups, [Some("nightly"), Some("b30")]);
        // A field has none.
        let mut field = target("movies");
        field.column = Some("genre".into());
        let r = dependents(&field, &facts());
        assert!(r.items.is_empty() && r.external_users.is_empty());
    }

    #[test]
    fn the_lineage() {
        let g = graph(&facts(), &LineageScope::default());
        let names: Vec<&str> = g.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["alone", "films", "movies", "movies-restored"]);
        let edges: Vec<(&str, &str)> = g
            .edges
            .iter()
            .map(|e| (e.from.name.as_str(), e.to.name.as_str()))
            .collect();
        assert_eq!(edges, [("alone", "movies"), ("movies", "movies-restored")]);
        let ext: Vec<(&str, &str)> = g
            .external
            .iter()
            .map(|e| (e.source.name.as_deref().unwrap(), e.to.name.as_str()))
            .collect();
        assert_eq!(
            ext,
            [("films-2026", "films"), ("nightly", "movies-restored")]
        );
        // Every backup of an index that exists reads it.
        assert_eq!(g.consumers.len(), 2);
        assert!(g.jobs.is_empty());
        let with_jobs = graph(
            &facts(),
            &LineageScope {
                jobs: true,
                ..Default::default()
            },
        );
        assert_eq!(with_jobs.jobs.len(), 1);
        assert_eq!(with_jobs.jobs[0].id, "schedule:movies/s1");
        assert_eq!(with_jobs.jobs[0].uses[0].name, "movies");
        let small = graph(
            &facts(),
            &LineageScope {
                limit: 2,
                ..Default::default()
            },
        );
        assert!(small.truncated && small.objects.len() == 2);
        assert!(small.edges.is_empty());
    }

    #[tokio::test]
    async fn the_session_reads_the_backups_and_restores() {
        let m = mock::serve(|host, r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/indexes") => (
                200,
                format!(
                    r#"{{"indexes":[{},{}]}}"#,
                    mock::serverless("movies", host),
                    mock::serverless("movies-restored", host)
                ),
            ),
            ("GET", "/backups?limit=100") => (
                200,
                r#"{"data":[{"backup_id":"b29","name":"nightly","source_index_name":"movies","status":"Ready"}]}"#.into(),
            ),
            ("GET", "/restore-jobs?limit=100") => (
                200,
                r#"{"data":[{"restore_job_id":"r1","backup_id":"b29","target_index_name":"movies-restored","status":"Completed"}]}"#.into(),
            ),
            ("GET", p) if p.ends_with("/backup-schedules?limit=100") => (200, r#"{"data":[]}"#.into()),
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        let r = s.what_it_uses(&target("movies-restored")).await.unwrap();
        assert_eq!(r.items[0].name, "movies");
        let r = s.what_depends(&target("movies")).await.unwrap();
        assert_eq!(r.items[0].name, "movies-restored");
        let g = s.lineage(&LineageScope::default()).await.unwrap();
        assert_eq!(g.edges.len(), 1);
        // On a server without backups, no edges and a note, not an error.
        let m = mock::serve(|host, r| match r.path.as_str() {
            "/indexes" => (
                200,
                format!(r#"{{"indexes":[{}]}}"#, mock::serverless("movies", host)),
            ),
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        let g = s.lineage(&LineageScope::default()).await.unwrap();
        assert_eq!(g.objects.len(), 1);
        assert!(!g.notes.is_empty());
        let r = s.what_it_uses(&target("movies")).await.unwrap();
        assert!(r.items.is_empty() && r.note.is_some());
    }
}
