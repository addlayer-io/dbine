//! The vector search ("Buscar similares", the search panel) on SQL Server
//! 2025 and Azure SQL: an exact k-nearest search with `VECTOR_DISTANCE`.
//!
//! `VECTOR_SEARCH`, the approximate search through a DiskANN index, is not
//! written: it fails without a vector index of the same metric on the
//! column (Msg 42227), needs `PREVIEW_FEATURES` on the database to parse
//! at all, takes the query vector only from a variable (`DECLARE`, a
//! second statement) and filters after taking its `TOP_N`. The query
//! below runs on any vector column, with the grid's filters applied before
//! the nearest are taken.
//!
//! The query vector is a float32 `vector(n)` (`CAST(N'[…]' AS vector(n))`:
//! `VECTOR_DISTANCE` takes no text). SQL Server refuses to compare it with
//! a float16 column (Msg 42243) and converts neither way (Msg 42238); the
//! request doesn't say the column's base type, so float16 columns can't be
//! searched yet.

use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

/// The search's score column: `VECTOR_DISTANCE` is a distance (`dot` is
/// the negative dot product), lower is closer.
const SCORE: &str = "distance";

/// What the search offers: the three distances of `VECTOR_DISTANCE`, a
/// threshold and the grid's filters, all in the WHERE.
pub(crate) fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: [metric::COSINE, metric::L2, metric::IP]
            .iter()
            .map(|m| m.to_string())
            .collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// `VECTOR_DISTANCE`'s name of a metric.
fn distance_name(m: &str) -> Option<&'static str> {
    Some(match m {
        metric::COSINE => "cosine",
        metric::L2 => "euclidean",
        metric::IP => "dot",
        _ => return None,
    })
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

/// The search as T-SQL: the table's rows with their distance to the query
/// vector, computed once in a `CROSS APPLY` so the threshold and the order
/// use it by name.
pub(crate) fn script(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "SQL Server busca solo con vectores de números".into(),
        ));
    };
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let name = distance_name(m)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let table = qualified_name(Quote::Bracket, target.schema(), &target.name);
    let col = quote_ident(Quote::Bracket, &req.column);
    let literal = req.dense_literal().unwrap_or_default().replace('\'', "''");
    // The column's element when the request knows it (SQL Server converts
    // neither float16 nor float32 into the other).
    let query = match req.column_type.as_ref().map(|t| t.element) {
        Some(dbine_driver::VectorElement::F16) => {
            format!("CAST(N'{literal}' AS vector({}, float16))", values.len())
        }
        _ => format!("CAST(N'{literal}' AS vector({}))", values.len()),
    };
    let score = quote_ident(Quote::Bracket, SCORE);
    let mut text = format!(
        "SELECT TOP ({k}) t.*, d.{score}\nFROM {table} AS t\n\
         CROSS APPLY (SELECT VECTOR_DISTANCE('{name}', t.{col}, {query}) AS {score}) AS d",
        k = req.k
    );
    let filter = filter_condition(&table, req, filtered)?;
    match (filter, req.threshold) {
        (Some(f), Some(t)) => text.push_str(&format!("\nWHERE ({f})\n  AND d.{score} <= {t}")),
        (Some(f), None) => text.push_str(&format!("\nWHERE {f}")),
        (None, Some(t)) => text.push_str(&format!("\nWHERE d.{score} <= {t}")),
        (None, None) => {}
    }
    text.push_str(&format!("\nORDER BY d.{score}"));
    Ok(VectorSearchScript {
        text,
        score_column: SCORE.into(),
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
            schema: Some("dbo".into()),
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

    fn where_cat(base: &str) -> Result<String> {
        Ok(format!("{base}\nWHERE [cat] = N'b'"))
    }

    fn only_b() -> Vec<ColumnFilter> {
        vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }]
    }

    #[test]
    fn the_distance_is_computed_once_and_orders_the_rows() {
        let s = script(&target(), &req(&[1.0, 2.5, -3.0]), &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT TOP (5) t.*, d.[distance]\nFROM [dbo].[items] AS t\n\
             CROSS APPLY (SELECT VECTOR_DISTANCE('cosine', t.[embedding], CAST(N'[1,2.5,-3]' AS vector(3))) AS [distance]) AS d\n\
             ORDER BY d.[distance]"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
    }

    #[test]
    fn each_metric_has_its_distance() {
        let mut r = req(&[1.0]);
        for (m, name) in [("cosine", "cosine"), ("l2", "euclidean"), ("ip", "dot")] {
            r.metric = Some(m.into());
            let s = script(&target(), &r, &where_cat).unwrap();
            assert!(
                s.text
                    .contains(&format!("VECTOR_DISTANCE('{name}', t.[embedding]")),
                "{m}: {}",
                s.text
            );
        }
        r.metric = Some("l1".into());
        assert!(matches!(
            script(&target(), &r, &where_cat),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn filters_and_threshold_go_in_the_where() {
        let mut r = req(&[1.0, 0.0]);
        r.filters = only_b();
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text
                .ends_with("AS d\nWHERE [cat] = N'b'\nORDER BY d.[distance]"),
            "{}",
            s.text
        );
        r.threshold = Some(0.25);
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text.ends_with(
                "AS d\nWHERE ([cat] = N'b')\n  AND d.[distance] <= 0.25\nORDER BY d.[distance]"
            ),
            "{}",
            s.text
        );
        r.filters.clear();
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text
                .ends_with("AS d\nWHERE d.[distance] <= 0.25\nORDER BY d.[distance]"),
            "{}",
            s.text
        );
    }

    #[test]
    fn names_are_bracketed_and_the_schema_is_optional() {
        let mut r = req(&[1.0]);
        r.column = "my]vec".into();
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "odd name".into(),
        };
        let s = script(&t, &r, &where_cat).unwrap();
        assert!(s.text.contains("FROM [odd name] AS t"), "{}", s.text);
        assert!(s.text.contains("t.[my]]vec]"), "{}", s.text);
    }

    #[test]
    fn only_the_engines_with_vectors_search() {
        for d in crate::drivers() {
            let id = d.info().id;
            let has = matches!(id, "sqlserver" | "azuresql");
            assert_eq!(d.vector_search_spec().is_some(), has, "{id}");
            assert_eq!(
                d.vector_search(&target(), &req(&[1.0])).is_ok(),
                has,
                "{id}"
            );
        }
        let spec = crate::drivers()[0].vector_search_spec().unwrap();
        assert_eq!(spec.metrics, ["cosine", "l2", "ip"]);
        assert!(spec.threshold && spec.filters);
        assert!(!spec.sparse && !spec.server_text && spec.fusions.is_empty());
        assert_eq!(spec.max_k, 0);
    }

    #[test]
    fn what_sql_server_lacks_is_refused() {
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: Some(3),
        };
        assert!(script(&target(), &r, &where_cat).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("red shoes".into());
        assert!(script(&target(), &r, &where_cat).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(script(&target(), &r, &where_cat).is_err());
        // A filter the driver can't add is said, not dropped.
        let mut r = req(&[1.0]);
        r.filters = only_b();
        let refuse = |_: &str| -> Result<String> { Err(Error::Unsupported("no".into())) };
        assert!(script(&target(), &r, &refuse).is_err());
    }

    /// A float16 column gets a float16 query vector.
    #[test]
    fn a_float16_column_gets_a_float16_query() {
        use dbine_driver::{VectorElement as E, VectorMeta};
        let d = crate::drivers()
            .into_iter()
            .find(|d| d.info().id == "sqlserver")
            .unwrap();
        let mut r = req(&[1.0, 2.0]);
        r.column_type = Some(VectorMeta {
            dims: Some(2),
            element: E::F16,
            sparse: false,
        });
        let s = d.vector_search(&target(), &r).unwrap();
        assert!(s.text.contains("AS vector(2, float16))"), "{}", s.text);
        r.column_type = None;
        assert!(d
            .vector_search(&target(), &r)
            .unwrap()
            .text
            .contains("AS vector(2))"));
    }
}
