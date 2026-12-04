//! "Buscar en la base" › Datos on Cosmos DB for NoSQL (docs/search.md): one
//! query per container whose `WHERE` ORs a predicate per candidate field,
//! with the engine's own string functions (`CONTAINS`, `STARTSWITH`,
//! `STRINGEQUALS`) and their ignore-case argument. The value is a
//! double-quoted string literal with JSON's escapes: the driver's statement
//! splitter reads `\` escapes in those (inside the call's parentheses), not
//! in single-quoted ones. The documents it returns are checked in DBine
//! ([`hits_from_rows`]).

use crate::comment_text;
use dbine_driver::value_search::{
    date_range, hits_from_rows, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ObjectRef, ParamValue, QueryOutcome};
use serde_json::Value;

/// A top-level field (the sampled fields are top-level keys, dots
/// included): `c["<name>"]`, the name as a JSON string.
fn field(name: &str) -> String {
    format!("c[{}]", Value::String(name.into()))
}

/// A string literal: double quotes, JSON's escapes.
fn lit(s: &str) -> String {
    Value::String(s.into()).to_string()
}

/// The value as a number literal: an integer, else its `f64`.
fn number(v: &str) -> Option<String> {
    let v = v.trim();
    if let Ok(i) = v.parse::<i64>() {
        return Some(i.to_string());
    }
    let f = v.parse::<f64>().ok().filter(|f| f.is_finite())?;
    ParamValue::number(v).map(|_| f.to_string())
}

fn bound(v: &ParamValue) -> String {
    match v {
        ParamValue::Date(d) | ParamValue::DateTime(d) => d.clone(),
        _ => String::new(),
    }
}

/// `x` compared with `v` by `mode`; the last argument ignores case.
fn string_fn(x: &str, v: &str, mode: ValueMatch, ignore_case: bool) -> String {
    let f = match mode {
        ValueMatch::Exact => "STRINGEQUALS",
        ValueMatch::StartsWith => "STARTSWITH",
        _ => "CONTAINS",
    };
    format!("{f}({x}, {}, {ignore_case})", lit(v))
}

/// The predicate on one field; `None` when it can't hold the value.
fn predicate(c: &ValueColumn, search: &ValueSearch) -> Option<String> {
    let v = search.value.as_str();
    let mode = search.mode.effective();
    let ci = !search.case_sensitive;
    let x = field(&c.name);
    Some(match c.kind {
        ValueKind::Number => match mode {
            ValueMatch::Exact => format!("{x} = {}", number(v)?),
            m => {
                ParamValue::number(v.trim())?;
                string_fn(&format!("ToString({x})"), v.trim(), m, false)
            }
        },
        ValueKind::Date => {
            let (lo, hi) = date_range(v)?;
            format!(
                "({x} >= {} AND {x} < {})",
                lit(&bound(&lo)),
                lit(&bound(&hi))
            )
        }
        ValueKind::Json => string_fn(&format!("ToString({x})"), v, ValueMatch::Contains, ci),
        _ => string_fn(&x, v, mode, ci),
    })
}

/// The query, in the form of `browse_query` (a `-- container:` line, then
/// the `SELECT`); `None` when no field can hold the value.
pub(crate) fn request(table: &ObjectRef, search: &ValueSearch) -> Option<String> {
    let preds: Vec<String> = search
        .columns
        .iter()
        .filter_map(|c| predicate(c, search))
        .collect();
    if preds.is_empty() {
        return None;
    }
    Some(format!(
        "-- container: {}\nSELECT TOP {} * FROM c WHERE {}",
        comment_text(&table.name),
        search.row_limit(),
        preds.join(" OR ")
    ))
}

/// The hits in the documents, keyed by `id` when the search has no key.
/// `truncated` also when as many documents as asked for came back.
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.last() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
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
    use crate::{parse_script, Stmt};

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
            "2024-01-05",
            ValueMatch::Contains,
            vec![
                col("name", "string", ValueKind::Text),
                col("born", "date", ValueKind::Date),
            ],
        );
        assert_eq!(
            request(&table("items"), &s).unwrap(),
            "-- container: items\nSELECT TOP 100 * FROM c WHERE CONTAINS(c[\"name\"], \"2024-01-05\", true) OR (c[\"born\"] >= \"2024-01-05\" AND c[\"born\"] < \"2024-01-06\")"
        );
        let s = search(
            "42",
            ValueMatch::Exact,
            vec![
                col("name", "string", ValueKind::Text),
                col("qty", "integer", ValueKind::Number),
            ],
        );
        assert_eq!(
            request(&table("items"), &s).unwrap(),
            "-- container: items\nSELECT TOP 100 * FROM c WHERE STRINGEQUALS(c[\"name\"], \"42\", true) OR c[\"qty\"] = 42"
        );
    }

    #[test]
    fn modes_kinds_and_case() {
        let mut s = search(
            "Ac",
            ValueMatch::StartsWith,
            vec![
                col("name", "string", ValueKind::Text),
                col("doc", "object", ValueKind::Json),
            ],
        );
        s.case_sensitive = true;
        assert_eq!(
            request(&table("t"), &s).unwrap(),
            "-- container: t\nSELECT TOP 100 * FROM c WHERE STARTSWITH(c[\"name\"], \"Ac\", false) OR CONTAINS(ToString(c[\"doc\"]), \"Ac\", false)"
        );
        let s = search(
            "42",
            ValueMatch::Contains,
            vec![col("qty", "number", ValueKind::Number)],
        );
        assert!(request(&table("t"), &s)
            .unwrap()
            .ends_with("WHERE CONTAINS(ToString(c[\"qty\"]), \"42\", false)"));
        let s = search(
            "abc",
            ValueMatch::Exact,
            vec![col("qty", "number", ValueKind::Number)],
        );
        assert!(request(&table("t"), &s).is_none());
    }

    #[test]
    fn values_are_literals() {
        let value = "x'\"\\;--.*(";
        let s = search(
            value,
            ValueMatch::Contains,
            // A predicate after the value's: the splitter must not cut it.
            vec![
                col("a\"b\\", "string", ValueKind::Text),
                col("name", "string", ValueKind::Text),
            ],
        );
        let text = request(&table("it;\"x\n-- y"), &s).unwrap();
        let expected = lit(value);
        assert_eq!(expected, "\"x'\\\"\\\\;--.*(\"");
        assert!(
            text.contains(&format!("CONTAINS(c[\"a\\\"b\\\\\"], {expected}, true)")),
            "{text}"
        );
        // The container line can't be broken; the query is one statement.
        assert!(
            text.starts_with("-- container: it;\"x?-- y\nSELECT TOP 100"),
            "{text}"
        );
        let select = text.split_once('\n').unwrap().1;
        assert_eq!(
            parse_script(&text).unwrap(),
            vec![
                Stmt::Use("it;\"x?-- y".into()),
                Stmt::Query { sql: select.into() }
            ]
        );
    }
}
