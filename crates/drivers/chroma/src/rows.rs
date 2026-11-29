//! Chroma's answers as result rows.
//!
//! A record is one row: `id`, `distance` when a `query` ranks (`score` for
//! Chroma Cloud's `search`), `document`, `uri` when any record has one, the
//! metadata keys (by name: Chroma keeps no order for them), then the
//! `embedding`, marked as a dense vector, and the metadata keys that hold
//! sparse vectors (Chroma Cloud), marked sparse. Chroma answers with one
//! list per field; a `query` with several embeddings gives one result per
//! embedding. Lists of collections or databases give a row each, a count or
//! the version a one-row result, and any other answer one row with its keys
//! as columns.

use dbine_driver::vector::{self, VectorElement, VectorMeta};
use dbine_driver::{QueryOutcome, ResultColumn};
use dbine_driver_elasticsearch::json::J;

/// The names a record's own fields take; a metadata key with one of them
/// is shown as `metadata.<key>`.
pub const RESERVED: &[&str] = &["id", "distance", "score", "document", "uri", "embedding"];

/// The result column a metadata key is shown as.
pub fn metadata_column(key: &str) -> String {
    if RESERVED.contains(&key) {
        format!("metadata.{key}")
    } else {
        key.to_string()
    }
}

/// A dense vector's type, as the tree, the schema and results say it.
pub fn dense_type(dims: Option<u32>) -> String {
    match dims {
        Some(d) => format!("vector({d})"),
        None => "vector".into(),
    }
}

/// Pushes an answer as rows. `dims`: the embedding size of the collection
/// the request is about, when known; `scalar`: the column a lone value
/// (a count, the version) goes in.
pub fn push_answer(
    out: &mut QueryOutcome,
    answer: &J,
    dims: Option<u32>,
    scalar: &str,
    max_rows: usize,
) {
    match answer {
        J::Obj(o) if is_records(answer) => {
            let field = |k: &str| o.iter().find(|(n, _)| n == k).map(|(_, v)| v);
            let ids = field("ids").and_then(J::as_arr).unwrap_or_default();
            // A query (or a search) answers one list per embedding asked.
            if ids.iter().any(|i| matches!(i, J::Arr(_))) {
                for i in 0..ids.len() {
                    let at = |k: &str| field(k).and_then(J::as_arr).and_then(|a| a.get(i));
                    push_records(out, &Records::at(at), dims, max_rows);
                }
            } else {
                push_records(out, &Records::at(|k| field(k)), dims, max_rows);
            }
        }
        J::Obj(o) if o.is_empty() => {}
        J::Obj(o) if o.len() == 1 && o[0].0 == "deleted" => {
            out.push_affected(o[0].1.as_u64().unwrap_or(0));
        }
        J::Obj(_) => push_objects(out, std::slice::from_ref(answer), max_rows),
        J::Arr(items) if !items.is_empty() && items.iter().all(|i| i.as_obj().is_some()) => {
            push_objects(out, items, max_rows)
        }
        J::Arr(items) => {
            out.begin_result(vec![plain("value", "")]);
            for i in items {
                out.push_row(vec![i.cell()], max_rows);
            }
        }
        J::Null => {}
        other => {
            out.begin_result(vec![plain(scalar, type_of(other))]);
            out.push_row(vec![other.cell()], max_rows);
        }
    }
}

/// `get`, `query` and `search` answers: one list per field.
fn is_records(v: &J) -> bool {
    v.get("ids").is_some_and(|i| matches!(i, J::Arr(_)))
        && (v.get("include").is_some() || v.get("select").is_some())
}

/// A metadata value that is a sparse vector: `{"#type": "sparse_vector",
/// "indices": […], "values": […]}` (or without `#type`).
pub fn is_sparse(v: &J) -> bool {
    match v.get("#type") {
        Some(t) => t.as_str() == Some("sparse_vector"),
        None => {
            matches!(v.get("indices"), Some(J::Arr(_)))
                && matches!(v.get("values"), Some(J::Arr(_)))
        }
    }
}

/// A sparse vector's cell: `{"indices": […], "values": […]}`, as Qdrant's.
pub fn sparse_cell(v: &J) -> serde_json::Value {
    let kept = match v {
        J::Obj(o) => J::Obj(o.iter().filter(|(k, _)| k != "#type").cloned().collect()),
        other => other.clone(),
    };
    serde_json::Value::String(kept.compact())
}

/// One list of records: each field's list, `None` when it wasn't asked for.
struct Records<'a> {
    ids: &'a [J],
    /// `("distance", …)` for a query, `("score", …)` for a search.
    ranks: Option<(&'static str, &'a [J])>,
    documents: Option<&'a [J]>,
    uris: Option<&'a [J]>,
    metadatas: Option<&'a [J]>,
    embeddings: Option<&'a [J]>,
}

impl<'a> Records<'a> {
    fn at(field: impl Fn(&str) -> Option<&'a J>) -> Records<'a> {
        let list = |k: &str| field(k).and_then(J::as_arr);
        Records {
            ids: list("ids").unwrap_or_default(),
            ranks: list("distances")
                .map(|d| ("distance", d))
                .or_else(|| list("scores").map(|s| ("score", s))),
            documents: list("documents"),
            uris: list("uris"),
            metadatas: list("metadatas"),
            embeddings: list("embeddings"),
        }
    }
}

fn plain(name: &str, type_name: &str) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        type_name: type_name.to_string(),
        vector: None,
    }
}

/// A JSON value's type, for a metadata column.
pub fn type_of(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "float",
        J::Num(_) => "integer",
        J::Str(_) => "string",
        J::Arr(_) => "array",
        J::Obj(_) if is_sparse(v) => "sparse_vector",
        J::Obj(_) => "object",
    }
}

/// The numbers of a dense embedding.
fn numbers(v: &J) -> Option<Vec<f64>> {
    v.as_arr()?
        .iter()
        .map(|x| match x {
            J::Num(n) => n.as_f64(),
            _ => None,
        })
        .collect()
}

fn item(list: Option<&[J]>, i: usize) -> Option<&J> {
    list.and_then(|l| l.get(i))
}

fn push_records(out: &mut QueryOutcome, r: &Records<'_>, dims: Option<u32>, max_rows: usize) {
    let n = r.ids.len();
    let with_uris = r
        .uris
        .is_some_and(|u| u.iter().any(|x| !matches!(x, J::Null)));
    // Metadata keys, by name, with the type of their first value; those
    // that hold sparse vectors go with the vectors.
    let mut keys: Vec<(String, &'static str)> = Vec::new();
    for m in r.metadatas.unwrap_or_default() {
        for (k, v) in m.as_obj().map(Vec::as_slice).unwrap_or_default() {
            match keys.iter_mut().find(|(n, _)| n == k) {
                Some((_, t)) if t.is_empty() => *t = type_of(v),
                Some(_) => {}
                None => keys.push((k.clone(), type_of(v))),
            }
        }
    }
    keys.sort_by(|a, b| a.0.cmp(&b.0));
    let (sparse, plain_keys): (Vec<_>, Vec<_>) =
        keys.into_iter().partition(|(_, t)| *t == "sparse_vector");
    let mut columns = vec![plain("id", "string")];
    if let Some((name, _)) = r.ranks {
        columns.push(plain(name, "float"));
    }
    if r.documents.is_some() {
        columns.push(plain("document", "string"));
    }
    if with_uris {
        columns.push(plain("uri", "string"));
    }
    for (k, t) in &plain_keys {
        columns.push(plain(&metadata_column(k), t));
    }
    if let Some(e) = r.embeddings {
        let dims = dims.or_else(|| e.iter().find_map(J::as_arr).map(|a| a.len() as u32));
        columns.push(ResultColumn {
            name: "embedding".into(),
            type_name: dense_type(dims),
            vector: Some(VectorMeta::dense(dims, VectorElement::F32)),
        });
    }
    for (k, _) in &sparse {
        columns.push(ResultColumn {
            name: metadata_column(k),
            type_name: "sparse_vector".into(),
            vector: Some(VectorMeta::sparse(None, VectorElement::F32)),
        });
    }
    out.begin_result(columns);
    for i in 0..n {
        let mut row = vec![r.ids[i].cell()];
        if let Some((_, ranks)) = r.ranks {
            row.push(ranks.get(i).map(J::cell).unwrap_or_default());
        }
        if r.documents.is_some() {
            row.push(item(r.documents, i).map(J::cell).unwrap_or_default());
        }
        if with_uris {
            row.push(item(r.uris, i).map(J::cell).unwrap_or_default());
        }
        let meta = item(r.metadatas, i);
        for (k, _) in &plain_keys {
            row.push(meta.and_then(|m| m.get(k)).map(J::cell).unwrap_or_default());
        }
        if r.embeddings.is_some() {
            row.push(match item(r.embeddings, i) {
                Some(v) => match numbers(v) {
                    Some(n) => vector::json(n),
                    None if matches!(v, J::Null) => serde_json::Value::Null,
                    None => serde_json::Value::String(v.compact()),
                },
                None => serde_json::Value::Null,
            });
        }
        for (k, _) in &sparse {
            row.push(match meta.and_then(|m| m.get(k)) {
                Some(v) if is_sparse(v) => sparse_cell(v),
                Some(v) => v.cell(),
                None => serde_json::Value::Null,
            });
        }
        out.push_row(row, max_rows);
    }
}

/// Objects (collections, databases, any answer): one row each, the union
/// of their keys as columns.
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
    use serde_json::json;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn names(c: &[ResultColumn]) -> Vec<&str> {
        c.iter().map(|c| c.name.as_str()).collect()
    }

    const GET: &str = r#"{"ids":["a","b","c"],
      "embeddings":[[1.0,0.0,0.5],[0.0,1.0,0.0],[0.0,0.0,1.5]],
      "documents":["hola mundo","chau",null],
      "uris":["s3://a",null,null],
      "metadatas":[{"k":1,"t":"x","f":1.5,"b":true,"arr":[1,2]},{"t":"y","k":2},null],
      "include":["documents","metadatas","embeddings","uris"]}"#;

    #[test]
    fn records_become_rows_with_the_embedding_marked() {
        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j(GET), Some(3), "value", 100);
        assert_eq!(out.results.len(), 1);
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            [
                "id",
                "document",
                "uri",
                "arr",
                "b",
                "f",
                "k",
                "t",
                "embedding"
            ]
        );
        let col = |n: &str| r.columns.iter().find(|c| c.name == n).unwrap();
        assert_eq!(
            col("embedding").vector,
            Some(VectorMeta::dense(Some(3), VectorElement::F32))
        );
        assert_eq!(col("embedding").type_name, "vector(3)");
        assert_eq!(col("k").type_name, "integer");
        assert_eq!(col("f").type_name, "float");
        assert_eq!(col("t").type_name, "string");
        assert_eq!(col("b").type_name, "boolean");
        assert_eq!(col("arr").type_name, "array");
        assert_eq!(col("id").type_name, "string");
        assert_eq!(r.rows.len(), 3);
        assert_eq!(
            r.rows[0],
            vec![
                json!("a"),
                json!("hola mundo"),
                json!("s3://a"),
                json!("[1,2]"),
                json!(true),
                json!(1.5),
                json!(1),
                json!("x"),
                json!("[1,0,0.5]"),
            ]
        );
        // A record without metadata or document: nulls.
        assert_eq!(r.rows[2][1], serde_json::Value::Null);
        assert_eq!(r.rows[2][6], serde_json::Value::Null);
        assert_eq!(r.rows[2][8], json!("[0,0,1.5]"));
    }

    #[test]
    fn what_wasnt_asked_for_has_no_column() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"{"ids":["a","b"],"embeddings":null,"documents":["x",null],"uris":[null,null],"metadatas":null,"include":["documents","uris"]}"#,
            ),
            None,
            "value",
            100,
        );
        // No uri column when no record has one.
        assert_eq!(names(&out.results[0].columns), ["id", "document"]);
        // Without the collection's size, the embedding's own length.
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(r#"{"ids":["a"],"embeddings":[[0.5,-1]],"include":["embeddings"]}"#),
            None,
            "value",
            100,
        );
        assert_eq!(
            out.results[0].columns[1].vector,
            Some(VectorMeta::dense(Some(2), VectorElement::F32))
        );
    }

    #[test]
    fn a_query_gives_one_ranked_result_per_embedding() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(r#"{"ids":[["a","b"],["b"]],"embeddings":null,
                   "documents":[["hola","chau"],["chau"]],"uris":null,
                   "metadatas":[[{"t":"x"},{"t":"y"}],[{"t":"y"}]],
                   "distances":[[0.0,2.0],[0.0]],
                   "include":["documents","metadatas","distances"]}"#),
            None,
            "value",
            100,
        );
        assert_eq!(out.results.len(), 2);
        assert_eq!(
            names(&out.results[0].columns),
            ["id", "distance", "document", "t"]
        );
        assert_eq!(out.results[0].columns[1].type_name, "float");
        assert_eq!(
            out.results[0].rows[1],
            vec![json!("b"), json!(2.0), json!("chau"), json!("y")]
        );
        assert_eq!(out.results[1].rows.len(), 1);
    }

    #[test]
    fn cloud_search_carries_the_score_and_sparse_vectors() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r##"{"ids":[["a"]],"documents":[["hola"]],"embeddings":[null],
                    "metadatas":[[{"id":"sku-1","sp":{"#type":"sparse_vector","indices":[1,5],"values":[0.3,0.7]}}]],
                    "scores":[[0.91]],"select":[["#document","#score","#metadata"]]}"##,
            ),
            Some(3),
            "value",
            100,
        );
        let r = &out.results[0];
        assert_eq!(
            names(&r.columns),
            ["id", "score", "document", "metadata.id", "sp"]
        );
        assert_eq!(
            r.columns[4].vector,
            Some(VectorMeta::sparse(None, VectorElement::F32))
        );
        assert_eq!(r.columns[4].type_name, "sparse_vector");
        assert_eq!(
            r.rows[0],
            vec![
                json!("a"),
                json!(0.91),
                json!("hola"),
                json!("sku-1"),
                json!(r#"{"indices":[1,5],"values":[0.3,0.7]}"#),
            ]
        );
    }

    #[test]
    fn lists_counts_and_the_rest() {
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(
                r#"[{"id":"1","name":"b","metadata":{"x":1},"dimension":3},{"id":"2","name":"a","metadata":null,"dimension":null}]"#,
            ),
            None,
            "value",
            100,
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["id", "name", "metadata", "dimension"]
        );
        assert_eq!(out.results[0].rows[0][2], json!("{\"x\":1}"));
        assert_eq!(out.results[0].rows.len(), 2);

        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j("42"), None, "count", 100);
        assert_eq!(names(&out.results[0].columns), ["count"]);
        assert_eq!(out.results[0].rows[0][0], json!(42));

        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j(r#""1.0.0""#), None, "version", 100);
        assert_eq!(out.results[0].rows[0][0], json!("1.0.0"));

        // A delete says how many records went.
        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j(r#"{"deleted":2}"#), None, "value", 100);
        assert_eq!(out.results.len(), 1);
        assert_eq!(out.results[0].rows_affected, Some(2));
        assert!(out.results[0].columns.is_empty());

        // A write's empty answer: nothing to show.
        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j("{}"), None, "value", 100);
        assert!(out.results.is_empty());

        // One object: one row, its keys as columns.
        let mut out = QueryOutcome::default();
        push_answer(
            &mut out,
            &j(r#"{"user_id":"","tenant":"default_tenant","databases":["default_database"]}"#),
            None,
            "value",
            100,
        );
        assert_eq!(
            names(&out.results[0].columns),
            ["user_id", "tenant", "databases"]
        );
        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j(r#"["a","b"]"#), None, "value", 100);
        assert_eq!(names(&out.results[0].columns), ["value"]);
        assert_eq!(out.results[0].rows.len(), 2);
    }

    #[test]
    fn max_rows_bounds_what_is_kept() {
        let mut out = QueryOutcome::default();
        push_answer(&mut out, &j(GET), None, "value", 2);
        assert_eq!(out.results[0].rows.len(), 2);
    }

    #[test]
    fn sparse_values() {
        assert!(is_sparse(&j(
            r##"{"#type":"sparse_vector","indices":[1],"values":[0.5]}"##
        )));
        assert!(is_sparse(&j(r#"{"indices":[1],"values":[0.5]}"#)));
        assert!(!is_sparse(&j(r#"{"indices":[1]}"#)));
        assert!(!is_sparse(&j("[1,2]")));
    }
}
