//! "Buscar en la base" › Datos on Pinecone (docs/search.md): one read per
//! index, the browse by metadata (`fetch_by_metadata`, or the fixed-vector
//! query where the server lacks it) with a filter that ORs an `$eq` per
//! candidate metadata key. Pinecone compares whole values only, so the
//! search is exact; the records it returns are checked in DBine
//! ([`hits_from_rows`]).

use crate::browse::{any_of_browse, condition};
use crate::index::{ID, SPARSE, VALUES};
use dbine_driver::value_search::by_filter::filters_for;
use dbine_driver::value_search::{
    hits_from_rows, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{Error, QueryOutcome, Result};
use dbine_driver_elasticsearch::json::J;

/// Why "contains" and "starts with" can't be searched.
pub(crate) const EXACT_ONLY: &str = "Pinecone compara solo valores exactos: elegí «Exacto».";

/// A metadata key the value can be in (text or a number).
fn searched(c: &ValueColumn) -> bool {
    !matches!(c.name.as_str(), ID | VALUES | SPARSE)
        && matches!(
            c.kind,
            ValueKind::Text | ValueKind::Number | ValueKind::Uuid
        )
}

/// The browse reading the records whose metadata may hold the value;
/// `None` when no key can hold it. Only "exact": the other modes are
/// refused with the reason.
pub(crate) fn request(browse: &str, search: &ValueSearch) -> Result<Option<String>> {
    if search.mode.effective() != ValueMatch::Exact {
        return Err(Error::Unsupported(EXACT_ONLY.into()));
    }
    let conds: Vec<J> = search
        .columns
        .iter()
        .filter(|c| searched(c))
        .filter_map(|c| {
            let filters = filters_for(c, search)?;
            filters
                .iter()
                .map(condition)
                .collect::<Result<Vec<J>>>()
                .ok()
        })
        .flatten()
        .collect();
    if conds.is_empty() {
        return Ok(None);
    }
    any_of_browse(browse, conds).map(Some)
}

/// The hits in the records, keyed by `id` when the search has no key.
/// `truncated` also when as many records as asked for came back.
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    s.columns.retain(searched);
    if s.key_columns.is_empty() && result.columns.iter().any(|c| c.name == ID) {
        s.key_columns = vec![ID.into()];
    }
    let mut r = hits_from_rows(&s, result);
    r.truncated |= result.rows.len() >= search.row_limit() as usize;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::browse_query;
    use serde_json::{json, Value};

    fn col(name: &str, data_type: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: data_type.into(),
            kind,
        }
    }

    fn search(value: &str, mode: ValueMatch) -> ValueSearch {
        ValueSearch {
            columns: vec![
                col("id", "string", ValueKind::Text),
                col("title", "string", ValueKind::Text),
                col("qty", "number", ValueKind::Number),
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
        let browse = browse_query("docs", "", 100);
        let text = request(&browse, &search("42", ValueMatch::Exact))
            .unwrap()
            .unwrap();
        assert!(
            text.starts_with("POST /indexes/docs/vectors/fetch_by_metadata\n"),
            "{text}"
        );
        assert_eq!(
            body(&text),
            json!({"limit": 100, "filter": {"$or": [
                {"title": {"$eq": "42"}},
                {"qty": {"$eq": 42}}
            ]}})
        );
        // One key: no `$or`.
        let text = request(&browse, &search("abc", ValueMatch::Exact))
            .unwrap()
            .unwrap();
        assert_eq!(body(&text)["filter"], json!({"title": {"$eq": "abc"}}));
    }

    #[test]
    fn contains_is_refused() {
        let browse = browse_query("docs", "", 100);
        for mode in [ValueMatch::Contains, ValueMatch::StartsWith] {
            match request(&browse, &search("42", mode)) {
                Err(Error::Unsupported(m)) => assert_eq!(m, EXACT_ONLY),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn values_stay_data() {
        let value = "x\"'\\*%_;";
        let browse = browse_query("docs", "", 100);
        let text = request(&browse, &search(value, ValueMatch::Exact))
            .unwrap()
            .unwrap();
        assert_eq!(body(&text)["filter"], json!({"title": {"$eq": value}}));
    }
}
