//! The vector search ("Buscar similares", the search panel) on Oracle 23ai
//! and later: `VECTOR_DISTANCE` ordered with `FETCH APPROX FIRST k ROWS
//! ONLY`, which an HNSW or IVF index of the same distance serves (and
//! which is an exact search without one).
//!
//! Without a metric the query names none, so Oracle uses the column's
//! index distance (else COSINE, or HAMMING for BINARY vectors).
//!
//! `VECTOR_DISTANCE` needs both vectors in the same format (ORA-51812) and
//! converts no text between dense and sparse (ORA-51833), so the query
//! vector is written in the column's own format when the request carries
//! the column's type (`column_type`: FLOAT64, INT8, BINARY, FLOAT32).
//! Without it:
//! - SPARSE FLOAT32 for a sparse query (Oracle's `[dims,[indices],[values]]`);
//! - BINARY (one 0 / 1 per dimension, packed in bytes) for JACCARD, which
//!   takes nothing else, and for HAMMING or no metric when the values are
//!   all 0 / 1 in whole bytes, as a BINARY column's cells are;
//! - FLOAT32 otherwise.

use crate::vector::{native_metric, text_literal};
use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::{self, metric};
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

/// The search's score column: a distance (`DOT` is the negative dot
/// product), lower is closer.
const SCORE: &str = "distance";

/// Oracle's EUCLIDEAN_SQUARED, as the index listing names it.
const EUCLIDEAN_SQUARED: &str = "euclidean_squared";

/// What the search offers: every distance of `VECTOR_DISTANCE`, sparse
/// vectors, a threshold and the grid's filters.
pub(crate) fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        sparse: true,
        metrics: [
            metric::COSINE,
            metric::L2,
            EUCLIDEAN_SQUARED,
            metric::IP,
            metric::L1,
            metric::HAMMING,
            metric::JACCARD,
        ]
        .iter()
        .map(|m| m.to_string())
        .collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// The values of a BINARY vector's cell: all 0 or 1, in whole bytes.
fn is_bits(values: &[f64]) -> bool {
    !values.is_empty()
        && values.len().is_multiple_of(8)
        && values.iter().all(|&v| v == 0.0 || v == 1.0)
}

/// The query vector as Oracle builds it (`TO_VECTOR`, with its format).
fn query_vector(req: &VectorSearch) -> Result<String> {
    let m = req.metric.as_deref();
    Ok(match &req.query {
        VectorQuery::Dense { values } => {
            use dbine_driver::VectorElement as E;
            // The column's own element when the request knows it.
            let element = req.column_type.as_ref().map(|t| t.element);
            let binary = match (element, m) {
                (Some(E::Bit), _) => true,
                (Some(_), _) => false,
                (None, m) => match m {
                    Some(metric::JACCARD) => {
                        if !is_bits(values) {
                            return Err(Error::Query(
                            "JACCARD compara vectores BINARY: el vector de búsqueda tiene que ser de 0 y 1, en múltiplos de 8"
                                .into(),
                        ));
                        }
                        true
                    }
                    None | Some(metric::HAMMING) => is_bits(values),
                    Some(_) => false,
                },
            };
            let format = match element {
                Some(E::F64) => "FLOAT64",
                Some(E::I8) => "INT8",
                _ => "FLOAT32",
            };
            if binary {
                let packed = vector::text(vector::to_bits(values));
                format!(
                    "TO_VECTOR({}, {}, BINARY)",
                    text_literal(&packed),
                    values.len()
                )
            } else {
                let text = req.dense_literal().unwrap_or_default();
                format!(
                    "TO_VECTOR({}, {}, {format})",
                    text_literal(&text),
                    values.len()
                )
            }
        }
        VectorQuery::Sparse {
            indices,
            values,
            dims,
        } => {
            let dims = dims
                .or_else(|| indices.iter().max().map(|i| i + 1))
                .unwrap_or(0);
            if indices.iter().any(|&i| i >= dims) {
                return Err(Error::Query(format!(
                    "el vector disperso tiene {dims} dimensiones: sus índices van de 0 a {}",
                    dims.saturating_sub(1)
                )));
            }
            let text = format!(
                "[{dims},{},{}]",
                vector::text(indices.iter().map(|&i| f64::from(i))),
                vector::text(values.iter().copied())
            );
            format!(
                "TO_VECTOR({}, {dims}, FLOAT32, SPARSE)",
                text_literal(&text)
            )
        }
        VectorQuery::Text { .. } => {
            return Err(Error::Unsupported(
                "este motor no convierte texto en vector: generalo con un modelo de IA".into(),
            ))
        }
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

/// The search as SQL: the nearest `k` rows with their distance, the
/// threshold around them (so the index still finds the nearest).
pub(crate) fn script(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let table = qualified_name(Quote::Double, target.schema(), &target.name);
    let col = quote_ident(Quote::Double, &req.column);
    let distance = match req.metric.as_deref() {
        Some(m) => {
            let native = native_metric(m).ok_or_else(|| {
                Error::Unsupported(format!("este motor no busca con la métrica {m}"))
            })?;
            format!("VECTOR_DISTANCE(t.{col}, {}, {native})", query_vector(req)?)
        }
        None => format!("VECTOR_DISTANCE(t.{col}, {})", query_vector(req)?),
    };
    let score = quote_ident(Quote::Double, SCORE);
    let mut inner = format!("SELECT t.*, {distance} AS {score}\nFROM {table} t");
    if let Some(f) = filter_condition(&table, req, filtered)? {
        inner.push_str(&format!("\nWHERE {f}"));
    }
    inner.push_str(&format!(
        "\nORDER BY {score}\nFETCH APPROX FIRST {} ROWS ONLY",
        req.k
    ));
    let text = match req.threshold {
        Some(t) => {
            format!("SELECT * FROM (\n{inner}\n) nearest\nWHERE {score} <= {t}\nORDER BY {score}")
        }
        None => inner,
    };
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

    fn only_b() -> Vec<ColumnFilter> {
        vec![ColumnFilter {
            column: "CAT".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }]
    }

    #[test]
    fn the_index_metric_serves_a_search_without_one() {
        let s = script(&target(), &req(&[1.0, 2.5, -3.0]), &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT t.*, VECTOR_DISTANCE(t.\"EMBEDDING\", TO_VECTOR('[1,2.5,-3]', 3, FLOAT32)) AS \"distance\"\n\
             FROM \"DBINE\".\"ITEMS\" t\n\
             ORDER BY \"distance\"\n\
             FETCH APPROX FIRST 5 ROWS ONLY"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
    }

    #[test]
    fn each_metric_has_its_distance() {
        let mut r = req(&[1.0, 2.0]);
        for (m, native) in [
            ("cosine", "COSINE"),
            ("l2", "EUCLIDEAN"),
            ("euclidean_squared", "EUCLIDEAN_SQUARED"),
            ("ip", "DOT"),
            ("l1", "MANHATTAN"),
            ("hamming", "HAMMING"),
        ] {
            r.metric = Some(m.into());
            let s = script(&target(), &r, &where_cat).unwrap();
            assert!(
                s.text.contains(&format!(
                    "VECTOR_DISTANCE(t.\"EMBEDDING\", TO_VECTOR('[1,2]', 2, FLOAT32), {native})"
                )),
                "{m}: {}",
                s.text
            );
        }
        r.metric = Some("dot_product".into());
        assert!(script(&target(), &r, &where_cat).is_err());
    }

    #[test]
    fn filters_go_inside_and_the_threshold_around_the_nearest() {
        let mut r = req(&[1.0]);
        r.filters = only_b();
        r.metric = Some("cosine".into());
        r.threshold = Some(0.25);
        let s = script(&target(), &r, &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\n\
             SELECT t.*, VECTOR_DISTANCE(t.\"EMBEDDING\", TO_VECTOR('[1]', 1, FLOAT32), COSINE) AS \"distance\"\n\
             FROM \"DBINE\".\"ITEMS\" t\n\
             WHERE \"CAT\" = 'b'\n\
             ORDER BY \"distance\"\n\
             FETCH APPROX FIRST 5 ROWS ONLY\n\
             ) nearest\n\
             WHERE \"distance\" <= 0.25\n\
             ORDER BY \"distance\""
        );
        let refuse = |_: &str| -> Result<String> { Err(Error::Unsupported("no".into())) };
        assert!(script(&target(), &r, &refuse).is_err());
    }

    #[test]
    fn bits_search_as_binary_vectors() {
        // A BINARY column's cell: one 0 / 1 per dimension, packed.
        let bits = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let mut r = req(&bits);
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text
                .contains("VECTOR_DISTANCE(t.\"EMBEDDING\", TO_VECTOR('[129]', 8, BINARY))"),
            "{}",
            s.text
        );
        r.metric = Some("hamming".into());
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text.contains("TO_VECTOR('[129]', 8, BINARY), HAMMING)"),
            "{}",
            s.text
        );
        r.metric = Some("jaccard".into());
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text.contains("TO_VECTOR('[129]', 8, BINARY), JACCARD)"),
            "{}",
            s.text
        );
        // A distance BINARY doesn't take: the same numbers as FLOAT32.
        r.metric = Some("cosine".into());
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text
                .contains("TO_VECTOR('[1,0,0,0,0,0,0,1]', 8, FLOAT32), COSINE)"),
            "{}",
            s.text
        );
        // JACCARD needs bits; HAMMING over other numbers is FLOAT32.
        let mut r = req(&[1.0, 0.5]);
        r.metric = Some("jaccard".into());
        assert!(matches!(
            script(&target(), &r, &where_cat),
            Err(Error::Query(_))
        ));
        r.metric = Some("hamming".into());
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text
                .contains("TO_VECTOR('[1,0.5]', 2, FLOAT32), HAMMING)"),
            "{}",
            s.text
        );
    }

    #[test]
    fn sparse_queries_use_oracles_sparse_text() {
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0, 3],
            values: vec![0.5, 2.0],
            dims: Some(5),
        };
        r.metric = Some("ip".into());
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(
            s.text.contains(
                "VECTOR_DISTANCE(t.\"EMBEDDING\", TO_VECTOR('[5,[0,3],[0.5,2]]', 5, FLOAT32, SPARSE), DOT)"
            ),
            "{}",
            s.text
        );
        // Without the dimensions, the highest index says the least.
        r.query = VectorQuery::Sparse {
            indices: vec![2],
            values: vec![1.0],
            dims: None,
        };
        let s = script(&target(), &r, &where_cat).unwrap();
        assert!(s
            .text
            .contains("TO_VECTOR('[3,[2],[1]]', 3, FLOAT32, SPARSE)"));
        r.query = VectorQuery::Sparse {
            indices: vec![7],
            values: vec![1.0],
            dims: Some(5),
        };
        assert!(script(&target(), &r, &where_cat).is_err());
    }

    #[test]
    fn long_vectors_pass_the_literal_limit() {
        let values: Vec<f64> = (0..1536).map(|i| f64::from(i) + 0.123_456).collect();
        let s = script(&target(), &req(&values), &where_cat).unwrap();
        assert!(
            s.text.contains("TO_VECTOR(TO_CLOB('[0.123456,"),
            "{}",
            &s.text[..200]
        );
        assert!(s.text.contains(", 1536, FLOAT32))"));
    }

    #[test]
    fn what_oracle_lacks_is_refused() {
        let mut r = req(&[1.0]);
        r.keywords = Some("red shoes".into());
        assert!(script(&target(), &r, &where_cat).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(script(&target(), &r, &where_cat).is_err());
        // Both drivers (on-premises and Autonomous) search.
        for d in crate::drivers() {
            let spec = d.vector_search_spec().unwrap();
            assert!(spec.sparse && spec.threshold && spec.filters);
            assert!(!spec.server_text && spec.fusions.is_empty());
            assert_eq!(spec.max_k, 0);
            assert!(d.vector_search(&target(), &req(&[1.0])).is_ok());
        }
    }

    /// The column's element, when the request carries it, sets the query
    /// vector's format (Oracle refuses mixed formats).
    #[test]
    fn the_column_element_sets_the_query_format() {
        use dbine_driver::{VectorElement as E, VectorMeta};
        let d = crate::drivers()
            .into_iter()
            .find(|d| d.info().id == "oracle")
            .unwrap();
        for (e, want) in [(E::F64, "FLOAT64)"), (E::I8, "INT8)"), (E::F32, "FLOAT32)")] {
            let mut r = req(&[1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
            r.column_type = Some(VectorMeta {
                dims: Some(8),
                element: e,
                sparse: false,
            });
            let s = d.vector_search(&target(), &r).unwrap();
            assert!(s.text.contains(&format!("8, {want}")), "{e:?}: {}", s.text);
        }
        // A FLOAT32 column of 0s and 1s isn't taken for a BINARY one.
        let mut r = req(&[1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        r.column_type = Some(VectorMeta {
            dims: Some(8),
            element: E::F32,
            sparse: false,
        });
        assert!(!d
            .vector_search(&target(), &r)
            .unwrap()
            .text
            .contains("BINARY"));
        r.column_type = Some(VectorMeta {
            dims: Some(8),
            element: E::Bit,
            sparse: false,
        });
        assert!(d
            .vector_search(&target(), &r)
            .unwrap()
            .text
            .contains("BINARY"));
    }
}
