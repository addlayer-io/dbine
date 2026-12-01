//! The vector search (docs/vectors.md) as the console's native read,
//! `POST /v2/query`: `vector_search_nodes` (`vector_search_edges` on an
//! edge label) over the property's vector index, its hits as rows with the
//! label's columns and `$distance`.
//!
//! - **The vector:** dense, as HelixDB stores it (`f32_array`), in the
//!   property the index covers. A property without one fails on the server
//!   (`index_not_found`).
//! - **The metric** is the index's (cosine, Euclidean or Manhattan, set when
//!   it is made): a search takes none.
//! - **The score** is HelixDB's `$distance`, lower is closer under every
//!   metric: `(1 - cosine similarity) / 2`, the squared Euclidean distance,
//!   the Manhattan distance. Hits come closest first.
//! - **The columns:** `value_map` returns `$distance` only when it is
//!   listed, so the request lists the label's columns as the describe gives
//!   them ([`VectorSearch::columns`]); unknown, `$id`, `$distance` and the
//!   vector.
//! - **The threshold** is a `where` on `$distance` (at most it) over the
//!   hits: they come closest first, so the ones it keeps are the closest
//!   within it.
//! - **Filters:** the grid's, as the browse writes them, in a label scan
//!   that `vector_search_nodes_within` (`_edges_within`) ranks: HelixDB's
//!   prefiltered search. Membership is exact; the ranking is exact up to 800
//!   candidates and walks the HNSW graph restricted to them beyond that.
//! - **`k`:** at most 800. HelixDB caps a whole-index search at 800 hits
//!   and refuses a prefiltered one above it.
//! - Not offered: sparse vectors, text (HelixDB has no embedding model),
//!   hybrid search (no operator fuses vector and BM25 rankings), a metric
//!   per query. A tenant-partitioned index needs a `tenant_value` the
//!   request doesn't carry: the server refuses that search and names the
//!   partition property.

use crate::browse;
use crate::native::{self, obj, s, Entity};
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use dbine_driver_elasticsearch::json::J;

/// The hits' score column: HelixDB's distance.
pub const SCORE: &str = "$distance";
/// The most hits a search returns (docs: Vector indexes, "Result limits").
pub const MAX_K: u32 = 800;
const QUERY_NAME: &str = "dbine_vector_search";
const HITS: &str = "hits";

pub fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        threshold: true,
        filters: true,
        max_k: MAX_K,
        ..Default::default()
    }
}

fn number(x: f64) -> J {
    serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
}

/// What each hit returns: its id (and an edge's ends), the distance, then
/// the label's columns and the vector searched.
fn properties(entity: Entity, req: &VectorSearch) -> Vec<String> {
    let mut out = vec!["$id".to_string()];
    if entity == Entity::Edge {
        out.extend(["$from".to_string(), "$to".to_string()]);
    }
    out.push(SCORE.into());
    for c in req.columns.iter().chain([&req.column]) {
        if c != "$score" && !out.contains(c) {
            out.push(c.clone());
        }
    }
    out
}

pub fn script(target: &ObjectRef, req: &VectorSearch) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    // `check` refused sparse and text queries.
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Query(
            "el vector de búsqueda tiene que tener números".into(),
        ));
    };
    let entity = Entity::of_kind(&target.kind);
    let label = target.name.as_str();
    let mut fields: Vec<(String, J)> = Vec::new();
    let op = if req.filters.is_empty() {
        format!("vector_search_{}", entity.plural())
    } else {
        let mut predicates = vec![native::label_is(label)];
        for f in &req.filters {
            predicates.push(browse::condition(f)?);
        }
        fields.push((
            "input".into(),
            native::where_(entity, native::and(predicates)),
        ));
        format!("vector_search_{}_within", entity.plural())
    };
    let vector = J::Arr(values.iter().map(|v| number(*v)).collect());
    fields.extend([
        ("label".to_string(), s(label)),
        ("property".to_string(), s(&req.column)),
        (
            "query_vector".to_string(),
            obj([("value", obj([("f32_array", vector)]))]),
        ),
        ("k".to_string(), native::literal(u64::from(req.k))),
    ]);
    let mut hits = J::Obj(vec![(op, J::Obj(fields))]);
    if let Some(t) = req.threshold {
        hits = native::step(
            "where",
            hits,
            vec![(
                "predicate",
                native::compare(
                    "lte",
                    native::property(SCORE),
                    native::constant(obj([("f64", number(t))])),
                ),
            )],
        );
    }
    let listed = properties(entity, req).into_iter().map(J::Str).collect();
    let root = native::step("value_map", hits, vec![("properties", J::Arr(listed))]);
    let request = native::request(false, QUERY_NAME, vec![(HITS, root)]);
    Ok(VectorSearchScript {
        text: format!("POST /v2/query\n{}", layout(&request, 0)),
        score_column: SCORE.into(),
        // `$distance` is a distance under every metric (see the module).
        higher_is_closer: false,
    })
}

/// A value written on one line: a scalar, a list of scalars (the query
/// vector), or a chain of one-key objects ending in one.
fn flat(j: &J) -> bool {
    match j {
        J::Obj(fields) => fields.len() <= 1 && fields.iter().all(|(_, v)| flat(v)),
        J::Arr(items) => items.iter().all(J::is_scalar),
        _ => true,
    }
}

/// The request indented, one key per line, with its flat values on their
/// line: a long query vector stays on one.
fn layout(j: &J, depth: usize) -> String {
    if flat(j) {
        return j.compact();
    }
    let pad = "  ".repeat(depth + 1);
    let end = "  ".repeat(depth);
    match j {
        J::Obj(fields) => {
            let lines: Vec<String> = fields
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{pad}{}: {}",
                        J::Str(k.clone()).compact(),
                        layout(v, depth + 1)
                    )
                })
                .collect();
            format!("{{\n{}\n{end}}}", lines.join(",\n"))
        }
        J::Arr(items) => {
            let lines: Vec<String> = items
                .iter()
                .map(|v| format!("{pad}{}", layout(v, depth + 1)))
                .collect();
            format!("[\n{}\n{end}]", lines.join(",\n"))
        }
        other => other.compact(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::{self, Unit};
    use dbine_driver::{ColumnFilter, FilterOp, SearchIndex};
    use serde_json::json;

    fn doc() -> ObjectRef {
        ObjectRef {
            kind: crate::LABEL.into(),
            schema: None,
            name: "Doc".into(),
        }
    }

    fn cites() -> ObjectRef {
        ObjectRef {
            kind: crate::EDGE.into(),
            schema: None,
            name: "CITES".into(),
        }
    }

    /// A search as the app sends it, with the describe's index and columns.
    fn req(metric: Option<&str>) -> VectorSearch {
        VectorSearch {
            column: "embedding".into(),
            query: VectorQuery::Dense {
                values: vec![1.0, 0.0, 0.5],
            },
            k: 5,
            metric: None,
            threshold: None,
            filters: vec![],
            keywords: None,
            fusion: None,
            alpha: None,
            column_type: None,
            index: metric.map(|m| SearchIndex {
                name: Some("node_vector:Doc:embedding".into()),
                metric: Some(m.into()),
                algorithm: Some("hnsw".into()),
            }),
            columns: vec!["$id".into(), "n".into(), "title".into(), "embedding".into()],
            column_types: vec![
                "id".into(),
                "integer".into(),
                "string".into(),
                "vector(3)".into(),
            ],
            keywords_column: None,
            server_version: None,
        }
    }

    fn filter(column: &str, op: FilterOp, values: Vec<serde_json::Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    /// The request the console sends for a script's text.
    fn body(text: &str) -> J {
        let units = console::parse_located(text).unwrap();
        assert_eq!(units.len(), 1, "{text}");
        match &units[0].unit {
            Unit::Rest(r) => {
                assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/v2/query"));
                J::parse(r.body.as_deref().unwrap()).unwrap()
            }
            other => panic!("a native query: {other:?}"),
        }
    }

    #[test]
    fn the_spec_offers_threshold_filters_and_800_results() {
        assert_eq!(
            spec(),
            VectorSearchSpec {
                sparse: false,
                server_text: false,
                fusions: vec![],
                metrics: vec![],
                threshold: true,
                filters: true,
                max_k: 800,
                keyword_field: false,
            }
        );
    }

    #[test]
    fn a_search_is_a_native_read_of_the_hits() {
        let s = script(&doc(), &req(Some("cosine"))).unwrap();
        assert_eq!(
            s.text,
            r#"POST /v2/query
{
  "request_type": "read",
  "query_name": "dbine_vector_search",
  "query": {
    "read": {
      "entries": [
        {
          "query": {
            "name": "hits",
            "root": {
              "value_map": {
                "input": {
                  "vector_search_nodes": {
                    "label": "Doc",
                    "property": "embedding",
                    "query_vector": {"value":{"f32_array":[1.0,0.0,0.5]}},
                    "k": {"literal":5}
                  }
                },
                "properties": ["$id","$distance","n","title","embedding"]
              }
            }
          }
        }
      ],
      "returns": ["hits"]
    }
  }
}"#
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("$distance", false)
        );
        // The console reads it as the native query it is, and the driver
        // knows the label it reads (the vector column is marked).
        let b = body(&s.text);
        assert_eq!(
            native::labels_in(&b),
            vec![(Entity::Node, "Doc".to_string())]
        );
        assert_eq!(native::returns(&b), vec!["hits"]);
        assert!(matches!(
            crate::readonly::request(&dbine_driver_elasticsearch::console::Request {
                method: "POST".into(),
                path: "/v2/query".into(),
                body: Some(b.compact()),
            }),
            crate::readonly::Verdict::Read
        ));
    }

    #[test]
    fn the_distance_is_lower_closer_whatever_the_metric() {
        for m in [Some("cosine"), Some("l2"), Some("l1"), None] {
            let s = script(&doc(), &req(m)).unwrap();
            assert_eq!(
                (s.score_column.as_str(), s.higher_is_closer),
                ("$distance", false),
                "{m:?}"
            );
        }
    }

    #[test]
    fn an_edge_label_searches_its_edges_with_their_ends() {
        let mut r = req(Some("l2"));
        r.column = "v".into();
        r.columns = vec!["$id".into(), "$from".into(), "$to".into(), "w".into()];
        let b = body(&script(&cites(), &r).unwrap().text);
        let root = native::entries(&b)[0].1.clone();
        assert_eq!(
            root.compact(),
            r#"{"value_map":{"input":{"vector_search_edges":{"label":"CITES","property":"v","query_vector":{"value":{"f32_array":[1.0,0.0,0.5]}},"k":{"literal":5}}},"properties":["$id","$from","$to","$distance","w","v"]}}"#
        );
        assert_eq!(
            native::labels_in(&b),
            vec![(Entity::Edge, "CITES".to_string())]
        );
    }

    #[test]
    fn without_the_columns_the_hits_have_their_id_distance_and_vector() {
        let mut r = req(None);
        r.columns.clear();
        r.column_types.clear();
        let b = body(&script(&doc(), &r).unwrap().text);
        let root = native::entries(&b)[0].1.clone();
        assert_eq!(
            root.at(&["value_map", "properties"]).unwrap().compact(),
            r#"["$id","$distance","embedding"]"#
        );
    }

    #[test]
    fn a_threshold_keeps_the_hits_at_most_that_far() {
        let mut r = req(Some("cosine"));
        r.threshold = Some(0.1);
        let b = body(&script(&doc(), &r).unwrap().text);
        let root = native::entries(&b)[0].1.clone();
        assert_eq!(
            root.at(&["value_map", "input"]).unwrap().compact(),
            r#"{"where":{"input":{"vector_search_nodes":{"label":"Doc","property":"embedding","query_vector":{"value":{"f32_array":[1.0,0.0,0.5]}},"k":{"literal":5}}},"predicate":{"lte":{"left":{"property":"$distance"},"right":{"constant":{"f64":0.1}}}}}}"#
        );
        r.threshold = Some(2.0);
        let text = script(&doc(), &r).unwrap().text;
        assert!(
            text.contains(r#""right": {"constant":{"f64":2.0}}"#),
            "{text}"
        );
    }

    #[test]
    fn filters_rank_only_the_rows_they_keep() {
        let mut r = req(Some("cosine"));
        r.filters = vec![
            filter("n", FilterOp::Ge, vec![json!(2)]),
            filter("title", FilterOp::Contains, vec![json!("o")]),
        ];
        r.threshold = Some(0.5);
        let s = script(&doc(), &r).unwrap();
        let b = body(&s.text);
        let root = native::entries(&b)[0].1.clone();
        assert_eq!(
            root.at(&["value_map", "input", "where", "input"])
                .unwrap()
                .compact(),
            r#"{"vector_search_nodes_within":{"input":{"nodes_where":{"predicate":{"and":{"predicates":[{"eq":{"left":{"property":"$label"},"right":{"constant":{"string":"Doc"}}}},{"gte":{"left":{"property":"n"},"right":{"constant":{"i64":2}}}},{"contains":{"value":{"property":"title"},"substring":{"constant":{"string":"o"}}}}]}}}},"label":"Doc","property":"embedding","query_vector":{"value":{"f32_array":[1.0,0.0,0.5]}},"k":{"literal":5}}}"#
        );
        assert_eq!(
            native::labels_in(&b),
            vec![(Entity::Node, "Doc".to_string())]
        );
        // On edges, the scan is of edges.
        let mut r = req(None);
        r.column = "v".into();
        r.filters = vec![filter("w", FilterOp::IsNull, vec![])];
        let b = body(&script(&cites(), &r).unwrap().text);
        let root = native::entries(&b)[0].1.clone();
        let within = root
            .at(&["value_map", "input", "vector_search_edges_within"])
            .unwrap();
        assert_eq!(
            within.at(&["input"]).unwrap().compact(),
            r#"{"edges_where":{"predicate":{"and":{"predicates":[{"eq":{"left":{"property":"$label"},"right":{"constant":{"string":"CITES"}}}},{"is_null":{"property":"w"}}]}}}}"#
        );
        // A filter HelixDB can't write in a native query is refused.
        let mut r = req(None);
        r.filters = vec![ColumnFilter {
            column: "n".into(),
            op: FilterOp::Sql,
            values: vec![],
            sql: Some("n > 1".into()),
        }];
        assert!(matches!(script(&doc(), &r), Err(Error::Unsupported(_))));
    }

    #[test]
    fn a_long_vector_stays_on_one_line() {
        let mut r = req(None);
        r.query = VectorQuery::Dense {
            values: vec![0.25; 1536],
        };
        let s = script(&doc(), &r).unwrap();
        assert_eq!(s.text.lines().count(), 30, "{}", s.text);
        let b = body(&s.text);
        let v = native::entries(&b)[0]
            .1
            .at(&[
                "value_map",
                "input",
                "vector_search_nodes",
                "query_vector",
                "value",
                "f32_array",
            ])
            .and_then(J::as_arr)
            .map(<[J]>::len);
        assert_eq!(v, Some(1536));
    }

    #[test]
    fn what_helixdb_does_not_search_is_refused() {
        let mut r = req(Some("cosine"));
        r.metric = Some("cosine".into());
        assert!(matches!(script(&doc(), &r), Err(Error::Unsupported(_))));

        let mut r = req(None);
        r.k = 801;
        let e = script(&doc(), &r).unwrap_err().to_string();
        assert!(e.contains("800"), "{e}");
        r.k = 800;
        script(&doc(), &r).unwrap();

        let mut r = req(None);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: None,
        };
        assert!(script(&doc(), &r).is_err());
        r.query = VectorQuery::Text {
            text: "zapatos".into(),
        };
        assert!(script(&doc(), &r).is_err());

        let mut r = req(None);
        r.keywords = Some("zapatos".into());
        assert!(script(&doc(), &r).is_err());
    }
}
