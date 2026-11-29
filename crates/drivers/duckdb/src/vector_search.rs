//! DuckDB's vector search: the `array_*` distances over `FLOAT[n]` /
//! `DOUBLE[n]` columns, in the form vss's HNSW index serves. Only
//! `dbine_driver` is used here: the Flight SQL driver includes this file for
//! the DuckDB behind GizmoSQL.

/// The `array_*` distance of a metric, the one vss's HNSW index of that
/// metric serves (`l2sq`: `array_distance`, `cosine`:
/// `array_cosine_distance`, `ip`: `array_negative_inner_product`); lower is
/// closer.
fn search_function(m: &str) -> Option<&'static str> {
    use dbine_driver::vector::metric;
    Some(match m {
        metric::COSINE => "array_cosine_distance",
        metric::L2 => "array_distance",
        metric::IP => "array_negative_inner_product",
        _ => return None,
    })
}

/// The engine the request's server version names: DuckDB and its version
/// (`DuckDB v1.4.1` embedded, `gizmosql duckdb v1.4.1` over Flight SQL;
/// `None` when it has no number), or the refusal of an engine without
/// DuckDB's functions; `Ok(None)` when it names none.
fn duckdb_version(req: &dbine_driver::VectorSearch) -> dbine_driver::Result<Option<&str>> {
    use dbine_driver::Error;
    let Some(text) = req.server_version.as_deref() else {
        return Ok(None);
    };
    let lower = text.to_ascii_lowercase();
    if lower.contains("sqlite") {
        return Err(Error::Unsupported(
            "el motor detrás de este servidor es SQLite, que no tiene funciones vectoriales".into(),
        ));
    }
    if lower.contains("dremio") {
        return Err(Error::Unsupported(
            "Dremio no tiene las funciones vectoriales de DuckDB (array_cosine_distance y las demás) con las que se escribe esta búsqueda".into(),
        ));
    }
    Ok(lower
        .find("duckdb")
        .map(|i| &text[i + "duckdb".len()..])
        .filter(|v| !dbine_driver::functions::version_numbers(v).is_empty()))
}

/// DuckDB's vector search: the `array_*` distances over `FLOAT[n]` /
/// `DOUBLE[n]` columns, exact, or served by an HNSW index of the same
/// metric (the app asks with the index's). The grid's filters go in the
/// same `WHERE`.
pub fn search_spec() -> dbine_driver::VectorSearchSpec {
    use dbine_driver::vector::metric;
    dbine_driver::VectorSearchSpec {
        metrics: [metric::COSINE, metric::L2, metric::IP]
            .iter()
            .map(|m| m.to_string())
            .collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// The search as SQL, in the form vss's HNSW index matches: `ORDER BY
/// array_cosine_distance(column, [ … ]::FLOAT[n]) LIMIT k`. The query vector
/// is a `FLOAT[n]` (the only one the index takes); DuckDB widens it for a
/// `DOUBLE[n]` column. `filtered` adds the grid's filters to a `SELECT *
/// FROM …` (the driver's `filtered_browse`). A threshold keeps, of the
/// nearest `k`, those close enough.
///
/// The request carries the server's version: DuckDB 0.10–1.0, which have
/// neither `array_cosine_distance` nor `array_negative_inner_product`
/// (1.1's), get `1 - array_cosine_similarity(…)` and
/// `-array_inner_product(…)`, the same values; SQLite (GizmoSQL's other
/// engine) and Dremio behind Flight SQL are refused; an unknown version or
/// engine gets 1.1's functions.
pub fn search(
    target: &dbine_driver::ObjectRef,
    req: &dbine_driver::VectorSearch,
    filtered: &dyn Fn(&str) -> dbine_driver::Result<String>,
) -> dbine_driver::Result<dbine_driver::VectorSearchScript> {
    use dbine_driver::sql::{qualified_name, quote_ident, Quote};
    use dbine_driver::{vector::metric, Error, VectorQuery};
    req.check(&search_spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "DuckDB busca solo con vectores de números".into(),
        ));
    };
    let before_1_1 =
        duckdb_version(req)?.is_some_and(|v| !dbine_driver::functions::version_at_least(v, "1.1"));
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let function = search_function(m)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let args = format!(
        "{}, {}::FLOAT[{}]",
        quote_ident(Quote::Double, &req.column),
        dbine_driver::vector::text(values.iter().copied()),
        values.len()
    );
    let expr = match m {
        metric::COSINE if before_1_1 => format!("1 - array_cosine_similarity({args})"),
        metric::IP if before_1_1 => format!("-array_inner_product({args})"),
        _ => format!("{function}({args})"),
    };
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
    // Ordered by the expression itself, the plan vss's optimizer matches.
    let inner = format!(
        "SELECT *, {expr} AS distance{rest}\nORDER BY {expr}\nLIMIT {}",
        req.k
    );
    let text = match req.threshold {
        Some(t) => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE distance <= {t}\nORDER BY distance"
        ),
        None => inner,
    };
    Ok(dbine_driver::VectorSearchScript {
        text,
        score_column: "distance".into(),
        higher_is_closer: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp, ObjectRef, VectorQuery, VectorSearch};

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: Some("main".into()),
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

    fn where_is_null(base: &str) -> dbine_driver::Result<String> {
        Ok(format!("{base}\nWHERE \"cat\" IS NULL"))
    }

    #[test]
    fn orders_by_the_array_distance_of_the_metric() {
        let mut r = req(&[1.0, 2.5, -3.0]);
        let s = search(&target(), &r, &where_is_null).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, array_cosine_distance(\"embedding\", [1,2.5,-3]::FLOAT[3]) AS distance\nFROM \"main\".\"items\"\nORDER BY array_cosine_distance(\"embedding\", [1,2.5,-3]::FLOAT[3])\nLIMIT 5"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        for (m, f) in [
            ("l2", "array_distance"),
            ("ip", "array_negative_inner_product"),
        ] {
            r.metric = Some(m.into());
            let s = search(&target(), &r, &where_is_null).unwrap();
            assert!(
                s.text.ends_with(&format!(
                    "ORDER BY {f}(\"embedding\", [1,2.5,-3]::FLOAT[3])\nLIMIT 5"
                )),
                "{m}: {}",
                s.text
            );
        }
        r.metric = Some("l1".into());
        assert!(search(&target(), &r, &where_is_null).is_err());
    }

    #[test]
    fn filters_and_threshold_wrap_the_nearest() {
        let mut r = req(&[1.0]);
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
            "SELECT * FROM (\nSELECT *, array_cosine_distance(\"embedding\", [1]::FLOAT[1]) AS distance\nFROM \"main\".\"items\"\nWHERE \"cat\" IS NULL\nORDER BY array_cosine_distance(\"embedding\", [1]::FLOAT[1])\nLIMIT 5\n) AS nearest\nWHERE distance <= 0.25\nORDER BY distance"
        );
    }

    #[test]
    fn what_duckdb_lacks_is_refused() {
        let spec = search_spec();
        assert!(!spec.sparse && !spec.server_text && spec.fusions.is_empty());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: None,
        };
        assert!(search(&target(), &r, &where_is_null).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("red".into());
        assert!(search(&target(), &r, &where_is_null).is_err());
    }

    #[test]
    fn the_version_says_the_engine_and_its_functions() {
        let at = |v: &str, m: &str| {
            let mut r = req(&[1.0, 0.0]);
            r.metric = Some(m.into());
            r.server_version = Some(v.into());
            search(&target(), &r, &where_is_null)
        };
        // DuckDB 0.10–1.0: 1.1's distances written with what they have.
        for v in ["DuckDB v1.0.0", "gizmosql duckdb v0.10.3"] {
            let s = at(v, "cosine").unwrap();
            assert!(
                s.text.starts_with("SELECT *, 1 - array_cosine_similarity(\"embedding\", [1,0]::FLOAT[2]) AS distance\n"),
                "{v}: {}",
                s.text
            );
            let s = at(v, "ip").unwrap();
            assert!(
                s.text
                    .contains("ORDER BY -array_inner_product(\"embedding\", [1,0]::FLOAT[2])\n"),
                "{v}: {}",
                s.text
            );
            assert!(at(v, "l2").unwrap().text.contains("array_distance("), "{v}");
        }
        // 1.1 and later, and an unknown version or engine: 1.1's functions.
        for v in [
            "DuckDB v1.1.0",
            "gizmosql duckdb v1.4.1",
            "DuckDB",
            "Flight SQL",
            "Apache Doris 3.0",
        ] {
            let s = at(v, "cosine").unwrap();
            assert!(s.text.contains("array_cosine_distance("), "{v}: {}", s.text);
            assert!(
                at(v, "ip")
                    .unwrap()
                    .text
                    .contains("array_negative_inner_product("),
                "{v}"
            );
        }
        // Engines without DuckDB's functions behind Flight SQL.
        for v in ["gizmosql sqlite 3", "Dremio 25.2.0"] {
            assert!(
                matches!(at(v, "cosine"), Err(dbine_driver::Error::Unsupported(_))),
                "{v}"
            );
        }
    }
}
