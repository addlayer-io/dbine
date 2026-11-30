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
//!
//! The index the request names (`index`, the app's describe) is preferred
//! over the noted one; Memgraph searches it by name, without looking it up.
//! The exact search measures with the similarity asked for, else the
//! index's, else cosine.
//!
//! By the request's server version (unknown: as the latest): Neo4j before
//! 5.11 has no vector index and is refused; 5.11 to 5.18 has the index but
//! not the `vector.similarity.*` functions (5.18), so a search the index
//! can't serve (filters, another similarity, no index) is refused with the
//! version needed. Memgraph before 3.0 (an experimental vector search with
//! another API) is refused. The procedure stays on Neo4j 2026.x, where
//! Cypher 25's `SEARCH` clause is preferred and the procedures are
//! deprecated (2026.04) but still answer.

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

/// The server's version from the request (`Neo4j 5.26.0 community` →
/// `[5, 26, 0]`, `Neo4j 2025.10.1` → `[2025, 10, 1]`, `Memgraph 3.7.2`);
/// `None` when it doesn't say.
fn version(req: &VectorSearch) -> Option<Vec<u32>> {
    let token = req
        .server_version
        .as_deref()?
        .split(|c: char| c.is_whitespace() || c == ',')
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))?;
    let numbers: String = token
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let parts: Vec<u32> = numbers.split('.').map_while(|p| p.parse().ok()).collect();
    (!parts.is_empty()).then_some(parts)
}

fn dotted(v: &[u32]) -> String {
    v.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
}

/// Neo4j's vector indexes (`db.index.vector.queryNodes`): 5.11 (beta, GA
/// in 5.13).
const NEO4J_INDEXES: &[u32] = &[5, 11];
/// `vector.similarity.cosine` / `euclidean`, the exact search: 5.18.
const NEO4J_FUNCTIONS: &[u32] = &[5, 18];
/// Memgraph's vector search left the experimental features (and changed
/// its API) in 3.0.
const MEMGRAPH_STABLE: &[u32] = &[3, 0];

/// The column's index as the request names it (the app's describe), with
/// the noted one's similarity when the request has none.
fn request_index(req: &VectorSearch, noted: Option<&Index>) -> Option<Index> {
    let i = req.index.as_ref()?;
    let name = i.name.clone().filter(|n| !n.trim().is_empty())?;
    let metric = i
        .metric
        .as_deref()
        .map(|m| match m.to_ascii_lowercase().as_str() {
            "euclidean" => metric::L2.to_string(),
            other => other.to_string(),
        })
        .or_else(|| noted.and_then(|n| n.metric.clone()));
    Some(Index { name, metric })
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
    let version = version(req);
    match (flavor, &version) {
        (Flavor::Neo4j, Some(v)) if v.as_slice() < NEO4J_INDEXES => {
            return Err(Error::Unsupported(format!(
                "la búsqueda vectorial necesita Neo4j 5.11 o posterior (índices vectoriales; la búsqueda exacta, 5.18); este servidor es {}",
                dotted(v)
            )));
        }
        (Flavor::Memgraph, Some(v)) if v.as_slice() < MEMGRAPH_STABLE => {
            return Err(Error::Unsupported(format!(
                "la búsqueda vectorial de Memgraph necesita la versión 3.0 o posterior (antes era experimental, con otra API); este servidor es {}",
                dotted(v)
            )));
        }
        _ => {}
    }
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
        match req.index.as_ref().and_then(|i| i.name.as_deref()) {
            // The request names the index: searched by its name.
            Some(name) if !name.trim().is_empty() => format!(
                "CALL vector_search.search({}, {}, {vector}) YIELD node, similarity\nWITH node AS n, similarity AS {SCORE}{}\nRETURN n, {SCORE}\nORDER BY {SCORE} DESC",
                string(name),
                req.k,
                threshold(SCORE),
            ),
            _ => format!(
                "CALL vector_search.show_index_info() YIELD index_name, label, property\nWITH index_name, label, property\nWHERE label IN [{}, {}] AND property = {}\nWITH index_name LIMIT 1\nCALL vector_search.search(index_name, {}, {vector}) YIELD node, similarity\nWITH node AS n, similarity AS {SCORE}{}\nRETURN n, {SCORE}\nORDER BY {SCORE} DESC",
                string(&format!(":{}", target.name)),
                string(&target.name),
                string(&req.column),
                req.k,
                threshold(SCORE),
            ),
        }
    } else {
        let m = req.metric.as_deref();
        let noted = noted(&target.name, &req.column);
        // The request's index first (the app's describe), else the noted.
        let index = request_index(req, noted.as_ref()).or(noted);
        match index {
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
            index => {
                if let Some(v) = version.as_deref().filter(|v| *v < NEO4J_FUNCTIONS) {
                    let why = if index.is_none() {
                        "sin un índice vectorial de la propiedad"
                    } else if req.filters.is_empty() {
                        "con otra similitud que la del índice"
                    } else {
                        "con filtros"
                    };
                    return Err(Error::Unsupported(format!(
                        "{why}, la búsqueda es exacta (vector.similarity.*), que necesita Neo4j 5.18 o posterior; este servidor es {}",
                        dotted(v)
                    )));
                }
                // The similarity asked for, else the index's (the same
                // score the index would give), else cosine.
                let similarity = m
                    .or_else(|| index.as_ref().and_then(|i| i.metric.as_deref()))
                    .unwrap_or(metric::COSINE);
                let function = match similarity {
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
    fn neo4j_versions_pick_the_index_or_the_functions() {
        note(&[(
            "VDoc".into(),
            "emb".into(),
            "vdoc_emb".into(),
            Some("l2".into()),
        )]);
        let with = |v: &str, filters: bool, label: &str| {
            let mut r = req(&[1.0]);
            r.server_version = Some(v.into());
            if filters {
                r.filters = only_cat();
            }
            search(Flavor::Neo4j, &target(label), &r, &filtered)
        };
        for (v, filters, label, want) in [
            (
                "Neo4j 5.10.0 community",
                false,
                "VDoc",
                Err("5.11 o posterior"),
            ),
            ("Neo4j 5.13.0 community", false, "VDoc", Ok("CALL db.index")),
            ("Neo4j 5.13.0 community", true, "VDoc", Err("con filtros")),
            (
                "Neo4j 5.17.0 enterprise",
                false,
                "NoIndex",
                Err("sin un índice"),
            ),
            ("Neo4j 5.18.0 community", true, "VDoc", Ok("MATCH (n:VDoc)")),
            ("Neo4j 5.26.12 community", false, "NoIndex", Ok("MATCH")),
            ("Neo4j 2025.10.1 enterprise", true, "VDoc", Ok("MATCH")),
            ("Neo4j  community", true, "VDoc", Ok("MATCH")),
        ] {
            match (with(v, filters, label), want) {
                (Ok(s), Ok(start)) => {
                    assert!(s.text.starts_with(start), "{v}: {}", s.text);
                    assert_eq!(crate::cypher::write_reason(&s.text), None);
                }
                (Err(e), Err(part)) => {
                    let e = e.to_string();
                    assert!(e.contains(part) && e.contains(&v[6..10]), "{v}: {e}");
                }
                (got, want) => panic!("{v}: {got:?} / {want:?}"),
            }
        }
        // Filtered, the exact search measures with the index's similarity.
        let s = with("Neo4j 5.26.0 community", true, "VDoc").unwrap();
        assert!(s.text.contains("vector.similarity.euclidean"), "{}", s.text);
    }

    #[test]
    fn the_requests_index_is_preferred() {
        note(&[(
            "RDoc".into(),
            "emb".into(),
            "old_name".into(),
            Some("cosine".into()),
        )]);
        let mut r = req(&[1.0]);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("rdoc_emb".into()),
            metric: Some("euclidean".into()),
            algorithm: None,
        });
        for label in ["RDoc", "NeverRead"] {
            let s = search(Flavor::Neo4j, &target(label), &r, &filtered).unwrap();
            assert!(
                s.text
                    .starts_with("CALL db.index.vector.queryNodes('rdoc_emb', 5,"),
                "{}",
                s.text
            );
        }
        // Its similarity decides whether it serves the one asked for.
        r.metric = Some("cosine".into());
        let s = search(Flavor::Neo4j, &target("RDoc"), &r, &filtered).unwrap();
        assert!(s.text.starts_with("MATCH (n:RDoc)"), "{}", s.text);
        r.metric = Some("l2".into());
        let s = search(Flavor::Neo4j, &target("RDoc"), &r, &filtered).unwrap();
        assert!(s.text.starts_with("CALL"), "{}", s.text);
    }

    #[test]
    fn memgraph_searches_the_requests_index_by_name_from_3_0() {
        let mut r = req(&[1.0, 2.0]);
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("doc's index".into()),
            metric: Some("cos".into()),
            algorithm: None,
        });
        let s = search(Flavor::Memgraph, &target("Doc"), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "CALL vector_search.search('doc\\'s index', 5, [1.0, 2.0]) YIELD node, similarity\nWITH node AS n, similarity AS score\nRETURN n, score\nORDER BY score DESC"
        );
        assert_eq!(crate::cypher::write_reason(&s.text), None);
        for (v, ok) in [
            ("Memgraph 2.22.1", false),
            ("Memgraph 3.0.0", true),
            ("Memgraph 3.7.2", true),
            ("Memgraph", true),
        ] {
            r.server_version = Some(v.into());
            let got = search(Flavor::Memgraph, &target("Doc"), &r, &filtered);
            assert_eq!(got.is_ok(), ok, "{v}: {got:?}");
            if let Err(e) = got {
                assert!(e.to_string().contains("3.0 o posterior"), "{e}");
            }
        }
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
