//! Vectors in DuckDB: a fixed-size `FLOAT[n]` or `DOUBLE[n]` array is the
//! vector type (`array_cosine_similarity`, `array_distance` and the other
//! `array_*` distances take only arrays, and the vss extension's HNSW
//! indexes only `FLOAT[n]`). Lists (`FLOAT[]`) and arrays of other types
//! aren't vectors.

use dbine_driver::{VectorElement, VectorMeta};
use duckdb::types::Value;

/// Whether `t` (a type as DuckDB writes it: `FLOAT[3]`, `DOUBLE[768]`) is a
/// vector, and its numbers and dimensions.
pub fn type_meta(t: &str) -> Option<(VectorElement, u32)> {
    let t = t.trim();
    let open = t.strip_suffix(']')?.rfind('[')?;
    let dims: u32 = t[open + 1..t.len() - 1].trim().parse().ok()?;
    let element = match t[..open].trim().to_ascii_uppercase().as_str() {
        "FLOAT" | "REAL" | "FLOAT4" => VectorElement::F32,
        "DOUBLE" | "FLOAT8" => VectorElement::F64,
        _ => return None,
    };
    Some((element, dims))
}

/// The column metadata for a vector type ([`type_meta`]).
pub fn meta(t: &str) -> Option<VectorMeta> {
    type_meta(t).map(|(e, d)| VectorMeta::dense(Some(d), e))
}

/// A result column's type, from the result's Arrow schema: `FLOAT[3]` and
/// `DOUBLE[3]` (a fixed-size list of floats), else `None`.
pub fn result_type(dt: &duckdb::arrow::datatypes::DataType) -> Option<String> {
    use duckdb::arrow::datatypes::DataType as D;
    match dt {
        D::FixedSizeList(f, n) => match f.data_type() {
            D::Float32 => Some(format!("FLOAT[{n}]")),
            D::Float64 => Some(format!("DOUBLE[{n}]")),
            _ => None,
        },
        _ => None,
    }
}

/// A vector cell as DBine's vector text (`[0.1,2]`: each number the
/// shortest way its own type reads back, not widened to f64); `None` when
/// it isn't a whole array of floats (a NULL element, another value).
pub fn cell(v: &Value) -> Option<serde_json::Value> {
    let Value::Array(items) = v else {
        return None;
    };
    if items.iter().all(|x| matches!(x, Value::Float(_))) {
        return Some(dbine_driver::vector::json(items.iter().map(|x| match x {
            Value::Float(f) => *f,
            _ => 0.0,
        })));
    }
    if items.iter().all(|x| matches!(x, Value::Double(_))) {
        return Some(dbine_driver::vector::json(items.iter().map(|x| match x {
            Value::Double(f) => *f,
            _ => 0.0,
        })));
    }
    None
}

/// A vector value of an edit or insert script (a JSON array of numbers):
/// `'[1,2.5]'`, which DuckDB casts to the column's `FLOAT[n]` on INSERT
/// and UPDATE.
pub fn literal(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Array(_) => {
            dbine_driver::vector::value_text(v).map(|t| format!("'{t}'"))
        }
        _ => None,
    }
}

/// The text DuckDB writes for a `FLOAT[n]` / `DOUBLE[n]` (`[0.1, 2.0]`) as
/// DBine's vector text, in the column's precision; `None` when it isn't
/// one (`nan` and `inf` aren't JSON).
pub fn text(raw: &str, element: VectorElement) -> Option<String> {
    let n = dbine_driver::vector::parse(raw)?;
    Some(match element {
        VectorElement::F32 => dbine_driver::vector::text(n.into_iter().map(|x| x as f32)),
        _ => dbine_driver::vector::text(n),
    })
}

// -- vector search ------------------------------------------------------------------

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
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let function = search_function(m)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let expr = format!(
        "{function}({}, {}::FLOAT[{}])",
        quote_ident(Quote::Double, &req.column),
        dbine_driver::vector::text(values.iter().copied()),
        values.len()
    );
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
mod search_tests {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vector_types() {
        assert_eq!(type_meta("FLOAT[3]"), Some((VectorElement::F32, 3)));
        assert_eq!(type_meta("double[768]"), Some((VectorElement::F64, 768)));
        assert_eq!(type_meta("REAL[ 2 ]"), Some((VectorElement::F32, 2)));
        for no in [
            "FLOAT[]",
            "INTEGER[3]",
            "FLOAT[3][2]x",
            "FLOAT",
            "VARCHAR[2]",
        ] {
            assert_eq!(type_meta(no), None, "{no}");
        }
        assert_eq!(
            meta("FLOAT[2]"),
            Some(VectorMeta::dense(Some(2), VectorElement::F32))
        );
    }

    #[test]
    fn cells_and_literals() {
        let v = Value::Array(vec![
            Value::Float(0.1),
            Value::Float(2.0),
            Value::Float(-3.5),
        ]);
        assert_eq!(cell(&v), Some(json!("[0.1,2,-3.5]")));
        let d = Value::Array(vec![Value::Double(1e-7), Value::Double(2.0)]);
        assert_eq!(cell(&d), Some(json!("[0.0000001,2]")));
        assert_eq!(
            cell(&Value::Array(vec![Value::Float(1.0), Value::Null])),
            None
        );
        assert_eq!(cell(&Value::Int(1)), None);
        assert_eq!(literal(&json!([1.0, 2.5])).as_deref(), Some("'[1,2.5]'"));
        assert_eq!(literal(&json!("[1]")), None);
        assert_eq!(
            text("[0.1, 2.0, 3.5]", VectorElement::F32).as_deref(),
            Some("[0.1,2,3.5]")
        );
        assert_eq!(text("[nan, 1.0]", VectorElement::F32), None);
    }
}
