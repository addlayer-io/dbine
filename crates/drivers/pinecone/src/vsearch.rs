//! The vector search (docs/vectors.md) as the console's request: a vector
//! index's `POST /indexes/<index>/query`, which the session sends to the
//! index's host and the tab's namespace.
//!
//! - **The vector:** `values` searches with a dense `vector`,
//!   `sparse_values` with a `sparseVector` (Pinecone's indices, zero-based
//!   as the cells show them), as a sparse index takes it. The metric is the
//!   index's.
//! - **The score:** Pinecone's `score` is a similarity for `cosine` and
//!   `dotproduct` (higher is closer) and the squared distance for
//!   `euclidean` (lower is closer). The query is written without the
//!   index, so it says higher is closer, as cosine (Pinecone's default) and
//!   every sparse index (dotproduct only) are.
//! - **Filters:** the grid's metadata filters, as the browse's `filter`
//!   (see `browse`). Pinecone can't narrow a query by id.
//! - **Not offered:** a threshold (`query` has none), keywords (Pinecone
//!   ranks keywords only as a sparse vector made by a model), text (an
//!   integrated index's `records/namespaces/<namespace>/search` names the
//!   namespace in its path, which the request doesn't carry), and document
//!   indexes (API 2026-07), whose vector fields are searched with
//!   `documents/search`.

use crate::index::{ID, SCORE, SPARSE, VALUES};
use dbine_driver::{
    ColumnFilter, Error, FilterOp, ObjectRef, Result, VectorQuery, VectorSearch,
    VectorSearchScript, VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// `topK`'s largest with metadata or values in the answer.
const MAX_TOP_K: u32 = 1_000;

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        sparse: true,
        filters: true,
        max_k: MAX_TOP_K,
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

/// A filter on the id that narrows: Pinecone's query takes none.
fn narrows_by_id(f: &ColumnFilter) -> bool {
    f.column == ID && !matches!(f.op, FilterOp::NotNull | FilterOp::NotEmpty)
}

/// The search's request.
pub fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let (key, query) = match (&req.query, req.column.as_str()) {
        (VectorQuery::Dense { values }, VALUES) => (
            "vector",
            J::Arr(values.iter().map(|v| num(*v)).collect()),
        ),
        (
            VectorQuery::Sparse {
                indices, values, ..
            },
            SPARSE,
        ) => (
            "sparseVector",
            J::Obj(vec![
                (
                    "indices".into(),
                    J::Arr(indices.iter().map(|i| J::Num((*i).into())).collect()),
                ),
                (
                    "values".into(),
                    J::Arr(values.iter().map(|v| num(*v)).collect()),
                ),
            ]),
        ),
        (VectorQuery::Dense { .. }, SPARSE) | (VectorQuery::Sparse { .. }, VALUES) => {
            return Err(Error::Query(format!(
                "«{}» se busca con un vector {}",
                req.column,
                if req.column == VALUES {
                    "denso"
                } else {
                    "disperso"
                }
            )))
        }
        (VectorQuery::Text { .. }, _) => {
            return Err(Error::Unsupported(
                "este motor no convierte texto en vector: generalo con un modelo de IA".into(),
            ))
        }
        _ => {
            return Err(Error::Unsupported(format!(
                "Pinecone busca en values o sparse_values de un índice de vectores; «{}» es un campo de un índice de documentos, que se busca con documents/search",
                req.column
            )))
        }
    };
    if req.filters.iter().any(narrows_by_id) {
        return Err(Error::Unsupported(
            "Pinecone no filtra una búsqueda por id: se filtra en la grilla".into(),
        ));
    }
    let mut body: Obj = vec![(key.into(), query)];
    body.push(("topK".into(), J::Num(req.k.into())));
    let metadata: Vec<ColumnFilter> = req
        .filters
        .iter()
        .filter(|f| f.column != ID)
        .cloned()
        .collect();
    let path = format!("/indexes/{}/query", crate::index::seg(&target.name));
    if !metadata.is_empty() {
        let filtered = crate::browse::filtered_browse(&format!("POST {path}\n{{}}"), &metadata)?;
        let filter = filtered
            .split_once('\n')
            .and_then(|(_, b)| J::parse(b).ok())
            .and_then(|b| b.get("filter").cloned());
        if let Some(f) = filter {
            body.push(("filter".into(), f));
        }
    }
    body.push(("includeValues".into(), J::Bool(true)));
    body.push(("includeMetadata".into(), J::Bool(true)));
    // An euclidean index scores by distance (lower is closer); cosine and
    // dotproduct by similarity. The request carries the index's metric
    // when the app read it.
    let higher_is_closer = req
        .effective_metric()
        .and_then(dbine_driver::similarity_metric)
        .unwrap_or(true);
    Ok(VectorSearchScript {
        text: format!("POST {path}\n{}", layout(&body)),
        score_column: SCORE.into(),
        higher_is_closer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "movies".into(),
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

    fn filter(column: &str, op: FilterOp, values: Vec<serde_json::Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    #[test]
    fn a_dense_query_with_the_metadata_filters() {
        let mut r = req("values", dense(&[1.0, 0.5, -2.0]));
        r.filters = vec![
            filter("genre", FilterOp::Eq, vec![json!("drama")]),
            filter("year", FilterOp::Ge, vec![json!(2000)]),
            // Every record has an id: no condition.
            filter("id", FilterOp::NotNull, vec![]),
        ];
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            "POST /indexes/movies/query\n{\n  \"vector\": [1,0.5,-2],\n  \"topK\": 5,\n  \"filter\": {\"$and\":[{\"genre\":{\"$eq\":\"drama\"}},{\"year\":{\"$gte\":2000}}]},\n  \"includeValues\": true,\n  \"includeMetadata\": true\n}"
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("score", true)
        );
        let (_, body) = s.text.split_once('\n').unwrap();
        assert!(J::parse(body).is_ok());
        assert_eq!(
            search(&target(), &req("values", dense(&[1.0])))
                .unwrap()
                .text,
            "POST /indexes/movies/query\n{\n  \"vector\": [1],\n  \"topK\": 5,\n  \"includeValues\": true,\n  \"includeMetadata\": true\n}"
        );
    }

    #[test]
    fn a_sparse_query_of_sparse_values() {
        let r = req(
            "sparse_values",
            VectorQuery::Sparse {
                indices: vec![3, 7],
                values: vec![0.5, 0.25],
                dims: None,
            },
        );
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            "POST /indexes/movies/query\n{\n  \"sparseVector\": {\"indices\":[3,7],\"values\":[0.5,0.25]},\n  \"topK\": 5,\n  \"includeValues\": true,\n  \"includeMetadata\": true\n}"
        );
    }

    #[test]
    fn what_a_query_cant_do_is_refused() {
        let mut r = req("values", dense(&[1.0]));
        r.filters = vec![filter("id", FilterOp::Eq, vec![json!("a")])];
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req("values", dense(&[1.0]));
        r.filters = vec![filter("genre", FilterOp::Contains, vec![json!("dra")])];
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req("values", dense(&[1.0]));
        r.threshold = Some(0.5);
        assert!(search(&target(), &r).is_err());
        let mut r = req("values", dense(&[1.0]));
        r.keywords = Some("drama".into());
        assert!(search(&target(), &r).is_err());
        let r = req(
            "values",
            VectorQuery::Text {
                text: "drama".into(),
            },
        );
        assert!(search(&target(), &r).is_err());
        // A vector of the other kind, and a document index's field.
        assert!(search(&target(), &req("sparse_values", dense(&[1.0]))).is_err());
        assert!(matches!(
            search(&target(), &req("embedding", dense(&[1.0]))),
            Err(Error::Unsupported(_))
        ));
        let mut r = req("values", dense(&[1.0]));
        r.k = MAX_TOP_K + 1;
        assert!(search(&target(), &r).is_err());
    }

    /// The score reads as a distance on a euclidean index, as a similarity
    /// otherwise (the request carries the column's index).
    #[test]
    fn the_index_metric_sets_which_way_the_score_goes() {
        let mut r = req("values", dense(&[1.0, 0.5]));
        assert!(
            search(&target(), &r).unwrap().higher_is_closer,
            "unknown: similarity"
        );
        for (m, higher) in [("l2", false), ("l1", false), ("cosine", true), ("ip", true)] {
            r.index = Some(dbine_driver::SearchIndex {
                name: None,
                metric: Some(m.into()),
                algorithm: None,
            });
            assert_eq!(
                search(&target(), &r).unwrap().higher_is_closer,
                higher,
                "{m}"
            );
        }
    }
}
