//! The vector search (docs/vectors.md) as the console's request:
//! `POST /v2/vectordb/entities/search` with one query.
//!
//! - **The vector:** dense (`[…]`), sparse (Milvus's dict, `{"3": 0.5}`,
//!   positions from 0) or text (`["…"]`, which the field's function turns
//!   into the vector on the server: BM25 into a sparse field since 2.5, a
//!   text embedding function into a dense one since 2.6; a field without
//!   one is refused by the server), in the `annsField` the column names.
//! - **The metric:** a search names it (`searchParams.metric_type`: the
//!   REST API of 2.6 reads that key and leaves `metricType`, which its docs
//!   show, out) and Milvus takes only the one the field's index was built
//!   with ("metric type not match"), so the index's metric is the one to
//!   ask for (the UI passes it) and the direction the script says is the
//!   server's. Without one, Milvus uses the index's, and the script says
//!   higher is closer, as COSINE (Milvus's default) and BM25 are.
//! - **The distance:** Milvus's `distance` is a similarity for COSINE, IP
//!   and BM25 (higher is closer) and a distance for L2, HAMMING and
//!   JACCARD (lower is closer).
//! - **Threshold:** a range search's `radius`, which Milvus reads by the
//!   metric: the largest distance, or the smallest similarity (both
//!   strict).
//! - **Filters:** the grid's, as the browse's `filter` expression (see
//!   `browse`).
//! - **Not offered:** keywords with the vector (`hybrid_search` with a
//!   BM25 search of a sparse field, ranked by RRFRanker or WeightedRanker):
//!   the request doesn't name that field.

use crate::{MAX_WINDOW, PREFIX};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Milvus's full-text metric, for a BM25 function's sparse field.
const BM25: &str = "bm25";

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        sparse: true,
        server_text: true,
        metrics: [
            metric::COSINE,
            metric::L2,
            metric::IP,
            metric::HAMMING,
            metric::JACCARD,
            BM25,
        ]
        .iter()
        .map(|m| m.to_string())
        .collect(),
        threshold: true,
        filters: true,
        max_k: MAX_WINDOW,
        ..Default::default()
    }
}

fn num(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return J::Num((x as i64).into());
    }
    serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
}

/// A request body with one key per line, each value compact (a vector
/// stays on its line).
fn layout(body: &Obj) -> String {
    let lines: Vec<String> = body
        .iter()
        .map(|(k, v)| format!("  {}: {}", J::Str(k.clone()).compact(), v.compact()))
        .collect();
    format!("{{\n{}\n}}", lines.join(",\n"))
}

/// Whether a higher `distance` is closer with metric `m` (Milvus's own
/// spelling or the standard name).
fn higher_is_closer(m: Option<&str>) -> bool {
    !matches!(
        m.map(crate::ddl::metric_type).as_deref(),
        Some("L2" | "HAMMING" | "JACCARD")
    )
}

/// The search's request.
pub fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let data = match &req.query {
        VectorQuery::Dense { values } => J::Arr(values.iter().map(|v| num(*v)).collect()),
        VectorQuery::Sparse {
            indices, values, ..
        } => {
            let mut pairs: Vec<(u32, f64)> = indices
                .iter()
                .copied()
                .zip(values.iter().copied())
                .collect();
            pairs.sort_by_key(|p| p.0);
            if pairs.windows(2).any(|w| w[0].0 == w[1].0) {
                return Err(Error::Query(
                    "el vector disperso repite una posición".into(),
                ));
            }
            J::Obj(
                pairs
                    .into_iter()
                    .map(|(i, v)| (i.to_string(), num(v)))
                    .collect(),
            )
        }
        VectorQuery::Text { text } => J::Str(text.clone()),
    };
    let mut body: Obj = vec![
        ("collectionName".into(), J::Str(target.name.clone())),
        ("data".into(), J::Arr(vec![data])),
        ("annsField".into(), J::Str(req.column.clone())),
        ("limit".into(), J::Num(req.k.into())),
    ];
    if !req.filters.is_empty() {
        let filtered = crate::browse::filtered_browse(
            &format!("POST {PREFIX}/entities/search\n{{}}"),
            &req.filters,
        )?;
        let filter = filtered
            .split_once('\n')
            .and_then(|(_, b)| J::parse(b).ok())
            .and_then(|b| b.get("filter").cloned());
        if let Some(f) = filter {
            body.push(("filter".into(), f));
        }
    }
    let mut params: Obj = Vec::new();
    if let Some(m) = &req.metric {
        params.push(("metric_type".into(), J::Str(crate::ddl::metric_type(m))));
    }
    if let Some(t) = req.threshold {
        params.push(("params".into(), J::Obj(vec![("radius".into(), num(t))])));
    }
    if !params.is_empty() {
        body.push(("searchParams".into(), J::Obj(params)));
    }
    body.push(("outputFields".into(), J::Arr(vec![J::Str("*".into())])));
    body.push(("consistencyLevel".into(), J::Str("Strong".into())));
    Ok(VectorSearchScript {
        text: format!("POST {PREFIX}/entities/search\n{}", layout(&body)),
        score_column: "distance".into(),
        higher_is_closer: higher_is_closer(req.metric.as_deref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "docs".into(),
        }
    }

    fn req(column: &str, query: VectorQuery) -> VectorSearch {
        VectorSearch {
            column: column.into(),
            query,
            k: 5,
            metric: None,
            threshold: None,
            filters: vec![],
            keywords: None,
            fusion: None,
            alpha: None,
            column_type: None,
            index: None,
            columns: vec![],
            column_types: vec![],
            keywords_column: None,
            server_version: None,
        }
    }

    fn dense(v: &[f64]) -> VectorQuery {
        VectorQuery::Dense { values: v.to_vec() }
    }

    #[test]
    fn a_dense_search_names_its_field_and_the_indexs_metric() {
        let s = search(&target(), &req("emb", dense(&[1.0, 0.25]))).unwrap();
        assert_eq!(
            s.text,
            "POST /v2/vectordb/entities/search\n{\n  \"collectionName\": \"docs\",\n  \"data\": [[1,0.25]],\n  \"annsField\": \"emb\",\n  \"limit\": 5,\n  \"outputFields\": [\"*\"],\n  \"consistencyLevel\": \"Strong\"\n}"
        );
        assert_eq!(s.score_column, "distance");
        assert!(s.higher_is_closer);
        for (m, ty, higher) in [
            ("cosine", "COSINE", true),
            ("ip", "IP", true),
            ("l2", "L2", false),
            ("hamming", "HAMMING", false),
            ("jaccard", "JACCARD", false),
            ("bm25", "BM25", true),
        ] {
            let mut r = req("emb", dense(&[1.0]));
            r.metric = Some(m.into());
            let s = search(&target(), &r).unwrap();
            assert!(
                s.text
                    .contains(&format!("\"searchParams\": {{\"metric_type\":\"{ty}\"}}")),
                "{}",
                s.text
            );
            assert_eq!(s.higher_is_closer, higher, "{m}");
        }
    }

    #[test]
    fn sparse_text_threshold_and_filters() {
        let mut r = req(
            "sp",
            VectorQuery::Sparse {
                indices: vec![7, 0],
                values: vec![2.0, 0.5],
                dims: None,
            },
        );
        r.metric = Some("ip".into());
        r.threshold = Some(0.1);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            "POST /v2/vectordb/entities/search\n{\n  \"collectionName\": \"docs\",\n  \"data\": [{\"0\":0.5,\"7\":2}],\n  \"annsField\": \"sp\",\n  \"limit\": 5,\n  \"filter\": \"cat == \\\"b\\\"\",\n  \"searchParams\": {\"metric_type\":\"IP\",\"params\":{\"radius\":0.1}},\n  \"outputFields\": [\"*\"],\n  \"consistencyLevel\": \"Strong\"\n}"
        );
        let (_, body) = s.text.split_once('\n').unwrap();
        assert!(J::parse(body).is_ok());
        let s = search(
            &target(),
            &req(
                "sparse",
                VectorQuery::Text {
                    text: "red shoes".into(),
                },
            ),
        )
        .unwrap();
        assert!(s.text.contains("\"data\": [\"red shoes\"]"), "{}", s.text);
        assert!(s.higher_is_closer);
        // A sparse vector can't repeat a position.
        let r = req(
            "sp",
            VectorQuery::Sparse {
                indices: vec![1, 1],
                values: vec![2.0, 0.5],
                dims: None,
            },
        );
        assert!(search(&target(), &r).is_err());
    }

    #[test]
    fn what_milvus_cant_do_here_is_refused() {
        let mut r = req("emb", dense(&[1.0]));
        r.keywords = Some("red".into());
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req("emb", dense(&[1.0]));
        r.metric = Some("l1".into());
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req("emb", dense(&[1.0]));
        r.k = MAX_WINDOW + 1;
        assert!(search(&target(), &r).is_err());
    }
}
