//! The vector search ([`dbine_driver::Driver::vector_search`], see
//! docs/vectors.md): the console request that finds the documents nearest
//! a vector, in each flavor's query DSL. The app runs it as any other
//! request: a search (`POST /<index>/_search`), which a read-only
//! connection allows. Its result is the hits, each with its `_score`
//! (higher is closer) beside `_index`, `_id` and the document's fields.
//!
//! - **Elasticsearch** (8.4 and later): the search's `knn` section (`k`,
//!   `num_candidates`), the grid's filters as its `filter` (applied while
//!   the graph is searched, not to what it found), a threshold as
//!   `min_score`. Keywords (hybrid search): an `rrf` retriever (8.14+, with
//!   an Enterprise or trial license; a basic one answers 403), or the
//!   `knn` beside a `multi_match` query, each scaled by its `boost` and
//!   their scores added (weighted: BM25 scores aren't normalized).
//!   Elasticsearch 7 has no k-NN search (only `script_score`) and 8.0–8.3
//!   only the `_knn_search` endpoint: they refuse the request.
//! - **OpenSearch**: the k-NN plugin's `knn` query, filters in its
//!   `filter` (the Lucene and Faiss engines; NMSLIB refuses filters).
//!   Keywords: a `hybrid` query whose results the search pipeline sent
//!   with the request fuses: by rank (`score-ranker-processor`, 2.19+), or
//!   normalized (min-max) and averaged with the weights
//!   (`normalization-processor`, 2.10+). Older servers refuse it.
//! - **Open Distro**: the `knn` query, without filters (its k-NN plugin
//!   has none) or keywords.
//!
//! The field's mapping fixes the similarity, so a query names none. The
//! driver writes the request without knowing the server's version (the
//! contract gives it no session), so it is the form of the versions above.
//! A bit (binary) vector given one 0 or 1 per dimension is packed by the
//! session when it runs the request (see [`pack_query_bits`]).

use crate::json::{Obj, J};
use crate::vectors::{Elem, VecType};
use crate::{ddl, Flavor};
use dbine_driver::{
    Error, Fusion, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};

/// The largest `k` (and `num_candidates`) the k-NN searches take.
pub(crate) const MAX_K: u32 = 10_000;

/// What the flavor's vector search does.
pub(crate) fn spec(flavor: Flavor) -> VectorSearchSpec {
    let (fusions, filters) = match flavor {
        Flavor::Elastic => (vec![Fusion::Rrf, Fusion::Weighted], true),
        Flavor::OpenSearch => (vec![Fusion::Rrf, Fusion::Weighted], true),
        Flavor::OpenDistro => (Vec::new(), false),
    };
    VectorSearchSpec {
        fusions,
        threshold: true,
        filters,
        max_k: MAX_K,
        ..Default::default()
    }
}

fn obj<const N: usize>(pairs: [(&str, J); N]) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn int(n: u32) -> J {
    J::Num(n.into())
}

/// A weight or threshold, rounded so `1 - 0.7` reads `0.3`.
fn float(x: f64) -> J {
    let x = (x * 1e6).round() / 1e6;
    serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
}

/// The body as the console shows a request: one key per line, indented,
/// and an array of scalars (the vector) on one line.
fn layout(j: &J, indent: usize, out: &mut String) {
    let pad = |out: &mut String, n: usize| out.push_str(&" ".repeat(n));
    match j {
        J::Obj(o) if !o.is_empty() => {
            out.push_str("{\n");
            for (i, (k, v)) in o.iter().enumerate() {
                pad(out, indent + 2);
                out.push_str(&J::Str(k.clone()).compact());
                out.push_str(": ");
                layout(v, indent + 2, out);
                if i + 1 < o.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(out, indent);
            out.push('}');
        }
        J::Arr(a) if a.iter().any(|x| !x.is_scalar()) => {
            out.push_str("[\n");
            for (i, v) in a.iter().enumerate() {
                pad(out, indent + 2);
                layout(v, indent + 2, out);
                if i + 1 < a.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(out, indent);
            out.push(']');
        }
        other => out.push_str(&other.compact()),
    }
}

/// The keyword side of a hybrid search: every text field of the index
/// (`multi_match` without fields takes `index.query.default_field`, all
/// of them by default; `lenient` skips those the words don't fit), with
/// the grid's filters and the side's weight.
fn keyword_query(keywords: &str, filters: Option<&J>, boost: Option<f64>) -> J {
    let mut mm: Obj = vec![
        ("query".into(), J::Str(keywords.to_string())),
        ("lenient".into(), J::Bool(true)),
    ];
    let Some(filters) = filters else {
        if let Some(b) = boost {
            mm.push(("boost".into(), float(b)));
        }
        return obj([("multi_match", J::Obj(mm))]);
    };
    let mut b: Obj = vec![
        (
            "must".into(),
            J::Arr(vec![obj([("multi_match", J::Obj(mm))])]),
        ),
        ("filter".into(), filters.clone()),
    ];
    if let Some(x) = boost {
        b.push(("boost".into(), float(x)));
    }
    obj([("bool", J::Obj(b))])
}

/// `num_candidates`: ten per result, at least 100, at most [`MAX_K`].
fn candidates(k: u32) -> u32 {
    k.saturating_mul(10).clamp(100, MAX_K).max(k)
}

/// The search as a console request.
pub(crate) fn search(
    flavor: Flavor,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Result<VectorSearchScript> {
    req.check(&spec(flavor))?;
    let vector = match (&req.query, req.dense_literal()) {
        (VectorQuery::Dense { .. }, Some(text)) => {
            J::parse(&text).map_err(|e| Error::Query(e.to_string()))?
        }
        _ => {
            return Err(Error::Unsupported(format!(
                "{} busca solo con vectores densos",
                flavor.name()
            )))
        }
    };
    let keywords = req.keywords();
    if keywords.is_some() && req.threshold.is_some() {
        return Err(Error::Unsupported(
            "el umbral se aplica a la búsqueda por vector sola, sin palabras clave".into(),
        ));
    }
    // The filters as a `bool` query's clauses, and as one query (what a
    // k-NN `filter` takes).
    let clauses = if req.filters.is_empty() {
        None
    } else {
        let list = ddl::filter_clauses(&req.filters)?;
        Some(
            serde_json::from_value::<J>(serde_json::Value::Array(list))
                .map_err(|e| Error::Query(e.to_string()))?,
        )
    };
    let filter = clauses
        .as_ref()
        .map(|c| obj([("bool", obj([("filter", c.clone())]))]));
    let k = req.k;
    let alpha = req.alpha.unwrap_or(0.5);
    let mut body: Obj = vec![("size".into(), int(k))];
    if let Some(t) = req.threshold {
        body.push(("min_score".into(), float(t)));
    }
    match flavor {
        Flavor::Elastic => {
            let mut knn: Obj = vec![
                ("field".into(), J::Str(req.column.clone())),
                ("query_vector".into(), vector),
                ("k".into(), int(k)),
                ("num_candidates".into(), int(candidates(k))),
            ];
            if let Some(f) = &filter {
                knn.push(("filter".into(), f.clone()));
            }
            match (keywords, req.fusion.unwrap_or(Fusion::Rrf)) {
                (None, _) => body.push(("knn".into(), J::Obj(knn))),
                (Some(kw), Fusion::Rrf) => body.push((
                    "retriever".into(),
                    obj([(
                        "rrf",
                        obj([(
                            "retrievers",
                            J::Arr(vec![
                                obj([(
                                    "standard",
                                    obj([("query", keyword_query(kw, clauses.as_ref(), None))]),
                                )]),
                                obj([("knn", J::Obj(knn))]),
                            ]),
                        )]),
                    )]),
                )),
                (Some(kw), Fusion::Weighted) => {
                    let vector_weight = (alpha * 1e6).round() / 1e6;
                    body.push((
                        "query".into(),
                        keyword_query(kw, clauses.as_ref(), Some(1.0 - vector_weight)),
                    ));
                    knn.push(("boost".into(), float(vector_weight)));
                    body.push(("knn".into(), J::Obj(knn)));
                }
            }
        }
        Flavor::OpenSearch | Flavor::OpenDistro => {
            let mut inner: Obj = vec![("vector".into(), vector), ("k".into(), int(k))];
            if let Some(f) = &filter {
                inner.push(("filter".into(), f.clone()));
            }
            let knn = J::Obj(vec![(
                "knn".into(),
                J::Obj(vec![(req.column.clone(), J::Obj(inner))]),
            )]);
            match keywords {
                None => body.push(("query".into(), knn)),
                Some(kw) => {
                    body.push((
                        "query".into(),
                        obj([(
                            "hybrid",
                            obj([(
                                "queries",
                                J::Arr(vec![keyword_query(kw, clauses.as_ref(), None), knn]),
                            )]),
                        )]),
                    ));
                    let processor = match req.fusion.unwrap_or(Fusion::Rrf) {
                        Fusion::Rrf => obj([(
                            "score-ranker-processor",
                            obj([("combination", obj([("technique", J::Str("rrf".into()))]))]),
                        )]),
                        Fusion::Weighted => {
                            let vector_weight = (alpha * 1e6).round() / 1e6;
                            obj([(
                                "normalization-processor",
                                obj([
                                    (
                                        "normalization",
                                        obj([("technique", J::Str("min_max".into()))]),
                                    ),
                                    (
                                        "combination",
                                        obj([
                                            ("technique", J::Str("arithmetic_mean".into())),
                                            (
                                                "parameters",
                                                obj([(
                                                    "weights",
                                                    J::Arr(vec![
                                                        float(1.0 - vector_weight),
                                                        float(vector_weight),
                                                    ]),
                                                )]),
                                            ),
                                        ]),
                                    ),
                                ]),
                            )])
                        }
                    };
                    body.push((
                        "search_pipeline".into(),
                        obj([("phase_results_processors", J::Arr(vec![processor]))]),
                    ));
                }
            }
        }
    }
    let mut text = format!("POST /{}/_search\n", ddl::path_segment(&target.name));
    layout(&J::Obj(body), 0, &mut text);
    Ok(VectorSearchScript {
        text,
        score_column: "_score".into(),
        higher_is_closer: true,
    })
}

/// A search body's query vectors of bit (binary) fields given one 0 or 1
/// per dimension, as results show them and [`search`] writes them,
/// packed into the signed bytes the field takes (a vector already packed
/// is `dims / 8` long and stays): Elasticsearch's `knn` sections (also as
/// retrievers) `{"field": f, "query_vector": […]}`, OpenSearch's `knn`
/// queries `{"knn": {f: {"vector": […]}}}`. `fields` are the index's
/// vector fields. Whether anything changed.
pub(crate) fn pack_query_bits(body: &mut J, fields: &[(String, VecType)]) -> bool {
    let bits = |name: &str| {
        fields
            .iter()
            .find(|(n, t)| n == name && t.elem == Elem::Bit && !t.multi)
            .map(|(_, t)| t)
    };
    let pack = |v: &mut J, t: &VecType| -> bool {
        let J::Arr(a) = v else { return false };
        let numbers: Option<Vec<f64>> = a
            .iter()
            .map(|x| match x {
                J::Num(n) => n.as_f64(),
                _ => None,
            })
            .collect();
        match numbers.and_then(|b| crate::vectors::packed_bits(&b, t.dims)) {
            Some(bytes) => {
                *v = J::Arr(bytes.into_iter().map(|b| J::Num(b.into())).collect());
                true
            }
            None => false,
        }
    };
    fn walk(j: &mut J, f: &mut dyn FnMut(&mut Obj) -> bool) -> bool {
        let mut changed = false;
        match j {
            J::Obj(o) => {
                changed |= f(o);
                for (_, v) in o.iter_mut() {
                    changed |= walk(v, f);
                }
            }
            J::Arr(a) => {
                for v in a.iter_mut() {
                    changed |= walk(v, f);
                }
            }
            _ => {}
        }
        changed
    }
    walk(body, &mut |o: &mut Obj| {
        let mut changed = false;
        // Elasticsearch: {"field": f, "query_vector": […]}.
        let field = o
            .iter()
            .find(|(k, _)| k == "field")
            .and_then(|(_, v)| v.as_str())
            .map(str::to_string);
        if let Some(t) = field.as_deref().and_then(bits) {
            if let Some((_, v)) = o.iter_mut().find(|(k, _)| k == "query_vector") {
                changed |= pack(v, t);
            }
        }
        // OpenSearch: {"knn": {f: {"vector": […]}}}.
        if let Some((_, J::Obj(knn))) = o.iter_mut().find(|(k, _)| k == "knn") {
            for (name, q) in knn.iter_mut() {
                let Some(t) = bits(name) else { continue };
                if let Some(v) = match q {
                    J::Obj(q) => q.iter_mut().find(|(k, _)| k == "vector").map(|(_, v)| v),
                    _ => None,
                } {
                    changed |= pack(v, t);
                }
            }
        }
        changed
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "index".into(),
            schema: None,
            name: "items".into(),
        }
    }

    fn req(v: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "embedding".into(),
            query: VectorQuery::Dense { values: v.to_vec() },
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

    fn only_b() -> Vec<ColumnFilter> {
        vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }]
    }

    #[test]
    fn elasticsearch_searches_with_its_knn_section() {
        let s = search(Flavor::Elastic, &target(), &req(&[1.0, 2.5, -3.0])).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "knn": {
    "field": "embedding",
    "query_vector": [1,2.5,-3],
    "k": 5,
    "num_candidates": 100
  }
}"#
        );
        assert_eq!(s.score_column, "_score");
        assert!(s.higher_is_closer);
    }

    #[test]
    fn elasticsearch_filters_inside_the_knn_and_thresholds_the_score() {
        let mut r = req(&[1.0]);
        r.k = 50;
        r.filters = only_b();
        r.threshold = Some(0.8);
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 50,
  "min_score": 0.8,
  "knn": {
    "field": "embedding",
    "query_vector": [1],
    "k": 50,
    "num_candidates": 500,
    "filter": {
      "bool": {
        "filter": [
          {
            "match_phrase": {
              "cat": "b"
            }
          }
        ]
      }
    }
  }
}"#
        );
    }

    #[test]
    fn elasticsearch_fuses_keywords_by_rank_or_by_weight() {
        let mut r = req(&[1.0, 0.0]);
        r.keywords = Some(" red shoes ".into());
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "retriever": {
    "rrf": {
      "retrievers": [
        {
          "standard": {
            "query": {
              "multi_match": {
                "query": "red shoes",
                "lenient": true
              }
            }
          }
        },
        {
          "knn": {
            "field": "embedding",
            "query_vector": [1,0],
            "k": 5,
            "num_candidates": 100
          }
        }
      ]
    }
  }
}"#
        );
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(0.7);
        r.filters = only_b();
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "query": {
    "bool": {
      "must": [
        {
          "multi_match": {
            "query": "red shoes",
            "lenient": true
          }
        }
      ],
      "filter": [
        {
          "match_phrase": {
            "cat": "b"
          }
        }
      ],
      "boost": 0.3
    }
  },
  "knn": {
    "field": "embedding",
    "query_vector": [1,0],
    "k": 5,
    "num_candidates": 100,
    "filter": {
      "bool": {
        "filter": [
          {
            "match_phrase": {
              "cat": "b"
            }
          }
        ]
      }
    },
    "boost": 0.7
  }
}"#
        );
        // A threshold of the vector score doesn't apply to fused ones.
        r.threshold = Some(0.5);
        assert!(matches!(
            search(Flavor::Elastic, &target(), &r),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn opensearch_searches_with_the_knn_query_and_its_filter() {
        let mut r = req(&[0.5, 1.0]);
        r.filters = only_b();
        r.threshold = Some(0.9);
        let s = search(Flavor::OpenSearch, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "min_score": 0.9,
  "query": {
    "knn": {
      "embedding": {
        "vector": [0.5,1],
        "k": 5,
        "filter": {
          "bool": {
            "filter": [
              {
                "match_phrase": {
                  "cat": "b"
                }
              }
            ]
          }
        }
      }
    }
  }
}"#
        );
        assert_eq!(s.score_column, "_score");
        assert!(s.higher_is_closer);
    }

    #[test]
    fn opensearch_hybrid_normalizes_and_weighs_in_the_request() {
        let mut r = req(&[1.0]);
        r.keywords = Some("shoes".into());
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(0.25);
        let s = search(Flavor::OpenSearch, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "query": {
    "hybrid": {
      "queries": [
        {
          "multi_match": {
            "query": "shoes",
            "lenient": true
          }
        },
        {
          "knn": {
            "embedding": {
              "vector": [1],
              "k": 5
            }
          }
        }
      ]
    }
  },
  "search_pipeline": {
    "phase_results_processors": [
      {
        "normalization-processor": {
          "normalization": {
            "technique": "min_max"
          },
          "combination": {
            "technique": "arithmetic_mean",
            "parameters": {
              "weights": [0.75,0.25]
            }
          }
        }
      }
    ]
  }
}"#
        );
        // By rank (2.19+).
        r.fusion = Some(Fusion::Rrf);
        let s = search(Flavor::OpenSearch, &target(), &r).unwrap();
        assert!(
            s.text.ends_with(
                r#"  "search_pipeline": {
    "phase_results_processors": [
      {
        "score-ranker-processor": {
          "combination": {
            "technique": "rrf"
          }
        }
      }
    ]
  }
}"#
            ),
            "{}",
            s.text
        );
    }

    #[test]
    fn open_distro_has_neither_filters_nor_keywords() {
        let s = search(Flavor::OpenDistro, &target(), &req(&[1.0])).unwrap();
        assert!(
            s.text.contains("\"knn\": {\n      \"embedding\""),
            "{}",
            s.text
        );
        let mut r = req(&[1.0]);
        r.filters = only_b();
        assert!(search(Flavor::OpenDistro, &target(), &r).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("x".into());
        assert!(search(Flavor::OpenDistro, &target(), &r).is_err());
    }

    #[test]
    fn what_no_flavor_does_is_refused() {
        for flavor in [Flavor::Elastic, Flavor::OpenSearch, Flavor::OpenDistro] {
            let spec = spec(flavor);
            assert!(!spec.sparse && !spec.server_text && spec.metrics.is_empty());
            assert_eq!(spec.max_k, MAX_K);
            let mut r = req(&[1.0]);
            r.metric = Some("cosine".into());
            assert!(search(flavor, &target(), &r).is_err());
            let mut r = req(&[1.0]);
            r.k = MAX_K + 1;
            assert!(search(flavor, &target(), &r).is_err());
            let mut r = req(&[1.0]);
            r.query = VectorQuery::Sparse {
                indices: vec![1],
                values: vec![1.0],
                dims: None,
            };
            assert!(search(flavor, &target(), &r).is_err());
        }
        // Names that aren't plain are escaped in the path.
        let mut t = target();
        t.name = "a b".into();
        let s = search(Flavor::Elastic, &t, &req(&[1.0])).unwrap();
        assert!(s.text.starts_with("POST /a%20b/_search\n"));
        // The most candidates the server takes, never fewer than k.
        assert_eq!(candidates(5), 100);
        assert_eq!(candidates(2_000), MAX_K);
        assert_eq!(candidates(MAX_K), MAX_K);
    }

    #[test]
    fn bit_query_vectors_are_packed_by_the_mapping() {
        let fields = vec![
            (
                "bits".to_string(),
                VecType::new("dense_vector", Some(16), Elem::Bit),
            ),
            (
                "f".to_string(),
                VecType::new("dense_vector", Some(16), Elem::Float),
            ),
        ];
        let ones = "[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1]";
        let mut es = J::parse(&format!(
            r#"{{"knn":{{"field":"bits","query_vector":{ones}}},"retriever":{{"rrf":{{"retrievers":[{{"knn":{{"field":"f","query_vector":{ones}}}}}]}}}}}}"#
        ))
        .unwrap();
        assert!(pack_query_bits(&mut es, &fields));
        assert_eq!(
            es.compact(),
            format!(
                r#"{{"knn":{{"field":"bits","query_vector":[-128,1]}},"retriever":{{"rrf":{{"retrievers":[{{"knn":{{"field":"f","query_vector":{ones}}}}}]}}}}}}"#
            )
        );
        let mut os = J::parse(&format!(
            r#"{{"query":{{"hybrid":{{"queries":[{{"knn":{{"bits":{{"vector":{ones},"k":1}}}}}}]}}}}}}"#
        ))
        .unwrap();
        assert!(pack_query_bits(&mut os, &fields));
        assert!(os.compact().contains(r#""vector":[-128,1]"#));
        // Already packed: as it is.
        assert!(!pack_query_bits(&mut os, &fields));
    }
}
