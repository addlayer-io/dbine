//! The vector search ("Buscar similares", the search panel) on Db2 LUW
//! 12.1.2 and later: an exact k-nearest search ordered by
//! `VECTOR_DISTANCE` with `FETCH FIRST k ROWS ONLY` (Db2 has no vector
//! indexes). The other ODBC presets have no vector type DBine drives, so no
//! search.
//!
//! The query vector is `VECTOR('[…]', n, FLOAT32)`, as the edit scripts
//! write it when they don't know the column: the request doesn't say the
//! column's coordinate type, and Db2 compares only vectors of the same one
//! (an INT8 column refuses it with SQL0461N), so INT8 columns can't be
//! searched yet.

use crate::design::{eng, Eng};
use crate::presets::Preset;
use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

/// The search's score column: `VECTOR_DISTANCE` is a distance (`DOT` the
/// negative dot product), lower is closer.
const SCORE: &str = "distance";

/// Db2's EUCLIDEAN_SQUARED, by its own name.
const EUCLIDEAN_SQUARED: &str = "euclidean_squared";

/// The metrics a query can choose and Db2's names for them.
const METRICS: &[(&str, &str)] = &[
    (metric::COSINE, "COSINE"),
    (metric::L2, "EUCLIDEAN"),
    (EUCLIDEAN_SQUARED, "EUCLIDEAN_SQUARED"),
    (metric::IP, "DOT"),
    (metric::L1, "MANHATTAN"),
    (metric::HAMMING, "HAMMING"),
];

/// What the preset's engine searches: Db2 LUW's `VECTOR_DISTANCE`, with a
/// threshold and the grid's filters; `None` for the other presets.
pub fn spec(p: &Preset) -> Option<VectorSearchSpec> {
    (eng(p) == Eng::Db2).then(|| VectorSearchSpec {
        metrics: METRICS.iter().map(|(m, _)| m.to_string()).collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    })
}

/// The grid's filters as a WHERE condition, with the preset's quoting and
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
/// threshold around them.
pub fn script(
    p: &Preset,
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    let spec = spec(p)
        .ok_or_else(|| Error::Unsupported("este motor no ofrece búsqueda vectorial".into()))?;
    req.check(&spec)?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "Db2 busca solo con vectores de números".into(),
        ));
    };
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let native = METRICS
        .iter()
        .find(|(name, _)| *name == m)
        .map(|(_, native)| *native)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let table = qualified_name(Quote::Double, target.schema(), &target.name);
    let col = quote_ident(Quote::Double, &req.column);
    let literal = req.dense_literal().unwrap_or_default();
    let score = quote_ident(Quote::Double, SCORE);
    // The column's element when the request knows it (Db2 refuses INT8
    // against FLOAT32).
    let element = match req.column_type.as_ref().map(|t| t.element) {
        Some(dbine_driver::VectorElement::I8) => "INT8",
        _ => "FLOAT32",
    };
    let mut inner = format!(
        "SELECT t.*, VECTOR_DISTANCE(t.{col}, VECTOR('{literal}', {}, {element}), {native}) AS {score}\nFROM {table} t",
        values.len()
    );
    if let Some(f) = filter_condition(&table, req, filtered)? {
        inner.push_str(&format!("\nWHERE {f}"));
    }
    inner.push_str(&format!(
        "\nORDER BY {score}\nFETCH FIRST {} ROWS ONLY",
        req.k
    ));
    let text = match req.threshold {
        Some(t) => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE {score} <= {t}\nORDER BY {score}"
        ),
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
    use crate::presets::PRESETS;
    use dbine_driver::{ColumnFilter, FilterOp};

    fn preset(id: &str) -> &'static Preset {
        PRESETS.iter().find(|p| p.id == id).unwrap()
    }

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: Some("APP".into()),
            name: "DOCS".into(),
        }
    }

    fn req(values: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "EMB".into(),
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
    fn db2_orders_by_the_distance() {
        let s = script(
            preset("db2"),
            &target(),
            &req(&[1.0, 2.5, -3.0]),
            &where_cat,
        )
        .unwrap();
        assert_eq!(
            s.text,
            "SELECT t.*, VECTOR_DISTANCE(t.\"EMB\", VECTOR('[1,2.5,-3]', 3, FLOAT32), COSINE) AS \"distance\"\n\
             FROM \"APP\".\"DOCS\" t\n\
             ORDER BY \"distance\"\n\
             FETCH FIRST 5 ROWS ONLY"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
    }

    #[test]
    fn each_metric_has_its_distance() {
        let mut r = req(&[1.0]);
        for (m, native) in [
            ("cosine", "COSINE"),
            ("l2", "EUCLIDEAN"),
            ("euclidean_squared", "EUCLIDEAN_SQUARED"),
            ("ip", "DOT"),
            ("l1", "MANHATTAN"),
            ("hamming", "HAMMING"),
        ] {
            r.metric = Some(m.into());
            let s = script(preset("db2"), &target(), &r, &where_cat).unwrap();
            assert!(
                s.text
                    .contains(&format!("VECTOR('[1]', 1, FLOAT32), {native}) AS")),
                "{m}: {}",
                s.text
            );
        }
        r.metric = Some("jaccard".into());
        assert!(script(preset("db2"), &target(), &r, &where_cat).is_err());
    }

    #[test]
    fn filters_go_inside_and_the_threshold_around_the_nearest() {
        let mut r = req(&[1.0, 0.0]);
        r.filters = vec![ColumnFilter {
            column: "CAT".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }];
        r.metric = Some("l2".into());
        r.threshold = Some(0.25);
        let s = script(preset("db2"), &target(), &r, &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\n\
             SELECT t.*, VECTOR_DISTANCE(t.\"EMB\", VECTOR('[1,0]', 2, FLOAT32), EUCLIDEAN) AS \"distance\"\n\
             FROM \"APP\".\"DOCS\" t\n\
             WHERE \"CAT\" = 'b'\n\
             ORDER BY \"distance\"\n\
             FETCH FIRST 5 ROWS ONLY\n\
             ) AS nearest\n\
             WHERE \"distance\" <= 0.25\n\
             ORDER BY \"distance\""
        );
    }

    #[test]
    fn the_presets_filter_is_used() {
        let d = crate::drivers()
            .into_iter()
            .find(|d| d.info().id == "db2")
            .unwrap();
        let mut r = req(&[1.0]);
        r.filters = vec![ColumnFilter {
            column: "CAT".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("O'b")],
            sql: None,
        }];
        let s = d.vector_search(&target(), &r).unwrap();
        assert!(
            s.text
                .contains("FROM \"APP\".\"DOCS\" t\nWHERE \"CAT\" = 'O''b'\nORDER BY"),
            "{}",
            s.text
        );
    }

    #[test]
    fn only_db2_luw_searches() {
        for d in crate::drivers() {
            let id = d.info().id;
            let has = id == "db2";
            assert_eq!(d.vector_search_spec().is_some(), has, "{id}");
            assert_eq!(
                d.vector_search(&target(), &req(&[1.0])).is_ok(),
                has,
                "{id}"
            );
        }
        let spec = spec(preset("db2")).unwrap();
        assert!(spec.threshold && spec.filters);
        assert!(!spec.sparse && !spec.server_text && spec.fusions.is_empty());
        assert_eq!(spec.max_k, 0);
        let mut r = req(&[1.0]);
        r.keywords = Some("shoes".into());
        assert!(script(preset("db2"), &target(), &r, &where_cat).is_err());
    }

    /// An INT8 column gets an INT8 query vector (Db2 refuses mixing them).
    #[test]
    fn an_int8_column_gets_an_int8_query() {
        use dbine_driver::{VectorElement as E, VectorMeta};
        let d = crate::drivers()
            .into_iter()
            .find(|d| d.info().id == "db2")
            .unwrap();
        let mut r = req(&[1.0, 2.0]);
        r.column_type = Some(VectorMeta {
            dims: Some(2),
            element: E::I8,
            sparse: false,
        });
        let s = d.vector_search(&target(), &r).unwrap();
        assert!(s.text.contains("VECTOR('[1,2]', 2, INT8)"), "{}", s.text);
    }
}
