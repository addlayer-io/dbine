//! Spanner's vector search: the exact distance functions (`COSINE_DISTANCE`,
//! `EUCLIDEAN_DISTANCE`, `DOT_PRODUCT`) over an `ARRAY<FLOAT32|FLOAT64>`
//! column, nearest first.
//!
//! Spanner compares only arrays of one element type, with no coercion
//! between `FLOAT32` and `FLOAT64` (not even through `CAST`), and a search
//! doesn't know the column's: the column's numbers are read as `FLOAT64`
//! (`ARRAY_TRANSFORM`) against an `ARRAY<FLOAT64>` query, which works for
//! both. The index-served form (`APPROX_COSINE_DISTANCE(…, options => …)`)
//! needs the column's exact type and fails where no vector index serves the
//! distance, which a search can't tell either, so the search is exact (a
//! scan). Rows without a vector are left out (Spanner sorts NULLs first).

use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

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
    let (function, higher) = match req.metric.as_deref().unwrap_or(metric::COSINE) {
        metric::COSINE => ("COSINE_DISTANCE", false),
        metric::L2 => ("EUCLIDEAN_DISTANCE", false),
        metric::IP => ("DOT_PRODUCT", true),
        m => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {m}"
            )))
        }
    };
    let col = quote_ident(Quote::Backtick, &req.column);
    let score = if higher { "score" } else { "distance" };
    let base = format!(
        "SELECT *\nFROM {}",
        qualified_name(Quote::Backtick, target.schema(), &target.name)
    );
    let q = if req.filters.is_empty() {
        base
    } else {
        filtered(&base)?
    };
    // The search's own condition first, then the grid's filters.
    let not_null = format!("{col} IS NOT NULL");
    let q = match q.split_once("\nWHERE ") {
        Some((head, cond)) => format!("{head}\nWHERE {not_null}\n  AND ({cond})"),
        None => format!("{q}\nWHERE {not_null}"),
    };
    // The score goes in after the filters, so a name in it can't be taken
    // for the query's FROM.
    let rest = q.strip_prefix("SELECT *").ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
    })?;
    let inner = format!(
        "SELECT *, {function}(ARRAY_TRANSFORM({col}, e -> CAST(e AS FLOAT64)), {}) AS {score}{rest}\nORDER BY {score}{}\nLIMIT {}",
        crate::vector_literal(values, "FLOAT64"),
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
