//! The vector search ([`dbine_driver::Driver::vector_search`], see
//! docs/vectors.md): a JSON Request API search (`POST /solr/<c>/select`),
//! which a read-only connection allows, with the `{!knn}` query parser
//! (Solr 9) over a `DenseVectorField`. Its result is the documents with
//! their `score` (`fields: "*,score"`), higher closer: the field type's
//! similarity as Lucene scores it (`(1 + cos) / 2` for cosine,
//! `1 / (1 + d²)` for euclidean, `(1 + dot) / 2` for dot product).
//!
//! - The grid's filters are filter queries (`filter`, Solr's `fq`), which
//!   Solr 9.1 and later apply while the graph is searched (an implicit
//!   pre-filter; 9.0 intersected them with the nearest found).
//! - A threshold makes it the `{!vectorSimilarity}` parser (Solr 9.7+):
//!   every document scored at least `minReturn`, the `limit` best of them.
//!   A filter query over `query($q)` won't do: it runs the k-NN again
//!   without the filters.
//! - No hybrid search: Solr 9 has no fusion of rankings, and a keyword
//!   query needs fields the driver doesn't know (`df` / `qf`).
//!
//! The field type fixes the similarity, so a query names none.

use crate::ddl;
use dbine_driver::{Error, ObjectRef, Result, VectorSearch, VectorSearchScript, VectorSearchSpec};
use dbine_driver_elasticsearch::json::J;

pub(crate) fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// A local parameter's value: bare when plain, else single-quoted.
fn local_value(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

pub(crate) fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let vector = req
        .dense_literal()
        .ok_or_else(|| Error::Unsupported("Solr busca solo con vectores densos".into()))?;
    let f = local_value(&req.column);
    let query = match req.threshold {
        None => format!("{{!knn f={f} topK={}}}{vector}", req.k),
        Some(t) => format!("{{!vectorSimilarity f={f} minReturn={t}}}{vector}"),
    };
    let mut lines = vec![format!("  \"query\": {}", J::Str(query).compact())];
    let filters = ddl::filter_queries(&req.filters)?;
    if !filters.is_empty() {
        lines.push(format!(
            "  \"filter\": {}",
            J::Arr(filters.into_iter().map(J::Str).collect()).compact()
        ));
    }
    lines.push("  \"fields\": \"*,score\"".into());
    lines.push(format!("  \"limit\": {}", req.k));
    Ok(VectorSearchScript {
        text: format!(
            "POST /solr/{}/select\n{{\n{}\n}}",
            target.name,
            lines.join(",\n")
        ),
        score_column: "score".into(),
        higher_is_closer: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp, Fusion, VectorQuery};
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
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

    #[test]
    fn the_knn_parser_searches_the_field() {
        let s = search(&target(), &req(&[1.0, 2.5, -3.0])).unwrap();
        assert_eq!(
            s.text,
            r#"POST /solr/items/select
{
  "query": "{!knn f=embedding topK=5}[1,2.5,-3]",
  "fields": "*,score",
  "limit": 5
}"#
        );
        assert_eq!(s.score_column, "score");
        assert!(s.higher_is_closer);
    }

    #[test]
    fn filters_are_filter_queries_and_a_threshold_the_similarity_parser() {
        let mut r = req(&[1.0]);
        r.filters = vec![
            ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![json!("b")],
                sql: None,
            },
            ColumnFilter {
                column: "n".into(),
                op: FilterOp::Ge,
                values: vec![json!(2)],
                sql: None,
            },
        ];
        r.threshold = Some(0.75);
        let s = search(&target(), &r).unwrap();
        assert_eq!(
            s.text,
            r#"POST /solr/items/select
{
  "query": "{!vectorSimilarity f=embedding minReturn=0.75}[1]",
  "filter": ["cat:\"b\"","n:[2 TO *]"],
  "fields": "*,score",
  "limit": 5
}"#
        );
    }

    #[test]
    fn a_field_name_that_isnt_plain_is_quoted() {
        let mut r = req(&[1.0]);
        r.column = "my field's".into();
        let s = search(&target(), &r).unwrap();
        assert!(
            s.text.contains(r#""{!knn f='my field\\'s' topK=5}[1]""#),
            "{}",
            s.text
        );
    }

    #[test]
    fn what_solr_lacks_is_refused() {
        let mut r = req(&[1.0]);
        r.keywords = Some("shoes".into());
        r.fusion = Some(Fusion::Rrf);
        assert!(search(&target(), &r).is_err());
        let mut r = req(&[1.0]);
        r.metric = Some("cosine".into());
        assert!(search(&target(), &r).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(search(&target(), &r).is_err());
        let mut r = req(&[1.0]);
        r.filters = vec![ColumnFilter {
            column: "a".into(),
            op: FilterOp::Sql,
            values: vec![],
            sql: Some("a > 1".into()),
        }];
        assert!(search(&target(), &r).is_err());
        let spec = spec();
        assert!(spec.fusions.is_empty() && spec.metrics.is_empty() && !spec.sparse);
    }
}
