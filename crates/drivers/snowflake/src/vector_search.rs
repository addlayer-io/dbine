//! Snowflake's vector search: the vector similarity functions over a
//! `VECTOR(FLOAT, n)` column, nearest first. Snowflake has no vector index:
//! every search scans the table.
//!
//! `VECTOR_COSINE_SIMILARITY` and `VECTOR_INNER_PRODUCT` are similarities
//! (higher is closer); `VECTOR_L2_DISTANCE` and `VECTOR_L1_DISTANCE`
//! distances. The query vector is a `VECTOR(FLOAT, n)` (Snowflake compares
//! only vectors of one element type, and a search doesn't know the
//! column's; `FLOAT` is what embeddings use).

use crate::ddl::vector_literal;
use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: [metric::COSINE, metric::L2, metric::IP, metric::L1]
            .iter()
            .map(|m| m.to_string())
            .collect(),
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
            "Snowflake busca solo con vectores de números".into(),
        ));
    };
    let (function, higher) = match req.metric.as_deref().unwrap_or(metric::COSINE) {
        metric::COSINE => ("VECTOR_COSINE_SIMILARITY", true),
        metric::IP => ("VECTOR_INNER_PRODUCT", true),
        metric::L2 => ("VECTOR_L2_DISTANCE", false),
        metric::L1 => ("VECTOR_L1_DISTANCE", false),
        m => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {m}"
            )))
        }
    };
    let score = if higher { "score" } else { "distance" };
    let expr = format!(
        "{function}({}, {})",
        quote_ident(Quote::Double, &req.column),
        // The column's element when the request knows it (`VECTOR(INT, n)`).
        vector_literal(
            values,
            match req.column_type.as_ref().map(|t| t.element) {
                Some(dbine_driver::VectorElement::I32) => "INT",
                _ => "FLOAT",
            }
        )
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
    // The score goes in after the filters, so a name in it can't be taken
    // for the query's FROM.
    let rest = q.strip_prefix("SELECT *").ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
    })?;
    let order = if higher { " DESC" } else { "" };
    let inner = format!(
        "SELECT *, {expr} AS {score}{rest}\nORDER BY {score}{order}\nLIMIT {}",
        req.k
    );
    let text = match req.threshold {
        Some(t) => format!(
            "SELECT * FROM (\n{inner}\n) AS nearest\nWHERE {score} {} {t}\nORDER BY {score}{order}",
            if higher { ">=" } else { "<=" }
        ),
        None => inner,
    };
    Ok(VectorSearchScript {
        text,
        score_column: score.into(),
        higher_is_closer: higher,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: Some("PUBLIC".into()),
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

    fn filtered(base: &str) -> Result<String> {
        crate::ddl::filtered_browse(
            base,
            &[ColumnFilter {
                column: "CAT".into(),
                op: FilterOp::IsNull,
                values: vec![],
                sql: None,
            }],
        )
    }

    #[test]
    fn cosine_is_a_similarity_in_descending_order() {
        let s = search(&target(), &req(&[1.0, 2.5, -3.0]), &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT *, VECTOR_COSINE_SIMILARITY(\"EMBEDDING\", [1, 2.5, -3]::VECTOR(FLOAT, 3)) AS score\nFROM \"PUBLIC\".\"ITEMS\"\nORDER BY score DESC\nLIMIT 5"
        );
        assert_eq!(s.score_column, "score");
        assert!(s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
    }

    #[test]
    fn distances_are_ascending_and_wrap_filters_and_threshold() {
        let mut r = req(&[1.0, 0.0]);
        r.metric = Some("l2".into());
        r.threshold = Some(0.25);
        r.filters = vec![ColumnFilter {
            column: "CAT".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM (\nSELECT *, VECTOR_L2_DISTANCE(\"EMBEDDING\", [1, 0]::VECTOR(FLOAT, 2)) AS distance\nFROM \"PUBLIC\".\"ITEMS\"\nWHERE \"CAT\" IS NULL\nORDER BY distance\nLIMIT 5\n) AS nearest\nWHERE distance <= 0.25\nORDER BY distance"
        );
        assert!(!s.higher_is_closer);
        r.metric = Some("l1".into());
        r.filters.clear();
        r.threshold = None;
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(
            s.text.starts_with("SELECT *, VECTOR_L1_DISTANCE("),
            "{}",
            s.text
        );
        r.metric = Some("ip".into());
        r.threshold = Some(0.5);
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(
            s.text.contains("VECTOR_INNER_PRODUCT(")
                && s.text.ends_with("WHERE score >= 0.5\nORDER BY score DESC"),
            "{}",
            s.text
        );
        r.metric = Some("hamming".into());
        assert!(search(&target(), &r, &filtered).is_err());
    }

    #[test]
    fn what_snowflake_lacks_is_refused() {
        let s = spec();
        assert!(!s.sparse && !s.server_text && s.fusions.is_empty());
        let mut r = req(&[1.0]);
        r.keywords = Some("red".into());
        assert!(search(&target(), &r, &filtered).is_err());
    }

    /// An INT column gets an INT query vector.
    #[test]
    fn an_int_column_gets_an_int_query() {
        use dbine_driver::{VectorElement as E, VectorMeta};
        let mut r = req(&[1.0, 2.0]);
        r.column_type = Some(VectorMeta {
            dims: Some(2),
            element: E::I32,
            sparse: false,
        });
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(s.text.contains("::VECTOR(INT, 2)"), "{}", s.text);
    }
}
