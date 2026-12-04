//! "Buscar en la base" › Datos on Weaviate (docs/search.md): one `SEARCH`
//! per collection, the browse with `filters` that OR a condition per
//! candidate property ([`crate::browse::any_filtered`]): `Equal` for exact
//! text and numbers, `Like` with `*` for "contains" and "starts with", and
//! `GreaterThanEqual` and `LessThan` for a date. Weaviate matches text as the
//! property tokenizes it (`word` lowercases, and a `Like` there takes one
//! word: for several, or punctuation, the text goes as `Equal`, which finds
//! the objects with all its words). The objects it returns are checked in
//! DBine ([`hits_from_rows`]), which drops what isn't the value.

use crate::browse::any_filtered;
use dbine_driver::value_search::by_filter::filters_for;
use dbine_driver::value_search::{hits_from_rows, ValueKind, ValueSearch, ValueSearchReport};
use dbine_driver::{ColumnFilter, FilterOp, QueryOutcome, Result};

/// The browse (`browse_query`'s `SEARCH`) finding the objects that may
/// hold the value; `None` when no property can hold it this way.
pub(crate) fn request(browse: &str, search: &ValueSearch) -> Result<Option<String>> {
    let groups: Vec<Vec<Vec<ColumnFilter>>> = search
        .columns
        .iter()
        .filter(|c| c.kind != ValueKind::Json)
        .filter_map(|c| {
            let filters = filters_for(c, search)?;
            // A `Like` Weaviate refuses: `Equal`, all the value's words.
            let words = match filters.as_slice() {
                [f] if matches!(f.op, FilterOp::Contains | FilterOp::StartsWith) => {
                    vec![vec![ColumnFilter {
                        op: FilterOp::Eq,
                        ..f.clone()
                    }]]
                }
                _ => Vec::new(),
            };
            Some([vec![filters], words].concat())
        })
        .collect();
    if groups.is_empty() {
        return Ok(None);
    }
    any_filtered(browse, &groups)
}

/// The hits in the objects, keyed by `id` when the search has no key.
/// `truncated` also when as many objects as asked for came back.
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    s.columns.retain(|c| c.kind != ValueKind::Json);
    if s.key_columns.is_empty() && result.columns.iter().any(|c| c.name == "id") {
        s.key_columns = vec!["id".into()];
    }
    let mut r = hits_from_rows(&s, result);
    r.truncated |= result.rows.len() >= search.row_limit() as usize;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::tests::article;
    use crate::collection::browse;
    use dbine_driver::value_search::{ValueColumn, ValueMatch};
    use dbine_driver_elasticsearch::json::J;

    fn col(name: &str, data_type: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: data_type.into(),
            kind,
        }
    }

    fn search(value: &str, mode: ValueMatch, columns: Vec<ValueColumn>) -> ValueSearch {
        ValueSearch {
            columns,
            value: value.into(),
            mode,
            ..Default::default()
        }
    }

    /// The `filters` of the request, as JSON text.
    fn filters(text: &str) -> String {
        let at = text.find("SEARCH\n").expect(text) + "SEARCH\n".len();
        let J::Obj(o) = J::parse(&text[at..]).expect(text) else {
            panic!("{text}")
        };
        o.iter()
            .find(|(k, _)| k == "filters")
            .map(|(_, v)| v.compact())
            .expect(text)
    }

    #[test]
    fn request_ors_the_fields() {
        let b = browse(&article(), None, 100);
        let s = search(
            "42",
            ValueMatch::Exact,
            vec![
                col("title", "text", ValueKind::Text),
                col("n", "int", ValueKind::Number),
            ],
        );
        let text = request(&b, &s).unwrap().unwrap();
        // The types stay above it.
        assert!(text.starts_with("# title: text (word)\n"), "{text}");
        assert_eq!(
            filters(&text),
            concat!(
                r#"{"operator":"OPERATOR_OR","filters":["#,
                r#"{"operator":"OPERATOR_EQUAL","valueText":"42","target":{"property":"title"}},"#,
                r#"{"operator":"OPERATOR_EQUAL","valueInt":"42","target":{"property":"n"}}]}"#
            )
        );
        // Contains a word: `Like`.
        let s = search(
            "Acme",
            ValueMatch::Contains,
            vec![col("title", "text", ValueKind::Text)],
        );
        assert_eq!(
            filters(&request(&b, &s).unwrap().unwrap()),
            r#"{"operator":"OPERATOR_LIKE","valueText":"*acme*","target":{"property":"title"}}"#
        );
        // Contains several words (or punctuation): `Equal`; a date: both
        // bounds joined with `And`.
        let s = search(
            "2024-01-05",
            ValueMatch::Contains,
            vec![
                col("title", "text", ValueKind::Text),
                col("when", "date", ValueKind::Date),
            ],
        );
        assert_eq!(
            filters(&request(&b, &s).unwrap().unwrap()),
            concat!(
                r#"{"operator":"OPERATOR_OR","filters":["#,
                r#"{"operator":"OPERATOR_EQUAL","valueText":"2024-01-05","target":{"property":"title"}},"#,
                r#"{"operator":"OPERATOR_AND","filters":["#,
                r#"{"operator":"OPERATOR_GREATER_THAN_EQUAL","valueText":"2024-01-05T00:00:00Z","target":{"property":"when"}},"#,
                r#"{"operator":"OPERATOR_LESS_THAN","valueText":"2024-01-06T00:00:00Z","target":{"property":"when"}}]}]}"#
            )
        );
        // Numbers only match exactly: nothing to search.
        let s = search(
            "42",
            ValueMatch::Contains,
            vec![col("n", "int", ValueKind::Number)],
        );
        assert!(request(&b, &s).unwrap().is_none());
    }

    #[test]
    fn values_stay_data() {
        let b = browse(&article(), None, 100);
        let value = "x\"'\\*%_;";
        let s = search(
            value,
            ValueMatch::Exact,
            vec![col("title", "text", ValueKind::Text)],
        );
        let f = filters(&request(&b, &s).unwrap().unwrap());
        let parsed: serde_json::Value = serde_json::from_str(&f).unwrap();
        assert_eq!(parsed["valueText"], serde_json::json!(value));
    }
}
