//! The vector search (docs/vectors.md) as the console's request: Chroma's
//! `POST /collections/<c>/query` with one query embedding.
//!
//! - **The vector:** the collection's one `embedding`, dense. The metric is
//!   the collection's index's: a query takes none.
//! - **The distance:** Chroma's `distances` (squared L2, `1 - cosine`,
//!   `1 - dot`): lower is closer in every space, the `distance` column.
//! - **Filters:** the grid's, as the browse's `ids`, `where` and
//!   `where_document` (see `browse`), which `query` takes as `get` does.
//!   `query` takes `ids` since Chroma 1.0: 0.6's server (which already
//!   answers `/api/v2`) has no such field and drops it, so a filter on the
//!   id is refused for it ([`VectorSearch::server_version`]; unknown: sent).
//! - **Not offered:** a threshold (`query` has none), text (Chroma's
//!   server embeds nothing: `query_texts` is the Python and JS clients'
//!   own, run with their embedding function before the request), sparse
//!   vectors and the hybrid search with keywords (only Chroma Cloud's
//!   `search` had them, and Chroma Cloud is shutting down).

use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The column of a record's embedding.
const EMBEDDING: &str = "embedding";

/// The first version whose `query` takes `ids` (the Rust server).
const QUERY_IDS: [u32; 3] = [1, 0, 0];

/// A server version's numbers (`Chroma 1.4.4` → `[1, 4, 4]`), read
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

/// A dense vector with the grid's filters: no sparse vectors, no keywords
/// and fusions (hybrid search), no text, no threshold.
pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        filters: true,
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

/// The search's request.
pub fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    if req.column != EMBEDDING {
        return Err(Error::Unsupported(format!(
            "Chroma busca por el embedding de la colección, no por «{}»",
            req.column
        )));
    }
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "Chroma busca con un vector de números".into(),
        ));
    };
    let mut body: Obj = vec![(
        "query_embeddings".into(),
        J::Arr(vec![J::Arr(values.iter().map(|v| num(*v)).collect())]),
    )];
    body.push(("n_results".into(), J::Num(req.k.into())));
    let head = format!(
        "POST /collections/{}/query",
        crate::paths::seg(&target.name)
    );
    if !req.filters.is_empty() {
        let filtered = crate::browse::filtered_browse(
            &format!(
                "POST /collections/{}/get\n{{}}",
                crate::paths::seg(&target.name)
            ),
            &req.filters,
        )?;
        if let Some(J::Obj(o)) = filtered
            .split_once('\n')
            .and_then(|(_, b)| J::parse(b).ok())
        {
            let old = req
                .server_version
                .as_deref()
                .and_then(|v| version_numbers(v).map(|n| (v, n)))
                .filter(|(_, n)| *n < QUERY_IDS);
            if let (Some((v, _)), true) = (old, o.iter().any(|(k, _)| k == "ids")) {
                return Err(Error::Unsupported(format!(
                    "filtrar la búsqueda por id: hace falta Chroma 1.0 o posterior (el servidor es {}, cuyo query no toma ids)",
                    v.trim()
                )));
            }
            body.extend(o);
        }
    }
    body.push((
        "include".into(),
        J::Arr(
            ["documents", "metadatas", "embeddings", "uris", "distances"]
                .iter()
                .map(|s| J::Str(s.to_string()))
                .collect(),
        ),
    ));
    Ok(VectorSearchScript {
        text: format!("{head}\n{}", layout(&body)),
        score_column: "distance".into(),
        higher_is_closer: false,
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
            name: "my docs".into(),
        }
    }

    fn req(values: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "embedding".into(),
            query: VectorQuery::Dense {
                values: values.to_vec(),
            },
            k: 4,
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

    fn filter(column: &str, op: FilterOp, values: Vec<serde_json::Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    #[test]
    fn a_search_is_a_query_with_one_embedding() {
        let s = search(&target(), &req(&[0.1, 2.0, -0.5])).unwrap();
        assert_eq!(
            s.text,
            "POST /collections/my%20docs/query\n{\n  \"query_embeddings\": [[0.1,2,-0.5]],\n  \"n_results\": 4,\n  \"include\": [\"documents\",\"metadatas\",\"embeddings\",\"uris\",\"distances\"]\n}"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
    }

    #[test]
    fn filters_are_the_gets_ids_where_and_where_document() {
        let mut r = req(&[1.0]);
        r.filters = vec![
            filter("cat", FilterOp::Eq, vec![json!("b")]),
            filter("document", FilterOp::Contains, vec![json!("hat")]),
            filter("id", FilterOp::In, vec![json!("a"), json!("b")]),
        ];
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            "POST /collections/my%20docs/query\n{\n  \"query_embeddings\": [[1]],\n  \"n_results\": 4,\n  \"ids\": [\"a\",\"b\"],\n  \"where\": {\"cat\":{\"$eq\":\"b\"}},\n  \"where_document\": {\"$contains\":\"hat\"},\n  \"include\": [\"documents\",\"metadatas\",\"embeddings\",\"uris\",\"distances\"]\n}"
        );
        let (_, body) = s.text.split_once('\n').unwrap();
        assert!(J::parse(body).is_ok());
    }

    #[test]
    fn an_id_filter_needs_chroma_1_0() {
        assert_eq!(version_numbers("Chroma 1.4.4"), Some([1, 4, 4]));
        assert_eq!(version_numbers("Chroma"), None);
        let at = |v: &str, f: ColumnFilter| {
            let mut r = req(&[1.0]);
            r.filters = vec![f];
            r.server_version = Some(v.into());
            search(&target(), &r)
        };
        let id = || filter("id", FilterOp::In, vec![json!("a")]);
        let e = at("Chroma 0.6.3", id()).unwrap_err().to_string();
        assert!(e.contains("hace falta Chroma 1.0 o posterior"), "{e}");
        assert!(e.contains("Chroma 0.6.3"), "{e}");
        at("Chroma 1.0.0", id()).unwrap();
        at("Chroma", id()).unwrap();
        // The metadata and the document: every version.
        at(
            "Chroma 0.6.3",
            filter("cat", FilterOp::Eq, vec![json!("b")]),
        )
        .unwrap();
        at(
            "Chroma 0.6.3",
            filter("document", FilterOp::Contains, vec![json!("hat")]),
        )
        .unwrap();
    }

    #[test]
    fn what_chroma_cant_do_is_refused() {
        let mut r = req(&[1.0]);
        r.threshold = Some(0.5);
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text { text: "hat".into() };
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![1],
            values: vec![1.0],
            dims: None,
        };
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req(&[1.0]);
        r.keywords = Some("hat".into());
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        let mut r = req(&[1.0]);
        r.column = "title".into();
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
        // A filter Chroma can't write keeps its reason.
        let mut r = req(&[1.0]);
        r.filters = vec![filter("cat", FilterOp::IsNull, vec![])];
        assert!(matches!(search(&target(), &r), Err(Error::Unsupported(_))));
    }
}
