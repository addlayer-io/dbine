//! Index usage (`Session::index_usage`): a label's indexes as the server
//! answers for them (see `catalog`). HelixDB doesn't count how often an
//! index is read or written; its diagnostics list the recent queries that
//! needed an index that doesn't exist (`queries.missing_indexes`), and the
//! ones about this label go in the report's note.

use crate::catalog::{Index, IndexKind};
use crate::native::Entity;
use dbine_driver::{IndexUsage, IndexUsageReport, ObjectRef, Result};
use dbine_driver_elasticsearch::json::J;

/// The lines of the diagnostics' missing indexes about `label`.
pub fn missing_for(diagnostics: Option<&J>, label: &str) -> Vec<String> {
    let detail = diagnostics
        .and_then(|d| d.get("checks"))
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .find(|c| c.get("id").and_then(J::as_str) == Some("queries.missing_indexes"))
        .and_then(|c| c.get("detail"))
        .map(J::text)
        .unwrap_or_default();
    let prefix = format!("{label}.");
    detail
        .lines()
        .map(str::trim)
        .filter(|l| l.trim_start_matches(['-', '•', ' ']).starts_with(&prefix))
        .map(str::to_string)
        .collect()
}

/// The report of a label's indexes.
pub fn report(indexes: &[Index], missing: &[String]) -> IndexUsageReport {
    let usage = indexes
        .iter()
        .map(|i| {
            let def = i.index_def();
            IndexUsage {
                name: def.name,
                kind: def.kind.unwrap_or_default(),
                unique: matches!(i.kind, IndexKind::Equality { unique: true }),
                primary_key: false,
                key_columns: vec![i.property.clone()],
                included_columns: Vec::new(),
                filter: None,
                size_kb: None,
                seeks: 0,
                scans: 0,
                lookups: 0,
                updates: 0,
                last_read: None,
                last_write: None,
                disabled: false,
                reads: 0,
                read_share: None,
                unused: false,
                writes_per_read: None,
                seek_ratio: None,
                seek_health: None,
                vector: def.vector,
            }
        })
        .collect();
    let mut note = String::from(
        "HelixDB no cuenta cuántas veces se lee o se escribe cada índice: la lista son los índices de la etiqueta, sin números.",
    );
    if !missing.is_empty() {
        note.push_str("\nConsultas recientes que necesitaron un índice de esta etiqueta que no existe, según el diagnóstico del servidor:");
        for m in missing {
            note.push('\n');
            note.push_str(m);
        }
    }
    IndexUsageReport {
        since: None,
        stats_available: false,
        note: Some(note),
        indexes: usage,
        foreign_keys: Vec::new(),
        seek_scan_split: false,
        writes_counted: false,
    }
    .derived()
}

impl crate::HelixSession {
    pub(crate) async fn index_report(&self, table: &ObjectRef) -> Result<IndexUsageReport> {
        let entity = Entity::of_kind(&table.kind);
        let (_, indexes) = self.shape(entity, &table.name).await?;
        let (_, diagnostics) = self.server_state().await;
        Ok(report(
            &indexes,
            &missing_for(diagnostics.as_ref(), &table.name),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Metric;

    #[test]
    fn indexes_without_numbers() {
        let idx = vec![
            Index {
                entity: Entity::Node,
                label: "Doc".into(),
                property: "emb".into(),
                kind: IndexKind::Vector {
                    dims: 3,
                    metric: Some(Metric::Cosine),
                    tenant: None,
                },
            },
            Index {
                entity: Entity::Node,
                label: "Doc".into(),
                property: "code".into(),
                kind: IndexKind::Equality { unique: true },
            },
        ];
        let r = report(
            &idx,
            &["Doc.year (node range): 3 queries, last seen 2s ago".into()],
        );
        assert!(!r.stats_available);
        assert_eq!(r.indexes.len(), 2);
        assert_eq!(r.indexes[0].kind, "vector");
        assert!(r.indexes[0].vector.is_some());
        assert!(r.indexes[1].unique);
        assert!(r.note.as_deref().unwrap().contains("Doc.year"));
    }

    #[test]
    fn missing_indexes_of_the_label() {
        let d = J::parse(r#"{"checks":[{"id":"queries.missing_indexes","detail":"Doc.year (node range): 3 queries, last seen 2s ago\nUser.name (node equality): 1 query, last seen 5s ago"}]}"#).unwrap();
        assert_eq!(
            missing_for(Some(&d), "Doc"),
            ["Doc.year (node range): 3 queries, last seen 2s ago"]
        );
        assert!(missing_for(None, "Doc").is_empty());
    }
}
