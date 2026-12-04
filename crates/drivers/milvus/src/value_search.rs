//! "Buscar en la base" › Datos on Milvus (docs/search.md): one
//! `entities/query` per collection, the browse's request with a `filter`
//! that ORs a condition per candidate field: `==` or `like` for text (the
//! value's `%`, `_` and `\` escaped), `==` for numbers. Milvus compares
//! with case, and has no date type; JSON fields aren't searched. The rows
//! it returns are checked in DBine ([`hits_from_rows`]).

use crate::browse::condition;
use crate::browse_text;
use dbine_driver::value_search::by_filter::filters_for;
use dbine_driver::value_search::{
    hits_from_rows, ValueColumn, ValueKind, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ObjectRef, QueryOutcome};
use dbine_driver_elasticsearch::json::J;

/// The expression for one column; `None` when it can't hold the value
/// this way.
fn expression(c: &ValueColumn, search: &ValueSearch) -> Option<String> {
    if matches!(c.kind, ValueKind::Date | ValueKind::Json) {
        return None;
    }
    let parts: Vec<String> = filters_for(c, search)?
        .iter()
        .map(condition)
        .collect::<dbine_driver::Result<_>>()
        .ok()?;
    match parts.as_slice() {
        [] => None,
        [one] => Some(format!("({one})")),
        _ => Some(format!("({})", parts.join(" and "))),
    }
}

/// The filter: the columns' expressions joined with `or`; `None` without any.
pub(crate) fn filter(search: &ValueSearch) -> Option<String> {
    let parts: Vec<String> = search
        .columns
        .iter()
        .filter_map(|c| expression(c, search))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" or "))
}

/// The browse's request with that filter; `None` when no column can hold
/// the value.
pub(crate) fn request(table: &ObjectRef, search: &ValueSearch) -> Option<String> {
    let expr = filter(search)?;
    let browse = browse_text(&table.name, search.row_limit());
    let (head, body) = browse.split_once('\n')?;
    let J::Obj(mut body) = J::parse(body).ok()? else {
        return None;
    };
    for (k, v) in body.iter_mut() {
        if k == "filter" {
            *v = J::Str(expr.clone());
        }
    }
    Some(format!("{head}\n{}", J::Obj(body).pretty()))
}

/// The hits in the rows. `truncated` also when as many rows as asked for
/// came back.
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    s.columns.retain(|c| expression(c, search).is_some());
    let mut r = hits_from_rows(&s, result);
    r.truncated |= result.rows.len() >= search.row_limit() as usize;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::value_search::ValueMatch;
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

    fn search(value: &str, mode: ValueMatch, columns: Vec<ValueColumn>) -> ValueSearch {
        ValueSearch {
            columns,
            value: value.into(),
            mode,
            ..Default::default()
        }
    }

    #[test]
    fn request_ors_the_fields() {
        let s = search(
            "42",
            ValueMatch::Exact,
            vec![
                col("title", "VarChar(200)", ValueKind::Text),
                col("qty", "Int64", ValueKind::Number),
            ],
        );
        assert_eq!(filter(&s).unwrap(), "(title == \"42\") or (qty == 42)");
        let text = request(&table("docs"), &s).unwrap();
        assert!(
            text.starts_with("POST /v2/vectordb/entities/query\n"),
            "{text}"
        );
        let body: Value = serde_json::from_str(text.split_once('\n').unwrap().1).unwrap();
        assert_eq!(body["collectionName"], json!("docs"));
        assert_eq!(body["filter"], json!("(title == \"42\") or (qty == 42)"));
        assert_eq!(body["limit"], json!(100));
        // Contains and starts with: `like`; numbers, dates and JSON left out.
        let s = search(
            "42",
            ValueMatch::Contains,
            vec![
                col("title", "VarChar(200)", ValueKind::Text),
                col("qty", "Int64", ValueKind::Number),
                col("meta", "JSON", ValueKind::Json),
            ],
        );
        assert_eq!(filter(&s).unwrap(), "(title like \"%42%\")");
        let s = search(
            "2024-01-05",
            ValueMatch::StartsWith,
            vec![
                col("title", "VarChar(200)", ValueKind::Text),
                col("at", "Timestamptz", ValueKind::Date),
            ],
        );
        assert_eq!(filter(&s).unwrap(), "(title like \"2024-01-05%\")");
        let s = search(
            "42",
            ValueMatch::Contains,
            vec![col("qty", "Int64", ValueKind::Number)],
        );
        assert!(request(&table("t"), &s).is_none());
    }

    #[test]
    fn values_stay_data() {
        let value = "x\"'\\*%_;";
        let s = search(
            value,
            ValueMatch::Contains,
            vec![col("title", "VarChar(200)", ValueKind::Text)],
        );
        // As `condition` escapes it: the `like` wildcards and `\` with `\`,
        // then the whole pattern as a JSON string.
        let expected = format!(
            "(title like {})",
            Value::String("%x\"'\\\\*\\%\\_;%".into())
        );
        assert_eq!(filter(&s).unwrap(), expected);
        let text = request(&table("c\";x"), &s).unwrap();
        let body: Value = serde_json::from_str(text.split_once('\n').unwrap().1).unwrap();
        assert_eq!(body["filter"], json!(expected));
        assert_eq!(body["collectionName"], json!("c\";x"));
    }
}
