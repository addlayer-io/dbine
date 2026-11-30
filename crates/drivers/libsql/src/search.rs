//! libSQL's vector search: `vector_distance_cos` / `vector_distance_l2`
//! over a vector column, nearest first.
//!
//! libSQL's index (`libsql_vector_idx`, DiskANN) is searched only through
//! `vector_top_k('<index>', <vector>, k)`, which takes the index's name and
//! returns the `k` nearest rows' `rowid`s by the index's metric. When the
//! request names the column's index and searches with its metric (cosine
//! when the index doesn't say), the search is that, joined back to the
//! table by `rowid`, the distance computed for the `k` rows found. With the
//! grid's filters it would filter those `k` (fewer, or none, of the rows
//! that match), so the search is exact then, as it is without an index:
//! ordered by the distance, every row scanned. On a `F1BIT_BLOB` column
//! libSQL's cosine distance is the Hamming distance, as its index ranks
//! them.
//!
//! libSQL compares only vectors of the same format (`vector_top_k` too):
//! the query vector is made in the column's when the statement runs, from
//! the catalog, as the edit scripts do ([`vector::literal`]).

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
    // The index's metric, libSQL's default when it doesn't say.
    let index = req
        .index
        .as_ref()
        .and_then(|i| Some((i.name.as_deref()?, i.metric.as_deref())))
        .filter(|(name, _)| !name.trim().is_empty())
        .map(|(name, m)| (name, m.unwrap_or(metric::COSINE)));
    let m = req
        .metric
        .as_deref()
        .or(index.map(|(_, m)| m))
        .unwrap_or(metric::COSINE);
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
    let table = qualified_name(Quote::Double, target.schema(), &target.name);
    let col = quote_ident(Quote::Double, &req.column);
    let inner = match index.filter(|(_, im)| *im == m && req.filters.is_empty()) {
        // The index's `k` nearest, by `rowid`, with their distance.
        Some((name, _)) => {
            let name = match target.schema().filter(|s| !s.is_empty()) {
                Some(schema) => format!("{schema}.{name}"),
                None => name.to_string(),
            };
            format!(
                "SELECT t.*, {function}(t.{col}, {query}) AS distance\n\
                 FROM vector_top_k('{}', {query}, {k}) AS knn\n\
                 JOIN {table} AS t ON t.rowid = knn.id\n\
                 ORDER BY distance",
                name.replace('\'', "''"),
                k = req.k
            )
        }
        None => {
            let base = format!("SELECT *\nFROM {table}");
            let q = if req.filters.is_empty() {
                base
            } else {
                filtered(&base)?
            };
            // The distance goes in after the filters, so a name in it can't
            // be taken for the query's FROM.
            let rest = q.strip_prefix("SELECT *").ok_or_else(|| {
                Error::Unsupported(
                    "no se pudo agregar el filtro a la consulta de este objeto".into(),
                )
            })?;
            format!(
                "SELECT *, {function}({col}, {query}) AS distance{rest}\nORDER BY distance\nLIMIT {}",
                req.k
            )
        }
    };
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

    fn indexed(r: &mut VectorSearch, metric: Option<&str>) {
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("items_embedding".into()),
            metric: metric.map(Into::into),
            algorithm: None,
        });
    }

    /// With the column's index named and its metric searched: its `k`
    /// nearest (`vector_top_k`), joined back by `rowid`.
    #[test]
    fn the_index_named_is_searched_with_vector_top_k() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        indexed(&mut r, Some("l2"));
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            format!("SELECT t.*, vector_distance_l2(t.\"embedding\", {QUERY}) AS distance\nFROM vector_top_k('items_embedding', {QUERY}, 5) AS knn\nJOIN \"items\" AS t ON t.rowid = knn.id\nORDER BY distance")
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        // Of the `k` found, those close enough.
        r.threshold = Some(0.25);
        r.metric = Some("l2".into());
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert!(
            s.text
                .starts_with("SELECT * FROM (\nSELECT t.*, vector_distance_l2(")
                && s.text.ends_with(
                    "ORDER BY distance\n) AS nearest\nWHERE distance <= 0.25\nORDER BY distance"
                ),
            "{}",
            s.text
        );
        // An index that doesn't say measures with libSQL's default, cosine.
        let mut r = req(&[1.0]);
        indexed(&mut r, None);
        assert!(search(&target(), &r, &where_is_null)
            .unwrap()
            .text
            .contains("vector_distance_cos(t.\"embedding\""));
        // In an attached database, the index by its schema.
        let t = ObjectRef {
            schema: Some("main".into()),
            ..target()
        };
        assert!(search(&t, &r, &where_is_null)
            .unwrap()
            .text
            .contains("FROM vector_top_k('main.items_embedding', "));
    }

    /// Another metric, an index without a name or the grid's filters (they
    /// would filter the `k` found): the exact search.
    #[test]
    fn the_exact_search_where_the_index_cant_serve_it() {
        let exact = |r: &VectorSearch| {
            let t = search(&target(), r, &where_is_null).unwrap().text;
            assert!(!t.contains("vector_top_k"), "{t}");
            t
        };
        let mut r = req(&[1.0]);
        indexed(&mut r, Some("cosine"));
        r.metric = Some("l2".into());
        assert!(exact(&r).starts_with("SELECT *, vector_distance_l2("));
        let mut r = req(&[1.0]);
        indexed(&mut r, Some("cosine"));
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        assert!(exact(&r).contains("\nWHERE \"cat\" IS NULL\n"));
        let mut r = req(&[1.0]);
        indexed(&mut r, Some("cosine"));
        r.index.as_mut().unwrap().name = None;
        exact(&r);
        // The index's metric is the search's when none is asked for.
        let mut r = req(&[1.0]);
        indexed(&mut r, Some("l2"));
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        assert!(exact(&r).starts_with("SELECT *, vector_distance_l2("));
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
