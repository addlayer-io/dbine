//! Qdrant's answers as result rows.
//!
//! A point is one row: `id`, `score` when the request ranks, its payload's
//! keys (in order of appearance, nested values as JSON text) and one column
//! per vector, marked as vectors so the grid, the cell viewer and the edit
//! scripts know them. Lists, counts, groups and batches get their own
//! shapes; any other answer is one row with its keys as columns.

use dbine_driver::vector::{self, VectorElement, VectorMeta};
use dbine_driver::{QueryOutcome, ResultColumn};
use dbine_driver_elasticsearch::json::J;

/// A vector a collection declares (its config's `vectors` and
/// `sparse_vectors`). The unnamed default vector has the name `""`.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorSpec {
    pub name: String,
    pub dims: Option<u32>,
    pub elem: VectorElement,
    pub sparse: bool,
    /// Several vectors per point (`multivector_config`, late interaction):
    /// shown as JSON text, not as one vector.
    pub multi: bool,
    /// Qdrant's spelling: `Cosine`, `Euclid`, `Dot`, `Manhattan`.
    pub distance: Option<String>,
}

impl VectorSpec {
    /// The result column's name: the vector's, or `vector` for the
    /// unnamed one.
    pub fn column(&self) -> String {
        if self.name.is_empty() {
            "vector".into()
        } else {
            self.name.clone()
        }
    }
}

/// The vectors `info` (the `result` of `GET /collections/<c>`) declares.
pub fn vector_specs(info: &J) -> Vec<VectorSpec> {
    let Some(params) = info.at(&["config", "params"]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match params.get("vectors") {
        // One unnamed vector: its settings right there.
        Some(v) if v.get("size").is_some() => out.push(dense("", v)),
        Some(J::Obj(named)) => out.extend(named.iter().map(|(n, v)| dense(n, v))),
        _ => {}
    }
    if let Some(J::Obj(sparse)) = params.get("sparse_vectors") {
        out.extend(sparse.iter().map(|(n, _)| VectorSpec {
            name: n.clone(),
            dims: None,
            elem: VectorElement::F32,
            sparse: true,
            multi: false,
            distance: None,
        }));
    }
    out
}

fn dense(name: &str, v: &J) -> VectorSpec {
    VectorSpec {
        name: name.to_string(),
        dims: v
            .get("size")
            .and_then(J::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        elem: element(v.get("datatype").and_then(J::as_str)),
        sparse: false,
        multi: v
            .get("multivector_config")
            .is_some_and(|m| !matches!(m, J::Null)),
        distance: v.get("distance").and_then(J::as_str).map(str::to_string),
    }
}

/// Qdrant's `datatype`.
pub fn element(datatype: Option<&str>) -> VectorElement {
    match datatype {
        Some("uint8") => VectorElement::U8,
        Some("float16") => VectorElement::F16,
        _ => VectorElement::F32,
    }
}

/// Pushes the `result` of an answer as rows. `specs`: the vectors of the
/// collection the request named, if any.
pub fn push_result(out: &mut QueryOutcome, result: &J, specs: &[VectorSpec], max_rows: usize) {
    match result {
        J::Obj(_) => {
            if let Some(points) = result.get("points").and_then(J::as_arr) {
                return push_points(out, points, specs, max_rows, None);
            }
            if let Some(groups) = result.get("groups").and_then(J::as_arr) {
                return push_groups(out, groups, specs, max_rows);
            }
            if let Some(list) = result.get("collections").and_then(J::as_arr) {
                return push_objects(out, list, max_rows);
            }
            if let Some(list) = result.get("aliases").and_then(J::as_arr) {
                return push_objects(out, list, max_rows);
            }
            if let Some(list) = result.get("hits").and_then(J::as_arr) {
                return push_objects(out, list, max_rows);
            }
            if is_operation(result) {
                let status = result.get("status").map(J::text).unwrap_or_default();
                let id = result.get("operation_id").map(J::text).unwrap_or_default();
                out.info(if id.is_empty() {
                    status
                } else {
                    format!("{status} (operation {id})")
                });
                return;
            }
            push_objects(out, std::slice::from_ref(result), max_rows);
        }
        J::Arr(items) => {
            if items.iter().all(|i| matches!(i, J::Arr(_))) && !items.is_empty() {
                for i in items {
                    push_points(out, i.as_arr().unwrap_or_default(), specs, max_rows, None);
                }
            } else if !items.is_empty() && items.iter().all(|i| i.get("points").is_some()) {
                for i in items {
                    push_result(out, i, specs, max_rows);
                }
            } else if items
                .iter()
                .any(|i| i.get("id").is_some() && i.as_obj().is_some())
            {
                push_points(out, items, specs, max_rows, None);
            } else if items.iter().all(|i| i.as_obj().is_some()) {
                push_objects(out, items, max_rows);
            } else {
                out.begin_result(vec![plain("value", "")]);
                for i in items {
                    out.push_row(vec![i.cell()], max_rows);
                }
            }
        }
        J::Null => {}
        other => out.info(other.text()),
    }
}

/// `{"operation_id": …, "status": …}`: what a write answers.
fn is_operation(v: &J) -> bool {
    v.as_obj().is_some_and(|o| {
        o.iter().all(|(k, _)| k == "operation_id" || k == "status")
            && o.iter().any(|(k, _)| k == "status")
    })
}

fn plain(name: &str, type_name: &str) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        type_name: type_name.to_string(),
        vector: None,
    }
}

/// A JSON value's type, for a payload column.
fn type_of(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "float",
        J::Num(_) => "integer",
        J::Str(_) => "string",
        J::Arr(_) => "array",
        J::Obj(_) => "object",
    }
}

/// Rows of points: `id`, `score`, payload keys, vectors. `group`: a first
/// `group_id` column with each point's group.
fn push_points(
    out: &mut QueryOutcome,
    points: &[J],
    specs: &[VectorSpec],
    max_rows: usize,
    group: Option<&[J]>,
) {
    let scored = points.iter().any(|p| p.get("score").is_some());
    // Vector names: the collection's, in its order, then any other seen.
    let mut vectors: Vec<String> = Vec::new();
    for p in points {
        match p.get("vector") {
            Some(J::Arr(_)) => {
                if !vectors.iter().any(|v| v.is_empty()) {
                    vectors.push(String::new());
                }
            }
            Some(J::Obj(named)) => {
                for (n, _) in named {
                    if !vectors.contains(n) {
                        vectors.push(n.clone());
                    }
                }
            }
            _ => {}
        }
    }
    vectors.sort_by_key(|n| {
        specs
            .iter()
            .position(|s| &s.name == n)
            .unwrap_or(usize::MAX)
    });
    let vector_col = |n: &str| {
        if n.is_empty() {
            "vector".to_string()
        } else {
            n.to_string()
        }
    };
    let mut reserved: Vec<String> = vec!["id".into()];
    if scored {
        reserved.push("score".into());
    }
    if group.is_some() {
        reserved.push("group_id".into());
    }
    reserved.extend(vectors.iter().map(|n| vector_col(n)));
    // Payload keys and the type of their first value.
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for p in points {
        if let Some(J::Obj(payload)) = p.get("payload") {
            for (k, v) in payload {
                match keys.iter_mut().find(|(n, _)| n == k) {
                    Some((_, t)) if t.is_empty() => *t = type_of(v),
                    Some(_) => {}
                    None => keys.push((k.clone(), type_of(v))),
                }
            }
        }
    }
    let mut columns = Vec::new();
    if group.is_some() {
        columns.push(plain("group_id", ""));
    }
    columns.push(plain("id", ""));
    if scored {
        columns.push(plain("score", "float"));
    }
    for (k, t) in &keys {
        let name = if reserved.contains(k) {
            format!("payload.{k}")
        } else {
            k.clone()
        };
        columns.push(plain(&name, t));
    }
    for n in &vectors {
        let spec = specs.iter().find(|s| &s.name == n);
        let sample = points.iter().find_map(|p| vector_of(p, n));
        columns.push(vector_column(&vector_col(n), spec, sample));
    }
    out.begin_result(columns);
    for (i, p) in points.iter().enumerate() {
        let mut row = Vec::new();
        if let Some(g) = group {
            row.push(g.get(i).map(J::cell).unwrap_or_default());
        }
        row.push(p.get("id").map(J::cell).unwrap_or_default());
        if scored {
            row.push(p.get("score").map(J::cell).unwrap_or_default());
        }
        for (k, _) in &keys {
            row.push(p.at(&["payload", k]).map(J::cell).unwrap_or_default());
        }
        for n in &vectors {
            row.push(match vector_of(p, n) {
                Some(v) => vector_cell(v, specs.iter().find(|s| &s.name == n)),
                None => serde_json::Value::Null,
            });
        }
        out.push_row(row, max_rows);
    }
}

/// Point `p`'s vector `name` (`""`: the unnamed one).
fn vector_of<'a>(p: &'a J, name: &str) -> Option<&'a J> {
    match p.get("vector")? {
        v @ J::Arr(_) if name.is_empty() => Some(v),
        J::Obj(_) if !name.is_empty() => p.at(&["vector", name]),
        _ => None,
    }
}

/// A vector column: dense ones marked with their size and element, sparse
/// ones as sparse, several vectors per point (or anything else) as text.
fn vector_column(name: &str, spec: Option<&VectorSpec>, sample: Option<&J>) -> ResultColumn {
    let sparse = spec
        .map(|s| s.sparse)
        .unwrap_or_else(|| sample.is_some_and(|v| v.get("indices").is_some()));
    let multi = spec.map(|s| s.multi).unwrap_or_else(|| {
        sample
            .and_then(J::as_arr)
            .is_some_and(|a| a.first().is_some_and(|x| matches!(x, J::Arr(_))))
    });
    let elem = spec.map(|s| s.elem).unwrap_or(VectorElement::F32);
    let (meta, type_name) = if multi {
        (None, "multivector".to_string())
    } else if sparse {
        (
            Some(VectorMeta::sparse(None, elem)),
            "sparse_vector".to_string(),
        )
    } else {
        let dims = spec
            .and_then(|s| s.dims)
            .or_else(|| sample.and_then(J::as_arr).map(|a| a.len() as u32));
        let type_name = match (dims, elem) {
            (Some(d), VectorElement::F32) => format!("vector({d})"),
            (Some(d), e) => format!("vector({d}, {})", element_name(e)),
            (None, _) => "vector".to_string(),
        };
        (Some(VectorMeta::dense(dims, elem)), type_name)
    };
    ResultColumn {
        name: name.to_string(),
        type_name,
        vector: meta,
    }
}

/// Qdrant's name for an element type.
pub fn element_name(e: VectorElement) -> &'static str {
    match e {
        VectorElement::U8 => "uint8",
        VectorElement::F16 => "float16",
        _ => "float32",
    }
}

/// A dense vector as the canonical JSON array text; anything else as JSON.
fn vector_cell(v: &J, spec: Option<&VectorSpec>) -> serde_json::Value {
    if spec.is_some_and(|s| s.sparse || s.multi) {
        return serde_json::Value::String(v.compact());
    }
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

/// `query/groups` and `search/groups`: one row per hit with its group.
fn push_groups(out: &mut QueryOutcome, groups: &[J], specs: &[VectorSpec], max_rows: usize) {
    let mut hits = Vec::new();
    let mut ids = Vec::new();
    for g in groups {
        for h in g.get("hits").and_then(J::as_arr).unwrap_or_default() {
            hits.push(h.clone());
            ids.push(g.get("id").cloned().unwrap_or(J::Null));
        }
    }
    push_points(out, &hits, specs, max_rows, Some(&ids));
}

/// Objects (collections, aliases, facet hits, snapshots, any answer): one
/// row each, the union of their keys as columns.
fn push_objects(out: &mut QueryOutcome, items: &[J], max_rows: usize) {
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for i in items {
        for (k, v) in i.as_obj().map(Vec::as_slice).unwrap_or_default() {
            match keys.iter_mut().find(|(n, _)| n == k) {
                Some((_, t)) if t.is_empty() => *t = type_of(v),
                Some(_) => {}
                None => keys.push((k.clone(), type_of(v))),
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

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn names(c: &[ResultColumn]) -> Vec<&str> {
        c.iter().map(|c| c.name.as_str()).collect()
    }

    const INFO: &str = r#"{"status":"green","points_count":2,"config":{"params":{
        "vectors":{"text":{"size":4,"distance":"Cosine"},"image":{"size":3,"distance":"Dot","datatype":"uint8"},
                   "colbert":{"size":2,"distance":"Cosine","multivector_config":{"comparator":"max_sim"}}},
        "sparse_vectors":{"bm25":{}}}}}"#;

    #[test]
    fn a_collections_vectors() {
        let specs = vector_specs(&j(INFO));
        let by = |n: &str| specs.iter().find(|s| s.name == n).unwrap().clone();
        assert_eq!(specs.len(), 4);
        assert_eq!(
            by("text"),
            VectorSpec {
                name: "text".into(),
                dims: Some(4),
                elem: VectorElement::F32,
                sparse: false,
                multi: false,
                distance: Some("Cosine".into()),
            }
        );
        assert_eq!(by("image").elem, VectorElement::U8);
        assert!(by("colbert").multi);
        assert!(by("bm25").sparse);
        let unnamed = vector_specs(&j(
            r#"{"config":{"params":{"vectors":{"size":3,"distance":"Euclid","datatype":"float16"}}}}"#,
        ));
        assert_eq!(unnamed.len(), 1);
        assert_eq!(unnamed[0].name, "");
        assert_eq!(unnamed[0].column(), "vector");
        assert_eq!(unnamed[0].elem, VectorElement::F16);
        assert_eq!(unnamed[0].dims, Some(3));
    }

    #[test]
    fn points_become_rows_with_vector_columns() {
        let specs = vector_specs(&j(INFO));
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"{"points":[
                {"id":1,"payload":{"title":"a","tags":["x"],"meta":{"n":1}},
                 "vector":{"bm25":{"indices":[3,7],"values":[0.5,0.2]},"image":[1,0,0],"text":[0.25,0.5,0.75,1],"colbert":[[1,0],[0,1]]}},
                {"id":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","payload":{"title":"b","price":3.5},"vector":{"text":[1,0,0,0]}}
              ],"next_page_offset":null}"#),
            &specs,
            100,
        );
        assert_eq!(out.results.len(), 1);
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            ["id", "title", "tags", "meta", "price", "text", "image", "colbert", "bm25"]
        );
        let col = |n: &str| r.columns.iter().find(|c| c.name == n).unwrap();
        assert_eq!(
            col("text").vector,
            Some(VectorMeta::dense(Some(4), VectorElement::F32))
        );
        assert_eq!(
            col("image").vector,
            Some(VectorMeta::dense(Some(3), VectorElement::U8))
        );
        assert_eq!(
            col("bm25").vector,
            Some(VectorMeta::sparse(None, VectorElement::F32))
        );
        assert_eq!(col("colbert").vector, None);
        assert_eq!(r.rows.len(), 2);
        let row = &r.rows[0];
        assert_eq!(row[0], serde_json::json!(1));
        assert_eq!(row[1], serde_json::json!("a"));
        assert_eq!(row[2], serde_json::json!("[\"x\"]"));
        assert_eq!(row[5], serde_json::json!("[0.25,0.5,0.75,1]"));
        assert_eq!(
            row[8],
            serde_json::json!("{\"indices\":[3,7],\"values\":[0.5,0.2]}")
        );
        assert_eq!(row[7], serde_json::json!("[[1,0],[0,1]]"));
        let second = &r.rows[1];
        assert_eq!(
            second[0],
            serde_json::json!("5c56c793-69f3-4fbf-87e6-c4bf54c28c26")
        );
        assert_eq!(second[4], serde_json::json!(3.5));
        assert_eq!(second[6], serde_json::Value::Null);
    }

    #[test]
    fn ranked_points_carry_their_score_and_keep_names_apart() {
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(
                r#"{"points":[{"id":7,"version":3,"score":0.91,"payload":{"id":"sku-1","score":5}}]}"#,
            ),
            &[],
            100,
        );
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            ["id", "score", "payload.id", "payload.score"]
        );
        assert_eq!(
            r.rows[0],
            vec![
                serde_json::json!(7),
                serde_json::json!(0.91),
                serde_json::json!("sku-1"),
                serde_json::json!(5),
            ]
        );
    }

    #[test]
    fn an_unnamed_vector_and_a_plain_list_of_points() {
        let specs = vector_specs(&j(
            r#"{"config":{"params":{"vectors":{"size":2,"distance":"Dot"}}}}"#,
        ));
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"[{"id":1,"payload":{},"vector":[0.5,-1]}]"#),
            &specs,
            100,
        );
        let r = &out.results[0];
        assert_eq!(names(&r.columns), ["id", "vector"]);
        assert_eq!(
            r.columns[1].vector,
            Some(VectorMeta::dense(Some(2), VectorElement::F32))
        );
        assert_eq!(r.rows[0][1], serde_json::json!("[0.5,-1]"));
    }

    #[test]
    fn batches_give_one_result_each() {
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"[[{"id":1,"score":0.5}],[{"id":2,"score":0.25},{"id":3,"score":0.1}]]"#),
            &[],
            100,
        );
        assert_eq!(out.results.len(), 2);
        assert_eq!(out.results[1].rows.len(), 2);
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"[{"points":[{"id":1,"score":0.5}]},{"points":[]}]"#),
            &[],
            100,
        );
        assert_eq!(out.results.len(), 2);
        assert_eq!(names(&out.results[0].columns), ["id", "score"]);
    }

    #[test]
    fn groups_lists_counts_and_the_rest() {
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(
                r#"{"groups":[{"id":"red","hits":[{"id":1,"score":0.9},{"id":2,"score":0.8}]},{"id":4,"hits":[{"id":3,"score":0.7}]}]}"#,
            ),
            &[],
            100,
        );
        let r = &out.results[0];
        assert_eq!(names(&r.columns), ["group_id", "id", "score"]);
        assert_eq!(r.rows.len(), 3);
        assert_eq!(r.rows[2][0], serde_json::json!(4));

        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"{"collections":[{"name":"b"},{"name":"a"}]}"#),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["name"]);
        assert_eq!(out.results[0].rows.len(), 2);

        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"{"aliases":[{"alias_name":"live","collection_name":"demo"}]}"#),
            &[],
            100,
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["alias_name", "collection_name"]
        );

        let mut out = QueryOutcome::default();
        push_result(&mut out, &j(r#"{"count":42}"#), &[], 100);
        assert_eq!(names(&out.results[0].columns), ["count"]);
        assert_eq!(out.results[0].rows[0][0], serde_json::json!(42));

        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"{"hits":[{"value":"red","count":3}]}"#),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["value", "count"]);

        // A write: no rows, a message.
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"{"operation_id":12,"status":"completed"}"#),
            &[],
            100,
        );
        assert!(out.results.is_empty());
        assert!(
            out.log
                .iter()
                .any(|m| m.text.contains("completed") && m.text.contains("12")),
            "{:?}",
            out.log
        );
        let mut out = QueryOutcome::default();
        push_result(&mut out, &J::Bool(true), &[], 100);
        assert!(out.results.is_empty());
        assert_eq!(out.log.len(), 1);

        // Anything else: one row, its keys as columns.
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"{"status":"green","points_count":2,"config":{"params":{}}}"#),
            &[],
            100,
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["status", "points_count", "config"]
        );
        assert_eq!(
            out.results[0].rows[0][2],
            serde_json::json!("{\"params\":{}}")
        );

        // A list of objects (snapshots) or of scalars.
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"[{"name":"s1","size":10},{"name":"s2","size":12,"checksum":"x"}]"#),
            &[],
            100,
        );
        assert_eq!(names(&out.results[0].columns), ["name", "size", "checksum"]);
        let mut out = QueryOutcome::default();
        push_result(&mut out, &j(r#"["a","b"]"#), &[], 100);
        assert_eq!(names(&out.results[0].columns), ["value"]);
    }

    #[test]
    fn max_rows_bounds_what_is_kept() {
        let mut out = QueryOutcome::default();
        push_result(
            &mut out,
            &j(r#"{"points":[{"id":1},{"id":2},{"id":3}]}"#),
            &[],
            2,
        );
        assert_eq!(out.results[0].rows.len(), 2);
    }
}
