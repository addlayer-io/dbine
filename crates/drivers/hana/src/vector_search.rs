//! The vector search ("Buscar similares", the search panel) on SAP HANA
//! Cloud: `SELECT TOP k … ORDER BY COSINE_SIMILARITY(column, vector) DESC`
//! (or `L2DISTANCE … ASC`), the form an HNSW index of the same similarity
//! function serves (SAP's SQL reference; DBine has no HANA Cloud at hand to
//! check the plans, so this is covered by unit tests). With no metric asked
//! for, the one of the column's index the request names.
//!
//! The two functions read in opposite directions: COSINE_SIMILARITY is a
//! similarity (`score`, higher is closer), L2DISTANCE a distance
//! (`distance`, lower is closer).
//!
//! The query vector is in the column's own type: `TO_REAL_VECTOR('[…]')`,
//! or `TO_HALF_VECTOR('[…]')` for a `HALF_VECTOR` column (HANA Cloud QRC
//! 2/2025) when the request's column type says its elements are float16.
//! HANA casts neither text nor the other vector type by itself: SAP's own
//! client (`langchain-hana`, `utils.py`: `_to_target_vector_type`) writes
//! the query vector as `TO_<column type>(…)`, and turns `VECTOR_EMBEDDING`'s
//! `REAL_VECTOR` into `TO_HALF_VECTOR(…)` for a `HALF_VECTOR` column.

use crate::vector::{native_metric, HALF, TYPE};
use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorElement, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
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
    // Vectors are SAP HANA Cloud's (`SYS.M_DATABASE.VERSION` 4.x); the
    // on-premise 2.0 has none. An unreadable version searches.
    let major = req
        .server_version
        .as_deref()
        .and_then(|v| dbine_driver::functions::version_numbers(v).first().copied());
    if major.is_some_and(|m| m < 4) {
        return Err(Error::Unsupported(
            "la búsqueda vectorial es de SAP HANA Cloud: hace falta SAP HANA Cloud (versión 4) o posterior".into(),
        ));
    }
    let m = req.effective_metric().unwrap_or(metric::COSINE);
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
    // The column's own vector type.
    let kind = match req.column_type.as_ref().map(|t| t.element) {
        Some(VectorElement::F16) => HALF,
        _ => TYPE,
    };
    let expr = format!("{function}(t.{col}, TO_{kind}('{literal}'))");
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

    /// A `HALF_VECTOR` column (float16 elements, as the result or the
    /// describe marks it) gets a `HALF_VECTOR` query vector; a `REAL_VECTOR`
    /// one, or an unknown column type, a `REAL_VECTOR`.
    #[test]
    fn a_half_vector_column_gets_a_half_vector_query() {
        use dbine_driver::VectorMeta;
        let mut r = req(&[1.0, 0.5]);
        r.column_type = Some(VectorMeta::dense(Some(2), VectorElement::F16));
        let s = script(&target(), &r, &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT TOP 5 t.*, COSINE_SIMILARITY(t.\"EMBEDDING\", TO_HALF_VECTOR('[1,0.5]')) AS \"score\"\n\
             FROM \"DBINE\".\"ITEMS\" t\n\
             ORDER BY COSINE_SIMILARITY(t.\"EMBEDDING\", TO_HALF_VECTOR('[1,0.5]')) DESC"
        );
        r.metric = Some("l2".into());
        r.threshold = Some(0.5);
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text.contains(
                "L2DISTANCE(t.\"EMBEDDING\", TO_HALF_VECTOR('[1,0.5]')) ASC\n) AS nearest"
            ),
            "{}",
            s.text
        );
        for other in [Some(VectorElement::F32), None] {
            r.column_type = other.map(|e| VectorMeta::dense(Some(2), e));
            let t = script(&target(), &r, &where_cat).unwrap().text;
            assert!(
                t.contains("TO_REAL_VECTOR('[1,0.5]')") && !t.contains("HALF"),
                "{t}"
            );
        }
    }

    /// With no metric asked for, the column's index's, so its HNSW index
    /// serves the search.
    #[test]
    fn the_indexs_function_when_none_is_asked_for() {
        let mut r = req(&[1.0]);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("IX".into()),
            metric: Some("l2".into()),
            algorithm: Some("hnsw".into()),
        });
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(s.text.contains("ORDER BY L2DISTANCE("), "{}", s.text);
        assert_eq!(s.score_column, "distance");
        r.metric = Some("cosine".into());
        assert!(script(&target(), &r, &where_cat)
            .unwrap()
            .text
            .contains("ORDER BY COSINE_SIMILARITY("));
    }

    /// Vectors are SAP HANA Cloud's: the on-premise 2.0 is refused with
    /// what's needed; Cloud and unknown versions search.
    #[test]
    fn on_premise_hana_is_refused_with_what_is_needed() {
        let mut r = req(&[1.0]);
        r.server_version = Some("SAP HANA 2.00.076.00.1705400033".into());
        let e = script(&target(), &r, &where_cat).unwrap_err().to_string();
        assert!(e.contains("hace falta SAP HANA Cloud"), "{e}");
        for ok in ["SAP HANA 4.00.000.00.1729232516", "SAP HANA ", ""] {
            r.server_version = Some(ok.into());
            script(&target(), &r, &where_cat).unwrap();
        }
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
