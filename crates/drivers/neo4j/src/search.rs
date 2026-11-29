//! The vector search (`Driver::vector_search`, docs/vectors.md) in Cypher,
//! over the nodes of a label (`target`) and one of their properties.
//!
//! - **Neo4j:** the label's vector index on the property
//!   (`db.index.vector.queryNodes`) when the sessions read one ([`note`],
//!   from the catalog) and the request asks nothing the index can't do: no
//!   filters (the procedure has none: a WHERE after it would leave fewer
//!   than `k`) and its similarity. Otherwise an exact search with
//!   `vector.similarity.cosine` / `vector.similarity.euclidean`, the grid's
//!   filters in its WHERE. Both score alike (0 to 1, higher is closer: the
//!   functions are the index's).
//! - **Memgraph:** `vector_search.search` over the vector index of the
//!   label and property, which the query finds itself
//!   (`vector_search.show_index_info`, whose label reads `:L`; older
//!   versions without the colon): its `similarity`, higher is closer.
//!   No filters (the procedure has none) and no metric to choose. Without
//!   such an index the result has no rows.
//!
//! The rows are the node (`n`) and its `score`. A threshold keeps the
//! closest whose score reaches it.

use crate::cypher::{ident, string};
use crate::Flavor;
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SCORE: &str = "score";

pub(crate) fn spec(flavor: Flavor) -> Option<VectorSearchSpec> {
    match flavor {
        Flavor::Neo4j => Some(VectorSearchSpec {
            metrics: [metric::COSINE, metric::L2]
                .iter()
                .map(|m| m.to_string())
                .collect(),
            threshold: true,
            filters: true,
            ..Default::default()
        }),
        Flavor::Memgraph => Some(VectorSearchSpec {
            threshold: true,
            ..Default::default()
        }),
        // Neptune Database has no vector index or similarity function.
        Flavor::Neptune => None,
    }
}

/// A Neo4j vector index on a label's property: its name and similarity.
#[derive(Debug, Clone, PartialEq)]
struct Index {
    name: String,
    metric: Option<String>,
}

type Notes = HashMap<(String, String), (Instant, Index)>;

fn notes() -> &'static Mutex<Notes> {
    static NOTES: OnceLock<Mutex<Notes>> = OnceLock::new();
    NOTES.get_or_init(Default::default)
}

const NOTE_TTL: Duration = Duration::from_secs(12 * 60 * 60);

/// Notes the vector indexes of nodes a session's catalog listed: label,
/// property, index name and metric (process-wide, the last read wins; an
/// index dropped since is refused by the server by its name).
pub(crate) fn note(indexes: &[(String, String, String, Option<String>)]) {
    if let Ok(mut m) = notes().lock() {
        m.retain(|_, (at, _)| at.elapsed() < NOTE_TTL);
        for (label, prop, name, metric) in indexes {
            m.insert(
                (label.clone(), prop.clone()),
                (
                    Instant::now(),
                    Index {
                        name: name.clone(),
                        metric: metric.clone(),
                    },
                ),
            );
        }
    }
}

fn noted(label: &str, prop: &str) -> Option<Index> {
    let m = notes().lock().ok()?;
    m.get(&(label.to_string(), prop.to_string()))
        .filter(|(at, _)| at.elapsed() < NOTE_TTL)
        .map(|(_, i)| i.clone())
}

/// A vector literal with its numbers as floats (`[1.0, 0.0]`).
fn list(values: &[f64]) -> String {
    let parts: Vec<String> = values
        .iter()
        .map(|v| {
            let t = v.to_string();
            if t.contains(['.', 'e', 'E', 'N', 'i']) {
                t
            } else {
                format!("{t}.0")
            }
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// The search as Cypher. `filtered` adds the grid's filters to a
/// `MATCH (n:L) RETURN n` (the driver's `filtered_browse`).
pub(crate) fn search(
    flavor: Flavor,
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    let spec = spec(flavor)
        .ok_or_else(|| Error::Unsupported("este motor no ofrece búsqueda vectorial".into()))?;
    req.check(&spec)?;
    if target.kind == crate::RELATIONSHIP {
        return Err(Error::Unsupported(
            "la búsqueda vectorial de DBine busca nodos de una etiqueta".into(),
        ));
    }
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "este motor busca solo con vectores de números".into(),
        ));
    };
    let vector = list(values);
    let threshold = |var: &str| {
        req.threshold
            .map(|t| format!("\nWHERE {var} >= {t}"))
            .unwrap_or_default()
    };
    let text = if flavor == Flavor::Memgraph {
        format!(
            "CALL vector_search.show_index_info() YIELD index_name, label, property\nWITH index_name, label, property\nWHERE label IN [{}, {}] AND property = {}\nWITH index_name LIMIT 1\nCALL vector_search.search(index_name, {}, {vector}) YIELD node, similarity\nWITH node AS n, similarity AS {SCORE}{}\nRETURN n, {SCORE}\nORDER BY {SCORE} DESC",
            string(&format!(":{}", target.name)),
            string(&target.name),
            string(&req.column),
            req.k,
            threshold(SCORE),
        )
    } else {
        let m = req.metric.as_deref();
        match noted(&target.name, &req.column) {
            Some(ix)
                if req.filters.is_empty()
                    && m.is_none_or(|m| ix.metric.as_deref().unwrap_or(metric::COSINE) == m) =>
            {
                format!(
                    "CALL db.index.vector.queryNodes({}, {}, {vector}) YIELD node AS n, score{}\nRETURN n, score",
                    string(&ix.name),
                    req.k,
                    threshold(SCORE).replacen('\n', " ", 1),
                )
            }
            _ => {
                let function = match m.unwrap_or(metric::COSINE) {
                    metric::L2 => "vector.similarity.euclidean",
                    _ => "vector.similarity.cosine",
                };
                let base = format!("MATCH (n:{}) RETURN n", ident(&target.name));
                let base = if req.filters.is_empty() {
                    base
                } else {
                    filtered(&base)?
                };
                let at = base.rfind("RETURN n").unwrap_or(base.len());
                let head = base[..at].trim_end();
                let prop = format!("n.{}", ident(&req.column));
                let present = if head.contains("\nWHERE ") {
                    format!("\n  AND {prop} IS NOT NULL")
                } else {
                    format!("\nWHERE {prop} IS NOT NULL")
                };
                format!(
                    "{head}{present}\nWITH n, {function}({prop}, {vector}) AS {SCORE}{}\nRETURN n, {SCORE}\nORDER BY {SCORE} DESC\nLIMIT {}",
                    threshold(SCORE),
                    req.k
                )
            }
        }
    };
    Ok(VectorSearchScript {
        text,
        score_column: SCORE.into(),
        higher_is_closer: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};
    use serde_json::json;

    fn target(label: &str) -> ObjectRef {
        ObjectRef {
            kind: crate::LABEL.into(),
            schema: None,
            name: label.into(),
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

    fn only_cat() -> Vec<ColumnFilter> {
        vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }]
    }

    #[test]
    fn neo4j_uses_the_index_when_it_can_else_searches_exactly() {
        let mut r = req(&[1.0, 0.0, 0.5]);
        let s = search(Flavor::Neo4j, &target("Plain"), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "MATCH (n:Plain)\nWHERE n.emb IS NOT NULL\nWITH n, vector.similarity.cosine(n.emb, [1.0, 0.0, 0.5]) AS score\nRETURN n, score\nORDER BY score DESC\nLIMIT 5"
        );
        assert_eq!(s.score_column, "score");
        assert_eq!(crate::cypher::write_reason(&s.text), None);
        assert!(s.higher_is_closer);
        r.metric = Some("l2".into());
        r.threshold = Some(0.5);
        r.filters = only_cat();
        let s = search(Flavor::Neo4j, &target("Plain"), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "MATCH (n:Plain)\nWHERE n.cat = 'b'\n  AND n.emb IS NOT NULL\nWITH n, vector.similarity.euclidean(n.emb, [1.0, 0.0, 0.5]) AS score\nWHERE score >= 0.5\nRETURN n, score\nORDER BY score DESC\nLIMIT 5"
        );

        // With the label's index read: the index, unless filtered or asked
        // for another similarity.
        note(&[(
            "Doc".into(),
            "emb".into(),
            "doc_emb".into(),
            Some("cosine".into()),
        )]);
        let mut r = req(&[1.0]);
        let s = search(Flavor::Neo4j, &target("Doc"), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "CALL db.index.vector.queryNodes('doc_emb', 5, [1.0]) YIELD node AS n, score\nRETURN n, score"
        );
        assert_eq!(crate::cypher::write_reason(&s.text), None);
        r.threshold = Some(0.9);
        let s = search(Flavor::Neo4j, &target("Doc"), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "CALL db.index.vector.queryNodes('doc_emb', 5, [1.0]) YIELD node AS n, score WHERE score >= 0.9\nRETURN n, score"
        );
        r.metric = Some("l2".into());
        let s = search(Flavor::Neo4j, &target("Doc"), &r, &filtered).unwrap();
        assert!(s.text.starts_with("MATCH (n:Doc)"), "{}", s.text);
        let mut r = req(&[1.0]);
        r.filters = only_cat();
        let s = search(Flavor::Neo4j, &target("Doc"), &r, &filtered).unwrap();
        assert!(
            s.text.starts_with("MATCH (n:Doc)\nWHERE n.cat"),
            "{}",
            s.text
        );
        // Another label's property isn't the index's.
        let s = search(Flavor::Neo4j, &target("Other"), &req(&[1.0]), &filtered).unwrap();
        assert!(s.text.starts_with("MATCH (n:Other)"), "{}", s.text);
    }

    #[test]
    fn memgraph_finds_the_labels_index_in_the_query() {
        let mut r = req(&[1.0, 2.0]);
        r.threshold = Some(0.8);
        let s = search(Flavor::Memgraph, &target("My Doc"), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "CALL vector_search.show_index_info() YIELD index_name, label, property\nWITH index_name, label, property\nWHERE label IN [':My Doc', 'My Doc'] AND property = 'emb'\nWITH index_name LIMIT 1\nCALL vector_search.search(index_name, 5, [1.0, 2.0]) YIELD node, similarity\nWITH node AS n, similarity AS score\nWHERE score >= 0.8\nRETURN n, score\nORDER BY score DESC"
        );
        assert!(s.higher_is_closer);
        assert_eq!(crate::cypher::write_reason(&s.text), None);
        let mut r = req(&[1.0]);
        r.filters = only_cat();
        assert!(search(Flavor::Memgraph, &target("Doc"), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.metric = Some("cosine".into());
        assert!(search(Flavor::Memgraph, &target("Doc"), &r, &filtered).is_err());
    }

    #[test]
    fn neptune_and_relationships_have_none() {
        assert!(spec(Flavor::Neptune).is_none());
        assert!(search(Flavor::Neptune, &target("Doc"), &req(&[1.0]), &filtered).is_err());
        let rel = ObjectRef {
            kind: crate::RELATIONSHIP.into(),
            schema: None,
            name: "KNOWS".into(),
        };
        assert!(search(Flavor::Neo4j, &rel, &req(&[1.0]), &filtered).is_err());
    }
}
