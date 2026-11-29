//! The vector search (`Driver::vector_search`, docs/vectors.md) in Cosmos
//! DB for NoSQL: `SELECT TOP k` ordered by `VectorDistance`, which the
//! container's vector index serves when the distance is its embedding's.
//! The distance is always named (`{"distanceFunction": …}`): the request
//! doesn't know the container's policy, and the score's direction depends
//! on it (`cosine` and `dotproduct` are similarities, `euclidean` a
//! distance). The grid's filters are its WHERE.
//!
//! Each row is the item (`item`, the whole document as JSON) and its
//! `score`: Cosmos DB's SQL can't select `*` next to an expression, and
//! has no function that merges objects.
//!
//! No threshold: a subquery can't have `TOP` or `ORDER BY`, and the
//! emulator answers a `VectorDistance` in the WHERE inconsistently (no rows
//! for a cosine bound every item passes), so it isn't offered.

use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use serde_json::Value;

/// The result columns: the item and its score.
pub const ITEM: &str = "item";
pub const SCORE: &str = "score";

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: [metric::COSINE, metric::L2, metric::IP]
            .iter()
            .map(|m| m.to_string())
            .collect(),
        filters: true,
        ..Default::default()
    }
}

/// `c["emb"]` (a nested path `a/b` is `c["a"]["b"]`, as the embedding
/// policy's `/a/b`).
fn field(column: &str) -> String {
    let parts: String = column
        .split('/')
        .map(|p| format!("[{}]", Value::String(p.to_string())))
        .collect();
    format!("c{parts}")
}

/// The search in Cosmos DB's SQL. `filtered` adds the grid's filters to a
/// `-- container:` + `SELECT … FROM c` (the driver's `filtered_browse`).
pub fn search(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "este motor busca solo con vectores de números".into(),
        ));
    };
    let m = req.metric.as_deref().unwrap_or(metric::COSINE);
    let distance_function = match m {
        metric::COSINE => "cosine",
        metric::L2 => "euclidean",
        metric::IP => "dotproduct",
        other => {
            return Err(Error::Unsupported(format!(
                "este motor no busca con la métrica {other}"
            )))
        }
    };
    let distance = format!(
        "VectorDistance({}, {}, false, {{\"distanceFunction\": \"{distance_function}\"}})",
        field(&req.column),
        dbine_driver::vector::text(values.iter().copied())
    );
    let base = format!(
        "-- container: {}\nSELECT TOP {} c AS {ITEM}, {distance} AS {SCORE}\nFROM c",
        crate::comment_text(&target.name),
        req.k
    );
    let base = if req.filters.is_empty() {
        base
    } else {
        filtered(&base)?
    };
    // ORDER BY VectorDistance takes no direction: closest first.
    Ok(VectorSearchScript {
        text: format!("{base}\nORDER BY {distance}"),
        score_column: SCORE.into(),
        higher_is_closer: m != metric::L2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "items".into(),
        }
    }

    fn req(v: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "emb".into(),
            query: VectorQuery::Dense { values: v.to_vec() },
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
                values: vec![json!("b")],
                sql: None,
            }],
        )
    }

    #[test]
    fn top_k_by_the_named_distance() {
        let mut r = req(&[1.0, 0.0, 0.5]);
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "-- container: items\nSELECT TOP 5 c AS item, VectorDistance(c[\"emb\"], [1,0,0.5], false, {\"distanceFunction\": \"cosine\"}) AS score\nFROM c\nORDER BY VectorDistance(c[\"emb\"], [1,0,0.5], false, {\"distanceFunction\": \"cosine\"})"
        );
        assert_eq!(s.score_column, "score");
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        assert!(s.higher_is_closer);
        r.metric = Some("l2".into());
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(s.text.contains("\"euclidean\"") && !s.higher_is_closer);
        r.metric = Some("ip".into());
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(s.text.contains("\"dotproduct\"") && s.higher_is_closer);
    }

    #[test]
    fn filters_go_in_the_where_and_nested_paths_are_followed() {
        let mut r = req(&[1.0]);
        r.column = "a/emb".into();
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "-- container: items\nSELECT TOP 5 c AS item, VectorDistance(c[\"a\"][\"emb\"], [1], false, {\"distanceFunction\": \"cosine\"}) AS score\nFROM c\nWHERE c[\"cat\"] = \"b\"\nORDER BY VectorDistance(c[\"a\"][\"emb\"], [1], false, {\"distanceFunction\": \"cosine\"})"
        );
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
    }

    #[test]
    fn no_threshold_sparse_or_hybrid_here() {
        let mut r = req(&[1.0]);
        r.threshold = Some(0.5);
        assert!(search(&target(), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("shoes".into());
        assert!(search(&target(), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.metric = Some("hamming".into());
        assert!(search(&target(), &r, &filtered).is_err());
    }
}
