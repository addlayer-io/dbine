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
//!
//! The metric not asked for is the column's index's (the container's
//! vector embedding policy, as the describe read it), else cosine.
//!
//! # Hybrid search
//!
//! Keywords rank the items with `FullTextScore` (BM25) over the text field
//! the request names (`keywords_column`, one term per word), fused with the
//! vector ranking by `ORDER BY RANK RRF(VectorDistance(…),
//! FullTextScore(…))`. [`Fusion::Weighted`] is the same rank fusion with
//! the weights `[alpha, 1 - alpha]` (`RRF(…, …, [w1, w2])`): Cosmos DB has
//! no fusion by score. The field needs the container's full-text policy and
//! a full-text index (the server says so otherwise); the emulator has
//! neither.
//!
//! `RRF` can't be projected, so a hybrid row's `score` is its vector
//! distance, and the rows follow the fused rank, not that score.

use dbine_driver::vector::metric;
use dbine_driver::{
    Error, Fusion, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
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
        fusions: vec![Fusion::Rrf, Fusion::Weighted],
        keyword_field: true,
        ..Default::default()
    }
}

/// Cosmos DB's name of a metric.
fn distance_function(m: &str) -> Option<&'static str> {
    Some(match m {
        metric::COSINE => "cosine",
        metric::L2 => "euclidean",
        metric::IP => "dotproduct",
        _ => return None,
    })
}

/// `FullTextScore(c["text"], "red", "shoes")`: one term per word.
fn full_text_score(column: &str, keywords: &str) -> String {
    let terms: Vec<String> = keywords
        .split_whitespace()
        .map(|t| Value::String(t.to_string()).to_string())
        .collect();
    format!("FullTextScore({}, {})", field(column), terms.join(", "))
}

/// A weight as the query writes it (`0.3`, not `0.30000000000000004`).
fn weight(w: f64) -> String {
    ((w * 1e6).round() / 1e6).to_string()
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
    // The metric asked for; else the column's index's (its embedding
    // policy), which the index serves; else cosine.
    let m = match req.metric.as_deref() {
        Some(m) => m,
        None => req
            .effective_metric()
            .filter(|m| distance_function(m).is_some())
            .unwrap_or(metric::COSINE),
    };
    let distance_function = distance_function(m)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let distance = format!(
        "VectorDistance({}, {}, false, {{\"distanceFunction\": \"{distance_function}\"}})",
        field(&req.column),
        dbine_driver::vector::text(values.iter().copied())
    );
    let rank = match req.keywords() {
        None => None,
        Some(words) => {
            let column = req
                .keywords_column
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .ok_or_else(|| {
                    Error::Query(
                        "elegí el campo de texto donde buscar las palabras clave (uno con índice de texto completo)"
                            .into(),
                    )
                })?;
            let score = full_text_score(column, words);
            Some(match req.fusion.unwrap_or(Fusion::Rrf) {
                Fusion::Rrf => format!("RRF({distance}, {score})"),
                Fusion::Weighted => {
                    let a = req.alpha.unwrap_or(0.5);
                    format!(
                        "RRF({distance}, {score}, [{}, {}])",
                        weight(a),
                        weight(1.0 - a)
                    )
                }
            })
        }
    };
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
    // ORDER BY VectorDistance takes no direction: closest first; ORDER BY
    // RANK, the best fused rank first.
    let order = match rank {
        Some(rrf) => format!("ORDER BY RANK {rrf}"),
        None => format!("ORDER BY {distance}"),
    };
    Ok(VectorSearchScript {
        text: format!("{base}\n{order}"),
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
    fn no_threshold_or_other_metric_here() {
        let mut r = req(&[1.0]);
        r.threshold = Some(0.5);
        assert!(search(&target(), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.metric = Some("hamming".into());
        assert!(search(&target(), &r, &filtered).is_err());
    }

    #[test]
    fn the_metric_not_asked_for_is_the_indexs() {
        let mut r = req(&[1.0]);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("emb".into()),
            metric: Some("l2".into()),
            algorithm: Some("diskANN".into()),
        });
        let s = search(&target(), &r, &filtered).unwrap();
        assert!(s.text.contains("\"euclidean\"") && !s.higher_is_closer);
        // The one asked for wins; one Cosmos DB lacks falls back to cosine.
        r.metric = Some("ip".into());
        assert!(search(&target(), &r, &filtered)
            .unwrap()
            .text
            .contains("\"dotproduct\""));
        r.metric = None;
        r.index.as_mut().unwrap().metric = Some("hamming".into());
        assert!(search(&target(), &r, &filtered)
            .unwrap()
            .text
            .contains("\"cosine\""));
    }

    #[test]
    fn keywords_fuse_with_rrf_over_the_text_field() {
        let mut r = req(&[1.0, 0.0]);
        r.keywords = Some("  red \"shoes\" ".into());
        // The field is the user's choice: none is refused with the reason.
        let e = search(&target(), &r, &filtered).unwrap_err().to_string();
        assert!(e.contains("campo de texto"), "{e}");
        r.keywords_column = Some("desc".into());
        let s = search(&target(), &r, &filtered).unwrap();
        let d = "VectorDistance(c[\"emb\"], [1,0], false, {\"distanceFunction\": \"cosine\"})";
        assert_eq!(
            s.text,
            format!("-- container: items\nSELECT TOP 5 c AS item, {d} AS score\nFROM c\nORDER BY RANK RRF({d}, FullTextScore(c[\"desc\"], \"red\", \"\\\"shoes\\\"\"))")
        );
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        assert!(s.higher_is_closer);
        // Weighted: the rank fusion's weights, vector first; filters stay
        // in the WHERE, a nested text field is followed.
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(0.7);
        r.keywords_column = Some("info/desc".into());
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        let s = search(&target(), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            format!("-- container: items\nSELECT TOP 5 c AS item, {d} AS score\nFROM c\nWHERE c[\"cat\"] = \"b\"\nORDER BY RANK RRF({d}, FullTextScore(c[\"info\"][\"desc\"], \"red\", \"\\\"shoes\\\"\"), [0.7, 0.3])")
        );
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        r.alpha = None;
        assert!(search(&target(), &r, &filtered)
            .unwrap()
            .text
            .ends_with(", [0.5, 0.5])"));
        // Blank keywords are a plain vector search.
        r.keywords = Some("   ".into());
        r.keywords_column = None;
        assert!(!search(&target(), &r, &filtered)
            .unwrap()
            .text
            .contains("RANK"));
    }
}
