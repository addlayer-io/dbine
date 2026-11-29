//! The vector search (docs/vectors.md) as the console's request: Qdrant's
//! Query API, `POST /collections/<c>/points/query`.
//!
//! - **The vector:** dense or sparse (`{"indices": […], "values": […]}`,
//!   Qdrant's own indices, zero-based as the cells show them), searched in
//!   the named vector `using` names; the `vector` column is the unnamed
//!   one, written without `using` (the session names it `vector` on a
//!   collection whose only vector of that name is a named one).
//! - **The metric** is the collection's (each vector's `distance`): Qdrant
//!   takes none in a query.
//! - **The score:** Qdrant's `score` is a similarity for Cosine and Dot
//!   (higher is closer) and the distance itself for Euclid and Manhattan
//!   (lower is closer); the server orders and applies `score_threshold` by
//!   the collection's distance either way. The query is written without the
//!   collection, so it says higher is closer: Cosine is Qdrant's usual
//!   distance and the only one sparse vectors have (dot product).
//! - **Text:** Qdrant's own BM25 (`{"text": …, "model": "qdrant/bm25"}`,
//!   inferred by the server since 1.15.2) into a sparse vector: the column
//!   is the sparse vector the collection keeps BM25 in. A dense vector has
//!   no model on an open-source server (Qdrant Cloud's inference needs one
//!   the request doesn't name): the server refuses it, and the unnamed
//!   `vector`, always dense, is refused here.
//! - **Filters:** the grid's, as the scroll's `filter` (see `browse`).
//! - **Not offered:** keywords with the vector (hybrid search): Qdrant
//!   ranks keywords through a BM25 sparse vector, as a second `prefetch`
//!   fused with `rrf` or `dbsf`, and the request doesn't name that vector.

use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The column of the unnamed vector.
const DEFAULT_COLUMN: &str = "vector";

/// Qdrant's BM25, inferred by the server.
const BM25: &str = "qdrant/bm25";

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        sparse: true,
        server_text: true,
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

fn num(x: f64) -> J {
    serde_json::Number::from_f64(x).map_or(J::Null, |n| {
        // Whole numbers without `.0`, as the cells show them.
        if x.fract() == 0.0 && x.abs() < 1e15 {
            J::Num((x as i64).into())
        } else {
            J::Num(n)
        }
    })
}

/// A request body with one key per line, each value compact (a vector
/// stays on its line).
pub fn layout(body: &Obj) -> String {
    let lines: Vec<String> = body
        .iter()
        .map(|(k, v)| format!("  {}: {}", J::Str(k.clone()).compact(), v.compact()))
        .collect();
    format!("{{\n{}\n}}", lines.join(",\n"))
}

/// The search's request.
pub fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let query = match &req.query {
        VectorQuery::Dense { values } => J::Arr(values.iter().map(|v| num(*v)).collect()),
        VectorQuery::Sparse {
            indices, values, ..
        } => J::Obj(vec![
            (
                "indices".into(),
                J::Arr(indices.iter().map(|i| J::Num((*i).into())).collect()),
            ),
            (
                "values".into(),
                J::Arr(values.iter().map(|v| num(*v)).collect()),
            ),
        ]),
        VectorQuery::Text { .. } if req.column == DEFAULT_COLUMN => {
            return Err(Error::Unsupported(
                "Qdrant convierte texto solo en un vector disperso, con su BM25 (qdrant/bm25): el vector sin nombre es denso; generalo con un modelo de IA".into(),
            ))
        }
        VectorQuery::Text { text } => J::Obj(vec![
            ("text".into(), J::Str(text.clone())),
            ("model".into(), J::Str(BM25.into())),
        ]),
    };
    let mut body: Obj = vec![("query".into(), query)];
    if req.column != DEFAULT_COLUMN {
        body.push(("using".into(), J::Str(req.column.clone())));
    }
    body.push(("limit".into(), J::Num(req.k.into())));
    if let Some(t) = req.threshold {
        body.push(("score_threshold".into(), num(t)));
    }
    body.push(("with_payload".into(), J::Bool(true)));
    body.push(("with_vector".into(), J::Bool(true)));
    let head = format!(
        "POST /collections/{}/points/query",
        crate::collection::seg(&target.name)
    );
    if !req.filters.is_empty() {
        let filtered = crate::browse::filtered_browse(&format!("{head}\n{{}}"), &req.filters)?;
        let filter = filtered
            .split_once('\n')
            .and_then(|(_, b)| J::parse(b).ok())
            .and_then(|b| b.get("filter").cloned());
        if let Some(f) = filter {
            body.push(("filter".into(), f));
        }
    }
    // Qdrant's score is the collection's distance function: a similarity
    // for Cosine and Dot, a distance for Euclid and Manhattan. The request
    // carries the column's index (its distance) when the app read it.
    let higher_is_closer = req
        .effective_metric()
        .and_then(dbine_driver::similarity_metric)
        .unwrap_or(true);
    Ok(VectorSearchScript {
        text: format!("{head}\n{}", layout(&body)),
        score_column: "score".into(),
        higher_is_closer,
    })
}

/// A `points/query` body without `using` searches the unnamed vector; on a
/// collection without one but with a vector named `vector` (both show as
/// the `vector` column), the body with `"using": "vector"`. `None`:
/// nothing to change.
pub fn resolve_default_using(
    path: &str,
    body: &str,
    specs: &[crate::rows::VectorSpec],
) -> Option<String> {
    let path = path.split('?').next().unwrap_or(path);
    let named = specs.iter().any(|s| s.name == DEFAULT_COLUMN);
    let default = specs.iter().any(|s| s.name.is_empty());
    if !path.trim_end_matches('/').ends_with("/points/query") || !named || default {
        return None;
    }
    let J::Obj(mut o) = J::parse(body).ok()? else {
        return None;
    };
    // Only a vector query: a query by id, an order or a sample names none.
    let vector = matches!(o.iter().find(|(k, _)| k == "query"), Some((_, J::Arr(_))));
    if !vector || o.iter().any(|(k, _)| k == "using") {
        return None;
    }
    let at = o
        .iter()
        .position(|(k, _)| k == "query")
        .map_or(0, |i| i + 1);
    o.insert(at, ("using".into(), J::Str(DEFAULT_COLUMN.into())));
    Some(layout(&o))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::VectorSpec;
    use dbine_driver::{ColumnFilter, FilterOp, Fusion};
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
    fn a_dense_search_queries_the_named_vector() {
        let s = search(&target(), &req("text", dense(&[1.0, 0.5, -2.0]))).unwrap();
        assert_eq!(
            s.text,
            "POST /collections/docs/points/query\n{\n  \"query\": [1,0.5,-2],\n  \"using\": \"text\",\n  \"limit\": 5,\n  \"with_payload\": true,\n  \"with_vector\": true\n}"
        );
        assert_eq!(s.score_column, "score");
        assert!(s.higher_is_closer);
        // The unnamed vector goes without `using`.
        let s = search(&target(), &req("vector", dense(&[1.0]))).unwrap();
        assert!(!s.text.contains("using"), "{}", s.text);
    }

    #[test]
    fn sparse_threshold_and_filters_go_in_the_body() {
        let mut r = req(
            "bm25",
            VectorQuery::Sparse {
                indices: vec![0, 7],
                values: vec![0.5, 2.0],
                dims: None,
            },
        );
        r.threshold = Some(0.25);
        r.filters = vec![
            ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![json!("b")],
                sql: None,
            },
            ColumnFilter {
                column: "id".into(),
                op: FilterOp::In,
                values: vec![json!(1), json!(2)],
                sql: None,
            },
        ];
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            "POST /collections/docs/points/query\n{\n  \"query\": {\"indices\":[0,7],\"values\":[0.5,2]},\n  \"using\": \"bm25\",\n  \"limit\": 5,\n  \"score_threshold\": 0.25,\n  \"with_payload\": true,\n  \"with_vector\": true,\n  \"filter\": {\"must\":[{\"key\":\"cat\",\"match\":{\"value\":\"b\"}},{\"has_id\":[1,2]}]}\n}"
        );
        // The request parses back as the console reads it.
        let (_, body) = s.text.split_once('\n').unwrap();
        assert!(J::parse(body).is_ok());
    }

    fn spec_named(name: &str) -> VectorSpec {
        VectorSpec {
            name: name.into(),
            dims: Some(3),
            elem: dbine_driver::VectorElement::F32,
            sparse: false,
            multi: false,
            distance: Some("Cosine".into()),
        }
    }

    #[test]
    fn the_vector_column_names_a_vector_called_vector() {
        let path = "/collections/docs/points/query";
        let body = "{\"query\":[1,0],\"limit\":3}";
        assert_eq!(
            resolve_default_using(path, body, &[spec_named("vector")]).unwrap(),
            "{\n  \"query\": [1,0],\n  \"using\": \"vector\",\n  \"limit\": 3\n}"
        );
        // A collection with the unnamed vector, a body naming one, a query
        // by id and any other endpoint stay as they are.
        assert!(resolve_default_using(path, body, &[spec_named("")]).is_none());
        assert!(resolve_default_using(path, body, &[spec_named("text")]).is_none());
        assert!(resolve_default_using(
            path,
            "{\"query\":[1],\"using\":\"x\"}",
            &[spec_named("vector")]
        )
        .is_none());
        assert!(resolve_default_using(path, "{\"query\":7}", &[spec_named("vector")]).is_none());
        assert!(resolve_default_using(
            "/collections/docs/points/scroll",
            body,
            &[spec_named("vector")]
        )
        .is_none());
    }

    #[test]
    fn text_is_qdrants_bm25_on_a_sparse_vector() {
        let s = search(
            &target(),
            &req(
                "kw",
                VectorQuery::Text {
                    text: "red \"shoes\"".into(),
                },
            ),
        )
        .unwrap();
        assert_eq!(
            s.text,
            "POST /collections/docs/points/query\n{\n  \"query\": {\"text\":\"red \\\"shoes\\\"\",\"model\":\"qdrant/bm25\"},\n  \"using\": \"kw\",\n  \"limit\": 5,\n  \"with_payload\": true,\n  \"with_vector\": true\n}"
        );
        assert!(s.higher_is_closer);
    }

    #[test]
    fn what_qdrant_cant_do_is_refused() {
        let mut r = req("text", dense(&[1.0]));
        r.keywords = Some("red shoes".into());
        r.fusion = Some(Fusion::Rrf);
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        // Text goes to a sparse vector only: the unnamed one is dense.
        let r = req(
            "vector",
            VectorQuery::Text {
                text: "shoes".into(),
            },
        );
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req("text", dense(&[1.0]));
        r.metric = Some("cosine".into());
        assert!(search(&target(), &r).is_err());
        // A filter Qdrant can't write is refused with its reason.
        let mut r = req("text", dense(&[1.0]));
        r.filters = vec![ColumnFilter {
            column: "title".into(),
            op: FilterOp::Contains,
            values: vec![json!("x")],
            sql: None,
        }];
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
    }

    /// The score reads as a distance on a Euclid and Manhattan index, as a similarity
    /// otherwise (the request carries the column's index).
    #[test]
    fn the_index_metric_sets_which_way_the_score_goes() {
        let mut r = req("text", dense(&[1.0, 0.5]));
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
