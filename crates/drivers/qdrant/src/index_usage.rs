//! A collection's indexes (`Session::index_usage`):
//!
//! - the point id, which Qdrant always indexes: the primary key;
//! - each payload index of `payload_schema`, with its type (`keyword`,
//!   `integer`, `text`…) and how many points have the field;
//! - each vector's index: HNSW for a dense vector (its distance, `m`,
//!   `ef_construct`, `full_scan_threshold`, on disk or not, and the
//!   quantization), the inverted index of a sparse one.
//!
//! Qdrant counts no use per index: the report has no counters and says so,
//! with the points each payload index covers and how many vectors are in
//! an HNSW graph already (`indexed_vectors_count`; segments smaller than
//! `indexing_threshold` are searched whole, without one).

use crate::config;
use dbine_driver::vector::{metric, param, VectorIndex};
use dbine_driver::{IndexUsage, IndexUsageReport};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// The report of a collection (`info`: the `result` of `GET /collections/<c>`).
pub fn report(info: &J) -> IndexUsageReport {
    let dense = config::dense(info);
    let sparse = config::sparse(info);
    let vector_names: Vec<String> = dense
        .iter()
        .chain(sparse.iter())
        .map(|(n, _)| column(n))
        .collect();
    let mut indexes = vec![IndexUsage {
        name: "id".into(),
        kind: "id".into(),
        unique: true,
        primary_key: true,
        key_columns: vec!["id".into()],
        ..Default::default()
    }];
    let mut covered = Vec::new();
    if let Some(J::Obj(schema)) = info.get("payload_schema") {
        for (field, idx) in schema {
            let shown = if field == "id" || vector_names.contains(field) {
                format!("payload.{field}")
            } else {
                field.clone()
            };
            if let Some(n) = idx.get("points").and_then(J::as_u64) {
                covered.push(format!("{field} {n}"));
            }
            indexes.push(IndexUsage {
                name: shown.clone(),
                kind: idx.get("data_type").map(J::text).unwrap_or_default(),
                key_columns: vec![shown],
                ..Default::default()
            });
        }
    }
    for (name, v) in &dense {
        let mut params = BTreeMap::new();
        let m = config::hnsw(info, v, "m").and_then(J::as_u64);
        let mut put = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                params.insert(key.to_string(), value);
            }
        };
        put(param::M, m.map(|m| m.to_string()));
        put(
            param::EF_CONSTRUCTION,
            config::hnsw(info, v, "ef_construct").map(J::text),
        );
        put(
            "full_scan_threshold",
            config::hnsw(info, v, "full_scan_threshold").map(J::text),
        );
        put(
            param::QUANTIZATION,
            config::quantization(info, v).and_then(quantization_name),
        );
        put("on_disk", v.get("on_disk").map(J::text));
        put("datatype", v.get("datatype").map(J::text));
        let graph = m != Some(0);
        indexes.push(IndexUsage {
            name: column(name),
            kind: if graph {
                "HNSW".into()
            } else {
                "sin índice (m = 0)".into()
            },
            key_columns: vec![column(name)],
            vector: Some(VectorIndex {
                algorithm: Some(if graph { "hnsw" } else { "flat" }.into()),
                metric: v.get("distance").and_then(J::as_str).map(metric_name),
                params,
            }),
            ..Default::default()
        });
    }
    for (name, v) in &sparse {
        let mut params = BTreeMap::new();
        for (key, value) in [
            ("modifier", v.get("modifier")),
            ("on_disk", v.at(&["index", "on_disk"])),
            (
                "full_scan_threshold",
                v.at(&["index", "full_scan_threshold"]),
            ),
            ("datatype", v.at(&["index", "datatype"])),
        ] {
            if let Some(value) = value.filter(|x| !matches!(x, J::Null)) {
                params.insert(key.to_string(), value.text());
            }
        }
        indexes.push(IndexUsage {
            name: column(name),
            kind: "sparse".into(),
            key_columns: vec![column(name)],
            vector: Some(VectorIndex {
                algorithm: Some("inverted".into()),
                metric: Some(metric::IP.into()),
                params,
            }),
            ..Default::default()
        });
    }
    let points = config::points(info);
    let mut note = String::from("Qdrant no cuenta cuántas veces se usa cada índice.");
    if !covered.is_empty() {
        note.push_str(&format!(
            " Puntos con cada campo indexado: {} de {points} puntos.",
            covered.join(", ")
        ));
    }
    if let (Some(indexed), false) = (
        info.get("indexed_vectors_count").and_then(J::as_u64),
        dense.is_empty(),
    ) {
        note.push_str(&format!(
            " Vectores en un índice HNSW: {indexed} de {}; los segmentos más chicos que indexing_threshold se buscan completos, sin índice.",
            points * dense.len() as u64
        ));
    }
    IndexUsageReport {
        since: None,
        stats_available: false,
        note: Some(note),
        indexes,
        foreign_keys: Vec::new(),
        seek_scan_split: false,
        writes_counted: false,
    }
}

/// A vector's column: its name, or `vector` for the unnamed one.
fn column(name: &str) -> String {
    if name.is_empty() {
        "vector".into()
    } else {
        name.to_string()
    }
}

/// `{"scalar": {"type": "int8"}}` → `scalar int8`; product → `product x16`.
fn quantization_name(q: &J) -> Option<String> {
    let (kind, settings) = match q {
        J::Obj(o) => o.first()?,
        _ => return None,
    };
    let detail = settings
        .get("type")
        .or_else(|| settings.get("compression"))
        .map(J::text);
    Some(match detail {
        Some(d) => format!("{kind} {d}"),
        None => kind.clone(),
    })
}

/// Qdrant's distance as a standard metric name.
pub fn metric_name(distance: &str) -> String {
    match distance {
        "Cosine" => metric::COSINE,
        "Euclid" => metric::L2,
        "Dot" => metric::IP,
        "Manhattan" => metric::L1,
        other => other,
    }
    .to_string()
}

impl crate::QdrantSession {
    pub(crate) async fn index_report(
        &self,
        table: &dbine_driver::ObjectRef,
    ) -> dbine_driver::Result<Option<IndexUsageReport>> {
        // An alias answers for its collection.
        let info = self.collection_info(&table.name).await?;
        Ok(Some(report(&info)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = r#"{"status":"green","points_count":5,"indexed_vectors_count":3,
      "config":{"params":{"vectors":{"text":{"size":4,"distance":"Cosine"},"image":{"size":3,"distance":"Euclid","datatype":"uint8","on_disk":true,"hnsw_config":{"m":32},"quantization_config":{"binary":{"always_ram":true}}}},
                          "sparse_vectors":{"bm25":{"modifier":"idf","index":{"on_disk":true}}}},
                "hnsw_config":{"m":16,"ef_construct":100,"full_scan_threshold":10000,"on_disk":false},
                "quantization_config":{"scalar":{"type":"int8","always_ram":true}}},
      "payload_schema":{"title":{"data_type":"keyword","points":5},"price":{"data_type":"float","points":2,"params":{"type":"float","is_principal":true}},"id":{"data_type":"integer","points":1}}}"#;

    #[test]
    fn the_id_the_payload_and_the_vector_indexes() {
        let r = report(&J::parse(INFO).unwrap());
        let names: Vec<&str> = r.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "id",
                "title",
                "price",
                "payload.id",
                "text",
                "image",
                "bm25"
            ]
        );
        let id = &r.indexes[0];
        assert!(id.primary_key && id.unique);
        assert_eq!(id.key_columns, ["id"]);
        let title = &r.indexes[1];
        assert_eq!(
            (title.kind.as_str(), title.key_columns.clone()),
            ("keyword", vec!["title".to_string()])
        );
        assert!(!title.primary_key && title.vector.is_none());
        // A payload field named like the id is shown as the columns show it.
        assert_eq!(r.indexes[3].key_columns, ["payload.id"]);

        let text = r.indexes[4].vector.clone().unwrap();
        assert_eq!(r.indexes[4].kind, "HNSW");
        assert_eq!(text.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(text.metric.as_deref(), Some("cosine"));
        assert_eq!(text.params.get(param::M).map(String::as_str), Some("16"));
        assert_eq!(
            text.params.get(param::EF_CONSTRUCTION).map(String::as_str),
            Some("100")
        );
        assert_eq!(
            text.params.get(param::QUANTIZATION).map(String::as_str),
            Some("scalar int8")
        );
        assert_eq!(
            text.params.get("full_scan_threshold").map(String::as_str),
            Some("10000")
        );
        let image = r.indexes[5].vector.clone().unwrap();
        assert_eq!(image.metric.as_deref(), Some("l2"));
        assert_eq!(image.params.get(param::M).map(String::as_str), Some("32"));
        assert_eq!(
            image.params.get(param::QUANTIZATION).map(String::as_str),
            Some("binary")
        );
        assert_eq!(
            image.params.get("on_disk").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            image.params.get("datatype").map(String::as_str),
            Some("uint8")
        );
        let bm25 = &r.indexes[6];
        assert_eq!(bm25.kind, "sparse");
        let v = bm25.vector.clone().unwrap();
        assert_eq!(
            (v.algorithm.as_deref(), v.metric.as_deref()),
            (Some("inverted"), Some("ip"))
        );
        assert_eq!(v.params.get("modifier").map(String::as_str), Some("idf"));
        assert_eq!(v.params.get("on_disk").map(String::as_str), Some("true"));

        // No counters: nothing is judged, and the note says what there is.
        assert!(!r.stats_available && !r.seek_scan_split && !r.writes_counted);
        let note = r.note.unwrap();
        assert!(
            note.contains("title 5, price 2, id 1 de 5 puntos"),
            "{note}"
        );
        assert!(note.contains("3 de 10"), "{note}");
        assert!(r.foreign_keys.is_empty());
    }

    #[test]
    fn hnsw_off_and_metrics() {
        let r = report(&J::parse(r#"{"points_count":0,"config":{"params":{"vectors":{"size":2,"distance":"Dot"}},"hnsw_config":{"m":0,"ef_construct":100}},"payload_schema":{}}"#).unwrap());
        assert_eq!(r.indexes.len(), 2);
        assert_eq!(r.indexes[1].name, "vector");
        assert_eq!(r.indexes[1].kind, "sin índice (m = 0)");
        assert_eq!(
            r.indexes[1].vector.clone().unwrap().metric.as_deref(),
            Some("ip")
        );
        assert_eq!(metric_name("Manhattan"), metric::L1);
        assert_eq!(metric_name("Other"), "Other");
    }
}
