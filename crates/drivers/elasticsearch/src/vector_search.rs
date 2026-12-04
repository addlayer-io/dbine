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
//!   an Enterprise or trial license; a basic one answers 403; 8.8–8.13 take
//!   the search's `rank: {rrf}` instead, with the same license), or the
//!   `knn` beside a `multi_match` query, each scaled by its `boost` and
//!   their scores added (weighted: BM25 scores aren't normalized). From
//!   9.2 the search asks for the vectors in `_source`
//!   (`exclude_vectors: false`, which older servers refuse), so a hit can
//!   be searched from in turn.
//! - **Elasticsearch 8.0–8.3**: no `knn` section, only the `_knn_search`
//!   endpoint (filters from 8.2), which takes neither a threshold nor a
//!   query; those, and filters on 8.0–8.1, make it the exact search
//!   below. No fusion by rank before 8.8.
//! - **Elasticsearch 7.3–7.17**: no k-NN search: an exact one, a
//!   `script_score` query whose script scores each document with
//!   `cosineSimilarity` (`doc['f']` before 7.6, the field's name from 7.6)
//!   the way the k-NN search scores (`(1 + cos) / 2`; 8.0–8.3 the field's
//!   similarity), over the documents that have the vector and pass the
//!   filters; keywords add their BM25 score to it with the weights. 7.0–7.2
//!   have no vector functions.
//! - **OpenSearch**: the k-NN plugin's `knn` query, filters in its
//!   `filter` (the Lucene engine from 2.4, Faiss from 2.9; NMSLIB refuses
//!   filters). Keywords: a `hybrid` query whose results the search
//!   pipeline sent with the request fuses: by rank
//!   (`score-ranker-processor`, 2.19+), or normalized (min-max) and
//!   averaged with the weights (`normalization-processor`, 2.10+).
//! - **Open Distro**: the `knn` query, without filters (its k-NN plugin
//!   has none) or keywords.
//!
//! The request carries the server's version as the session reported it
//! (`Elasticsearch 8.15.3`, `OpenSearch 2.17.1`): an older server gets the
//! form it takes, or the reason it can't with the version needed; an
//! unknown version, the newest form. The version's name also says the
//! flavor (an Elasticsearch connection to an OpenSearch server).
//!
//! The field's mapping fixes the similarity, so a query names none. A bit
//! (binary) vector given one 0 or 1 per dimension is packed by the session
//! when it runs the request (see [`pack_query_bits`]).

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

/// The server the request names ([`VectorSearch::server_version`]): its
/// flavor (the driver's when the version doesn't name one) and its version
/// text, `None` when unknown or without a number.
fn server_of(driver: Flavor, req: &VectorSearch) -> (Flavor, Option<&str>) {
    let Some(text) = req
        .server_version
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return (driver, None);
    };
    let lower = text.to_ascii_lowercase();
    // "Open Distro for Elasticsearch (Elasticsearch 7.10.2)" names both.
    let flavor = if lower.contains("opensearch") {
        Flavor::OpenSearch
    } else if lower.contains("open distro") || lower.contains("opendistro") {
        Flavor::OpenDistro
    } else if lower.contains("elasticsearch") {
        Flavor::Elastic
    } else {
        driver
    };
    let known = !dbine_driver::functions::version_numbers(text).is_empty();
    (flavor, known.then_some(text))
}

/// "hace falta <server> <min> o posterior para <what>".
fn needs(server: &str, min: &str, what: &str) -> Error {
    Error::Unsupported(format!("hace falta {server} {min} o posterior para {what}"))
}

/// A name in a Painless string literal.
fn painless_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// The exact search of Elasticsearch 7.3–8.3 (see the module): a
/// `script_score` over the documents with the vector that pass the
/// filters, scored as the k-NN search would (`(1 + cos) / 2`, `1 / (1 +
/// d²)` for `l2_norm`, `(1 + dot) / 2` for `dot_product`), plus the
/// keywords' BM25 score with the weights.
fn script_score(
    req: &VectorSearch,
    vector: J,
    clauses: Option<&J>,
    keywords: Option<&str>,
    doc_access: bool,
) -> Obj {
    use dbine_driver::vector::metric;
    let field = painless_str(&req.column);
    let field = if doc_access {
        format!("doc[{field}]")
    } else {
        field
    };
    let similarity = match req.effective_metric() {
        Some(metric::L2) => {
            format!("1 / (1 + Math.pow(l2norm(params.query_vector, {field}), 2))")
        }
        Some(metric::IP) => format!("(1 + dotProduct(params.query_vector, {field})) / 2"),
        _ => format!("(cosineSimilarity(params.query_vector, {field}) + 1.0) / 2.0"),
    };
    // Documents without the vector make the vector functions fail.
    let mut filter = vec![obj([(
        "exists",
        obj([("field", J::Str(req.column.clone()))]),
    )])];
    if let Some(J::Arr(c)) = clauses {
        filter.extend(c.iter().cloned());
    }
    let mut b: Obj = Vec::new();
    if let Some(kw) = keywords {
        // Optional beside the filter: documents without the words score 0.
        b.push((
            "should".into(),
            J::Arr(vec![obj([(
                "multi_match",
                obj([
                    ("query", J::Str(kw.to_string())),
                    ("lenient", J::Bool(true)),
                ]),
            )])]),
        ));
    }
    b.push(("filter".into(), J::Arr(filter)));
    let mut params: Obj = vec![("query_vector".into(), vector)];
    let source = match keywords {
        None => similarity,
        Some(_) => {
            let a = (req.alpha.unwrap_or(0.5) * 1e6).round() / 1e6;
            params.push(("keywords_weight".into(), float(1.0 - a)));
            params.push(("vector_weight".into(), float(a)));
            format!("params.keywords_weight * _score + params.vector_weight * {similarity}")
        }
    };
    vec![(
        "query".into(),
        obj([(
            "script_score",
            obj([
                ("query", obj([("bool", J::Obj(b))])),
                (
                    "script",
                    obj([("source", J::Str(source)), ("params", J::Obj(params))]),
                ),
            ]),
        )]),
    )]
}

/// The search as a console request.
pub(crate) fn search(
    driver: Flavor,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Result<VectorSearchScript> {
    use dbine_driver::functions::version_at_least;
    let (flavor, version) = server_of(driver, req);
    // The server's version is known and older than `min`.
    let below = |min: &str| version.is_some_and(|v| !version_at_least(v, min));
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
    // One index: a name that would read others (`remote:index`) is refused.
    let path = ddl::index_path(&target.name)?;
    let fusion = req.fusion.unwrap_or(Fusion::Rrf);
    match flavor {
        Flavor::Elastic => {
            const ES: &str = "Elasticsearch";
            if below("7.3") {
                return Err(needs(
                    ES,
                    "7.3",
                    "la búsqueda vectorial (sus funciones vectoriales)",
                ));
            }
            if keywords.is_some() && fusion == Fusion::Rrf && below("8.8") {
                return Err(needs(
                    ES,
                    "8.8",
                    "combinar palabras clave por posición (RRF)",
                ));
            }
            let mut knn: Obj = vec![
                ("field".into(), J::Str(req.column.clone())),
                ("query_vector".into(), vector.clone()),
                ("k".into(), int(k)),
                ("num_candidates".into(), int(candidates(k))),
            ];
            if below("8.4") {
                let exact = below("8.0")
                    || req.threshold.is_some()
                    || keywords.is_some()
                    || (filter.is_some() && below("8.2"));
                if !exact {
                    // The k-NN search API: its hits are a search's.
                    let mut b: Obj = vec![("knn".into(), J::Obj(knn))];
                    if let Some(f) = &filter {
                        b.push(("filter".into(), f.clone()));
                    }
                    let mut text = format!("GET /{path}/_knn_search\n");
                    layout(&J::Obj(b), 0, &mut text);
                    return Ok(VectorSearchScript {
                        text,
                        score_column: "_score".into(),
                        higher_is_closer: true,
                    });
                }
                body.extend(script_score(
                    req,
                    vector,
                    clauses.as_ref(),
                    keywords,
                    below("7.6"),
                ));
                let mut text = format!("POST /{path}/_search\n");
                layout(&J::Obj(body), 0, &mut text);
                return Ok(VectorSearchScript {
                    text,
                    score_column: "_score".into(),
                    higher_is_closer: true,
                });
            }
            if version.is_some() && !below("9.2") {
                body.push(("_source".into(), obj([("exclude_vectors", J::Bool(false))])));
            }
            if let Some(f) = &filter {
                knn.push(("filter".into(), f.clone()));
            }
            match (keywords, fusion) {
                (None, _) => body.push(("knn".into(), J::Obj(knn))),
                (Some(kw), Fusion::Rrf) if below("8.14") => {
                    // The search's `rank` (8.8–8.13), whose window takes
                    // 100 hits unless asked for more.
                    body.push(("query".into(), keyword_query(kw, clauses.as_ref(), None)));
                    body.push(("knn".into(), J::Obj(knn)));
                    let rrf = if k > 100 {
                        obj([("window_size", int(k))])
                    } else {
                        J::Obj(Vec::new())
                    };
                    body.push(("rank".into(), obj([("rrf", rrf)])));
                }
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
            const OS: &str = "OpenSearch";
            if flavor == Flavor::OpenSearch {
                if filter.is_some() && below("2.4") {
                    return Err(needs(
                        OS,
                        "2.4",
                        "filtrar mientras busca (con el motor Lucene; Faiss desde 2.9)",
                    ));
                }
                if keywords.is_some() && below("2.10") {
                    return Err(needs(
                        OS,
                        "2.10",
                        "combinar palabras clave con la búsqueda vectorial (la consulta hybrid)",
                    ));
                }
                if keywords.is_some() && fusion == Fusion::Rrf && below("2.19") {
                    return Err(needs(
                        OS,
                        "2.19",
                        "combinar palabras clave por posición (RRF)",
                    ));
                }
            }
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
                    let processor = match fusion {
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
    let mut text = format!("POST /{path}/_search\n");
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
    fn an_index_name_that_reaches_further_is_refused() {
        // `remote:index` would search another cluster; `a,b` two indices.
        for name in ["other:secret", "a,b", "*", "_all"] {
            let t = ObjectRef {
                name: name.into(),
                ..target()
            };
            for flavor in [Flavor::Elastic, Flavor::OpenSearch] {
                assert!(
                    matches!(search(flavor, &t, &req(&[1.0])), Err(Error::Query(_))),
                    "{name}"
                );
            }
        }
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
        // Names that aren't plain are escaped in the path (a space, which
        // no index name has, is refused).
        let mut t = target();
        t.name = "a;ñ".into();
        let s = search(Flavor::Elastic, &t, &req(&[1.0])).unwrap();
        assert!(
            s.text.starts_with("POST /a%3B%C3%B1/_search\n"),
            "{}",
            s.text
        );
        t.name = "a b".into();
        assert!(search(Flavor::Elastic, &t, &req(&[1.0])).is_err());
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

    fn at(version: &str, mut r: VectorSearch) -> VectorSearch {
        r.server_version = Some(version.into());
        r
    }

    fn refusal(flavor: Flavor, r: &VectorSearch) -> String {
        match search(flavor, &target(), r) {
            Err(Error::Unsupported(m)) => m,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_version_names_the_flavor_and_its_number() {
        let r = |v: Option<&str>| {
            let mut r = req(&[1.0]);
            r.server_version = v.map(Into::into);
            r
        };
        let es = r(Some("Elasticsearch 8.15.3"));
        assert_eq!(
            server_of(Flavor::OpenSearch, &es),
            (Flavor::Elastic, Some("Elasticsearch 8.15.3"))
        );
        let os = r(Some("OpenSearch 2.17.1"));
        assert_eq!(
            server_of(Flavor::Elastic, &os),
            (Flavor::OpenSearch, Some("OpenSearch 2.17.1"))
        );
        let od = r(Some("Open Distro for Elasticsearch (Elasticsearch 7.10.2)"));
        assert_eq!(server_of(Flavor::Elastic, &od).0, Flavor::OpenDistro);
        // No number, no version: the newest form.
        assert_eq!(
            server_of(Flavor::Elastic, &r(Some("Elasticsearch "))),
            (Flavor::Elastic, None)
        );
        assert_eq!(
            server_of(Flavor::OpenSearch, &r(None)),
            (Flavor::OpenSearch, None)
        );
        // An Elasticsearch connection to OpenSearch writes OpenSearch's query.
        let s = search(
            Flavor::Elastic,
            &target(),
            &at("OpenSearch 2.19.0", req(&[1.0])),
        )
        .unwrap();
        assert!(
            s.text.contains("\"knn\": {\n      \"embedding\""),
            "{}",
            s.text
        );
    }

    #[test]
    fn elasticsearch_7_scores_with_a_script_over_the_filtered_documents() {
        let mut r = at("Elasticsearch 7.17.9", req(&[1.0, 0.5]));
        r.filters = only_b();
        r.threshold = Some(0.9);
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "min_score": 0.9,
  "query": {
    "script_score": {
      "query": {
        "bool": {
          "filter": [
            {
              "exists": {
                "field": "embedding"
              }
            },
            {
              "match_phrase": {
                "cat": "b"
              }
            }
          ]
        }
      },
      "script": {
        "source": "(cosineSimilarity(params.query_vector, 'embedding') + 1.0) / 2.0",
        "params": {
          "query_vector": [1,0.5]
        }
      }
    }
  }
}"#
        );
        assert_eq!(s.score_column, "_score");
        assert!(s.higher_is_closer);
        // Before 7.6 the function takes the doc value, not the name.
        let mut r = at("Elasticsearch 7.5.2", req(&[1.0]));
        r.column = "it's".into();
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert!(
            s.text.contains(
                r#""source": "(cosineSimilarity(params.query_vector, doc['it\\'s']) + 1.0) / 2.0""#
            ),
            "{}",
            s.text
        );
        // 7.0–7.2 have no vector functions.
        let m = refusal(Flavor::Elastic, &at("Elasticsearch 7.2.1", req(&[1.0])));
        assert!(m.contains("Elasticsearch 7.3 o posterior"), "{m}");
    }

    #[test]
    fn elasticsearch_7_adds_the_keywords_score_with_the_weights() {
        let mut r = at("Elasticsearch 7.17.0", req(&[1.0]));
        r.keywords = Some("shoes".into());
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(0.7);
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "query": {
    "script_score": {
      "query": {
        "bool": {
          "should": [
            {
              "multi_match": {
                "query": "shoes",
                "lenient": true
              }
            }
          ],
          "filter": [
            {
              "exists": {
                "field": "embedding"
              }
            }
          ]
        }
      },
      "script": {
        "source": "params.keywords_weight * _score + params.vector_weight * (cosineSimilarity(params.query_vector, 'embedding') + 1.0) / 2.0",
        "params": {
          "query_vector": [1],
          "keywords_weight": 0.3,
          "vector_weight": 0.7
        }
      }
    }
  }
}"#
        );
        // By rank: 8.8.
        r.fusion = Some(Fusion::Rrf);
        let m = refusal(Flavor::Elastic, &r);
        assert_eq!(
            m,
            "hace falta Elasticsearch 8.8 o posterior para combinar palabras clave por posición (RRF)"
        );
    }

    #[test]
    fn elasticsearch_8_0_to_8_3_uses_the_knn_search_api_or_the_exact_search() {
        let mut r = at("Elasticsearch 8.3.3", req(&[1.0, 0.0]));
        r.filters = only_b();
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"GET /items/_knn_search
{
  "knn": {
    "field": "embedding",
    "query_vector": [1,0],
    "k": 5,
    "num_candidates": 100
  },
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
}"#
        );
        assert_eq!(s.score_column, "_score");
        assert!(s.higher_is_closer);
        // The API takes filters from 8.2: on 8.1, the exact search.
        let s = search(
            Flavor::Elastic,
            &target(),
            &at("Elasticsearch 8.1.3", r.clone()),
        )
        .unwrap();
        assert!(s.text.starts_with("POST /items/_search\n"), "{}", s.text);
        assert!(s.text.contains("\"script_score\""), "{}", s.text);
        // Without filters, the API on 8.0 too.
        let s = search(
            Flavor::Elastic,
            &target(),
            &at("Elasticsearch 8.0.1", req(&[1.0])),
        )
        .unwrap();
        assert!(s.text.starts_with("GET /items/_knn_search\n"), "{}", s.text);
        // A threshold or keywords: the exact search, scored by the field's
        // similarity.
        let mut r = at("Elasticsearch 8.3.3", req(&[1.0]));
        r.threshold = Some(0.5);
        r.index = Some(dbine_driver::SearchIndex {
            metric: Some("l2".into()),
            ..Default::default()
        });
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert!(
            s.text.contains(
                r#""source": "1 / (1 + Math.pow(l2norm(params.query_vector, 'embedding'), 2))""#
            ) && s.text.contains("\"min_score\": 0.5"),
            "{}",
            s.text
        );
        r.index.as_mut().unwrap().metric = Some("ip".into());
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert!(
            s.text
                .contains(r#""source": "(1 + dotProduct(params.query_vector, 'embedding')) / 2""#),
            "{}",
            s.text
        );
        let mut r = at("Elasticsearch 8.2.0", req(&[1.0]));
        r.keywords = Some("shoes".into());
        r.fusion = Some(Fusion::Weighted);
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert!(
            s.text.contains("params.keywords_weight * _score"),
            "{}",
            s.text
        );
        r.fusion = Some(Fusion::Rrf);
        assert!(refusal(Flavor::Elastic, &r).contains("8.8"));
    }

    #[test]
    fn elasticsearch_8_8_to_8_13_fuses_by_rank_in_the_searchs_rank() {
        let mut r = at("Elasticsearch 8.11.4", req(&[1.0, 0.0]));
        r.keywords = Some("red shoes".into());
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /items/_search
{
  "size": 5,
  "query": {
    "multi_match": {
      "query": "red shoes",
      "lenient": true
    }
  },
  "knn": {
    "field": "embedding",
    "query_vector": [1,0],
    "k": 5,
    "num_candidates": 100
  },
  "rank": {
    "rrf": {}
  }
}"#
        );
        // More hits than the window's default 100: a window as large.
        r.k = 200;
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert!(
            s.text.ends_with(
                "\"rank\": {\n    \"rrf\": {\n      \"window_size\": 200\n    }\n  }\n}"
            ),
            "{}",
            s.text
        );
        // 8.4–8.7: the knn section and the weighted fusion, not by rank.
        let mut r = at("Elasticsearch 8.7.1", req(&[1.0]));
        r.keywords = Some("shoes".into());
        assert!(refusal(Flavor::Elastic, &r).contains("8.8"));
        r.fusion = Some(Fusion::Weighted);
        let s = search(Flavor::Elastic, &target(), &r).unwrap();
        assert!(
            s.text.contains("\"knn\": {") && s.text.contains("\"boost\": 0.5"),
            "{}",
            s.text
        );
        // 8.14 and later (and an unknown version): the rrf retriever.
        r.fusion = Some(Fusion::Rrf);
        for v in ["Elasticsearch 8.14.0", "Elasticsearch"] {
            let s = search(Flavor::Elastic, &target(), &at(v, r.clone())).unwrap();
            assert!(s.text.contains("\"retriever\""), "{v}: {}", s.text);
        }
    }

    #[test]
    fn elasticsearch_9_2_asks_for_the_vectors_in_the_source() {
        let s = search(
            Flavor::Elastic,
            &target(),
            &at("Elasticsearch 9.2.0", req(&[1.0])),
        )
        .unwrap();
        assert!(
            s.text.starts_with(
                "POST /items/_search\n{\n  \"size\": 5,\n  \"_source\": {\n    \"exclude_vectors\": false\n  },\n  \"knn\": {"
            ),
            "{}",
            s.text
        );
        let mut r = at("Elasticsearch 9.5.5", req(&[1.0]));
        r.keywords = Some("x".into());
        assert!(search(Flavor::Elastic, &target(), &r)
            .unwrap()
            .text
            .contains("exclude_vectors"));
        // 8.x refuses the option; an unknown version doesn't get it.
        for v in ["Elasticsearch 9.1.4", "Elasticsearch 8.15.3"] {
            let s = search(Flavor::Elastic, &target(), &at(v, req(&[1.0]))).unwrap();
            assert!(!s.text.contains("_source"), "{v}: {}", s.text);
        }
        let s = search(Flavor::Elastic, &target(), &req(&[1.0])).unwrap();
        assert!(!s.text.contains("_source"), "{}", s.text);
    }

    #[test]
    fn older_opensearch_refuses_with_the_version_it_needs() {
        let mut r = at("OpenSearch 2.3.0", req(&[1.0]));
        r.filters = only_b();
        assert!(refusal(Flavor::OpenSearch, &r).contains("OpenSearch 2.4 o posterior"));
        r.server_version = Some("OpenSearch 2.4.0".into());
        search(Flavor::OpenSearch, &target(), &r).unwrap();
        let mut r = at("OpenSearch 2.9.0", req(&[1.0]));
        r.keywords = Some("shoes".into());
        r.fusion = Some(Fusion::Weighted);
        assert_eq!(
            refusal(Flavor::OpenSearch, &r),
            "hace falta OpenSearch 2.10 o posterior para combinar palabras clave con la búsqueda vectorial (la consulta hybrid)"
        );
        r.server_version = Some("OpenSearch 2.17.1".into());
        search(Flavor::OpenSearch, &target(), &r).unwrap();
        r.fusion = Some(Fusion::Rrf);
        assert_eq!(
            refusal(Flavor::OpenSearch, &r),
            "hace falta OpenSearch 2.19 o posterior para combinar palabras clave por posición (RRF)"
        );
        for v in ["OpenSearch 2.19.0", "OpenSearch 3.10.0", "OpenSearch"] {
            let s = search(Flavor::OpenSearch, &target(), &at(v, r.clone())).unwrap();
            assert!(s.text.contains("score-ranker-processor"), "{v}: {}", s.text);
        }
    }
}
