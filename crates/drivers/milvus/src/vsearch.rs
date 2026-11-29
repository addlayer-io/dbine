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
//!   `browse`); on a hybrid search, in each of its searches.
//! - **Hybrid:** `POST /v2/vectordb/entities/hybrid_search` with two
//!   searches, the vector's and the keywords' (as text, in the sparse field
//!   a BM25 function fills, [`VectorSearch::keywords_column`]), each of
//!   twice `k`, reranked by `rrf` (`k` 60, which Milvus 2.4 and 2.5 ask
//!   for) or `weighted` (`[alpha, 1 - alpha]` with `norm_score`: Milvus 2.6
//!   adds the raw scores without it, and a similarity and BM25 don't
//!   compare raw). The fused `distance` is higher-is-closer and no
//!   similarity, so a threshold is refused there.
//! - **Versions:** BM25 (text into a sparse field, keywords) since Milvus
//!   2.5, a text embedding function (text into a dense field) since 2.6
//!   ([`VectorSearch::server_version`]; unknown: the current forms).

use crate::{MAX_WINDOW, PREFIX};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, Fusion, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Milvus's full-text metric, for a BM25 function's sparse field.
const BM25: &str = "bm25";

/// The column type of a sparse field (`collection::type_text`).
const SPARSE_TYPE: &str = "SparseFloatVector";

/// The first version of each form.
const FULL_TEXT: [u32; 3] = [2, 5, 0];
const TEXT_EMBEDDING: [u32; 3] = [2, 6, 0];

/// RRFRanker's constant, Milvus's default.
const RRF_K: u32 = 60;

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        sparse: true,
        server_text: true,
        fusions: vec![Fusion::Rrf, Fusion::Weighted],
        keyword_field: true,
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
    }
}

fn num(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return J::Num((x as i64).into());
    }
    serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
}

/// A request body with one key per line, each value compact (a vector
/// stays on its line); a hybrid search's `search` list with one search per
/// line.
fn layout(body: &Obj) -> String {
    let lines: Vec<String> = body
        .iter()
        .map(|(k, v)| {
            let key = J::Str(k.clone()).compact();
            match v {
                J::Arr(items) if k == "search" && !items.is_empty() => {
                    let items: Vec<String> = items
                        .iter()
                        .map(|i| format!("    {}", i.compact()))
                        .collect();
                    format!("  {key}: [\n{}\n  ]", items.join(",\n"))
                }
                _ => format!("  {key}: {}", v.compact()),
            }
        })
        .collect();
    format!("{{\n{}\n}}", lines.join(",\n"))
}

/// A server version's numbers (`Milvus 2.6.27` → `[2, 6, 27]`), read
/// leniently: the first run of digits and dots, missing parts 0. `None`:
/// no number in it.
pub fn version_numbers(text: &str) -> Option<[u32; 3]> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let mut out = [0; 3];
    let run = text[start..]
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .next()?;
    for (slot, part) in out.iter_mut().zip(run.split('.').filter(|p| !p.is_empty())) {
        *slot = part.parse().ok()?;
    }
    Some(out)
}

/// Refused with what needs `floor` when the server is older; an unknown
/// version passes (the server answers).
fn needs(req: &VectorSearch, floor: [u32; 3], what: &str) -> Result<()> {
    let Some(text) = req.server_version.as_deref() else {
        return Ok(());
    };
    match version_numbers(text) {
        Some(v) if v < floor => Err(Error::Unsupported(format!(
            "{what}: hace falta Milvus {}.{} o posterior (el servidor es {})",
            floor[0],
            floor[1],
            text.trim()
        ))),
        _ => Ok(()),
    }
}

/// The declared type of `column`, from the request's columns.
fn type_of<'a>(req: &'a VectorSearch, column: &str) -> Option<&'a str> {
    let at = req.columns.iter().position(|c| c == column)?;
    req.column_types.get(at).map(String::as_str)
}

/// Whether the searched column is sparse: the request's column type, else
/// its declared type; `None`: unknown.
fn sparse_column(req: &VectorSearch) -> Option<bool> {
    req.column_type
        .as_ref()
        .map(|m| m.sparse)
        .or_else(|| type_of(req, &req.column).map(|t| t == SPARSE_TYPE))
}

/// The keywords' search: their text in the BM25 function's sparse field.
fn keywords_search(req: &VectorSearch, words: &str) -> Result<Obj> {
    let Some(column) = req
        .keywords_column
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    else {
        return Err(Error::Query(
            "elegí dónde buscar las palabras clave: el campo disperso que llena una función BM25"
                .into(),
        ));
    };
    match type_of(req, column) {
        // Without its type, the server says whether a BM25 function fills it.
        None | Some(SPARSE_TYPE) => {}
        Some(t) if t.starts_with("VarChar") => {
            return Err(Error::Unsupported(format!(
                "Milvus busca las palabras clave con BM25 en el campo disperso que una función BM25 llena desde el texto, no en el texto mismo: elegí ese campo en lugar de «{column}»"
            )))
        }
        Some(t) => {
            return Err(Error::Unsupported(format!(
                "Milvus busca las palabras clave en el campo disperso de una función BM25: «{column}» es {t}"
            )))
        }
    }
    needs(req, FULL_TEXT, "las palabras clave (BM25)")?;
    Ok(vec![
        ("data".into(), J::Arr(vec![J::Str(words.to_string())])),
        ("annsField".into(), J::Str(column.to_string())),
    ])
}

/// The rerank of a hybrid search.
fn rerank(req: &VectorSearch) -> J {
    let (strategy, params) = match req.fusion.unwrap_or(Fusion::Rrf) {
        Fusion::Rrf => ("rrf", vec![("k".to_string(), J::Num(RRF_K.into()))]),
        Fusion::Weighted => {
            let a = req.alpha.unwrap_or(0.5);
            (
                "weighted",
                vec![
                    ("weights".to_string(), J::Arr(vec![num(a), num(1.0 - a)])),
                    ("norm_score".to_string(), J::Bool(true)),
                ],
            )
        }
    };
    J::Obj(vec![
        ("strategy".into(), J::Str(strategy.into())),
        ("params".into(), J::Obj(params)),
    ])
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
        VectorQuery::Text { text } => {
            // BM25 into a sparse field; a text embedding function into a
            // dense one.
            match sparse_column(req) {
                Some(false) => needs(
                    req,
                    TEXT_EMBEDDING,
                    "el texto en un campo denso (una función de embeddings)",
                )?,
                _ => needs(req, FULL_TEXT, "el texto en un campo disperso (BM25)")?,
            }
            J::Str(text.clone())
        }
    };
    let filter = if req.filters.is_empty() {
        None
    } else {
        let filtered = crate::browse::filtered_browse(
            &format!("POST {PREFIX}/entities/search\n{{}}"),
            &req.filters,
        )?;
        filtered
            .split_once('\n')
            .and_then(|(_, b)| J::parse(b).ok())
            .and_then(|b| b.get("filter").cloned())
    };
    if let Some(words) = req.keywords() {
        return hybrid(target, req, data, words, filter);
    }
    let mut body: Obj = vec![
        ("collectionName".into(), J::Str(target.name.clone())),
        ("data".into(), J::Arr(vec![data])),
        ("annsField".into(), J::Str(req.column.clone())),
        ("limit".into(), J::Num(req.k.into())),
    ];
    if let Some(f) = filter {
        body.push(("filter".into(), f));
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

/// The hybrid search: the vector's search (`data`) and the keywords',
/// reranked.
fn hybrid(
    target: &ObjectRef,
    req: &VectorSearch,
    data: J,
    words: &str,
    filter: Option<J>,
) -> Result<VectorSearchScript> {
    if req.threshold.is_some() {
        return Err(Error::Unsupported(
            "Milvus no aplica un umbral a la búsqueda híbrida (su puntaje es el del reranking, no una distancia): buscá sin palabras clave para usar un umbral".into(),
        ));
    }
    let each = J::Num(req.k.saturating_mul(2).min(MAX_WINDOW).into());
    let mut vector: Obj = vec![
        ("data".into(), J::Arr(vec![data])),
        ("annsField".into(), J::Str(req.column.clone())),
        ("limit".into(), each.clone()),
    ];
    let mut keywords = keywords_search(req, words)?;
    keywords.push(("limit".into(), each));
    if let Some(f) = filter {
        vector.push(("filter".into(), f.clone()));
        keywords.push(("filter".into(), f));
    }
    if let Some(m) = &req.metric {
        vector.push((
            "params".into(),
            J::Obj(vec![(
                "metric_type".into(),
                J::Str(crate::ddl::metric_type(m)),
            )]),
        ));
    }
    let body: Obj = vec![
        ("collectionName".into(), J::Str(target.name.clone())),
        (
            "search".into(),
            J::Arr(vec![J::Obj(vector), J::Obj(keywords)]),
        ),
        ("rerank".into(), rerank(req)),
        ("limit".into(), J::Num(req.k.into())),
        ("outputFields".into(), J::Arr(vec![J::Str("*".into())])),
        ("consistencyLevel".into(), J::Str("Strong".into())),
    ];
    Ok(VectorSearchScript {
        text: format!("POST {PREFIX}/entities/hybrid_search\n{}", layout(&body)),
        score_column: "distance".into(),
        higher_is_closer: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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

    /// A hybrid search near `[1, 0]` for "red shoes" in `keywords_column`,
    /// the table's columns typed by `types`.
    fn hybrid(keywords_column: &str, types: &[(&str, &str)]) -> VectorSearch {
        let mut r = req("emb", dense(&[1.0, 0.0]));
        r.keywords = Some(" red shoes ".into());
        r.keywords_column = Some(keywords_column.into());
        r.columns = types.iter().map(|(c, _)| c.to_string()).collect();
        r.column_types = types.iter().map(|(_, t)| t.to_string()).collect();
        r
    }

    #[test]
    fn keywords_are_a_bm25_search_reranked_with_the_vectors() {
        let mut r = hybrid(
            "bm",
            &[
                ("id", "Int64"),
                ("emb", "FloatVector(2)"),
                ("bm", "SparseFloatVector"),
            ],
        );
        r.metric = Some("cosine".into());
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            "POST /v2/vectordb/entities/hybrid_search\n{\n  \"collectionName\": \"docs\",\n  \"search\": [\n    {\"data\":[[1,0]],\"annsField\":\"emb\",\"limit\":10,\"filter\":\"cat == \\\"b\\\"\",\"params\":{\"metric_type\":\"COSINE\"}},\n    {\"data\":[\"red shoes\"],\"annsField\":\"bm\",\"limit\":10,\"filter\":\"cat == \\\"b\\\"\"}\n  ],\n  \"rerank\": {\"strategy\":\"rrf\",\"params\":{\"k\":60}},\n  \"limit\": 5,\n  \"outputFields\": [\"*\"],\n  \"consistencyLevel\": \"Strong\"\n}"
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("distance", true)
        );
        let (_, body) = s.text.split_once('\n').unwrap();
        assert!(J::parse(body).is_ok());
        // Weighted: alpha the vector's weight, the scores normalized.
        let mut r = hybrid("bm", &[]);
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(0.25);
        let s = search(&target(), &r).unwrap();
        assert!(
            s.text.contains(
                "\"rerank\": {\"strategy\":\"weighted\",\"params\":{\"weights\":[0.25,0.75],\"norm_score\":true}}"
            ),
            "{}",
            s.text
        );
        // A distance metric on the vector's side: the fusion still ranks
        // higher first.
        let mut r = hybrid("bm", &[]);
        r.metric = Some("l2".into());
        assert!(search(&target(), &r).unwrap().higher_is_closer);
        // The sub-searches stay within Milvus's window.
        let mut r = hybrid("bm", &[]);
        r.k = MAX_WINDOW;
        assert!(search(&target(), &r)
            .unwrap()
            .text
            .contains(&format!("\"limit\":{MAX_WINDOW}")));
    }

    #[test]
    fn a_server_too_old_for_the_form_is_refused_with_the_version() {
        let at = |v: &str, mut r: VectorSearch| {
            r.server_version = Some(v.into());
            search(&target(), &r)
        };
        assert_eq!(version_numbers("Milvus 2.6.27"), Some([2, 6, 27]));
        assert_eq!(
            version_numbers("Milvus 3.0-20261127-8847de5afda"),
            Some([3, 0, 0])
        );
        assert_eq!(version_numbers("Milvus"), None);
        // Keywords and text into a sparse field: BM25, 2.5.
        let kw = hybrid("bm", &[("bm", "SparseFloatVector")]);
        let e = at("Milvus 2.4.17", kw.clone()).unwrap_err().to_string();
        assert!(e.contains("hace falta Milvus 2.5 o posterior"), "{e}");
        assert!(e.contains("Milvus 2.4.17"), "{e}");
        at("Milvus 2.5.0", kw.clone()).unwrap();
        at("Milvus", kw).unwrap();
        let text = |column: &str, ty: &str| {
            let mut r = req(column, VectorQuery::Text { text: "red".into() });
            r.columns = vec![column.into()];
            r.column_types = vec![ty.into()];
            r
        };
        assert!(at("Milvus 2.4.17", text("bm", "SparseFloatVector")).is_err());
        at("Milvus 2.5.14", text("bm", "SparseFloatVector")).unwrap();
        // Text into a dense field: a text embedding function, 2.6.
        let e = at("Milvus 2.5.14", text("emb", "FloatVector(3)"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("hace falta Milvus 2.6 o posterior"), "{e}");
        at("Milvus 2.6.0", text("emb", "FloatVector(3)")).unwrap();
        // The column type the request carries wins.
        let mut r = text("emb", "SparseFloatVector");
        r.column_type = Some(dbine_driver::VectorMeta {
            dims: Some(3),
            element: dbine_driver::VectorElement::F32,
            sparse: false,
        });
        assert!(at("Milvus 2.5.14", r).is_err());
    }

    #[test]
    fn what_milvus_cant_do_here_is_refused() {
        // Keywords without the field they search.
        let mut r = req("emb", dense(&[1.0]));
        r.keywords = Some("red".into());
        assert!(matches!(search(&target(), &r), Err(Error::Query(_))));
        // The text itself, a dense field: the BM25 function's output only.
        for (column, ty) in [("body", "VarChar(200)"), ("emb2", "FloatVector(3)")] {
            let e = search(&target(), &hybrid(column, &[(column, ty)]))
                .unwrap_err()
                .to_string();
            assert!(e.contains(column), "{e}");
        }
        // A threshold on the reranked score.
        let mut r = hybrid("bm", &[]);
        r.threshold = Some(0.5);
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req("emb", dense(&[1.0]));
        r.metric = Some("l1".into());
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req("emb", dense(&[1.0]));
        r.k = MAX_WINDOW + 1;
        assert!(search(&target(), &r).is_err());
    }
}
