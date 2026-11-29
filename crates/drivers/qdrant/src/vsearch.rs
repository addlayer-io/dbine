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
//! - **Filters:** the grid's, as the scroll's `filter` (see `browse`). On a
//!   hybrid search Qdrant applies the top-level `filter` to each `prefetch`
//!   too.
//! - **Hybrid:** two `prefetch`es, the vector's and the keywords', fused by
//!   rank (`{"fusion": "rrf"}`); each fetches twice `k`. The keywords
//!   search the column the request names ([`VectorSearch::keywords_column`]):
//!   a sparse vector, with the server's BM25 (`{"text": …, "model":
//!   "qdrant/bm25"}`), or a payload field with a full-text index that
//!   scores (`{"text": …}`, Qdrant 1.20). With `alpha` the ranks weigh
//!   `[alpha, 1 - alpha]` (Qdrant 1.17's weighted RRF). The fused score is
//!   higher-is-closer and no similarity, so a threshold is refused there.
//!   Not offered: a fusion by score. DBSF normalizes each side's scores
//!   and adds them unweighted, and Qdrant documents an alpha-weighted sum
//!   of raw scores as unreliable (cosine and BM25 live on different
//!   scales).
//! - **Versions:** the Query API since Qdrant 1.10, the server's BM25
//!   since 1.15.2, weighted RRF since 1.17, BM25 on a full-text index since
//!   1.20 ([`VectorSearch::server_version`]; unknown: the current forms).

use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The column of the unnamed vector.
const DEFAULT_COLUMN: &str = "vector";

/// Qdrant's BM25, inferred by the server.
const BM25: &str = "qdrant/bm25";

/// The column type of a sparse vector and of a payload field with a
/// full-text index (`collection::columns`).
const SPARSE_TYPE: &str = "sparse_vector";
const TEXT_INDEX_TYPE: &str = "text";

/// The first version of each form.
const QUERY_API: [u32; 3] = [1, 10, 0];
const SERVER_BM25: [u32; 3] = [1, 15, 2];
const WEIGHTED_RRF: [u32; 3] = [1, 17, 0];
const TEXT_INDEX_BM25: [u32; 3] = [1, 20, 0];

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        sparse: true,
        server_text: true,
        fusions: vec![dbine_driver::Fusion::Rrf],
        threshold: true,
        filters: true,
        keyword_field: true,
        ..Default::default()
    }
}

/// A server version's numbers (`Qdrant 1.20.2` → `[1, 20, 2]`), read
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

/// `v` as people write it: without a trailing `.0` patch.
fn shown(v: [u32; 3]) -> String {
    match v {
        [a, b, 0] => format!("{a}.{b}"),
        [a, b, c] => format!("{a}.{b}.{c}"),
    }
}

/// Refused with what needs `floor` when the server is older; an unknown
/// version passes (the server answers).
fn needs(req: &VectorSearch, floor: [u32; 3], what: &str) -> Result<()> {
    let Some(text) = req.server_version.as_deref() else {
        return Ok(());
    };
    match version_numbers(text) {
        Some(v) if v < floor => Err(Error::Unsupported(format!(
            "{what}: hace falta Qdrant {} o posterior (el servidor es {})",
            shown(floor),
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

/// The keywords' `prefetch`: their query and the column it searches.
fn keywords_prefetch(req: &VectorSearch, words: &str) -> Result<(J, String)> {
    let Some(column) = req
        .keywords_column
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    else {
        return Err(Error::Query(
            "elegí dónde buscar las palabras clave: un vector disperso (Qdrant le aplica su BM25) o un campo con índice de texto completo".into(),
        ));
    };
    let text = |model: bool| {
        let mut q = vec![("text".to_string(), J::Str(words.to_string()))];
        if model {
            q.push(("model".into(), J::Str(BM25.into())));
        }
        J::Obj(q)
    };
    // Without the column's type, a sparse vector: Qdrant's BM25 form
    // since 1.15.2 (the server says it when the column is something else).
    match type_of(req, column) {
        None | Some(SPARSE_TYPE) => {
            needs(
                req,
                SERVER_BM25,
                "las palabras clave en un vector disperso, con el BM25 del servidor",
            )?;
            Ok((text(true), column.to_string()))
        }
        Some(TEXT_INDEX_TYPE) => {
            needs(
                req,
                TEXT_INDEX_BM25,
                "las palabras clave en un campo con índice de texto completo",
            )?;
            Ok((text(false), column.to_string()))
        }
        Some(other) => Err(Error::Unsupported(format!(
            "Qdrant busca las palabras clave en un vector disperso (con su BM25) o en un campo con índice de texto completo que puntúa (Qdrant 1.20): «{column}» es {other}"
        ))),
    }
}

/// The fusion of a hybrid search: by rank, with `alpha` the vector's
/// weight.
fn fusion(req: &VectorSearch) -> Result<J> {
    match req.alpha {
        None => Ok(J::Obj(vec![("fusion".into(), J::Str("rrf".into()))])),
        Some(a) => {
            needs(req, WEIGHTED_RRF, "el peso de cada lado (RRF ponderado)")?;
            Ok(J::Obj(vec![(
                "rrf".into(),
                J::Obj(vec![("weights".into(), J::Arr(vec![num(a), num(1.0 - a)]))]),
            )]))
        }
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
/// stays on its line); a `prefetch` list with one search per line.
pub fn layout(body: &Obj) -> String {
    let lines: Vec<String> = body
        .iter()
        .map(|(k, v)| {
            let key = J::Str(k.clone()).compact();
            match v {
                J::Arr(items) if k == "prefetch" && !items.is_empty() => {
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

/// The search's request.
pub fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    needs(
        req,
        QUERY_API,
        "la búsqueda con la Query API (points/query)",
    )?;
    if matches!(req.query, VectorQuery::Text { .. }) && req.column != DEFAULT_COLUMN {
        needs(req, SERVER_BM25, "el texto con el BM25 del servidor")?;
    }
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
    let mut vector: Obj = vec![("query".into(), query)];
    if req.column != DEFAULT_COLUMN {
        vector.push(("using".into(), J::Str(req.column.clone())));
    }
    let hybrid = req.keywords();
    let mut body: Obj = match hybrid {
        None => {
            let mut body = vector;
            body.push(("limit".into(), J::Num(req.k.into())));
            if let Some(t) = req.threshold {
                body.push(("score_threshold".into(), num(t)));
            }
            body
        }
        Some(words) => {
            if req.threshold.is_some() {
                return Err(Error::Unsupported(
                    "Qdrant no aplica un umbral a la búsqueda híbrida (su puntaje es el de la fusión, no una similitud): buscá sin palabras clave para usar un umbral".into(),
                ));
            }
            let (keywords, using) = keywords_prefetch(req, words)?;
            let fused = fusion(req)?;
            let each = J::Num(req.k.saturating_mul(2).into());
            vector.push(("limit".into(), each.clone()));
            let keywords: Obj = vec![
                ("query".into(), keywords),
                ("using".into(), J::Str(using)),
                ("limit".into(), each),
            ];
            vec![
                (
                    "prefetch".into(),
                    J::Arr(vec![J::Obj(vector), J::Obj(keywords)]),
                ),
                ("query".into(), fused),
                ("limit".into(), J::Num(req.k.into())),
            ]
        }
    };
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
    // carries the column's index (its distance) when the app read it. A
    // fusion's score is higher-is-closer.
    let higher_is_closer = hybrid.is_some()
        || req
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
/// the `vector` column), the body with `"using": "vector"`, in the query
/// and in each of its `prefetch`es (a hybrid search). `None`: nothing to
/// change.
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
    let mut changed = with_default_using(&mut o);
    match o.iter_mut().find(|(k, _)| k == "prefetch") {
        Some((_, J::Arr(items))) => {
            for item in items {
                if let J::Obj(p) = item {
                    changed |= with_default_using(p);
                }
            }
        }
        Some((_, J::Obj(p))) => changed |= with_default_using(p),
        _ => {}
    }
    changed.then(|| layout(&o))
}

/// `"using": "vector"` after the vector `query` of `o` that names none.
fn with_default_using(o: &mut Obj) -> bool {
    // Only a vector query: a query by id, an order or a sample names none.
    let vector = matches!(o.iter().find(|(k, _)| k == "query"), Some((_, J::Arr(_))));
    if !vector || o.iter().any(|(k, _)| k == "using") {
        return false;
    }
    let at = o
        .iter()
        .position(|(k, _)| k == "query")
        .map_or(0, |i| i + 1);
    o.insert(at, ("using".into(), J::Str(DEFAULT_COLUMN.into())));
    true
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
        // A fusion by score: Qdrant has none that alpha weighs.
        let mut r = hybrid("bm25", &[("bm25", "sparse_vector")]);
        r.fusion = Some(Fusion::Weighted);
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        // Keywords without the column they search.
        let mut r = hybrid("bm25", &[("bm25", "sparse_vector")]);
        r.keywords_column = None;
        assert!(matches!(search(&target(), &r), Err(Error::Query(_))));
        // A keyword index, a plain string, a dense vector.
        for ty in ["keyword", "string", "vector(3)"] {
            let r = hybrid("cat", &[("cat", ty)]);
            let e = search(&target(), &r).unwrap_err().to_string();
            assert!(e.contains(&format!("«cat» es {ty}")), "{e}");
        }
        // A threshold on the fused score.
        let mut r = hybrid("bm25", &[("bm25", "sparse_vector")]);
        r.threshold = Some(0.5);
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

    /// A hybrid search near `[1, 0]` for "red shoes", the keywords in
    /// `keywords_column`, the table's columns typed by `types`.
    fn hybrid(keywords_column: &str, types: &[(&str, &str)]) -> VectorSearch {
        let mut r = req("text", dense(&[1.0, 0.0]));
        r.keywords = Some(" red shoes ".into());
        r.fusion = Some(Fusion::Rrf);
        r.keywords_column = Some(keywords_column.into());
        r.columns = types.iter().map(|(c, _)| c.to_string()).collect();
        r.column_types = types.iter().map(|(_, t)| t.to_string()).collect();
        r
    }

    #[test]
    fn keywords_are_a_bm25_prefetch_fused_by_rank() {
        let mut r = hybrid("bm25", &[("id", "integer"), ("bm25", "sparse_vector")]);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            "POST /collections/docs/points/query\n{\n  \"prefetch\": [\n    {\"query\":[1,0],\"using\":\"text\",\"limit\":10},\n    {\"query\":{\"text\":\"red shoes\",\"model\":\"qdrant/bm25\"},\"using\":\"bm25\",\"limit\":10}\n  ],\n  \"query\": {\"fusion\":\"rrf\"},\n  \"limit\": 5,\n  \"with_payload\": true,\n  \"with_vector\": true,\n  \"filter\": {\"must\":[{\"key\":\"cat\",\"match\":{\"value\":\"b\"}}]}\n}"
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("score", true)
        );
        // The console reads it as one request.
        let (_, body) = s.text.split_once('\n').unwrap();
        assert!(J::parse(body).is_ok());

        // A full-text index: BM25 on the payload field, no model.
        let s = search(&target(), &hybrid("body", &[("body", "text")])).unwrap();
        assert!(
            s.text
                .contains("{\"query\":{\"text\":\"red shoes\"},\"using\":\"body\",\"limit\":10}"),
            "{}",
            s.text
        );
        // The column's type unknown: a sparse vector.
        let s = search(&target(), &hybrid("kw", &[])).unwrap();
        assert!(s
            .text
            .contains("\"model\":\"qdrant/bm25\"},\"using\":\"kw\""));

        // Alpha weighs the ranks; the unnamed vector goes without `using`.
        let mut r = hybrid("bm25", &[("bm25", "sparse_vector")]);
        r.column = "vector".into();
        r.alpha = Some(0.75);
        let s = search(&target(), &r).unwrap();
        assert!(
            s.text.contains("    {\"query\":[1,0],\"limit\":10},\n"),
            "{}",
            s.text
        );
        assert!(
            s.text
                .contains("\"query\": {\"rrf\":{\"weights\":[0.75,0.25]}}"),
            "{}",
            s.text
        );
        // A sparse query vector with keywords.
        let mut r = hybrid("bm25", &[("bm25", "sparse_vector")]);
        r.column = "kw".into();
        r.query = VectorQuery::Sparse {
            indices: vec![3],
            values: vec![1.0],
            dims: None,
        };
        let s = search(&target(), &r).unwrap();
        assert!(s.text.contains(
            "{\"query\":{\"indices\":[3],\"values\":[1]},\"using\":\"kw\",\"limit\":10}"
        ));
    }

    #[test]
    fn a_server_too_old_for_the_form_is_refused_with_the_version() {
        let at = |v: &str, mut r: VectorSearch| {
            r.server_version = Some(v.into());
            search(&target(), &r)
        };
        assert_eq!(version_numbers("Qdrant 1.20.2"), Some([1, 20, 2]));
        assert_eq!(version_numbers("v1.9"), Some([1, 9, 0]));
        assert_eq!(version_numbers("1.17.0-dev"), Some([1, 17, 0]));
        assert_eq!(version_numbers("Qdrant"), None);
        // The Query API.
        let e = at("Qdrant 1.9.7", req("text", dense(&[1.0])))
            .unwrap_err()
            .to_string();
        assert!(e.contains("hace falta Qdrant 1.10 o posterior"), "{e}");
        assert!(e.contains("Qdrant 1.9.7"), "{e}");
        at("Qdrant 1.10.0", req("text", dense(&[1.0]))).unwrap();
        // The server's BM25: text and keywords on a sparse vector.
        let text = req(
            "bm25",
            VectorQuery::Text {
                text: "shoes".into(),
            },
        );
        let e = at("Qdrant 1.15.1", text.clone()).unwrap_err().to_string();
        assert!(e.contains("hace falta Qdrant 1.15.2 o posterior"), "{e}");
        at("Qdrant 1.15.2", text).unwrap();
        let sparse = hybrid("bm25", &[("bm25", "sparse_vector")]);
        assert!(at("Qdrant 1.14.1", sparse.clone()).is_err());
        at("Qdrant 1.15.2", sparse.clone()).unwrap();
        // Weighted RRF.
        let mut weighted = sparse;
        weighted.alpha = Some(0.5);
        let e = at("Qdrant 1.16.3", weighted.clone())
            .unwrap_err()
            .to_string();
        assert!(e.contains("hace falta Qdrant 1.17 o posterior"), "{e}");
        at("Qdrant 1.17.0", weighted).unwrap();
        // BM25 on a full-text index.
        let field = hybrid("body", &[("body", "text")]);
        let e = at("Qdrant 1.19.2", field.clone()).unwrap_err().to_string();
        assert!(e.contains("hace falta Qdrant 1.20 o posterior"), "{e}");
        at("Qdrant 1.20.0", field.clone()).unwrap();
        // A version without numbers: the current forms.
        at("Qdrant", field).unwrap();
    }

    #[test]
    fn the_vector_column_names_a_vector_called_vector_in_each_prefetch() {
        let path = "/collections/docs/points/query";
        let body = "{\"prefetch\":[{\"query\":[1,0],\"limit\":6},{\"query\":{\"text\":\"red\",\"model\":\"qdrant/bm25\"},\"using\":\"bm25\",\"limit\":6}],\"query\":{\"fusion\":\"rrf\"},\"limit\":3}";
        assert_eq!(
            resolve_default_using(path, body, &[spec_named("vector")]).unwrap(),
            "{\n  \"prefetch\": [\n    {\"query\":[1,0],\"using\":\"vector\",\"limit\":6},\n    {\"query\":{\"text\":\"red\",\"model\":\"qdrant/bm25\"},\"using\":\"bm25\",\"limit\":6}\n  ],\n  \"query\": {\"fusion\":\"rrf\"},\n  \"limit\": 3\n}"
        );
        assert!(resolve_default_using(path, body, &[spec_named("")]).is_none());
        // A single prefetch, as an object.
        let one = "{\"prefetch\":{\"query\":[1,0],\"limit\":6},\"query\":{\"fusion\":\"rrf\"}}";
        assert!(resolve_default_using(path, one, &[spec_named("vector")])
            .unwrap()
            .contains("{\"query\":[1,0],\"using\":\"vector\",\"limit\":6}"));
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
