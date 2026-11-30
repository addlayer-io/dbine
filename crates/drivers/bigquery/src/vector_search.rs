//! BigQuery's vector search: `VECTOR_SEARCH` over an `ARRAY<FLOAT64>`
//! column, in its GA (batch) form with a one-row query table.
//!
//! BigQuery searches with the column's vector index when there is one,
//! whatever the distance (the index is trained with the Euclidean one), and
//! exactly (brute force) when there is none. The grid's filters go in the
//! base table's query (`(SELECT * FROM t WHERE …)`, the only clauses
//! `VECTOR_SEARCH` takes there): BigQuery pre-filters on the index's stored
//! columns and post-filters on the others. The output's order isn't
//! guaranteed, so the result is ordered by the distance.
//!
//! The distance is always given: without one, BigQuery takes the index's,
//! which may be `DOT_PRODUCT`, whose distance's direction the reference
//! doesn't state. So `DOT_PRODUCT` isn't offered, and no metric is the
//! engine's default, `EUCLIDEAN`.
//!
//! The BigQuery emulator, which the request's server version names
//! (`BigQuery (emulador, proyecto …)`), has no `VECTOR_SEARCH`: it gets the
//! exact search with `COSINE_DISTANCE` / `EUCLIDEAN_DISTANCE` (the same
//! distances), ordered and limited, rows without a vector left out as
//! `VECTOR_SEARCH` leaves them.

use crate::ddl::{ident, lit, vector_literal};
use dbine_driver::vector::metric;
use dbine_driver::{Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript};

pub fn spec() -> dbine_driver::VectorSearchSpec {
    dbine_driver::VectorSearchSpec {
        metrics: vec![metric::COSINE.into(), metric::L2.into()],
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// The search as GoogleSQL. `filtered` adds the grid's filters to a
/// `SELECT * FROM …` (the driver's `filtered_browse`).
pub fn search(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "BigQuery busca solo con vectores de números".into(),
        ));
    };
    let distance = match req.metric.as_deref().unwrap_or(metric::L2) {
        metric::COSINE => "COSINE",
        metric::L2 => "EUCLIDEAN",
        m => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {m}"
            )))
        }
    };
    let table = match target.schema().filter(|s| !s.is_empty()) {
        Some(ds) => format!("{}.{}", ident(ds), ident(&target.name)),
        None => ident(&target.name),
    };
    let emulator = req
        .server_version
        .as_deref()
        .is_some_and(|v| v.contains("emulador") || v.contains("emulator"));
    if emulator {
        let base = format!("SELECT * FROM {table}");
        let q = if req.filters.is_empty() {
            base
        } else {
            filtered(&base)?
        };
        let rest = q.strip_prefix("SELECT *").ok_or_else(|| {
            Error::Unsupported("no se pudo agregar el filtro a la búsqueda vectorial".into())
        })?;
        let threshold = req
            .threshold
            .map(|t| format!(" AND distance <= {t}"))
            .unwrap_or_default();
        return Ok(VectorSearchScript {
            text: format!(
                "SELECT * FROM (\nSELECT *, {distance}_DISTANCE({}, {}) AS distance{rest}\n)\nWHERE distance IS NOT NULL{threshold}\nORDER BY distance\nLIMIT {}",
                ident(&req.column),
                vector_literal(values),
                req.k
            ),
            score_column: "distance".into(),
            higher_is_closer: false,
        });
    }
    let base = if req.filters.is_empty() {
        format!("TABLE {table}")
    } else {
        format!("({})", filtered(&format!("SELECT * FROM {table}"))?)
    };
    let threshold = req
        .threshold
        .map(|t| format!("\nWHERE distance <= {t}"))
        .unwrap_or_default();
    Ok(VectorSearchScript {
        text: format!(
            "SELECT base.*, distance\nFROM VECTOR_SEARCH(\n  {base},\n  {},\n  (SELECT {} AS query_vector),\n  query_column_to_search => 'query_vector',\n  top_k => {},\n  distance_type => '{distance}'\n){threshold}\nORDER BY distance",
            lit(&req.column),
            vector_literal(values),
            req.k
        ),
        score_column: "distance".into(),
        higher_is_closer: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: Some("ds".into()),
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

    fn filtered(base: &str) -> Result<String> {
        crate::ddl::filtered_browse(
            base,
            &[ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![serde_json::json!("b")],
                sql: None,
            }],
        )
    }

    #[test]
    fn searches_the_table_with_the_distance_given() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT base.*, distance\nFROM VECTOR_SEARCH(\n  TABLE `ds`.`items`,\n  'embedding',\n  (SELECT ARRAY<FLOAT64>[1, 2.5, -3] AS query_vector),\n  query_column_to_search => 'query_vector',\n  top_k => 5,\n  distance_type => 'EUCLIDEAN'\n)\nORDER BY distance"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        r.metric = Some("cosine".into());
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(s.text.contains("distance_type => 'COSINE'"), "{}", s.text);
        r.metric = Some("ip".into());
        assert!(search(&target(), &r, &filtered).is_err());
    }

    #[test]
    fn filters_go_in_the_base_query_and_the_threshold_after() {
        let mut r = req(&[1.0, 0.0]);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }];
        r.threshold = Some(0.25);
        r.column = "it's".into();
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT base.*, distance\nFROM VECTOR_SEARCH(\n  (SELECT * FROM `ds`.`items`\nWHERE `cat` = 'b'),\n  'it\\'s',\n  (SELECT ARRAY<FLOAT64>[1, 0] AS query_vector),\n  query_column_to_search => 'query_vector',\n  top_k => 5,\n  distance_type => 'EUCLIDEAN'\n)\nWHERE distance <= 0.25\nORDER BY distance"
        );
    }

    #[test]
    fn what_bigquery_lacks_is_refused() {
        let s = spec();
        assert!(!s.sparse && !s.server_text && s.fusions.is_empty());
        let mut r = req(&[1.0]);
        r.keywords = Some("red".into());
        assert!(search(&target(), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(search(&target(), &r, &filtered).is_err());
    }

    #[test]
    fn the_emulator_gets_the_exact_search() {
        let mut r = req(&[1.0, 0.0]);
        r.server_version = Some("BigQuery (emulador, proyecto test)".into());
        r.metric = Some("cosine".into());
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }];
        r.threshold = Some(0.25);
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, COSINE_DISTANCE(`embedding`, ARRAY<FLOAT64>[1, 0]) AS distance FROM `ds`.`items`\nWHERE `cat` = 'b'\n)\nWHERE distance IS NOT NULL AND distance <= 0.25\nORDER BY distance\nLIMIT 5"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        let mut r = req(&[1.0]);
        r.server_version = Some("BigQuery (emulador, proyecto test)".into());
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(s.text.contains("EUCLIDEAN_DISTANCE(`embedding`, ARRAY<FLOAT64>[1]) AS distance FROM `ds`.`items`\n)"), "{}", s.text);
        // BigQuery itself: VECTOR_SEARCH.
        r.server_version = Some("Google BigQuery (proyecto p)".into());
        assert!(search(&target(), &r, &filtered)
            .unwrap()
            .text
            .contains("VECTOR_SEARCH("));
    }
}
