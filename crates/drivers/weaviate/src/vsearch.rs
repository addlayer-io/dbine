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
//!   collection's text properties (or the one the request names,
//!   [`VectorSearch::keywords_column`]) fused with the vector (or the
//!   text) by `FUSION_TYPE_RANKED` (rrf) or `FUSION_TYPE_RELATIVE_SCORE`
//!   (weighted); its weight of the vector side is `alpha`, 0.5 when the
//!   request has none (Weaviate reads an unset `alpha` as 0, keywords
//!   only). Its `score` is higher-is-closer; Weaviate has no smallest
//!   score, so a threshold is refused there.
//! - **Filters:** the grid's, as the search's `filters` (see `browse`),
//!   each value typed by its property's data type, which the request's
//!   [`VectorSearch::column_types`] carry. A text's tokenization isn't
//!   there, and "contains", "starts with" and "ends with" are `Like`s whose
//!   match depends on it, so those are refused.
//! - **Versions** ([`VectorSearch::server_version`]; unknown: the current
//!   forms, every spelling the servers read): named vectors since Weaviate
//!   1.24, named as `targetVectors` until 1.25 and as `targets` since
//!   1.26; a hybrid's own `nearVector` / `nearText` since 1.25 (before, its
//!   `vector`; no text); `alphaParam` since 1.36, `alpha` before.
//! - **Not offered:** sparse vectors (Weaviate has none).

use crate::collection::layout;
use dbine_driver::{
    Error, FilterOp, Fusion, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The column of the default (unnamed) vector.
const DEFAULT_COLUMN: &str = "vector";

/// Weaviate's `QUERY_MAXIMUM_RESULTS` by default.
const MAX_RESULTS: u32 = 10_000;

/// The vector side's weight when the request gives none: both sides alike.
const EVEN: f64 = 0.5;

/// The first version of each form.
const NAMED_VECTORS: [u32; 3] = [1, 24, 0];
const HYBRID_SUBSEARCH: [u32; 3] = [1, 25, 0];
const TARGETS: [u32; 3] = [1, 26, 0];
const ALPHA_PARAM: [u32; 3] = [1, 36, 0];

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        server_text: true,
        fusions: vec![Fusion::Rrf, Fusion::Weighted],
        threshold: true,
        filters: true,
        max_k: MAX_RESULTS,
        keyword_field: true,
        ..Default::default()
    }
}

/// A server version's numbers (`Weaviate 1.41.0` → `[1, 41, 0]`), read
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

/// The server's version, when the request says it.
fn version(req: &VectorSearch) -> Option<[u32; 3]> {
    req.server_version.as_deref().and_then(version_numbers)
}

/// Refused with what needs `floor` when the server is older; an unknown
/// version passes (the server answers).
fn needs(req: &VectorSearch, floor: [u32; 3], what: &str) -> Result<()> {
    match version(req) {
        Some(v) if v < floor => Err(Error::Unsupported(format!(
            "{what}: hace falta Weaviate {}.{} o posterior (el servidor es {})",
            floor[0],
            floor[1],
            req.server_version.as_deref().unwrap_or_default().trim()
        ))),
        _ => Ok(()),
    }
}

/// The server is `floor` or newer, or its version unknown.
fn at_least(req: &VectorSearch, floor: [u32; 3]) -> bool {
    version(req).is_none_or(|v| v >= floor)
}

/// The declared type of `column`, from the request's columns.
fn type_of<'a>(req: &'a VectorSearch, column: &str) -> Option<&'a str> {
    let at = req.columns.iter().position(|c| c == column)?;
    req.column_types.get(at).map(String::as_str)
}

/// A text property's type (`text`, `text[]`).
fn is_text(ty: &str) -> bool {
    ty.strip_suffix("[]").unwrap_or(ty) == "text"
}

/// A vector column's type (`vector(3)`, `multivector`: `rows::vector_type`).
fn is_vector(ty: &str) -> bool {
    let kind = ty.split('(').next().unwrap_or(ty);
    matches!(kind, "vector" | "multivector")
}

/// The grid's filters as the search's `filters`, typed by the request's
/// column types.
fn filters(req: &VectorSearch, collection: &str) -> Result<Option<J>> {
    if req.filters.is_empty() {
        return Ok(None);
    }
    let typed = !req.column_types.is_empty() && req.column_types.len() == req.columns.len();
    if !typed && req.filters.iter().any(|f| f.column != "id") {
        return Err(Error::Unsupported(
            "Weaviate tipa el valor de cada filtro por el tipo de la propiedad, que la búsqueda no trae: el filtro se aplica en la grilla".into(),
        ));
    }
    for f in &req.filters {
        // A vector column, which can share its name with a property
        // (`properties.<name>`).
        if type_of(req, &f.column).is_some_and(is_vector) {
            return Err(Error::Unsupported(format!(
                "Weaviate no filtra por un vector: el filtro de «{}» se aplica en la grilla",
                f.column
            )));
        }
        let like = matches!(
            f.op,
            FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith
        );
        if like && type_of(req, &f.column).is_some_and(is_text) {
            return Err(Error::Unsupported(format!(
                "Weaviate busca un texto dentro de «{}» según cómo lo divide en palabras (su tokenización), que la búsqueda no trae: filtrá por igualdad, o en la grilla",
                f.column
            )));
        }
    }
    let types: Vec<(&str, &str)> = req
        .columns
        .iter()
        .zip(&req.column_types)
        .filter(|(c, t)| c.as_str() != "id" && !is_vector(t))
        .map(|(c, t)| (c.as_str(), t.as_str()))
        .collect();
    crate::browse::search_filters(&req.filters, &types, collection)
}

/// The text properties the keywords search: the one the request names.
fn keyword_properties(req: &VectorSearch) -> Result<Option<J>> {
    let Some(column) = req
        .keywords_column
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    else {
        return Ok(None);
    };
    if let Some(ty) = type_of(req, column).filter(|t| !is_text(t)) {
        return Err(Error::Unsupported(format!(
            "Weaviate busca las palabras clave (BM25) en propiedades de texto: «{column}» es {ty}"
        )));
    }
    let name = column.strip_prefix("properties.").unwrap_or(column);
    Ok(Some(J::Arr(vec![J::Str(name.to_string())])))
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
    if named {
        needs(req, NAMED_VECTORS, "buscar en un vector con nombre")?;
    }
    // The named vector: `targets` since 1.26, `targetVectors` before.
    let targets = || {
        let names = J::Arr(vec![J::Str(req.column.clone())]);
        if at_least(req, TARGETS) {
            ("targets", obj(vec![("targetVectors", names)]))
        } else {
            ("targetVectors", names)
        }
    };
    let filters = filters(req, &collection)?;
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
    if let Some(f) = filters {
        body.push(("filters".into(), f));
    }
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
            let mut h: Obj = vec![("query".into(), J::Str(words.to_string()))];
            if let Some(p) = keyword_properties(req)? {
                h.push(("properties".into(), p));
            }
            h.push(("fusionType".into(), J::Str(fusion.into())));
            // An unset `alpha` is 0 to Weaviate (keywords only): always
            // one, in the field the server reads.
            let a = num(req.alpha.unwrap_or(EVEN));
            match version(req) {
                Some(v) if v >= ALPHA_PARAM => {
                    h.push(("alphaParam".into(), a));
                    h.push(("useAlphaParam".into(), J::Bool(true)));
                }
                Some(_) => h.push(("alpha".into(), a)),
                None => {
                    h.push(("alphaParam".into(), a.clone()));
                    h.push(("useAlphaParam".into(), J::Bool(true)));
                    h.push(("alpha".into(), a));
                }
            }
            if named {
                let (k, v) = targets();
                h.push((k.into(), v));
            }
            if at_least(req, HYBRID_SUBSEARCH) {
                h.push((key.into(), J::Obj(near)));
            } else {
                // Before 1.25 a hybrid takes the vector itself, and no text.
                match &req.query {
                    VectorQuery::Dense { values } => h.push((
                        "vector".into(),
                        J::Arr(values.iter().map(|v| num(*v)).collect()),
                    )),
                    _ => needs(req, HYBRID_SUBSEARCH, "un texto con palabras clave")?,
                }
            }
            body.push(("hybridSearch".into(), J::Obj(h)));
            metadata.push(("score".into(), J::Bool(true)));
        }
        None => {
            if let Some(t) = req.threshold {
                near.push(("distance".into(), num(t)));
            }
            if named {
                let (k, v) = targets();
                near.push((k.into(), v));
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

    fn filter(column: &str, op: FilterOp, values: Vec<serde_json::Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    /// A search of `Article`'s `title_vec` with the columns the describe
    /// shows.
    fn typed(q: VectorQuery) -> VectorSearch {
        let mut r = req("title_vec", q);
        for (c, t) in [
            ("id", "uuid"),
            ("title", "text"),
            ("n", "int"),
            ("price", "number"),
            ("when", "date"),
            ("ok", "boolean"),
            ("tags", "text[]"),
            ("properties.title_vec", "text"),
            ("by", "Author, Editor"),
            ("title_vec", "vector(3)"),
        ] {
            r.columns.push(c.into());
            r.column_types.push(t.into());
        }
        r
    }

    #[test]
    fn the_grids_filters_are_typed_by_the_columns() {
        use serde_json::json;
        let mut r = typed(dense(&[1.0]));
        r.filters = vec![
            filter("title", FilterOp::Eq, vec![json!("uno")]),
            filter("n", FilterOp::Ge, vec![json!("3")]),
            filter("price", FilterOp::Lt, vec![json!(2.5)]),
            filter("when", FilterOp::Gt, vec![json!("2024-01-31")]),
            filter("ok", FilterOp::IsTrue, vec![]),
            filter("tags", FilterOp::In, vec![json!("a"), json!("b")]),
            filter(
                "id",
                FilterOp::Eq,
                vec![json!("00000000-0000-0000-0000-000000000001")],
            ),
            filter("properties.title_vec", FilterOp::IsNull, vec![]),
        ];
        let s = search(&target("collection", "Article"), &r).unwrap();
        let (_, body) = s.text.split_once('\n').unwrap();
        assert_eq!(
            J::parse(body).unwrap().get("filters").unwrap().compact(),
            concat!(
                r#"{"operator":"OPERATOR_AND","filters":["#,
                r#"{"operator":"OPERATOR_EQUAL","valueText":"uno","target":{"property":"title"}},"#,
                r#"{"operator":"OPERATOR_GREATER_THAN_EQUAL","valueInt":"3","target":{"property":"n"}},"#,
                r#"{"operator":"OPERATOR_LESS_THAN","valueNumber":2.5,"target":{"property":"price"}},"#,
                r#"{"operator":"OPERATOR_GREATER_THAN","valueText":"2024-01-31T00:00:00Z","target":{"property":"when"}},"#,
                r#"{"operator":"OPERATOR_EQUAL","valueBoolean":true,"target":{"property":"ok"}},"#,
                r#"{"operator":"OPERATOR_CONTAINS_ANY","valueTextArray":{"values":["a","b"]},"target":{"property":"tags"}},"#,
                r#"{"operator":"OPERATOR_EQUAL","valueText":"00000000-0000-0000-0000-000000000001","target":{"property":"_id"}},"#,
                r#"{"operator":"OPERATOR_IS_NULL","valueBoolean":true,"target":{"property":"title_vec"}}]}"#
            )
        );
        // The console sends it as gRPC's request, filter and all.
        assert!(sent(&s.text).filters.is_some());
        // With keywords too: the filter narrows the hybrid search.
        r.keywords = Some("red".into());
        let s = search(&target("tenant", "Article/acme"), &r).unwrap();
        assert!(sent(&s.text).filters.is_some());
        // A reference, by the id it points at.
        let mut r = typed(dense(&[1.0]));
        r.filters = vec![filter(
            "by",
            FilterOp::Eq,
            vec![json!("00000000-0000-0000-0000-00000000000a")],
        )];
        let s = search(&target("collection", "Article"), &r).unwrap();
        let (_, body) = s.text.split_once('\n').unwrap();
        let f = J::parse(body).unwrap().get("filters").unwrap().compact();
        assert!(f.contains("\"targetCollection\":\"Editor\""), "{f}");
        // The id needs no types.
        let mut r = req("vector", dense(&[1.0]));
        r.filters = vec![filter(
            "id",
            FilterOp::In,
            vec![json!("00000000-0000-0000-0000-000000000001")],
        )];
        let s = search(&target("collection", "A"), &r).unwrap();
        let (_, body) = s.text.split_once('\n').unwrap();
        let f = J::parse(body).unwrap().get("filters").unwrap().compact();
        assert!(f.contains("\"property\":\"_id\""), "{f}");
    }

    #[test]
    fn filters_weaviate_cant_type_or_match_here_are_refused() {
        use serde_json::json;
        // No types: a property's filter can't be typed.
        let mut r = req("vector", dense(&[1.0]));
        r.filters = vec![filter("title", FilterOp::Eq, vec![json!("x")])];
        assert!(matches!(
            search(&target("collection", "A"), &r),
            Err(Error::Unsupported(_))
        ));
        // A Like on a text: its tokenization decides the match.
        for op in [
            FilterOp::Contains,
            FilterOp::NotContains,
            FilterOp::StartsWith,
            FilterOp::EndsWith,
        ] {
            let mut r = typed(dense(&[1.0]));
            r.filters = vec![filter("title", op, vec![json!("ab")])];
            let e = search(&target("collection", "Article"), &r)
                .unwrap_err()
                .to_string();
            assert!(e.contains("tokenización"), "{op:?}: {e}");
        }
        // As the browse: a value of the wrong type, a vector, no such column.
        for (column, op, v) in [
            ("n", FilterOp::Eq, json!("tres")),
            ("title_vec", FilterOp::Eq, json!("x")),
            ("nope", FilterOp::Eq, json!("x")),
            ("title", FilterOp::IsEmpty, json!("x")),
        ] {
            let mut r = typed(dense(&[1.0]));
            r.filters = vec![filter(column, op, vec![v])];
            assert!(
                search(&target("collection", "Article"), &r).is_err(),
                "{column}"
            );
        }
    }

    #[test]
    fn keywords_search_the_text_property_the_request_names() {
        let mut r = typed(dense(&[1.0]));
        r.keywords = Some("red".into());
        r.keywords_column = Some("properties.title_vec".into());
        let h = sent(&search(&target("collection", "Article"), &r).unwrap().text)
            .hybrid_search
            .unwrap();
        assert_eq!(h.properties, ["title_vec"]);
        r.keywords_column = Some("tags".into());
        let s = search(&target("collection", "Article"), &r).unwrap();
        assert!(s.text.contains("\"properties\": [\"tags\"]"), "{}", s.text);
        // Not a text.
        r.keywords_column = Some("n".into());
        let e = search(&target("collection", "Article"), &r)
            .unwrap_err()
            .to_string();
        assert!(e.contains("«n» es int"), "{e}");
    }

    #[test]
    #[allow(deprecated)]
    fn the_server_version_picks_the_form() {
        let at = |v: Option<&str>, mut r: VectorSearch| {
            r.server_version = v.map(Into::into);
            search(&target("collection", "Article"), &r)
        };
        assert_eq!(version_numbers("Weaviate 1.41.0"), Some([1, 41, 0]));
        assert_eq!(version_numbers("Weaviate"), None);
        let mut kw = req("title_vec", dense(&[1.0, 0.5]));
        kw.keywords = Some("red".into());
        // No alpha: half and half, never Weaviate's unset 0.
        let h = sent(&at(Some("Weaviate 1.41.0"), kw.clone()).unwrap().text)
            .hybrid_search
            .unwrap();
        assert_eq!((h.alpha_param, h.use_alpha_param), (Some(0.5), true));
        assert_eq!(h.alpha, 0.0);
        assert_eq!(h.targets.unwrap().target_vectors, ["title_vec"]);
        assert_eq!(h.near_vector.unwrap().vector, [1.0, 0.5]);
        // Before 1.36: `alpha`.
        let h = sent(&at(Some("Weaviate 1.35.2"), kw.clone()).unwrap().text)
            .hybrid_search
            .unwrap();
        assert_eq!(
            (h.alpha, h.alpha_param, h.use_alpha_param),
            (0.5, None, false)
        );
        // Unknown: every spelling.
        let h = sent(&at(None, kw.clone()).unwrap().text)
            .hybrid_search
            .unwrap();
        assert_eq!((h.alpha, h.alpha_param), (0.5, Some(0.5)));
        // Before 1.26: `targetVectors`; before 1.25 the hybrid's own vector.
        let h = sent(&at(Some("Weaviate 1.25.9"), kw.clone()).unwrap().text)
            .hybrid_search
            .unwrap();
        assert_eq!(h.target_vectors, ["title_vec"]);
        assert!(h.targets.is_none() && h.near_vector.is_some());
        let h = sent(&at(Some("Weaviate 1.24.3"), kw.clone()).unwrap().text)
            .hybrid_search
            .unwrap();
        assert_eq!(h.vector, [1.0, 0.5]);
        assert!(h.near_vector.is_none());
        let r = sent(
            &at(Some("Weaviate 1.25.0"), req("title_vec", dense(&[1.0])))
                .unwrap()
                .text,
        );
        assert_eq!(r.near_vector.unwrap().target_vectors, ["title_vec"]);
        // Text with keywords needs the hybrid's nearText (1.25).
        let mut t = kw.clone();
        t.query = VectorQuery::Text { text: "x".into() };
        t.column = "vector".into();
        let e = at(Some("Weaviate 1.24.3"), t).unwrap_err().to_string();
        assert!(e.contains("hace falta Weaviate 1.25 o posterior"), "{e}");
        // Named vectors: 1.24.
        let e = at(Some("Weaviate 1.23.16"), req("title_vec", dense(&[1.0])))
            .unwrap_err()
            .to_string();
        assert!(e.contains("hace falta Weaviate 1.24 o posterior"), "{e}");
        at(Some("Weaviate 1.23.16"), req("vector", dense(&[1.0]))).unwrap();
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
