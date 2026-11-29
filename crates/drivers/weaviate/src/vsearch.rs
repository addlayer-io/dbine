//! The vector search (docs/vectors.md) as the console's `SEARCH`:
//! Weaviate's gRPC `SearchRequest`, which works where GraphQL is off
//! (Weaviate Cloud).
//!
//! - **The vector:** `nearVector` with the numbers (its `vector`, readable
//!   in the editor, rather than base64 bytes), in the named vector the
//!   column names (`targets`); the `vector` column is the collection's
//!   default vector, written without one. Text is `nearText`: the
//!   collection's vectorizer module turns it into the vector (a collection
//!   without one is refused by the server).
//! - **The distance:** Weaviate's `distance` is lower-is-closer in every
//!   metric (cosine distance, negative dot, squared L2, Hamming,
//!   Manhattan), and the threshold is `nearVector`'s / `nearText`'s
//!   `distance`, the largest one. The metric is the collection's.
//! - **Hybrid:** keywords go as `hybridSearch`, BM25 over the
//!   collection's text properties fused with the vector (or the text) by
//!   `FUSION_TYPE_RANKED` (rrf) or `FUSION_TYPE_RELATIVE_SCORE`
//!   (weighted); its weight of the vector side is `alpha`, written both as
//!   1.36's `alphaParam` and as the older `alpha` (each server reads its
//!   own). Its `score` is higher-is-closer; Weaviate has no smallest score,
//!   so a threshold is refused there.
//! - **Not offered:** sparse vectors (Weaviate has none) and the grid's
//!   filters: Weaviate types a filter's value by the property's data type,
//!   which the request doesn't carry (the browse writes it in its comments
//!   from the session's schema).

use crate::collection::layout;
use dbine_driver::{
    Error, Fusion, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The column of the default (unnamed) vector.
const DEFAULT_COLUMN: &str = "vector";

/// Weaviate's `QUERY_MAXIMUM_RESULTS` by default.
const MAX_RESULTS: u32 = 10_000;

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        server_text: true,
        fusions: vec![Fusion::Rrf, Fusion::Weighted],
        threshold: true,
        max_k: MAX_RESULTS,
        ..Default::default()
    }
}

fn num(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return J::Num((x as i64).into());
    }
    serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
}

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// The search's `SEARCH`.
pub fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let (collection, tenant) = if target.kind == crate::TENANT {
        let (c, t) = crate::class::split_tenant(&target.name);
        (c.to_string(), t.map(str::to_string))
    } else {
        (target.name.clone(), None)
    };
    let named = req.column != DEFAULT_COLUMN;
    let targets = || {
        obj(vec![(
            "targetVectors",
            J::Arr(vec![J::Str(req.column.clone())]),
        )])
    };
    // The vector side: `nearVector` or `nearText`, with its key.
    let (key, mut near): (&str, Obj) = match &req.query {
        VectorQuery::Dense { values } => (
            "nearVector",
            vec![(
                "vector".into(),
                J::Arr(values.iter().map(|v| num(*v)).collect()),
            )],
        ),
        VectorQuery::Text { text } => (
            "nearText",
            vec![("query".into(), J::Arr(vec![J::Str(text.clone())]))],
        ),
        VectorQuery::Sparse { .. } => {
            return Err(Error::Unsupported(
                "Weaviate no tiene vectores dispersos".into(),
            ))
        }
    };
    let mut body: Obj = vec![("collection".into(), J::Str(collection))];
    if let Some(t) = tenant {
        body.push(("tenant".into(), J::Str(t)));
    }
    body.push(("limit".into(), J::Num(req.k.into())));
    let hybrid = req.keywords();
    let mut metadata: Obj = vec![("uuid".into(), J::Bool(true))];
    match hybrid {
        Some(words) => {
            if req.threshold.is_some() {
                return Err(Error::Unsupported(
                    "Weaviate no aplica un puntaje mínimo a la búsqueda híbrida: buscá sin palabras clave para usar un umbral de distancia".into(),
                ));
            }
            let fusion = match req.fusion.unwrap_or(Fusion::Rrf) {
                Fusion::Rrf => "FUSION_TYPE_RANKED",
                Fusion::Weighted => "FUSION_TYPE_RELATIVE_SCORE",
            };
            let mut h: Obj = vec![
                ("query".into(), J::Str(words.to_string())),
                ("fusionType".into(), J::Str(fusion.into())),
            ];
            if let Some(a) = req.alpha {
                h.push(("alphaParam".into(), num(a)));
                h.push(("useAlphaParam".into(), J::Bool(true)));
                h.push(("alpha".into(), num(a)));
            }
            if named {
                h.push(("targets".into(), targets()));
            }
            h.push((key.into(), J::Obj(near)));
            body.push(("hybridSearch".into(), J::Obj(h)));
            metadata.push(("score".into(), J::Bool(true)));
        }
        None => {
            if let Some(t) = req.threshold {
                near.push(("distance".into(), num(t)));
            }
            if named {
                near.push(("targets".into(), targets()));
            }
            body.push((key.into(), J::Obj(near)));
            metadata.push(("distance".into(), J::Bool(true)));
        }
    }
    if named {
        metadata.push(("vectors".into(), J::Arr(vec![J::Str(req.column.clone())])));
    } else {
        metadata.push(("vector".into(), J::Bool(true)));
    }
    body.push((
        "properties".into(),
        obj(vec![("returnAllNonrefProperties", J::Bool(true))]),
    ));
    body.push(("metadata".into(), J::Obj(metadata)));
    let (score_column, higher_is_closer) = match hybrid {
        Some(_) => ("score", true),
        None => ("distance", false),
    };
    Ok(VectorSearchScript {
        text: format!("SEARCH\n{}", layout(&J::Obj(body))),
        score_column: score_column.into(),
        higher_is_closer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grpc::json::{parse, SEARCH_REQUEST};
    use crate::grpc::proto::SearchRequest;
    use dbine_driver::{ColumnFilter, FilterOp};

    fn target(kind: &str, name: &str) -> ObjectRef {
        ObjectRef {
            kind: kind.into(),
            schema: None,
            name: name.into(),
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

    /// The `SEARCH`'s request, as the console reads it.
    fn sent(text: &str) -> SearchRequest {
        let body = text.strip_prefix("SEARCH\n").expect(text);
        parse::<SearchRequest>(SEARCH_REQUEST, body).unwrap_or_else(|e| panic!("{e:?}: {text}"))
    }

    #[test]
    #[allow(deprecated)]
    fn a_near_vector_search_of_the_default_and_a_named_vector() {
        let s = search(
            &target("collection", "Article"),
            &req("vector", dense(&[1.0, 0.5])),
        )
        .unwrap();
        assert_eq!(
            s.text,
            "SEARCH\n{\n  \"collection\": \"Article\",\n  \"limit\": 5,\n  \"nearVector\": {\"vector\": [1, 0.5]},\n  \"properties\": {\"returnAllNonrefProperties\": true},\n  \"metadata\": {\"uuid\": true, \"distance\": true, \"vector\": true}\n}"
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("distance", false)
        );
        let r = sent(&s.text);
        assert_eq!(r.near_vector.unwrap().vector, vec![1.0, 0.5]);
        assert!(r.properties.unwrap().return_all_nonref_properties);

        let mut q = req("title_vec", dense(&[0.25]));
        q.threshold = Some(0.3);
        let s = search(&target("tenant", "Article/acme"), &q).unwrap();
        assert_eq!(
            s.text,
            "SEARCH\n{\n  \"collection\": \"Article\",\n  \"tenant\": \"acme\",\n  \"limit\": 5,\n  \"nearVector\": {\"vector\": [0.25], \"distance\": 0.3, \"targets\": {\"targetVectors\": [\"title_vec\"]}},\n  \"properties\": {\"returnAllNonrefProperties\": true},\n  \"metadata\": {\"uuid\": true, \"distance\": true, \"vectors\": [\"title_vec\"]}\n}"
        );
        let r = sent(&s.text);
        assert_eq!(r.tenant, "acme");
        let nv = r.near_vector.unwrap();
        assert_eq!(nv.distance, Some(0.3));
        assert_eq!(nv.targets.unwrap().target_vectors, ["title_vec"]);
    }

    #[test]
    fn text_is_near_text_and_keywords_a_hybrid_search() {
        let s = search(
            &target("collection", "Article"),
            &req(
                "vector",
                VectorQuery::Text {
                    text: "red shoes".into(),
                },
            ),
        )
        .unwrap();
        assert!(
            s.text
                .contains("\"nearText\": {\"query\": [\"red shoes\"]}"),
            "{}",
            s.text
        );
        assert_eq!(sent(&s.text).near_text.unwrap().query, ["red shoes"]);

        let mut q = req("title_vec", dense(&[1.0]));
        q.keywords = Some(" red ".into());
        q.fusion = Some(Fusion::Weighted);
        q.alpha = Some(0.25);
        let s = search(&target("collection", "Article"), &q).unwrap();
        assert_eq!(
            s.text,
            "SEARCH\n{\n  \"collection\": \"Article\",\n  \"limit\": 5,\n  \"hybridSearch\": {\n    \"query\": \"red\",\n    \"fusionType\": \"FUSION_TYPE_RELATIVE_SCORE\",\n    \"alphaParam\": 0.25,\n    \"useAlphaParam\": true,\n    \"alpha\": 0.25,\n    \"targets\": {\"targetVectors\": [\"title_vec\"]},\n    \"nearVector\": {\"vector\": [1]}\n  },\n  \"properties\": {\"returnAllNonrefProperties\": true},\n  \"metadata\": {\"uuid\": true, \"score\": true, \"vectors\": [\"title_vec\"]}\n}"
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("score", true)
        );
        let h = sent(&s.text).hybrid_search.unwrap();
        assert_eq!(h.query, "red");
        assert_eq!(h.alpha_param, Some(0.25));
        assert_eq!(h.fusion_type, 2);
        // Without a fusion: rrf, Weaviate's ranked fusion.
        q.fusion = None;
        let s = search(&target("collection", "Article"), &q).unwrap();
        assert_eq!(sent(&s.text).hybrid_search.unwrap().fusion_type, 1);
    }

    #[test]
    fn what_weaviate_cant_do_here_is_refused() {
        let mut q = req("vector", dense(&[1.0]));
        q.keywords = Some("red".into());
        q.threshold = Some(0.5);
        assert!(matches!(
            search(&target("collection", "A"), &q),
            Err(Error::Unsupported(_))
        ));
        let q = req(
            "vector",
            VectorQuery::Sparse {
                indices: vec![1],
                values: vec![1.0],
                dims: None,
            },
        );
        assert!(search(&target("collection", "A"), &q).is_err());
        let mut q = req("vector", dense(&[1.0]));
        q.filters = vec![ColumnFilter {
            column: "title".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        assert!(matches!(
            search(&target("collection", "A"), &q),
            Err(Error::Unsupported(_))
        ));
        let mut q = req("vector", dense(&[1.0]));
        q.metric = Some("cosine".into());
        assert!(search(&target("collection", "A"), &q).is_err());
    }
}
