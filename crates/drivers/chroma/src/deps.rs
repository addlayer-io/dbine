//! Dependencies (`Session::dependents`, `references`, `lineage_graph`):
//! what Chroma records between its objects.
//!
//! - A field is used by its index: a metadata key by its inverted index,
//!   the document by its full-text index, the embedding by its vector
//!   index, all from the collection's schema and configuration.
//! - A collection has no code that names another, nor foreign keys. On
//!   Chroma Cloud an attached function reads a collection and writes
//!   another; the one it writes keeps the function's id
//!   (`schema.source_attached_function_id`), but the API neither lists a
//!   collection's attached functions nor says which collection a function
//!   reads. So the written collection names the function as what it reads
//!   from (an external source, by its id), and a collection's report says
//!   when the database has collections written by functions it can't tie.

use dbine_driver::dependencies::{
    ExternalRef, LineageExternal, LineageGraph, LineageScope, GRAPH_OBJECTS,
};
use dbine_driver::{
    kinds, Confidence, DependencyReport, DependencyTarget, Dependent, ObjectRef, Relation,
};
use dbine_driver_elasticsearch::json::J;

/// The attached function that writes a collection (Chroma Cloud).
pub fn source_function(info: &J) -> Option<String> {
    info.at(&["schema", "source_attached_function_id"])
        .and_then(J::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn object(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.into(),
    }
}

/// The indexes on column `column` of a collection, as Chroma names them.
fn indexes_on(info: &J, column: &str) -> Vec<String> {
    let on = |v: &J| v.get("enabled").and_then(J::as_bool) == Some(true);
    let key = match column {
        "embedding" => {
            let (index, space) = crate::monitor::index_of(info);
            let index = index.unwrap_or("hnsw").to_ascii_uppercase();
            return vec![match space {
                Some(s) => format!("{index} ({s})"),
                None => index,
            }];
        }
        "document" => "#document".to_string(),
        "id" => return Vec::new(),
        other => other
            .strip_prefix("metadata.")
            .filter(|k| crate::rows::RESERVED.contains(k))
            .unwrap_or(other)
            .to_string(),
    };
    let mut out = Vec::new();
    for (_, idxs) in info
        .at(&["schema", "keys", &key])
        .and_then(J::as_obj)
        .into_iter()
        .flatten()
    {
        for (idx, v) in idxs.as_obj().into_iter().flatten() {
            if on(v) {
                out.push(idx.clone());
            }
        }
    }
    out
}

/// The database's collections an attached function writes (Chroma Cloud),
/// which the API can't tie to the one it reads.
fn written(others: &[(String, J)]) -> Option<String> {
    let names: Vec<&str> = others
        .iter()
        .filter(|(_, i)| source_function(i).is_some())
        .map(|(n, _)| n.as_str())
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// What a collection's report says about [`written`] ones.
fn untied(others: &[(String, J)]) -> Option<String> {
    written(others).map(|names| {
        format!(
            "Funciones adjuntas de Chroma Cloud escriben estas colecciones de la base: {names}. Su API no dice de qué colección lee cada función, así que puede que alguna lea esta."
        )
    })
}

/// What the lineage says about [`written`] ones.
fn untied_in_graph(all: &[(String, J)]) -> Option<String> {
    written(all).map(|names| {
        format!(
            "Funciones adjuntas de Chroma Cloud escriben estas colecciones: {names}. Su API no dice de qué colección lee cada función, así que el gráfico no las une con ninguna."
        )
    })
}

/// What depends on `target` (`info`: its collection's info; `others`: the
/// database's collections, by name with their info).
pub fn dependents(target: &DependencyTarget, info: &J, others: &[(String, J)]) -> DependencyReport {
    let mut r = DependencyReport::default();
    let name = &target.object.name;
    match &target.column {
        Some(col) => {
            for idx in indexes_on(info, col) {
                r.items.push(Dependent {
                    kind: kinds::COLLECTION.into(),
                    schema: None,
                    name: name.clone(),
                    parent: None,
                    relation: Relation::Index,
                    confidence: Confidence::Confirmed,
                    detail: Some(format!("índice {idx} sobre {col}")),
                    mentions: Vec::new(),
                });
            }
        }
        None => {
            let others: Vec<(String, J)> =
                others.iter().filter(|(n, _)| n != name).cloned().collect();
            r.note = untied(&others);
        }
    }
    r
}

/// What `target` uses: the attached function that writes it.
pub fn references(target: &DependencyTarget, info: &J) -> DependencyReport {
    let mut r = DependencyReport::default();
    if target.column.is_some() {
        return r;
    }
    if let Some(f) = source_function(info) {
        r.external.push(ExternalRef {
            system: Some("Chroma Cloud".into()),
            name: Some(f),
            detail: Some("función adjunta que escribe esta colección".into()),
            ..Default::default()
        });
        r.note = Some(
            "Una función adjunta de Chroma Cloud escribe esta colección; su API no dice de qué colección lee."
                .into(),
        );
    }
    r
}

/// Every collection, with the attached function that writes it.
pub fn graph(collections: &[(String, J)], scope: &LineageScope) -> LineageGraph {
    let mut g = LineageGraph::default();
    let wants = scope.kinds.is_empty() || scope.kinds.iter().any(|k| k == kinds::COLLECTION);
    if !wants {
        return g;
    }
    let mut all: Vec<&(String, J)> = collections.iter().collect();
    all.sort_by_key(|(n, _)| n.to_lowercase());
    let limit = if scope.limit == 0 {
        GRAPH_OBJECTS
    } else {
        scope.limit
    } as usize;
    g.truncated = all.len() > limit;
    all.truncate(limit);
    for (name, info) in &all {
        g.objects.push(object(name));
        if let Some(f) = source_function(info) {
            g.external.push(LineageExternal {
                source: ExternalRef {
                    system: Some("Chroma Cloud".into()),
                    name: Some(f),
                    detail: Some("función adjunta".into()),
                    ..Default::default()
                },
                to: object(name),
            });
        }
    }
    let shown: Vec<(String, J)> = all.into_iter().cloned().collect();
    g.notes.extend(untied_in_graph(&shown));
    g
}

impl crate::ChromaSession {
    /// The database's collections with their info.
    async fn infos_of(&self, database: &str) -> dbine_driver::Result<Vec<(String, J)>> {
        Ok(self
            .listed(database)
            .await?
            .into_iter()
            .map(|c| (c.name, c.info))
            .collect())
    }

    pub(crate) async fn what_depends(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        let info = self.fresh_info(&target.object.name).await?;
        let others = match target.column {
            Some(_) => Vec::new(),
            None => self.infos_of(&self.database).await?,
        };
        Ok(dependents(target, &info.raw, &others))
    }

    pub(crate) async fn what_it_uses(
        &self,
        target: &DependencyTarget,
    ) -> dbine_driver::Result<DependencyReport> {
        let info = self.fresh_info(&target.object.name).await?;
        Ok(references(target, &info.raw))
    }

    pub(crate) async fn lineage(
        &self,
        database: &str,
        scope: &LineageScope,
    ) -> dbine_driver::Result<LineageGraph> {
        let database = if database.is_empty() {
            self.database.clone()
        } else {
            database.to_string()
        };
        Ok(graph(&self.infos_of(&database).await?, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn target(name: &str, column: Option<&str>) -> DependencyTarget {
        DependencyTarget {
            object: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: name.into(),
            },
            column: column.map(str::to_string),
        }
    }

    const INFO: &str = r##"{"id":"1","name":"docs","configuration_json":{"hnsw":{"space":"cosine"},"spann":null},
      "schema":{"defaults":{},"keys":{
        "#document":{"string":{"fts_index":{"enabled":true,"config":{}}}},
        "genre":{"string":{"string_inverted_index":{"enabled":true,"config":{}}}},
        "hidden":{"string":{"string_inverted_index":{"enabled":false,"config":{}}}},
        "id":{"int":{"int_inverted_index":{"enabled":true,"config":{}}}}}}}"##;

    const OUTPUT: &str = r#"{"id":"2","name":"counts","schema":{"defaults":{},"keys":{},"source_attached_function_id":"af-77"}}"#;

    #[test]
    fn a_field_is_used_by_its_index() {
        let info = j(INFO);
        let one = |col: &str| dependents(&target("docs", Some(col)), &info, &[]);
        let r = one("genre");
        assert_eq!(r.items.len(), 1);
        let d = &r.items[0];
        assert_eq!(
            (d.kind.as_str(), d.name.as_str(), d.relation, d.confidence),
            (
                kinds::COLLECTION,
                "docs",
                Relation::Index,
                Confidence::Confirmed
            )
        );
        assert_eq!(
            d.detail.as_deref(),
            Some("índice string_inverted_index sobre genre")
        );
        // A key named like a field is its column; one with its index off has none.
        assert_eq!(one("metadata.id").items.len(), 1);
        assert!(one("hidden").items.is_empty());
        assert!(one("nowhere").items.is_empty());
        assert_eq!(
            one("document").items[0].detail.as_deref(),
            Some("índice fts_index sobre document")
        );
        assert_eq!(
            one("embedding").items[0].detail.as_deref(),
            Some("índice HNSW (cosine) sobre embedding")
        );
    }

    #[test]
    fn chroma_clouds_attached_functions() {
        let out = j(OUTPUT);
        assert_eq!(source_function(&out).as_deref(), Some("af-77"));
        assert_eq!(source_function(&j(INFO)), None);
        // The written collection reads from its function.
        let r = references(&target("counts", None), &out);
        assert_eq!(r.external.len(), 1);
        assert_eq!(r.external[0].name.as_deref(), Some("af-77"));
        assert!(r.note.is_some());
        assert!(references(&target("docs", None), &j(INFO))
            .external
            .is_empty());
        // A collection's report says what can't be tied, when there is any.
        let others = [
            ("docs".to_string(), j(INFO)),
            ("counts".to_string(), out.clone()),
        ];
        let r = dependents(&target("docs", None), &j(INFO), &others);
        assert!(r.items.is_empty());
        assert!(
            r.note.as_deref().unwrap().contains("counts"),
            "{:?}",
            r.note
        );
        let r = dependents(&target("docs", None), &j(INFO), &others[..1]);
        assert!(r.note.is_none());
    }

    #[test]
    fn the_lineage() {
        let cols = [
            ("docs".to_string(), j(INFO)),
            ("counts".to_string(), j(OUTPUT)),
            ("lonely".to_string(), j(r#"{"id":"3","name":"lonely"}"#)),
        ];
        let g = graph(&cols, &LineageScope::default());
        let names: Vec<&str> = g.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["counts", "docs", "lonely"]);
        assert!(g.edges.is_empty());
        assert_eq!(g.external.len(), 1);
        assert_eq!(g.external[0].to.name, "counts");
        assert!(!g.notes.is_empty());
        let small = LineageScope {
            limit: 2,
            ..Default::default()
        };
        let g = graph(&cols, &small);
        assert!(g.truncated && g.objects.len() == 2);
        // Without functions there's nothing to say.
        assert!(graph(&cols[..1], &LineageScope::default()).notes.is_empty());
    }
}
