//! libSQL's vector search: `vector_distance_cos` / `vector_distance_l2`
//! over a vector column, nearest first.
//!
//! libSQL's index (`libsql_vector_idx`) is searched only through
//! `vector_top_k('<index>', …)`, which takes the index's name; a search asks
//! for a column, so it orders by the distance instead (exact, every row
//! scanned). On a `F1BIT_BLOB` column libSQL's cosine distance is the Hamming
//! distance, as its index ranks them.
//!
//! libSQL compares only vectors of the same format, and a search doesn't
//! know the column's (`F32_BLOB`, `F64_BLOB`…): the query vector is made in
//! it when the statement runs, from the catalog, as the edit scripts do
//! ([`vector::literal`]).

use dbine_driver::vector::metric;
use dbine_driver::{sql::qualified_name, sql::quote_ident, sql::Quote, VectorSearchSpec};
use dbine_driver::{Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript};
use dbine_driver_sqlite::vector;

/// The metrics libSQL's distance functions offer, any column's (its index
/// has the same two).
pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: vec![metric::COSINE.into(), metric::L2.into()],
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// The search as SQL. `filtered` adds the grid's filters to a `SELECT *
/// FROM …` (the driver's `filtered_browse`). A threshold keeps, of the
/// nearest `k`, those close enough.
pub fn search(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "libSQL busca solo con vectores de números".into(),
        ));
    };
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let function = match m {
        metric::COSINE => "vector_distance_cos",
        metric::L2 => "vector_distance_l2",
        _ => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {m}"
            )))
        }
    };
    let query = vector::literal(
        vector::Engine::Libsql,
        target,
        &req.column,
        &serde_json::json!(values),
    )
    .ok_or_else(|| Error::Query("el vector de búsqueda tiene que tener números".into()))?;
    let base = format!(
        "SELECT *\nFROM {}",
        qualified_name(Quote::Double, target.schema(), &target.name)
    );
    let q = if req.filters.is_empty() {
        base
    } else {
        filtered(&base)?
    };
    // The distance goes in after the filters, so a name in it can't be
    // taken for the query's FROM.
    let rest = q.strip_prefix("SELECT *").ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
    })?;
    let inner = format!(
        "SELECT *, {function}({}, {query}) AS distance{rest}\nORDER BY distance\nLIMIT {}",
        quote_ident(Quote::Double, &req.column),
        req.k
    );
    let text = match req.threshold {
        Some(t) => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE distance <= {t}\nORDER BY distance"
        ),
        None => inner,
    };
    Ok(VectorSearchScript {
        text,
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
        Ok(format!("{base}\nWHERE \"cat\" IS NULL"))
    }

    /// The query vector in the column's format, as the catalog says.
    const QUERY: &str = "(SELECT CASE WHEN t.type LIKE 'F32%' OR t.type LIKE 'FLOAT32(%' THEN vector32(x.v) WHEN t.type LIKE 'F64%' OR t.type LIKE 'FLOAT64(%' THEN vector64(x.v) WHEN t.type LIKE 'F16%' OR t.type LIKE 'FLOAT16(%' THEN vector16(x.v) WHEN t.type LIKE 'FB16%' OR t.type LIKE 'FLOATB16(%' THEN vectorb16(x.v) WHEN t.type LIKE 'F8%' OR t.type LIKE 'FLOAT8(%' THEN vector8(x.v) WHEN t.type LIKE 'F1BIT%' OR t.type LIKE 'FLOAT1BIT(%' THEN vector1bit(x.v) WHEN t.type IS NULL THEN vector32(x.v) ELSE x.v END FROM (SELECT '[1,2.5,-3]' AS v) AS x LEFT JOIN pragma_table_info('items') AS t ON t.name = 'embedding' COLLATE NOCASE)";

    #[test]
    fn orders_by_the_distance_with_the_vector_in_the_columns_format() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            format!("SELECT *, vector_distance_cos(\"embedding\", {QUERY}) AS distance\nFROM \"items\"\nORDER BY distance\nLIMIT 5")
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        // A read, with the catalog lookup inside.
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        r.metric = Some("l2".into());
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert!(
            s.text
                .starts_with("SELECT *, vector_distance_l2(\"embedding\", (SELECT CASE"),
            "{}",
            s.text
        );
        r.metric = Some("ip".into());
        assert!(search(&target(), &r, &where_is_null).is_err());
    }

    #[test]
    fn filters_and_threshold_wrap_the_nearest() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        r.threshold = Some(0.25);
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            format!("SELECT * FROM (\nSELECT *, vector_distance_cos(\"embedding\", {QUERY}) AS distance\nFROM \"items\"\nWHERE \"cat\" IS NULL\nORDER BY distance\nLIMIT 5\n) AS nearest\nWHERE distance <= 0.25\nORDER BY distance")
        );
    }

    #[test]
    fn what_libsql_lacks_is_refused() {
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
