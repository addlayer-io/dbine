//! A table's indexes (`Session::index_usage`): each vector, scalar and
//! full-text index with its columns, its size on disk, the pieces it's in
//! and, for a vector one, its algorithm, metric and parameters. LanceDB
//! counts no use per index: the report says so, with how many rows each
//! index covers and how many it doesn't yet (rows added after it was built,
//! which a search reads apart until `OPTIMIZE … INDEX`).

use crate::index::IndexInfo;
use dbine_driver::{IndexUsage, IndexUsageReport};

pub fn report(table: &str, indexes: &[IndexInfo]) -> IndexUsageReport {
    let mut covered = Vec::new();
    let usage = indexes
        .iter()
        .map(|ix| {
            if let (Some(done), Some(left)) = (ix.indexed_rows, ix.unindexed_rows) {
                // Whole sentences, so each one is translated as is.
                let total = done + left;
                covered.push(match ix.segments {
                    Some(n) => format!(
                        "{}: {done} de {total} filas, en piezas del índice: {n}",
                        ix.name
                    ),
                    None => format!("{}: {done} de {total} filas", ix.name),
                });
            }
            let def = ix.def();
            IndexUsage {
                name: ix.name.clone(),
                kind: ix.kind.clone(),
                key_columns: ix.columns.clone(),
                size_kb: ix.size_bytes.map(|b| b.div_ceil(1024)),
                vector: def.vector,
                ..Default::default()
            }
        })
        .collect();
    let mut note = String::from("LanceDB no cuenta cuántas veces se usa cada índice.");
    if !covered.is_empty() {
        note.push_str(&format!(" Filas en cada índice: {}.", covered.join("; ")));
    }
    if indexes
        .iter()
        .any(|i| i.unindexed_rows.is_some_and(|n| n > 0))
    {
        note.push_str(&format!(
            " Las filas que no están en un índice se recorren aparte en cada búsqueda: OPTIMIZE {} INDEX las suma.",
            dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, table)
        ));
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
}

impl crate::LanceSession {
    pub(crate) async fn index_report(
        &self,
        table: &dbine_driver::ObjectRef,
    ) -> dbine_driver::Result<Option<IndexUsageReport>> {
        let t = self.open(&table.name).await?;
        let indexes = crate::table::indexes(&t).await?;
        Ok(Some(report(t.name(), &indexes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_covered_not_hits() {
        let ix = IndexInfo {
            name: "vec_idx".into(),
            columns: vec!["vec".into()],
            kind: "IVF_PQ".into(),
            params: [("metric".to_string(), "cosine".to_string())]
                .into_iter()
                .collect(),
            indexed_rows: Some(90),
            unindexed_rows: Some(10),
            size_bytes: Some(2048),
            segments: Some(2),
        };
        let r = report("docs", &[ix]);
        assert!(!r.stats_available && !r.seek_scan_split && !r.writes_counted);
        let u = &r.indexes[0];
        assert_eq!((u.size_kb, u.seeks, u.reads), (Some(2), 0, 0));
        assert_eq!(u.vector.as_ref().unwrap().metric.as_deref(), Some("cosine"));
        let note = r.note.unwrap();
        assert!(
            note.contains("vec_idx: 90 de 100 filas, en piezas del índice: 2"),
            "{note}"
        );
        assert!(note.contains("OPTIMIZE \"docs\" INDEX"), "{note}");
    }
}
