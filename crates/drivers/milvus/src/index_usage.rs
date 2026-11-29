//! A collection's indexes (`Session::index_usage`): the primary key, which
//! Milvus always indexes, and each index of `indexes/describe` with its
//! type, its metric and build parameters for a vector, and how far its
//! build went (`indexedRows`, `totalRows`, `pendingRows`, the state and
//! why it failed).
//!
//! Milvus counts no use per index: the report has no counters and says
//! so, with each index's build.

use crate::collection::{Collection, Index};
use dbine_driver::{IndexUsage, IndexUsageReport};

/// The build of `i`, as the note says it: one whole sentence per fact,
/// each on its own line (each translated as is).
fn build(i: &Index) -> Vec<String> {
    let name = &i.name;
    let mut out = Vec::new();
    if let (Some(done), Some(total)) = (i.indexed_rows, i.total_rows) {
        out.push(format!("«{name}»: {done} de {total} entidades indexadas."));
    }
    if let Some(p) = i.pending_rows.filter(|p| *p > 0) {
        out.push(format!("«{name}»: {p} entidades pendientes de indexar."));
    }
    if !i.state.is_empty() && i.state != "Finished" {
        out.push(format!("«{name}»: estado de la construcción: {}.", i.state));
    }
    if let Some(r) = &i.fail_reason {
        out.push(format!("La construcción de «{name}» falló: {r}"));
    }
    out
}

/// The report of collection `c` with its `indexes`.
pub fn report(c: &Collection, indexes: &[Index]) -> IndexUsageReport {
    let table = crate::schema::table_schema(c, indexes);
    let mut out = Vec::new();
    if let Some(pk) = c.pk() {
        out.push(IndexUsage {
            name: pk.name.clone(),
            kind: "clave primaria".into(),
            unique: true,
            primary_key: true,
            key_columns: vec![pk.name.clone()],
            ..Default::default()
        });
    }
    for def in &table.indexes {
        out.push(IndexUsage {
            name: def.name.clone(),
            kind: def
                .vector
                .as_ref()
                .and_then(|v| v.algorithm.clone())
                .map(|a| a.to_ascii_uppercase())
                .or_else(|| def.kind.clone())
                .unwrap_or_default(),
            key_columns: def.columns.clone(),
            vector: def.vector.clone(),
            ..Default::default()
        });
    }
    let unindexed: Vec<&str> = c
        .fields
        .iter()
        .filter(|f| f.is_vector() && !indexes.iter().any(|i| i.field == f.name))
        .map(|f| f.name.as_str())
        .collect();
    let mut lines = vec!["Milvus no cuenta cuántas veces se usa cada índice.".to_string()];
    lines.extend(indexes.iter().flat_map(build));
    if !unindexed.is_empty() {
        lines.push(format!(
            "Vectores sin índice (la colección no se puede cargar hasta crearlo): {}.",
            unindexed.join(", ")
        ));
    }
    let note = lines.join("\n");
    IndexUsageReport {
        since: None,
        stats_available: false,
        note: Some(note),
        indexes: out,
        foreign_keys: Vec::new(),
        seek_scan_split: false,
        writes_counted: false,
    }
}

impl crate::MilvusSession {
    pub(crate) async fn index_report(
        &self,
        table: &dbine_driver::ObjectRef,
    ) -> dbine_driver::Result<Option<IndexUsageReport>> {
        if table.kind == crate::PARTITION {
            return Ok(None);
        }
        let c = self.describe(&table.name).await?;
        let indexes = self.indexes(&c.name).await?;
        Ok(Some(report(&c, &indexes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver_elasticsearch::json::J;

    #[test]
    fn the_key_and_every_index_with_its_build() {
        let c = Collection::parse(
            "docs",
            &J::parse(
                r#"{"collectionName":"docs","fields":[
                {"name":"id","type":"Int64","primaryKey":true},
                {"name":"title","type":"VarChar","params":[{"key":"max_length","value":"20"}]},
                {"name":"v","type":"FloatVector","params":[{"key":"dim","value":"4"}]},
                {"name":"w","type":"FloatVector","params":[{"key":"dim","value":"2"}]}]}"#,
            )
            .unwrap(),
        );
        let ix = crate::collection::parse_indexes(&J::parse(r#"[
            {"fieldName":"v","indexName":"v_hnsw","indexParams":[{"key":"index_type","value":"HNSW"},{"key":"metric_type","value":"COSINE"},{"key":"params","value":"{\"M\":8,\"efConstruction\":64}"}],
             "indexState":"InProgress","indexedRows":10,"totalRows":50,"pendingRows":40},
            {"fieldName":"title","indexName":"title_idx","indexParams":[{"key":"index_type","value":"INVERTED"}],"indexState":"Failed","failReason":"sin disco","indexedRows":0,"totalRows":50,"pendingRows":0}]"#).unwrap());
        let r = report(&c, &ix);
        assert!(!r.stats_available);
        let names: Vec<&str> = r.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["id", "title_idx", "v_hnsw"]);
        assert!(r.indexes[0].primary_key && r.indexes[0].unique);
        assert_eq!(r.indexes[1].kind, "INVERTED");
        let v = &r.indexes[2];
        assert_eq!(v.kind, "HNSW");
        let vi = v.vector.as_ref().unwrap();
        assert_eq!(vi.metric.as_deref(), Some("cosine"));
        assert_eq!(vi.params.get("m").map(String::as_str), Some("8"));
        let note = r.note.unwrap();
        // One whole sentence per line, each translated as is.
        for line in [
            "«v_hnsw»: 10 de 50 entidades indexadas.",
            "«v_hnsw»: 40 entidades pendientes de indexar.",
            "«v_hnsw»: estado de la construcción: InProgress.",
            "«title_idx»: 0 de 50 entidades indexadas.",
            "La construcción de «title_idx» falló: sin disco",
        ] {
            assert!(note.lines().any(|l| l == line), "{line}\n{note}");
        }
        assert!(
            note.contains(
                "Vectores sin índice (la colección no se puede cargar hasta crearlo): w."
            ),
            "{note}"
        );
    }
}
