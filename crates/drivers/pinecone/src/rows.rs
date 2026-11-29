//! Pinecone's answers as result rows.
//!
//! A record is one row: `id`, `score` when the request ranks, its
//! metadata's keys (in order of appearance; a list of strings as JSON text)
//! and its vectors: `values`, marked as a dense vector with the index's
//! dimension, and `sparse_values`, marked as sparse and written
//! `{"indices": […], "values": […]}` (indices from 0, as Pinecone keeps
//! them). A query's matches, a fetch's map of records and an integrated
//! index's search hits all give these rows. The index's stats give one row
//! per namespace; lists (indexes, collections, backups, imports…) one row
//! per item; a write the count it reports.

use crate::index::{
    metadata_column, observed_type, IndexInfo, DEFAULT_NAMESPACE, DOC_ID, ID, SCORE, SPARSE, VALUES,
};
use dbine_driver::vector::{self, VectorElement, VectorMeta};
use dbine_driver::{QueryOutcome, ResultColumn};
use dbine_driver_elasticsearch::json::J;

/// A record's parts, whatever answer it came in.
#[derive(Debug, Clone, PartialEq)]
pub struct Record<'a> {
    pub id: Option<&'a J>,
    pub score: Option<&'a J>,
    pub metadata: Option<&'a J>,
    pub values: Option<&'a J>,
    pub sparse: Option<&'a J>,
}

/// A record of a query, a fetch or a list (`id`, `score`, `metadata`,
/// `values`, `sparseValues`), or a search hit of an integrated index
/// (`_id`, `_score`, `fields`).
pub fn record(r: &J) -> Record<'_> {
    Record {
        id: r.get("id").or_else(|| r.get("_id")),
        score: r.get("score").or_else(|| r.get("_score")),
        metadata: r.get("metadata").or_else(|| r.get("fields")),
        values: some_vector(r.get("values")),
        sparse: some_vector(r.get("sparseValues").or_else(|| r.get("sparse_values"))),
    }
}

/// Pushes an answer as rows. `info`: the index the request went to, if any.
pub fn push_answer(out: &mut QueryOutcome, answer: &J, info: Option<&IndexInfo>, max_rows: usize) {
    let o = match answer {
        J::Obj(o) if o.is_empty() => return out.info("Listo."),
        J::Obj(o) => o,
        J::Null => return out.info("Listo."),
        J::Str(s) if s.trim().is_empty() || s.trim() == "\"\"" => return out.info("Listo."),
        J::Arr(items) => return push_objects(out, items, max_rows),
        other => return out.info(other.text()),
    };
    let get = |k: &str| o.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    let documents = |items: Vec<&J>| -> bool {
        items.iter().any(|d| d.get(DOC_ID).is_some()) && items.iter().all(|d| d.get(ID).is_none())
    };
    if let Some(J::Arr(m)) =
        get("matches").filter(|m| documents(m.as_arr().unwrap_or_default().iter().collect()))
    {
        // A document index's search.
        let docs: Vec<&J> = m.iter().collect();
        crate::documents::push_documents(out, &docs, info, max_rows);
    } else if let Some(J::Obj(map)) = get("documents") {
        let docs: Vec<&J> = map.iter().map(|(_, d)| d).collect();
        crate::documents::push_documents(out, &docs, info, max_rows);
    } else if let Some(J::Arr(list)) = get("documents") {
        let docs: Vec<&J> = list.iter().collect();
        crate::documents::push_documents(out, &docs, info, max_rows);
    } else if let Some(n) = get("upserted_count")
        .or_else(|| get("matched_records"))
        .and_then(J::as_u64)
    {
        out.push_affected(n);
    } else if let Some(J::Arr(m)) = get("matches") {
        let recs: Vec<Record> = m.iter().map(record).collect();
        push_records(out, &recs, info, max_rows);
    } else if let Some(J::Obj(map)) = get("vectors") {
        let recs: Vec<Record> = map.iter().map(|(_, r)| record(r)).collect();
        push_records(out, &recs, info, max_rows);
    } else if let Some(J::Arr(list)) = get("vectors") {
        out.begin_result(vec![plain(ID, "string")]);
        for r in list {
            out.push_row(vec![r.get("id").map(J::cell).unwrap_or_default()], max_rows);
        }
    } else if let Some(hits) = answer.at(&["result", "hits"]).and_then(J::as_arr) {
        let recs: Vec<Record> = hits.iter().map(record).collect();
        push_records(out, &recs, info, max_rows);
    } else if let Some(J::Obj(ns)) = get("namespaces") {
        out.begin_result(vec![
            plain("namespace", "string"),
            plain("vectorCount", "integer"),
        ]);
        for (n, v) in ns {
            let name = if n.is_empty() { DEFAULT_NAMESPACE } else { n };
            out.push_row(
                vec![
                    serde_json::Value::String(name.to_string()),
                    v.get("vectorCount").map(J::cell).unwrap_or_default(),
                ],
                max_rows,
            );
        }
        let facts: Vec<String> = o
            .iter()
            .filter(|(k, v)| k != "namespaces" && !matches!(v, J::Null))
            .map(|(k, v)| format!("{k}: {}", v.text()))
            .collect();
        if !facts.is_empty() {
            out.info(facts.join(" · "));
        }
    } else if let Some(J::Arr(items)) = ["indexes", "collections", "data", "namespaces"]
        .iter()
        .find_map(|k| get(k).filter(|v| v.as_arr().is_some()))
    {
        push_objects(out, items, max_rows);
    } else if let Some(n) = get("upsertedCount")
        .or_else(|| get("matchedRecords"))
        .and_then(J::as_u64)
    {
        out.push_affected(n);
    } else {
        push_objects(out, std::slice::from_ref(answer), max_rows);
        return;
    }
    if let Some(next) = answer
        .at(&["pagination", "next"])
        .and_then(J::as_str)
        .filter(|t| !t.is_empty())
    {
        out.info(format!(
            "Hay más: seguí con paginationToken={}",
            crate::index::seg(next)
        ));
    }
    if let Some(J::Obj(usage)) = get("usage") {
        let parts: Vec<String> = usage
            .iter()
            .map(|(k, v)| format!("{k}: {}", v.text()))
            .collect();
        if !parts.is_empty() {
            out.info(format!("Uso: {}", parts.join(", ")));
        }
    }
}

/// Rows of records: `id`, `score`, metadata keys, `values`, `sparse_values`.
pub fn push_records(
    out: &mut QueryOutcome,
    records: &[Record<'_>],
    info: Option<&IndexInfo>,
    max_rows: usize,
) {
    let scored = records.iter().any(|r| r.score.is_some());
    let dense = records.iter().find_map(|r| r.values);
    let sparse = records.iter().any(|r| r.sparse.is_some());
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for r in records {
        if let Some(J::Obj(m)) = r.metadata {
            for (k, v) in m {
                match keys.iter_mut().find(|(n, _)| n == k) {
                    Some((_, t)) if t.is_empty() => *t = observed_type(v),
                    Some(_) => {}
                    None => keys.push((k.clone(), observed_type(v))),
                }
            }
        }
    }
    let mut columns = vec![plain(ID, "string")];
    if scored {
        columns.push(plain(SCORE, "float"));
    }
    for (k, t) in &keys {
        columns.push(plain(&metadata_column(k), t));
    }
    if let Some(sample) = dense {
        let dims = info
            .and_then(|i| i.dimension)
            .or_else(|| sample.as_arr().map(|a| a.len() as u32));
        columns.push(values_column(dims));
    }
    if sparse {
        columns.push(sparse_column());
    }
    out.begin_result(columns);
    for r in records {
        let mut row = vec![r.id.map(J::cell).unwrap_or_default()];
        if scored {
            row.push(r.score.map(J::cell).unwrap_or_default());
        }
        for (k, _) in &keys {
            row.push(
                r.metadata
                    .and_then(|m| m.get(k))
                    .map(J::cell)
                    .unwrap_or_default(),
            );
        }
        if dense.is_some() {
            row.push(r.values.map(dense_cell).unwrap_or_default());
        }
        if sparse {
            row.push(
                r.sparse
                    .map(|s| serde_json::Value::String(sparse_text(s)))
                    .unwrap_or_default(),
            );
        }
        out.push_row(row, max_rows);
    }
}

/// Objects (indexes, collections, backups, any answer): one row each, the
/// union of their keys as columns.
fn push_objects(out: &mut QueryOutcome, items: &[J], max_rows: usize) {
    if !items.is_empty() && items.iter().all(|i| i.as_obj().is_none()) {
        out.begin_result(vec![plain("value", "")]);
        for i in items {
            out.push_row(vec![i.cell()], max_rows);
        }
        return;
    }
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for i in items {
        for (k, v) in i.as_obj().map(Vec::as_slice).unwrap_or_default() {
            let t = match v {
                J::Num(n) if !n.is_f64() => "integer",
                J::Num(_) => "float",
                other => observed_type(other),
            };
            match keys.iter_mut().find(|(n, _)| n == k) {
                Some((_, ty)) if ty.is_empty() => *ty = t,
                Some(_) => {}
                None => keys.push((k.clone(), t)),
            }
        }
    }
    out.begin_result(keys.iter().map(|(k, t)| plain(k, t)).collect());
    for i in items {
        out.push_row(
            keys.iter()
                .map(|(k, _)| i.get(k).map(J::cell).unwrap_or_default())
                .collect(),
            max_rows,
        );
    }
}

/// A dense vector as the canonical JSON array text.
pub fn dense_cell(v: &J) -> serde_json::Value {
    let numbers: Option<Vec<f64>> = v.as_arr().and_then(|a| {
        a.iter()
            .map(|x| match x {
                J::Num(n) => n.as_f64(),
                _ => None,
            })
            .collect()
    });
    match numbers {
        Some(n) => vector::json(n),
        None => serde_json::Value::String(v.compact()),
    }
}

/// A sparse vector as its canonical text: `{"indices": […], "values": […]}`
/// with the values written as the dense ones are (`1`, not `1.0`).
pub fn sparse_text(v: &J) -> String {
    let values: Option<Vec<f64>> = v.get("values").and_then(J::as_arr).and_then(|a| {
        a.iter()
            .map(|x| match x {
                J::Num(n) => n.as_f64(),
                _ => None,
            })
            .collect()
    });
    match (v.get("indices").filter(|i| i.as_arr().is_some()), values) {
        (Some(i), Some(vals)) => format!(
            "{{\"indices\":{},\"values\":{}}}",
            i.compact(),
            vector::text(vals)
        ),
        _ => v.compact(),
    }
}

/// A non-empty vector: a query without `includeValues` answers `[]`.
pub fn some_vector(v: Option<&J>) -> Option<&J> {
    v.filter(|v| match v {
        J::Arr(a) => !a.is_empty(),
        J::Obj(_) => v
            .get("indices")
            .and_then(J::as_arr)
            .is_some_and(|a| !a.is_empty()),
        _ => false,
    })
}

pub fn plain(name: &str, type_name: &str) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        type_name: type_name.to_string(),
        vector: None,
    }
}

/// The `values` column: a dense vector of the index's dimension.
pub fn values_column(dims: Option<u32>) -> ResultColumn {
    ResultColumn {
        name: VALUES.into(),
        type_name: match dims {
            Some(d) => format!("vector({d})"),
            None => "vector".into(),
        },
        vector: Some(VectorMeta::dense(dims, VectorElement::F32)),
    }
}

/// The `sparse_values` column.
pub fn sparse_column() -> ResultColumn {
    ResultColumn {
        name: SPARSE.into(),
        type_name: "sparse_vector".into(),
        vector: Some(VectorMeta::sparse(None, VectorElement::F32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn names(out: &QueryOutcome, i: usize) -> Vec<&str> {
        out.results[i]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect()
    }

    fn info(s: &str) -> IndexInfo {
        IndexInfo::parse(&j(s))
    }

    const DENSE: &str = r#"{"name":"m","dimension":3,"metric":"dotproduct","host":"h","spec":{"serverless":{}},"status":{"ready":true},"vector_type":"dense"}"#;

    #[test]
    fn sparse_vectors_are_written_one_way() {
        assert_eq!(
            sparse_text(&j(r#"{"indices":[9,2],"values":[1.0,0.25]}"#)),
            r#"{"indices":[9,2],"values":[1,0.25]}"#
        );
        // Anything else stays as it came.
        assert_eq!(sparse_text(&j(r#"{"indices":[1]}"#)), r#"{"indices":[1]}"#);
    }

    #[test]
    fn a_querys_matches_are_ranked_rows() {
        let mut out = QueryOutcome::default();
        let ix = info(DENSE);
        push_answer(
            &mut out,
            &j(r#"{"matches":[
                {"id":"a","score":0.9,"values":[1,0,0],"metadata":{"genre":"drama","year":2020,"tags":["x","y"],"score":5}},
                {"id":"b","score":0.1,"values":[0,1,0],"sparseValues":{"indices":[3,7],"values":[0.5,0.25]},"metadata":{"genre":"comedy","seen":true}}
              ],"namespace":"en","usage":{"readUnits":5}}"#),
            Some(&ix),
            100,
        );
        assert_eq!(out.results.len(), 1);
        assert_eq!(
            names(&out, 0),
            [
                "id",
                "score",
                "genre",
                "year",
                "tags",
                "metadata.score",
                "seen",
                "values",
                "sparse_values"
            ]
        );
        let r = &out.results[0];
        assert_eq!(
            r.columns[7].vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(r.columns[7].type_name, "vector(3)");
        assert!(r.columns[8].vector.as_ref().is_some_and(|v| v.sparse));
        assert_eq!(r.rows[0][0], serde_json::json!("a"));
        assert_eq!(r.rows[0][1], serde_json::json!(0.9));
        assert_eq!(r.rows[0][4], serde_json::json!("[\"x\",\"y\"]"));
        assert_eq!(r.rows[0][5], serde_json::json!(5));
        assert_eq!(r.rows[0][7], serde_json::json!("[1,0,0]"));
        assert_eq!(r.rows[0][8], serde_json::Value::Null);
        assert_eq!(
            r.rows[1][8],
            serde_json::json!("{\"indices\":[3,7],\"values\":[0.5,0.25]}")
        );
        assert!(
            out.log.iter().any(|m| m.text.contains("5")),
            "{:?}",
            out.log
        );
    }

    #[test]
    fn a_query_without_values_has_no_vector_columns() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"{"matches":[{"id":"a","score":1.0,"values":[]},{"id":"b","score":0.0,"values":[]}],"namespace":""}"#,
            ),
            Some(&info(DENSE)),
            100,
        );
        assert_eq!(names(&out, 0), ["id", "score"]);
    }

    #[test]
    fn a_fetchs_records_and_a_lists_ids() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"{"vectors":{"b":{"id":"b","values":[0,1,0],"metadata":{"k":"v"}},"a":{"id":"a","values":[1,0,0]}},"namespace":"en"}"#,
            ),
            Some(&info(DENSE)),
            100,
        );
        assert_eq!(names(&out, 0), ["id", "k", "values"]);
        assert_eq!(out.results[0].rows[0][0], serde_json::json!("b"));
        assert_eq!(out.results[0].rows[1][1], serde_json::Value::Null);

        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"{"vectors":[{"id":"a"},{"id":"b"}],"pagination":{"next":"tok=="},"namespace":"en"}"#,
            ),
            None,
            100,
        );
        assert_eq!(names(&out, 0), ["id"]);
        assert_eq!(out.results[0].rows.len(), 2);
        assert!(
            out.log
                .iter()
                .any(|m| m.text.contains("paginationToken=tok%3D%3D")),
            "{:?}",
            out.log
        );
    }

    #[test]
    fn an_integrated_indexs_hits() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"{"result":{"hits":[{"_id":"r1","_score":0.8,"fields":{"chunk_text":"hola","category":"x"}}]},"usage":{"read_units":2,"embed_total_tokens":7}}"#,
            ),
            None,
            100,
        );
        assert_eq!(names(&out, 0), ["id", "score", "chunk_text", "category"]);
        assert_eq!(out.results[0].rows[0][0], serde_json::json!("r1"));
    }

    #[test]
    fn stats_give_one_row_per_namespace() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"{"namespaces":{"en":{"vectorCount":3},"":{"vectorCount":1}},"dimension":3,"indexFullness":0.0,"totalVectorCount":4,"metric":"cosine","vectorType":"dense"}"#,
            ),
            None,
            100,
        );
        assert_eq!(names(&out, 0), ["namespace", "vectorCount"]);
        assert_eq!(
            out.results[0].rows[1][0],
            serde_json::json!(DEFAULT_NAMESPACE)
        );
        assert_eq!(out.results[0].rows[0][1], serde_json::json!(3));
        assert!(
            out.log
                .iter()
                .any(|m| m.text.contains("totalVectorCount: 4")),
            "{:?}",
            out.log
        );
    }

    #[test]
    fn lists_writes_and_the_rest() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"{"indexes":[{"name":"a","dimension":3,"spec":{"serverless":{"cloud":"aws"}}},{"name":"b","vector_type":"sparse"}]}"#,
            ),
            None,
            100,
        );
        assert_eq!(names(&out, 0), ["name", "dimension", "spec", "vector_type"]);
        assert_eq!(
            out.results[0].rows[0][2],
            serde_json::json!("{\"serverless\":{\"cloud\":\"aws\"}}")
        );

        for list in [
            r#"{"collections":[{"name":"c","status":"Ready"}]}"#,
            r#"{"data":[{"backup_id":"b1","status":"Ready"}],"pagination":null}"#,
            r#"{"namespaces":[{"name":"en","record_count":3}],"total_count":1}"#,
        ] {
            let mut out = QueryOutcome::default();
            push_answer(&mut out, &j(list), None, 100);
            assert_eq!(out.results[0].rows.len(), 1, "{list}");
        }

        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j(r#"{"upsertedCount":3}"#), None, 100);
        assert_eq!(out.results.len(), 1);
        assert!(out.results[0].columns.is_empty());
        assert_eq!(out.results[0].rows_affected, Some(3));
        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j(r#"{"matchedRecords":7}"#), None, 100);
        assert_eq!(out.results[0].rows_affected, Some(7));
        // `{}` and an empty body: done, no rows.
        for empty in [J::Obj(Vec::new()), J::Str(String::new()), J::Null] {
            let mut out = QueryOutcome::default();
            push_answer(&mut out, &empty, None, 100);
            assert!(out.results.is_empty());
            assert_eq!(out.log.len(), 1, "{empty:?}");
        }
        // Anything else: one row, its keys as columns.
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(r#"{"name":"m","dimension":3,"status":{"ready":true}}"#),
            None,
            100,
        );
        assert_eq!(names(&out, 0), ["name", "dimension", "status"]);
        // max_rows bounds what is kept.
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(r#"{"vectors":[{"id":"a"},{"id":"b"},{"id":"c"}]}"#),
            None,
            2,
        );
        assert_eq!(out.results[0].rows.len(), 2);
    }
}
