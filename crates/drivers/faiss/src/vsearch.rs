//! The vector search (docs/vectors.md) as the console's own commands:
//! `search <index> {"vector": […], "k": k}`, and with a threshold
//! `range_search <index> {"vector": […], "radius": r, "k": k}`, the `k`
//! closest within the radius (see `exec`).
//!
//! - **The vector:** the index's only one, the `vector` column; a binary
//!   index's is a list of 0 and 1, as its cells show it.
//! - **The metric** is the index's: Faiss fixes it when the index is made,
//!   and a search takes none.
//! - **The score** is what Faiss reports, in the column `exec` names after
//!   it: `score` for a similarity (inner product, and Faiss's Jaccard on
//!   float vectors), higher is closer; `distance` for the other metrics (L2,
//!   squared as Faiss gives it; L1, Linf…; Hamming on a binary index), lower
//!   is closer. The query is written without opening the index, so the
//!   metric is the request's: the column's index as the describe reports it
//!   (`describe::vector_index`), else Faiss's default, L2.
//! - **The threshold** is Faiss's `radius`, which keeps a distance below it
//!   or a score above it, strictly: on float vectors the threshold is the
//!   radius (only a value exactly at it differs from "at most"). A Hamming
//!   distance is a whole number, so on a binary index the radius is
//!   `floor(t) + 1`: exactly the distances at most `t`.
//! - **Search settings:** the index's own `nprobe` and `efSearch` (`set`
//!   changes them); the query adds none.
//! - Not offered: filters (the console's search ranks the whole index),
//!   sparse or text queries, hybrid search. Faiss has no limit of its own
//!   on `k`.

use crate::console;
use crate::format::model::Metric;
use crate::rows;
use dbine_driver::vector::{metric, VectorElement};
use dbine_driver::{
    similarity_metric, Error, ObjectRef, Result, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

/// The column of an index's vector (`rows::vector_column`).
const COLUMN: &str = "vector";

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        threshold: true,
        ..Default::default()
    }
}

/// A binary index: bits, measured by Hamming.
fn binary(req: &VectorSearch) -> bool {
    req.column_type
        .as_ref()
        .is_some_and(|t| t.element == VectorElement::Bit)
        || req
            .effective_metric()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case(metric::HAMMING))
}

/// The index scores a similarity, as `exec` names the column: by its
/// metric; unknown, Faiss's default, L2.
fn similarity(req: &VectorSearch) -> bool {
    !binary(req)
        && req
            .effective_metric()
            .and_then(|m| {
                Metric::from_short(m)
                    .map(Metric::is_similarity)
                    // Faiss has no cosine: it is the inner product of
                    // normalized vectors.
                    .or_else(|| similarity_metric(m.trim()))
            })
            .unwrap_or(false)
}

/// Faiss's `radius` for "within `t`" (see the module).
fn radius(req: &VectorSearch, t: f64) -> f64 {
    if binary(req) {
        t.floor() + 1.0
    } else {
        t
    }
}

pub fn script(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    if req.column != COLUMN {
        return Err(Error::Query(format!(
            "En Faiss se busca en la columna «vector», el vector del índice: «{}» no lo es.",
            req.column
        )));
    }
    // `check` refused sparse and text queries.
    let vector = req
        .dense_literal()
        .ok_or_else(|| Error::Query("el vector de búsqueda tiene que tener números".into()))?;
    let name = console::quote(&target.name);
    let k = req.k;
    let text = match req.threshold {
        None => format!("search {name} {{\"vector\": {vector}, \"k\": {k}}}"),
        Some(t) => format!(
            "range_search {name} {{\"vector\": {vector}, \"radius\": {}, \"k\": {k}}}",
            radius(req, t)
        ),
    };
    let higher_is_closer = similarity(req);
    Ok(VectorSearchScript {
        text,
        score_column: rows::score_column(higher_is_closer).into(),
        higher_is_closer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp, SearchIndex, VectorMeta, VectorQuery};

    fn docs() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "docs".into(),
        }
    }

    /// A search as the app sends it, with the describe's index metric.
    fn req(metric: Option<&str>) -> VectorSearch {
        VectorSearch {
            column: "vector".into(),
            query: VectorQuery::Dense {
                values: vec![1.0, 0.0, 0.5],
            },
            k: 5,
            metric: None,
            threshold: None,
            filters: vec![],
            keywords: None,
            fusion: None,
            alpha: None,
            column_type: None,
            index: metric.map(|m| SearchIndex {
                name: Some("docs_faiss".into()),
                metric: Some(m.into()),
                algorithm: Some("flat".into()),
            }),
            columns: vec![],
            column_types: vec![],
            keywords_column: None,
            server_version: None,
        }
    }

    fn bits(mut r: VectorSearch) -> VectorSearch {
        r.query = VectorQuery::Dense {
            values: vec![1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        };
        r.column_type = Some(VectorMeta::dense(Some(8), VectorElement::Bit));
        r
    }

    #[test]
    fn the_spec_offers_the_threshold_only() {
        assert_eq!(
            spec(),
            VectorSearchSpec {
                sparse: false,
                server_text: false,
                fusions: vec![],
                metrics: vec![],
                threshold: true,
                filters: false,
                max_k: 0,
                keyword_field: false,
            }
        );
    }

    #[test]
    fn a_search_is_the_consoles_search() {
        let s = script(&docs(), &req(Some("l2"))).unwrap();
        assert_eq!(s.text, "search docs {\"vector\": [1,0,0.5], \"k\": 5}");
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("distance", false)
        );
        // A name with blanks goes in quotes.
        let mut t = docs();
        t.name = "mis docs".into();
        let s = script(&t, &req(Some("ip"))).unwrap();
        assert_eq!(
            s.text,
            "search \"mis docs\" {\"vector\": [1,0,0.5], \"k\": 5}"
        );
        // The text parses as the console's command.
        let cmd = &console::parse(&s.text).unwrap()[0].command;
        assert_eq!(cmd.verb, console::Verb::Search);
        assert_eq!(cmd.index.as_deref(), Some("mis docs"));
        assert_eq!(cmd.body["k"], 5);
    }

    #[test]
    fn the_score_column_and_direction_follow_the_index_metric() {
        let got = |r: VectorSearch| {
            let s = script(&docs(), &r).unwrap();
            (s.score_column, s.higher_is_closer)
        };
        let score = ("score".to_string(), true);
        let distance = ("distance".to_string(), false);
        assert_eq!(got(req(Some("ip"))), score);
        // Faiss's Jaccard on float vectors is a similarity.
        assert_eq!(got(req(Some("jaccard"))), score);
        assert_eq!(got(req(Some("cosine"))), score);
        for m in [
            "l2",
            "l1",
            "linf",
            "lp",
            "canberra",
            "braycurtis",
            "hamming",
        ] {
            assert_eq!(got(req(Some(m))), distance, "{m}");
        }
        // Unknown: Faiss's default, L2.
        assert_eq!(got(req(None)), distance);
        assert_eq!(got(req(Some("gower"))), distance);
        // A binary index measures Hamming whatever the hint says.
        assert_eq!(got(bits(req(None))), distance);
        assert_eq!(got(bits(req(Some("ip")))), distance);
    }

    #[test]
    fn a_threshold_is_range_search_with_its_radius_and_k() {
        let mut r = req(Some("l2"));
        r.threshold = Some(0.25);
        let s = script(&docs(), &r).unwrap();
        assert_eq!(
            s.text,
            "range_search docs {\"vector\": [1,0,0.5], \"radius\": 0.25, \"k\": 5}"
        );
        assert!(!s.higher_is_closer);
        let cmd = &console::parse(&s.text).unwrap()[0].command;
        assert_eq!(cmd.verb, console::Verb::RangeSearch);
        assert_eq!(cmd.body["radius"], 0.25);

        let mut r = req(Some("ip"));
        r.threshold = Some(2.0);
        let s = script(&docs(), &r).unwrap();
        assert_eq!(
            s.text,
            "range_search docs {\"vector\": [1,0,0.5], \"radius\": 2, \"k\": 5}"
        );
        assert!(s.higher_is_closer);

        // Hamming: whole distances, so "at most 3" is a radius of 4.
        let mut r = bits(req(Some("hamming")));
        r.threshold = Some(3.0);
        let s = script(&docs(), &r).unwrap();
        assert_eq!(
            s.text,
            "range_search docs {\"vector\": [1,0,1,1,0,0,0,1], \"radius\": 4, \"k\": 5}"
        );
        r.threshold = Some(2.5);
        assert!(script(&docs(), &r).unwrap().text.contains("\"radius\": 3,"));
    }

    #[test]
    fn what_faiss_does_not_search_is_refused() {
        let mut r = req(Some("l2"));
        r.column = "title".into();
        let e = script(&docs(), &r).unwrap_err().to_string();
        assert!(e.contains("«title»"), "{e}");

        let mut r = req(Some("l2"));
        r.metric = Some("l2".into());
        assert!(matches!(script(&docs(), &r), Err(Error::Unsupported(_))));

        let mut r = req(Some("l2"));
        r.filters = vec![ColumnFilter {
            column: "title".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        assert!(matches!(script(&docs(), &r), Err(Error::Unsupported(_))));

        let mut r = req(Some("l2"));
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: None,
        };
        assert!(script(&docs(), &r).is_err());
        r.query = VectorQuery::Text {
            text: "zapatos".into(),
        };
        assert!(script(&docs(), &r).is_err());

        let mut r = req(Some("l2"));
        r.keywords = Some("zapatos".into());
        assert!(script(&docs(), &r).is_err());
    }
}
