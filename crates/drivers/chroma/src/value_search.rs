//! "Buscar en la base" › Datos on Chroma (docs/search.md): the browse's
//! `get`, at most twice per collection. The `document` with
//! `where_document: {"$contains": v}` in every mode, and, for "exact", the
//! metadata keys with `where: {"$or": [{k: {"$eq": v}}…]}` (Chroma finds
//! text inside documents only). Both compare with case. The records they
//! return are checked in DBine ([`hits_from_rows`]) on the columns each
//! one searched.

use crate::browse::metadata_condition;
use crate::paths::seg;
use dbine_driver::value_search::by_filter::filters_for;
use dbine_driver::value_search::{
    hits_from_rows, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ObjectRef, QueryOutcome};
use dbine_driver_elasticsearch::json::J;

/// Columns that are no metadata key.
const NOT_METADATA: [&str; 6] = ["id", "document", "uri", "embedding", "distance", "score"];

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn get(table: &ObjectRef, search: &ValueSearch, filter: (&str, J)) -> String {
    let body = obj(vec![
        ("limit", J::Num(search.row_limit().into())),
        (
            "include",
            J::Arr(vec![J::Str("documents".into()), J::Str("metadatas".into())]),
        ),
        filter,
    ]);
    format!(
        "POST /collections/{}/get\n{}",
        seg(&table.name),
        body.pretty()
    )
}

/// The requests, each with the columns it searches (to check its records
/// on): the document's, then the metadata's (exact only).
pub(crate) fn requests(table: &ObjectRef, search: &ValueSearch) -> Vec<(String, Vec<ValueColumn>)> {
    let mut out = Vec::new();
    if let Some(doc) = search
        .columns
        .iter()
        .find(|c| c.name == "document" && c.kind == ValueKind::Text)
    {
        let cond = obj(vec![("$contains", J::Str(search.value.clone()))]);
        out.push((
            get(table, search, ("where_document", cond)),
            vec![doc.clone()],
        ));
    }
    if search.mode.effective() == ValueMatch::Exact {
        let (mut conds, mut cols) = (Vec::new(), Vec::new());
        for c in search.columns.iter().filter(|c| {
            !NOT_METADATA.contains(&c.name.as_str())
                && matches!(c.kind, ValueKind::Text | ValueKind::Number)
        }) {
            let Some(filters) = filters_for(c, search) else {
                continue;
            };
            let Ok(cond) = filters
                .iter()
                .map(metadata_condition)
                .collect::<dbine_driver::Result<Vec<J>>>()
            else {
                continue;
            };
            conds.extend(cond);
            cols.push(c.clone());
        }
        let cond = match conds.len() {
            0 => None,
            1 => conds.pop(),
            _ => Some(obj(vec![("$or", J::Arr(conds))])),
        };
        if let Some(cond) = cond {
            out.push((get(table, search, ("where", cond)), cols));
        }
    }
    out
}

/// The hits in one request's records, on the columns it searched, keyed by
/// `id` when the search has no key. `truncated` also when as many records
/// as asked for came back.
pub(crate) fn report(
    search: &ValueSearch,
    columns: &[ValueColumn],
    out: &QueryOutcome,
) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    s.columns = columns.to_vec();
    if s.key_columns.is_empty() && result.columns.iter().any(|c| c.name == "id") {
        s.key_columns = vec!["id".into()];
    }
    let mut r = hits_from_rows(&s, result);
    r.truncated |= result.rows.len() >= search.row_limit() as usize;
    r
}

/// `b` merged into `a`: hits not already there (by row key and column), up
/// to the search's limit.
pub(crate) fn merge(a: &mut ValueSearchReport, b: ValueSearchReport, limit: usize) {
    a.scanned += b.scanned;
    a.truncated |= b.truncated;
    a.timed_out |= b.timed_out;
    for h in b.hits {
        if a.hits
            .iter()
            .any(|x| x.key == h.key && x.column == h.column)
        {
            continue;
        }
        if a.hits.len() >= limit {
            a.truncated = true;
            break;
        }
        a.hits.push(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::value_search::{KeyPart, ValueHit};
    use serde_json::{json, Value};

    fn col(name: &str, data_type: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: data_type.into(),
            kind,
        }
    }

    fn table(name: &str) -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: name.into(),
        }
    }

    fn search(value: &str, mode: ValueMatch) -> ValueSearch {
        ValueSearch {
            columns: vec![
                col("id", "string", ValueKind::Text),
                col("document", "string", ValueKind::Text),
                col("title", "string", ValueKind::Text),
                col("qty", "integer", ValueKind::Number),
            ],
            value: value.into(),
            mode,
            ..Default::default()
        }
    }

    fn body(text: &str) -> Value {
        serde_json::from_str(text.split_once('\n').unwrap().1).unwrap()
    }

    #[test]
    fn request_ors_the_fields() {
        let r = requests(&table("my docs"), &search("42", ValueMatch::Exact));
        assert_eq!(r.len(), 2);
        assert!(
            r[0].0.starts_with("POST /collections/my%20docs/get\n"),
            "{}",
            r[0].0
        );
        assert_eq!(
            body(&r[0].0),
            json!({"limit": 100, "include": ["documents", "metadatas"],
                   "where_document": {"$contains": "42"}})
        );
        assert_eq!(r[0].1.len(), 1);
        assert_eq!(
            body(&r[1].0)["where"],
            json!({"$or": [{"title": {"$eq": "42"}}, {"qty": {"$eq": 42}}]})
        );
        let names: Vec<&str> = r[1].1.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["title", "qty"]);
        // Contains: the document only; one metadata key: no `$or`.
        let r = requests(&table("t"), &search("42", ValueMatch::Contains));
        assert_eq!(r.len(), 1);
        let mut one = search("abc", ValueMatch::Exact);
        one.columns.retain(|c| c.name == "title");
        let r = requests(&table("t"), &one);
        assert_eq!(body(&r[0].0)["where"], json!({"title": {"$eq": "abc"}}));
    }

    #[test]
    fn values_stay_data() {
        let value = "x\"'\\*%_;";
        let r = requests(&table("c\";x"), &search(value, ValueMatch::Exact));
        assert!(
            r[0].0.starts_with("POST /collections/c%22%3Bx/get\n"),
            "{}",
            r[0].0
        );
        assert_eq!(body(&r[0].0)["where_document"]["$contains"], json!(value));
        assert_eq!(body(&r[1].0)["where"], json!({"title": {"$eq": value}}));
    }

    #[test]
    fn merged_hits_are_one_per_row_and_column() {
        let hit = |id: &str, column: &str| ValueHit {
            column: column.into(),
            key: vec![KeyPart {
                column: "id".into(),
                value: json!(id),
            }],
            ..Default::default()
        };
        let mut a = ValueSearchReport {
            hits: vec![hit("1", "document")],
            ..Default::default()
        };
        let b = ValueSearchReport {
            hits: vec![hit("1", "document"), hit("1", "title"), hit("2", "title")],
            ..Default::default()
        };
        merge(&mut a, b, 2);
        assert_eq!(a.hits, vec![hit("1", "document"), hit("1", "title")]);
        assert!(a.truncated);
    }
}
