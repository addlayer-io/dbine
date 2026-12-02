//! The vector search (docs/vectors.md) as the console's `GETSIMN`, in the
//! DB's language (`WITH [vector]`) and in the AI proxy's (`WITH [text]`,
//! which the store's query model turns into the vector).
//!
//! - **The metric is the query's:** `USING cosinesimilarity`,
//!   `euclideandistance` or `dotproductsimilarity` (a linear scan), or a
//!   store's non-linear index, `kdtree` (Euclidean) or `hnsw` (its own
//!   metric). Without one, cosine.
//! - **The score** is `similarity`: higher is closer for cosine and the
//!   dot product, lower for the Euclidean distance (and `kdtree`'s). An
//!   `hnsw` index ranks by the metric it was built with, which the query
//!   doesn't say: the script says higher is closer, as its default
//!   (cosine) is.
//! - **Filters:** the grid's, as the browse's `WHERE` (see `browse`).
//! - **Versions:** `hnsw` since Ahnlich 0.2 (DB and AI proxy alike; an
//!   older server's algorithms end at `kdtree`), from
//!   [`VectorSearch::server_version`]; unknown: written as asked.
//! - **Not offered:** a threshold (`GETSIMN` takes the closest n only),
//!   sparse vectors, keywords, and on the DB text (only the AI proxy
//!   embeds); the AI proxy searches with text (or images) only, never a
//!   vector.

use crate::dsl;
use crate::proto::keyval::{store_input, StoreInput};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

const KDTREE: &str = "kdtree";
const HNSW: &str = "hnsw";

/// The first version with the HNSW index (DB and AI proxy 0.2.0).
const HNSW_SINCE: [u32; 3] = [0, 2, 0];

/// A server version's numbers (`Ahnlich DB 0.4.3` → `[0, 4, 3]`), read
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

/// Refused when the server is older than the HNSW index; an unknown
/// version passes (the server answers).
fn hnsw_needs(req: &VectorSearch) -> Result<()> {
    let Some(text) = req.server_version.as_deref() else {
        return Ok(());
    };
    match version_numbers(text) {
        Some(v) if v < HNSW_SINCE => Err(Error::Unsupported(format!(
            "buscar con el índice hnsw: hace falta Ahnlich 0.2 o posterior (el servidor es {})",
            text.trim()
        ))),
        _ => Ok(()),
    }
}

fn spec_with(server_text: bool) -> VectorSearchSpec {
    VectorSearchSpec {
        server_text,
        metrics: [metric::COSINE, metric::L2, metric::IP, KDTREE, HNSW]
            .iter()
            .map(|m| m.to_string())
            .collect(),
        filters: true,
        ..Default::default()
    }
}

/// The DB's search: vectors.
pub fn spec() -> VectorSearchSpec {
    spec_with(false)
}

/// The AI proxy's: text its model embeds.
pub fn ai_spec() -> VectorSearchSpec {
    spec_with(true)
}

/// `USING`'s algorithm for a metric, and whether its higher similarity is
/// closer.
fn algorithm(m: Option<&str>) -> Result<(&'static str, bool)> {
    Ok(match m.unwrap_or(metric::COSINE) {
        metric::COSINE => ("cosinesimilarity", true),
        metric::IP => ("dotproductsimilarity", true),
        metric::L2 => ("euclideandistance", false),
        KDTREE => (KDTREE, false),
        HNSW => (HNSW, true),
        other => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {other}"
            )))
        }
    })
}

/// `GETSIMN` with `with` (the `WITH` clause, brackets and all).
fn getsimn(target: &ObjectRef, req: &VectorSearch, with: &str) -> Result<VectorSearchScript> {
    let (name, schema) = crate::target(target);
    let (algo, mut higher_is_closer) = algorithm(req.metric.as_deref())?;
    // An HNSW index scores with its own distance: the column's index says
    // which, when the app read it.
    if algo == HNSW {
        hnsw_needs(req)?;
        if let Some(h) = req
            .index
            .as_ref()
            .and_then(|i| i.metric.as_deref())
            .and_then(dbine_driver::similarity_metric)
        {
            higher_is_closer = h;
        }
    }
    let condition = crate::browse::where_of(&req.filters)?
        .map(|c| format!(" WHERE {}", dsl::condition(&c)))
        .unwrap_or_default();
    Ok(VectorSearchScript {
        text: format!(
            "GETSIMN {} WITH {with} USING {algo} {}{condition}",
            req.k,
            dsl::in_store(name, schema)
        ),
        score_column: crate::rows::SIMILARITY.into(),
        higher_is_closer,
    })
}

/// The DB's `GETSIMN` with the vector.
pub fn search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    if req.column != crate::rows::KEY {
        return Err(Error::Unsupported(format!(
            "Ahnlich busca por la clave de cada entrada, su vector, no por «{}»",
            req.column
        )));
    }
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "Ahnlich busca con un vector de números".into(),
        ));
    };
    let key: Vec<f32> = values.iter().map(|v| *v as f32).collect();
    getsimn(target, req, &dsl::vector(&key))
}

/// The AI proxy's `GETSIMN` with the text.
pub fn ai_search(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&ai_spec())?;
    let VectorQuery::Text { text } = &req.query else {
        return Err(Error::Unsupported(
            "el proxy de IA de Ahnlich busca con un texto, que convierte en vector su modelo: un vector se busca en la base (ahnlich-db)".into(),
        ));
    };
    let input = StoreInput {
        value: Some(store_input::Value::RawString(text.clone())),
    };
    getsimn(target, req, &dsl::ai::input(&input))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};
    use serde_json::json;

    fn target(schema: Option<&str>) -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: schema.map(Into::into),
            name: "docs".into(),
        }
    }

    fn req(query: VectorQuery) -> VectorSearch {
        VectorSearch {
            column: "key".into(),
            query,
            k: 3,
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

    fn eq(column: &str, v: &str) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op: FilterOp::Eq,
            values: vec![json!(v)],
            sql: None,
        }
    }

    #[test]
    fn the_db_searches_with_getsimn_and_the_querys_algorithm() {
        let s = search(&target(None), &req(dense(&[1.0, 0.5, -2.0]))).unwrap();
        assert_eq!(
            s.text,
            "GETSIMN 3 WITH [1, 0.5, -2] USING cosinesimilarity IN docs"
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("similarity", true)
        );
        // It reads back as the console runs it.
        assert!(dsl::parse(&s.text).is_ok());
        for (m, algo, higher) in [
            ("ip", "dotproductsimilarity", true),
            ("l2", "euclideandistance", false),
            ("kdtree", "kdtree", false),
            ("hnsw", "hnsw", true),
        ] {
            let mut r = req(dense(&[1.0]));
            r.metric = Some(m.into());
            let s = search(&target(None), &r).unwrap();
            assert!(s.text.contains(&format!("USING {algo} IN")), "{}", s.text);
            assert_eq!(s.higher_is_closer, higher, "{m}");
            assert!(dsl::parse(&s.text).is_ok(), "{}", s.text);
        }
        let mut r = req(dense(&[1.0]));
        r.filters = vec![eq("lang", "es"), eq("autor", "ana")];
        let s = search(&target(Some("work")), &r).unwrap();
        assert_eq!(
            s.text,
            "GETSIMN 3 WITH [1] USING cosinesimilarity IN docs SCHEMA work WHERE ((lang = es) AND (autor = ana))"
        );
        assert!(dsl::parse(&s.text).is_ok());
    }

    #[test]
    fn the_ai_proxy_searches_with_text() {
        let mut r = req(VectorQuery::Text {
            text: "un animal, (grande)".into(),
        });
        r.filters = vec![eq("lang", "es")];
        let s = ai_search(&target(None), &r).unwrap();
        assert_eq!(
            s.text,
            "GETSIMN 3 WITH [\"un animal, (grande)\"] USING cosinesimilarity IN docs WHERE (lang = es)"
        );
        assert!(dsl::ai::parse(&s.text).is_ok(), "{}", s.text);
        assert!(ai_search(&target(None), &req(dense(&[1.0]))).is_err());
    }

    #[test]
    fn hnsw_needs_ahnlich_0_2() {
        assert_eq!(version_numbers("Ahnlich DB 0.4.3"), Some([0, 4, 3]));
        assert_eq!(version_numbers("Ahnlich AI"), None);
        let at = |v: &str, metric: &str, text: bool| {
            let mut r = req(if text {
                VectorQuery::Text { text: "x".into() }
            } else {
                dense(&[1.0])
            });
            r.metric = Some(metric.into());
            r.server_version = Some(v.into());
            if text {
                ai_search(&target(None), &r)
            } else {
                search(&target(None), &r)
            }
        };
        for text in [false, true] {
            let v = if text {
                "Ahnlich AI 0.1.0"
            } else {
                "Ahnlich DB 0.1.0"
            };
            let e = at(v, "hnsw", text).unwrap_err().to_string();
            assert!(e.contains("hace falta Ahnlich 0.2 o posterior"), "{e}");
            assert!(e.contains(v), "{e}");
            // The linear ones and the k-d tree were there.
            at(v, "kdtree", text).unwrap();
            at(v, "cosine", text).unwrap();
            at("Ahnlich DB 0.2.0", "hnsw", text).unwrap();
            at("Ahnlich", "hnsw", text).unwrap();
        }
    }

    #[test]
    fn what_getsimn_cant_do_is_refused() {
        let mut r = req(dense(&[1.0]));
        r.threshold = Some(0.5);
        assert!(search(&target(None), &r).is_err());
        let r = req(VectorQuery::Text { text: "x".into() });
        assert!(matches!(
            search(&target(None), &r),
            Err(Error::Unsupported(_))
        ));
        let mut r = req(dense(&[1.0]));
        r.column = "lang".into();
        assert!(search(&target(None), &r).is_err());
        let mut r = req(dense(&[1.0]));
        r.metric = Some("l1".into());
        assert!(search(&target(None), &r).is_err());
        let mut r = req(dense(&[1.0]));
        r.filters = vec![ColumnFilter {
            column: "lang".into(),
            op: FilterOp::Contains,
            values: vec![json!("e")],
            sql: None,
        }];
        assert!(matches!(
            search(&target(None), &r),
            Err(Error::Unsupported(_))
        ));
    }
}
