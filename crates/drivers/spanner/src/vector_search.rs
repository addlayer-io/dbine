//! Spanner's vector search over an `ARRAY<FLOAT32|FLOAT64>` column, nearest
//! first.
//!
//! Through the column's vector index when the request names one that
//! measures with the metric searched and says the column's element: the
//! approximate functions (`APPROX_COSINE_DISTANCE`,
//! `APPROX_EUCLIDEAN_DISTANCE`, `APPROX_DOT_PRODUCT`) with the query vector
//! in the column's own element type (Spanner compares only arrays of one,
//! with no coercion between `FLOAT32` and `FLOAT64`, not even through
//! `CAST`) and `options => JSON '{"num_leaves_to_search": 10}'`, the
//! documentation's example (the request doesn't carry the index's
//! `num_leaves`, whose 1% Google recommends). They fail where no vector
//! index serves the distance ("No usable vector index"), hence the request's
//! index decides. With the grid's filters the index would filter the leaves
//! it searched (fewer, or none, of the rows that match), so the search is
//! exact then.
//!
//! Otherwise the exact distance functions (`COSINE_DISTANCE`,
//! `EUCLIDEAN_DISTANCE`, `DOT_PRODUCT`), every row scanned: the column's
//! numbers read as `FLOAT64` (`ARRAY_TRANSFORM`) against an
//! `ARRAY<FLOAT64>` query, which works for both element types. Rows without
//! a vector are left out (Spanner sorts NULLs first; the index needs it).

use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorElement, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};

/// The leaves an approximate search reads (`num_leaves_to_search`): the
/// documentation's example; the request doesn't say the index's own size.
const LEAVES: u32 = 10;

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: vec![metric::COSINE.into(), metric::L2.into(), metric::IP.into()],
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// The search as GoogleSQL. `filtered` adds the grid's filters to a
/// `SELECT * FROM …` (the driver's `filtered_browse`). A threshold keeps, of
/// the nearest `k`, those close enough.
pub fn search(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "Spanner busca solo con vectores de números".into(),
        ));
    };
    let indexed = req.index.as_ref().and_then(|i| i.metric.as_deref());
    let m = req.metric.as_deref().or(indexed).unwrap_or(metric::COSINE);
    let (function, higher) = match m {
        metric::COSINE => ("COSINE_DISTANCE", false),
        metric::L2 => ("EUCLIDEAN_DISTANCE", false),
        metric::IP => ("DOT_PRODUCT", true),
        m => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {m}"
            )))
        }
    };
    // The column's element, for a query vector of the same type.
    let element = req
        .column_type
        .as_ref()
        .filter(|t| !t.sparse)
        .and_then(|t| match t.element {
            VectorElement::F32 => Some("FLOAT32"),
            VectorElement::F64 => Some("FLOAT64"),
            _ => None,
        });
    let approx = element.filter(|_| indexed == Some(m) && req.filters.is_empty());
    let col = quote_ident(Quote::BacktickBackslash, &req.column);
    let score = if higher { "score" } else { "distance" };
    let base = format!(
        "SELECT *\nFROM {}",
        qualified_name(Quote::BacktickBackslash, target.schema(), &target.name)
    );
    let q = if req.filters.is_empty() {
        base.clone()
    } else {
        filtered(&base)?
    };
    // The search's own condition first, then the grid's filters: what
    // follows `base` in the filtered browse, never a piece of it (a quoted
    // name can hold a line break), or the search is refused.
    let not_null = format!("{col} IS NOT NULL");
    let refused =
        || Error::Unsupported("no se pudo agregar el filtro a la búsqueda vectorial".into());
    let q = match q.strip_prefix(&base) {
        Some("") => format!("{base}\nWHERE {not_null}"),
        Some(rest) => {
            let cond = rest.strip_prefix("\nWHERE ").ok_or_else(refused)?;
            format!("{base}\nWHERE {not_null}\n  AND ({cond})")
        }
        None => return Err(refused()),
    };
    // The score goes in after the filters, so a name in it can't be taken
    // for the query's FROM.
    let rest = q.strip_prefix("SELECT *").ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
    })?;
    let expr = match approx {
        Some(float) => format!(
            "APPROX_{function}({col}, {}, options => JSON '{{\"num_leaves_to_search\": {LEAVES}}}')",
            crate::vector_literal(values, float)
        ),
        None => format!(
            "{function}(ARRAY_TRANSFORM({col}, e -> CAST(e AS FLOAT64)), {})",
            crate::vector_literal(values, "FLOAT64")
        ),
    };
    let inner = format!(
        "SELECT *, {expr} AS {score}{rest}\nORDER BY {score}{}\nLIMIT {}",
        if higher { " DESC" } else { "" },
        req.k
    );
    let text = match req.threshold {
        Some(t) if higher => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE score >= {t}\nORDER BY score DESC"
        ),
        Some(t) => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE distance <= {t}\nORDER BY distance"
        ),
        None => inner,
    };
    Ok(VectorSearchScript {
        text,
        score_column: score.into(),
        higher_is_closer: higher,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "items".into(),
        }
    }

    fn req(values: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "embedding".into(),
            query: VectorQuery::Dense {
                values: values.to_vec(),
            },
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

    fn where_is_null(base: &str) -> Result<String> {
        Ok(format!("{base}\nWHERE `cat` IS NULL"))
    }

    #[test]
    fn orders_by_the_distance_of_the_metric_over_float64() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, COSINE_DISTANCE(ARRAY_TRANSFORM(`embedding`, e -> CAST(e AS FLOAT64)), ARRAY<FLOAT64>[1, 2.5, -3]) AS distance\nFROM `items`\nWHERE `embedding` IS NOT NULL\nORDER BY distance\nLIMIT 5"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        r.metric = Some("l2".into());
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert!(
            s.text.starts_with("SELECT *, EUCLIDEAN_DISTANCE("),
            "{}",
            s.text
        );
        r.metric = Some("l1".into());
        assert!(search(&target(), &r, &where_is_null).is_err());
    }

    /// The grid's condition comes from the browse only when it starts
    /// with the search's own query: a table name with a line break stays
    /// in its quotes, and a browse that doesn't start with it is refused.
    #[test]
    fn the_grids_condition_comes_only_after_the_query() {
        let mut r = req(&[1.0]);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        let odd = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "t\nx".into(),
        };
        let s = search(&odd, &r, &|q| crate::filtered_browse(q, &r.filters)).unwrap();
        assert!(
            s.text
                .contains("\nFROM `t\nx`\nWHERE `embedding` IS NOT NULL\n  AND (`cat` IS NULL)\n"),
            "{}",
            s.text
        );
        let elsewhere = |_: &str| Ok("SELECT *\nFROM `x`\nWHERE `cat` IS NULL".to_string());
        assert!(search(&target(), &r, &elsewhere).is_err());
    }

    /// The vector column and the table quoted as GoogleSQL reads them.
    #[test]
    fn hostile_names_stay_one_name() {
        let mut r = req(&[1.0]);
        r.column = "e\\".into();
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("s`".into()),
            name: "t\\` WHERE TRUE --".into(),
        };
        let s = search(&t, &r, &where_is_null).unwrap();
        assert!(
            s.text
                .contains("FROM `s\\``.`t\\\\\\` WHERE TRUE --`\nWHERE `e\\\\` IS NOT NULL"),
            "{}",
            s.text
        );
    }

    #[test]
    fn the_dot_product_is_a_score_in_descending_order() {
        let mut r = req(&[1.0, 0.0]);
        r.metric = Some("ip".into());
        r.threshold = Some(0.5);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, DOT_PRODUCT(ARRAY_TRANSFORM(`embedding`, e -> CAST(e AS FLOAT64)), ARRAY<FLOAT64>[1, 0]) AS score\nFROM `items`\nWHERE `embedding` IS NOT NULL\n  AND (`cat` IS NULL)\nORDER BY score DESC\nLIMIT 5\n) AS nearest\nWHERE score >= 0.5\nORDER BY score DESC"
        );
        assert_eq!(s.score_column, "score");
        assert!(s.higher_is_closer);
    }

    fn indexed(r: &mut VectorSearch, metric: &str, element: VectorElement) {
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("items_embedding".into()),
            metric: Some(metric.into()),
            algorithm: None,
        });
        r.column_type = Some(dbine_driver::VectorMeta::dense(Some(3), element));
    }

    /// With the column's index named, its metric searched and the column's
    /// element known: the approximate function, the query vector in that
    /// element, no ARRAY_TRANSFORM.
    #[test]
    fn the_index_named_is_searched_with_the_approximate_function() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        indexed(&mut r, "cosine", VectorElement::F32);
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, APPROX_COSINE_DISTANCE(`embedding`, ARRAY<FLOAT32>[1, 2.5, -3], options => JSON '{\"num_leaves_to_search\": 10}') AS distance\nFROM `items`\nWHERE `embedding` IS NOT NULL\nORDER BY distance\nLIMIT 5"
        );
        assert!(!s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        indexed(&mut r, "l2", VectorElement::F64);
        assert!(search(&target(), &r, &where_is_null)
            .unwrap()
            .text
            .starts_with(
            "SELECT *, APPROX_EUCLIDEAN_DISTANCE(`embedding`, ARRAY<FLOAT64>[1, 2.5, -3], options"
        ));
        // The dot product: a score, in descending order; the threshold
        // around the `k` found.
        indexed(&mut r, "ip", VectorElement::F32);
        r.metric = Some("ip".into());
        r.threshold = Some(0.5);
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, APPROX_DOT_PRODUCT(`embedding`, ARRAY<FLOAT32>[1, 2.5, -3], options => JSON '{\"num_leaves_to_search\": 10}') AS score\nFROM `items`\nWHERE `embedding` IS NOT NULL\nORDER BY score DESC\nLIMIT 5\n) AS nearest\nWHERE score >= 0.5\nORDER BY score DESC"
        );
        assert!(s.higher_is_closer);
    }

    /// Another metric, an unknown element (or one Spanner's index doesn't
    /// take), an index of unknown metric or the grid's filters: exact.
    #[test]
    fn the_exact_search_where_the_index_cant_serve_it() {
        let exact = |r: &VectorSearch| {
            let t = search(&target(), r, &where_is_null).unwrap().text;
            assert!(!t.contains("APPROX_"), "{t}");
            assert!(t.contains("ARRAY_TRANSFORM("), "{t}");
            t
        };
        let mut r = req(&[1.0]);
        indexed(&mut r, "cosine", VectorElement::F32);
        r.metric = Some("l2".into());
        assert!(exact(&r).starts_with("SELECT *, EUCLIDEAN_DISTANCE("));
        let mut r = req(&[1.0]);
        indexed(&mut r, "cosine", VectorElement::F32);
        r.column_type = None;
        exact(&r);
        indexed(&mut r, "cosine", VectorElement::I8);
        exact(&r);
        indexed(&mut r, "cosine", VectorElement::F32);
        r.index.as_mut().unwrap().metric = None;
        exact(&r);
        let mut r = req(&[1.0]);
        indexed(&mut r, "ip", VectorElement::F32);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        // The index's metric is still the search's.
        assert!(exact(&r).starts_with("SELECT *, DOT_PRODUCT("));
    }

    #[test]
    fn what_spanner_lacks_is_refused() {
        let s = spec();
        assert!(!s.sparse && !s.server_text && s.fusions.is_empty());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: None,
        };
        assert!(search(&target(), &r, &where_is_null).is_err());
    }
}
