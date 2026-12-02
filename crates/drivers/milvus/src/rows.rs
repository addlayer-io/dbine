//! Milvus's answers (`{"code": 0, "data": …}`) as result rows.
//!
//! An entity is one row (`entities/query`, `get`, `search`,
//! `hybrid_search`): its primary key, `distance` when the request ranks,
//! the other fields in the schema's order, the dynamic field's keys (in
//! order of appearance; one named like a field or `distance` shows as
//! `$meta.<key>`), and the vectors last, marked as vectors so the grid,
//! the cell viewer and the edit scripts know them. A search with several
//! query vectors gives one result per vector (`topks`). Lists of names
//! are one column; other answers one row per object, their keys as
//! columns; writes their count.

use crate::collection::{dynamic_column, observed_type, Collection};
use crate::values;
use dbine_driver::{QueryOutcome, ResultColumn};
use dbine_driver_elasticsearch::json::J;

/// The endpoints whose `data` is entities.
pub const ENTITY_READS: &[&str] = &[
    "entities/query",
    "entities/get",
    "entities/search",
    "entities/hybrid_search",
    "entities/advanced_search",
];

fn plain(name: &str, type_name: &str) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        type_name: type_name.to_string(),
        vector: None,
    }
}

/// What a column of entities is.
#[derive(Debug, Clone, PartialEq)]
enum Col {
    Field(usize),
    Distance,
    /// A dynamic key (or any key, without the collection's schema).
    Key(String),
}

/// Pushes the answer of the request to `endpoint` (the path after
/// `/v2/vectordb/`, e.g. `entities/query`). `coll`: the collection the
/// request named, when known.
pub fn push_answer(
    out: &mut QueryOutcome,
    endpoint: &str,
    answer: &J,
    coll: Option<&Collection>,
    max_rows: usize,
) {
    let data = answer.get("data").unwrap_or(&J::Null);
    if ENTITY_READS.contains(&endpoint) {
        let rows = data.as_arr().unwrap_or_default();
        // A search ranks: its `distance` is the score, not a dynamic key.
        let ranked = endpoint.ends_with("search");
        let topks: Option<Vec<usize>> = answer.get("topks").and_then(J::as_arr).map(|t| {
            t.iter()
                .filter_map(|n| n.as_u64().map(|n| n as usize))
                .collect()
        });
        match topks {
            Some(ks) if ks.len() > 1 => {
                let mut at = 0;
                for k in ks {
                    let end = (at + k).min(rows.len());
                    push_entities(out, &rows[at..end], coll, ranked, max_rows);
                    at = end;
                }
            }
            _ => push_entities(out, rows, coll, ranked, max_rows),
        }
        return;
    }
    match data {
        J::Arr(items) if items.iter().all(|i| i.as_obj().is_none()) => {
            out.begin_result(vec![plain(list_column(endpoint), "")]);
            for i in items {
                out.push_row(vec![i.cell()], max_rows);
            }
        }
        J::Arr(items) => push_objects(out, items, max_rows),
        J::Obj(o) if o.is_empty() => out.info("OK"),
        J::Obj(_) => {
            let count = ["insertCount", "upsertCount", "deleteCount"]
                .iter()
                .find_map(|k| data.get(k).and_then(J::as_u64));
            match count {
                Some(n) => {
                    out.push_affected(n);
                    for k in ["insertIds", "upsertIds"] {
                        if let Some(ids) = data.get(k).filter(|i| !matches!(i, J::Null)) {
                            out.info(format!(
                                "{k}: {}",
                                dbine_driver_elasticsearch::http::clip(&ids.compact(), 300)
                            ));
                        }
                    }
                }
                None => push_objects(out, std::slice::from_ref(data), max_rows),
            }
        }
        J::Null => out.info("OK"),
        other => out.info(other.text()),
    }
}

/// The column of a list of names, by what it lists.
fn list_column(endpoint: &str) -> &'static str {
    match endpoint.split('/').next().unwrap_or_default() {
        "collections" => "collection",
        "databases" => "database",
        "partitions" => "partition",
        "indexes" => "index",
        "aliases" => "alias",
        "users" => "user",
        "roles" => "role",
        "privilege_groups" => "privilege_group",
        "resource_groups" => "resource_group",
        _ => "value",
    }
}

/// Rows of entities, typed by `coll`'s schema when known. `ranked`: a
/// search's, with their `distance`.
pub fn push_entities(
    out: &mut QueryOutcome,
    rows: &[J],
    coll: Option<&Collection>,
    ranked: bool,
    max_rows: usize,
) {
    let seen = |key: &str| rows.iter().any(|r| r.get(key).is_some());
    let mut cols: Vec<(Col, ResultColumn)> = Vec::new();
    match coll {
        Some(c) => {
            let field_col = |i: usize| {
                let f = &c.fields[i];
                ResultColumn {
                    name: f.name.clone(),
                    type_name: f.type_text(),
                    vector: f.vector(),
                }
            };
            let pk = c.fields.iter().position(|f| f.primary);
            if let Some(i) = pk.filter(|i| seen(&c.fields[*i].name)) {
                cols.push((Col::Field(i), field_col(i)));
            }
            if ranked {
                cols.push((Col::Distance, plain("distance", "Float")));
            }
            for (i, f) in c.fields.iter().enumerate() {
                if Some(i) != pk && !f.is_vector() && seen(&f.name) {
                    cols.push((Col::Field(i), field_col(i)));
                }
            }
            let sample: Vec<J> = rows
                .iter()
                .map(|r| match r {
                    J::Obj(o) => J::Obj(
                        o.iter()
                            .filter(|(k, _)| !(ranked && k == "distance"))
                            .cloned()
                            .collect(),
                    ),
                    other => other.clone(),
                })
                .collect();
            for (k, t) in crate::collection::dynamic_keys(c, &sample) {
                cols.push((Col::Key(k.clone()), plain(&dynamic_column(c, &k), t)));
            }
            for (i, f) in c.fields.iter().enumerate() {
                if f.is_vector() && seen(&f.name) {
                    cols.push((Col::Field(i), field_col(i)));
                }
            }
        }
        None => {
            let mut keys: Vec<(String, &'static str)> = Vec::new();
            for r in rows {
                for (k, v) in r.as_obj().map(Vec::as_slice).unwrap_or_default() {
                    match keys.iter_mut().find(|(n, _)| n == k) {
                        Some((_, t)) if t.is_empty() => *t = observed_type(v),
                        Some(_) => {}
                        None => keys.push((k.clone(), observed_type(v))),
                    }
                }
            }
            for (k, t) in keys {
                if ranked && k == "distance" {
                    cols.push((Col::Distance, plain("distance", "Float")));
                } else {
                    cols.push((Col::Key(k.clone()), plain(&k, t)));
                }
            }
        }
    }
    out.begin_result(cols.iter().map(|(_, c)| c.clone()).collect());
    for r in rows {
        let row = cols
            .iter()
            .map(|(c, _)| match c {
                Col::Distance => r.get("distance").map(J::cell).unwrap_or_default(),
                Col::Key(k) => r.get(k).map(J::cell).unwrap_or_default(),
                Col::Field(i) => {
                    let f = &coll.expect("a field column has its collection").fields[*i];
                    r.get(&f.name)
                        .map(|v| values::cell(v, Some(f)))
                        .unwrap_or_default()
                }
            })
            .collect();
        out.push_row(row, max_rows);
    }
}

/// Objects (describes, index details, jobs…): one row each, the union of
/// their keys as columns, nested values as JSON text.
pub fn push_objects(out: &mut QueryOutcome, items: &[J], max_rows: usize) {
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for i in items {
        for (k, v) in i.as_obj().map(Vec::as_slice).unwrap_or_default() {
            match keys.iter_mut().find(|(n, _)| n == k) {
                Some((_, t)) if t.is_empty() => *t = observed_type(v),
                Some(_) => {}
                None => keys.push((k.clone(), observed_type(v))),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::tests::{j, probe};
    use dbine_driver::vector::{VectorElement, VectorMeta};
    use serde_json::json;

    fn names(c: &[ResultColumn]) -> Vec<&str> {
        c.iter().map(|c| c.name.as_str()).collect()
    }

    /// The probe's two rows as `entities/query` with `outputFields: ["*"]`
    /// gave them (Milvus 3.0; keys sorted, as Go writes a map).
    const QUERY: &str = r#"{"code":0,"cost":0,"data":[
      {"bf":"gD8AQEBA","bin":"/wA=","cat":"a","emb":[0.1,0.2,0.3,0.4],"extra":"dyn","half":"ADgANAA8","i8":"Af4Dfw==","id":1,"meta":"{\"k\":1}","n":7,"price":3.5,"sp":{"1":0.5,"7":0.25},"tags":{"Data":{"StringData":{"data":["x","y"]}}},"title":"uno"},
      {"bf":"AAAAAIA/","bin":"AQI=","cat":"b","emb":[0.4,0.3,0.2,0.1],"half":"AAAAAAAA","i8":"AAAAAQ==","id":9007199254740993,"meta":"[1,2]","n":7,"price":null,"sp":{"3":1.5},"tags":{"Data":{"StringData":{}}},"title":"dos"}]}"#;

    #[test]
    fn entities_are_rows_with_their_vectors_last() {
        let c = probe();
        let mut out = QueryOutcome::default();
        push_answer(&mut out, "entities/query", &j(QUERY), Some(&c), 100);
        assert_eq!(out.results.len(), 1);
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            [
                "id", "title", "cat", "price", "n", "meta", "tags", "extra", "emb", "half", "bf",
                "bin", "sp", "i8"
            ]
        );
        let col = |n: &str| r.columns.iter().find(|c| c.name == n).unwrap();
        assert_eq!(col("id").type_name, "Int64");
        assert_eq!(col("title").type_name, "VarChar(200)");
        assert_eq!(col("extra").type_name, "VarChar");
        assert_eq!(
            col("emb").vector,
            Some(VectorMeta::dense(Some(4), VectorElement::F32))
        );
        assert_eq!(col("emb").type_name, "FloatVector(4)");
        assert_eq!(
            col("sp").vector,
            Some(VectorMeta::sparse(None, VectorElement::F32))
        );
        let at = |row: usize, n: &str| {
            let i = r.columns.iter().position(|c| c.name == n).unwrap();
            r.rows[row][i].clone()
        };
        assert_eq!(at(0, "id"), json!(1));
        assert_eq!(at(1, "id"), json!("9007199254740993"));
        assert_eq!(at(0, "meta"), json!(r#"{"k":1}"#));
        assert_eq!(at(0, "tags"), json!(r#"["x","y"]"#));
        assert_eq!(at(1, "tags"), json!("[]"));
        assert_eq!(at(0, "extra"), json!("dyn"));
        assert_eq!(at(1, "extra"), Value::Null);
        assert_eq!(at(1, "price"), Value::Null);
        assert_eq!(at(0, "half"), json!("[0.5,0.25,1]"));
        assert_eq!(at(1, "bf"), json!("[0,0,1]"));
        assert_eq!(at(0, "sp"), json!(r#"{"1":0.5,"7":0.25}"#));
    }

    use serde_json::Value;

    #[test]
    fn a_search_ranks_and_splits_per_query_vector() {
        let c = probe();
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "entities/search",
            &j(
                r#"{"code":0,"data":[{"distance":1,"id":1,"title":"uno"},{"distance":0.6666666,"id":2,"title":"dos"},
                {"distance":1,"id":2,"title":"dos"},{"distance":0.5,"id":1,"title":"uno","distance_x":1}],"topks":[2,2]}"#,
            ),
            Some(&c),
            100,
        );
        assert_eq!(out.results.len(), 2);
        assert_eq!(names(&out.results[0].columns), ["id", "distance", "title"]);
        assert_eq!(out.results[0].rows[1][1], json!(0.6666666));
        assert_eq!(
            names(&out.results[1].columns),
            ["id", "distance", "title", "distance_x"]
        );
        // One query vector: one result.
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "entities/search",
            &j(r#"{"code":0,"data":[{"distance":0,"pk":"a1","t":5}],"topks":[1]}"#),
            None,
            100,
        );
        assert_eq!(out.results.len(), 1);
        assert_eq!(names(&out.results[0].columns), ["distance", "pk", "t"]);
    }

    #[test]
    fn a_dynamic_key_named_like_a_field_keeps_apart() {
        let c = probe();
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "entities/query",
            &j(r#"{"code":0,"data":[{"id":1,"distance":"far"}]}"#),
            Some(&c),
            100,
        );
        // Not ranked: `distance` is a dynamic key, shown apart.
        assert_eq!(names(&out.results[0].columns), ["id", "$meta.distance"]);
        assert_eq!(out.results[0].rows[0][1], json!("far"));
    }

    #[test]
    fn lists_objects_writes_and_the_rest() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "collections/list",
            &j(r#"{"code":0,"data":["b","a"]}"#),
            None,
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["collection"]);
        assert_eq!(out.results[0].rows.len(), 2);

        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "collections/get_load_state",
            &j(r#"{"code":0,"data":{"loadProgress":100,"loadState":"LoadStateLoaded"}}"#),
            None,
            100,
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["loadProgress", "loadState"]
        );

        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "indexes/describe",
            &j(
                r#"{"code":0,"data":[{"indexName":"a","indexParams":[{"key":"index_type","value":"HNSW"}]}]}"#,
            ),
            None,
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["indexName", "indexParams"]);
        assert_eq!(
            out.results[0].rows[0][1],
            json!(r#"[{"key":"index_type","value":"HNSW"}]"#)
        );

        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "entities/insert",
            &j(r#"{"code":0,"data":{"insertCount":2,"insertIds":["1","2"]}}"#),
            None,
            100,
        );
        assert!(out.results.iter().all(|r| r.columns.is_empty()));
        assert!(
            out.log.iter().any(|m| m.text.contains("insertIds")),
            "{:?}",
            out.log
        );

        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "collections/load",
            &j(r#"{"code":0,"data":{}}"#),
            None,
            100,
        );
        assert!(out.results.is_empty());
        assert_eq!(out.log.len(), 1);
    }

    #[test]
    fn max_rows_bounds_what_is_kept() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            "entities/query",
            &j(r#"{"code":0,"data":[{"id":1},{"id":2},{"id":3}]}"#),
            None,
            2,
        );
        assert_eq!(out.results[0].rows.len(), 2);
    }
}
