//! The vector search ("Buscar similares", the search panel) on SAP HANA
//! Cloud: `SELECT TOP k … ORDER BY COSINE_SIMILARITY(column, vector) DESC`
//! (or `L2DISTANCE … ASC`), the form an HNSW index of the same similarity
//! function serves (SAP's SQL reference; DBine has no HANA Cloud at hand to
//! check the plans, so this is covered by unit tests).
//!
//! The two functions read in opposite directions: COSINE_SIMILARITY is a
//! similarity (`score`, higher is closer), L2DISTANCE a distance
//! (`distance`, lower is closer).
//!
//! The query vector is a `REAL_VECTOR` (`TO_REAL_VECTOR('[…]')`): HANA casts
//! neither text nor the other vector type by itself, and the request
//! doesn't say the column's type, so a `HALF_VECTOR` column can't be
//! searched yet.

use crate::vector::{native_metric, TYPE};
use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

/// What the search offers: the two similarity functions of the vector
/// engine (and of its HNSW indexes), a threshold and the grid's filters.
pub(crate) fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: vec![metric::COSINE.into(), metric::L2.into()],
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// The grid's filters as a WHERE condition, with the driver's quoting and
/// literals (`filtered`: its `filtered_browse`); `None` without filters.
fn filter_condition(
    table: &str,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<Option<String>> {
    if req.filters.is_empty() {
        return Ok(None);
    }
    let base = format!("SELECT *\nFROM {table}");
    let q = filtered(&base)?;
    q.strip_prefix(&base)
        .and_then(|r| r.strip_prefix("\nWHERE "))
        .map(|c| Some(c.to_string()))
        .ok_or_else(|| {
            Error::Unsupported("no se pudo agregar el filtro a la búsqueda vectorial".into())
        })
}

/// The search as SQL: the `k` closest rows with their score, ordered by
/// the function itself (so the index serves it), the threshold around
/// them.
pub(crate) fn script(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    if !matches!(req.query, VectorQuery::Dense { .. }) {
        return Err(Error::Unsupported(
            "SAP HANA busca solo con vectores de números".into(),
        ));
    }
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let function = native_metric(m)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let similarity = m == metric::COSINE;
    let (score, order, keep) = if similarity {
        ("score", "DESC", ">=")
    } else {
        ("distance", "ASC", "<=")
    };
    let table = qualified_name(Quote::Double, target.schema(), &target.name);
    let col = quote_ident(Quote::Double, &req.column);
    let literal = req.dense_literal().unwrap_or_default();
    let expr = format!("{function}(t.{col}, TO_{TYPE}('{literal}'))");
    let alias = quote_ident(Quote::Double, score);
    let mut inner = format!(
        "SELECT TOP {} t.*, {expr} AS {alias}\nFROM {table} t",
        req.k
    );
    if let Some(f) = filter_condition(&table, req, filtered)? {
        inner.push_str(&format!("\nWHERE {f}"));
    }
    inner.push_str(&format!("\nORDER BY {expr} {order}"));
    let text = match req.threshold {
        Some(t) => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE {alias} {keep} {t}\nORDER BY {alias} {order}"
        ),
        None => inner,
    };
    Ok(VectorSearchScript {
        text,
        score_column: score.into(),
        higher_is_closer: similarity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: Some("DBINE".into()),
            name: "ITEMS".into(),
        }
    }

    fn req(values: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "EMBEDDING".into(),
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

    fn where_cat(base: &str) -> Result<String> {
        Ok(format!("{base}\nWHERE \"CAT\" = 'b'"))
    }

    #[test]
    fn cosine_is_a_similarity_ordered_by_the_function() {
        let s = script(&target(), &req(&[1.0, 2.5, -3.0]), &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT TOP 5 t.*, COSINE_SIMILARITY(t.\"EMBEDDING\", TO_REAL_VECTOR('[1,2.5,-3]')) AS \"score\"\n\
             FROM \"DBINE\".\"ITEMS\" t\n\
             ORDER BY COSINE_SIMILARITY(t.\"EMBEDDING\", TO_REAL_VECTOR('[1,2.5,-3]')) DESC"
        );
        assert_eq!(s.score_column, "score");
        assert!(s.higher_is_closer);
    }

    #[test]
    fn l2_is_a_distance() {
        let mut r = req(&[1.0, 0.0]);
        r.metric = Some("l2".into());
        let s = script(&target(), &r, &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT TOP 5 t.*, L2DISTANCE(t.\"EMBEDDING\", TO_REAL_VECTOR('[1,0]')) AS \"distance\"\n\
             FROM \"DBINE\".\"ITEMS\" t\n\
             ORDER BY L2DISTANCE(t.\"EMBEDDING\", TO_REAL_VECTOR('[1,0]')) ASC"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        r.metric = Some("ip".into());
        assert!(script(&target(), &r, &where_cat).is_err());
    }

    #[test]
    fn filters_go_inside_and_the_threshold_keeps_the_close_side() {
        let mut r = req(&[1.0]);
        r.filters = vec![ColumnFilter {
            column: "CAT".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }];
        r.threshold = Some(0.8);
        let s = script(&target(), &r, &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\n\
             SELECT TOP 5 t.*, COSINE_SIMILARITY(t.\"EMBEDDING\", TO_REAL_VECTOR('[1]')) AS \"score\"\n\
             FROM \"DBINE\".\"ITEMS\" t\n\
             WHERE \"CAT\" = 'b'\n\
             ORDER BY COSINE_SIMILARITY(t.\"EMBEDDING\", TO_REAL_VECTOR('[1]')) DESC\n\
             ) AS nearest\n\
             WHERE \"score\" >= 0.8\n\
             ORDER BY \"score\" DESC"
        );
        r.metric = Some("l2".into());
        r.threshold = Some(0.5);
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text
                .ends_with(") AS nearest\nWHERE \"distance\" <= 0.5\nORDER BY \"distance\" ASC"),
            "{}",
            s.text
        );
    }

    #[test]
    fn the_drivers_filters_and_quoting_are_used() {
        let d = crate::drivers().remove(0);
        let spec = d.vector_search_spec().unwrap();
        assert_eq!(spec.metrics, ["cosine", "l2"]);
        assert!(spec.threshold && spec.filters);
        assert!(!spec.sparse && !spec.server_text && spec.fusions.is_empty());
        let mut r = req(&[1.0]);
        r.filters = vec![ColumnFilter {
            column: "CAT".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }];
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "My \"T\"".into(),
        };
        let s = d.vector_search(&t, &r).unwrap();
        assert!(
            s.text
                .contains("FROM \"My \"\"T\"\"\" t\nWHERE \"CAT\" = 'b'\n"),
            "{}",
            s.text
        );
    }

    #[test]
    fn what_hana_lacks_is_refused() {
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: Some(3),
        };
        assert!(script(&target(), &r, &where_cat).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(script(&target(), &r, &where_cat).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("shoes".into());
        assert!(script(&target(), &r, &where_cat).is_err());
    }
}
