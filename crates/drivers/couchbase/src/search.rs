//! The vector search (`Driver::vector_search`, docs/vectors.md) in SQL++:
//! the browse query's documents with their `APPROX_VECTOR_DISTANCE`, ordered
//! by it and limited to `k`, which a GSI vector index (hyperscale or
//! composite, Couchbase 8.0) of the same similarity serves; without one the
//! server computes it exactly. The grid's filters are its WHERE: a
//! hyperscale index's `INCLUDE` fields or a composite index's scalar keys
//! filter inside the index scan.
//!
//! Every similarity gives a distance (lower is closer): `COSINE` is one
//! minus the cosine, `DOT` the negative inner product.
//!
//! Not covered: Search (FTS) vector indexes, which a `SEARCH()` query with a
//! `knn` clause would use (the request doesn't say which kind of index the
//! field has), and fields kept as base64 (their index key is
//! `DECODE_VECTOR(field, false)`, which the query would have to repeat).

use crate::ddl::{path, q};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

/// The result field with each document's distance (`_distance`, as the
/// browse query's `_id`: a document's own `distance` field stays).
pub const DISTANCE: &str = "_distance";

/// Couchbase's similarity that isn't a standard metric name.
const L2_SQUARED: &str = "l2_squared";

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: [metric::COSINE, metric::L2, L2_SQUARED, metric::IP]
            .iter()
            .map(|m| m.to_string())
            .collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// The similarity's name in SQL++.
fn similarity(m: &str) -> Option<&'static str> {
    Some(match m {
        metric::COSINE => "COSINE",
        metric::L2 => "L2",
        L2_SQUARED => "L2_SQUARED",
        metric::IP => "DOT",
        _ => return None,
    })
}

/// `` d.`emb` `` (`a.b` is the nested `` d.`a`.`b` ``, as a vector index's
/// key names it).
fn field(column: &str) -> String {
    let parts: Vec<String> = column.split('.').map(q).collect();
    format!("d.{}", parts.join("."))
}

/// The search as SQL++. `filtered` adds the grid's filters to a
/// `SELECT … FROM ks AS d` (the driver's `filtered_browse`).
pub fn search(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "este motor busca solo con vectores de números".into(),
        ));
    };
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let sim = similarity(m)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let distance = format!(
        "APPROX_VECTOR_DISTANCE({}, {}, \"{sim}\")",
        field(&req.column),
        dbine_driver::vector::text(values.iter().copied())
    );
    let base = format!(
        "SELECT META(d).id AS _id, d.*, {distance} AS {DISTANCE}\nFROM {} AS d",
        path(target.schema(), &target.name)
    );
    let base = if req.filters.is_empty() {
        base
    } else {
        filtered(&base)?
    };
    // Ordered by the function itself, so the vector index serves it.
    let inner = format!("{base}\nORDER BY {distance}\nLIMIT {}", req.k);
    let text = match req.threshold {
        Some(t) => format!(
            "SELECT nearest.* FROM (\n{inner}\n) AS nearest\nWHERE nearest.{DISTANCE} <= {t}\nORDER BY nearest.{DISTANCE}"
        ),
        None => inner,
    };
    Ok(VectorSearchScript {
        text,
        score_column: DISTANCE.into(),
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
            schema: Some("shop._default".into()),
            name: "items".into(),
        }
    }

    fn req(v: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "emb".into(),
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

    fn filtered(base: &str) -> Result<String> {
        crate::ddl::filtered_browse(
            base,
            &[ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![json!("b")],
                sql: None,
            }],
        )
    }

    #[test]
    fn the_distance_orders_and_scores() {
        let mut r = req(&[1.0, 0.0, 0.5]);
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT META(d).id AS _id, d.*, APPROX_VECTOR_DISTANCE(d.`emb`, [1,0,0.5], \"COSINE\") AS _distance\nFROM `shop`.`_default`.`items` AS d\nORDER BY APPROX_VECTOR_DISTANCE(d.`emb`, [1,0,0.5], \"COSINE\")\nLIMIT 5"
        );
        assert_eq!(s.score_column, "_distance");
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        assert!(!s.higher_is_closer);
        for (m, sim) in [
            ("l2", "\"L2\""),
            ("l2_squared", "\"L2_SQUARED\""),
            ("ip", "\"DOT\""),
        ] {
            r.metric = Some(m.into());
            let s = search(&target(), &r, &filtered).unwrap();
            assert!(s.text.contains(&format!("[1,0,0.5], {sim})")), "{m}");
        }
        r.metric = Some("hamming".into());
        assert!(search(&target(), &r, &filtered).is_err());
    }

    #[test]
    fn filters_and_threshold_wrap_the_nearest() {
        let mut r = req(&[1.0]);
        r.column = "a.emb".into();
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        r.threshold = Some(0.25);
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT nearest.* FROM (\nSELECT META(d).id AS _id, d.*, APPROX_VECTOR_DISTANCE(d.`a`.`emb`, [1], \"COSINE\") AS _distance\nFROM `shop`.`_default`.`items` AS d\nWHERE d.`cat` = \"b\"\nORDER BY APPROX_VECTOR_DISTANCE(d.`a`.`emb`, [1], \"COSINE\")\nLIMIT 5\n) AS nearest\nWHERE nearest._distance <= 0.25\nORDER BY nearest._distance"
        );
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
    }

    #[test]
    fn what_it_doesnt_take_is_refused() {
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: None,
        };
        assert!(search(&target(), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("shoes".into());
        assert!(search(&target(), &r, &filtered).is_err());
    }
}
