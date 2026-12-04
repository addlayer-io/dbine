//! "Buscar en la base" › Datos on Couchbase (docs/search.md): one N1QL
//! `SELECT` per collection whose `WHERE` ORs a predicate per candidate
//! field, the value written as an N1QL string literal. The documents it
//! returns are checked in DBine ([`hits_from_rows`]).

use crate::ddl::{path, q};
use dbine_driver::params::sql_string;
use dbine_driver::value_search::{
    date_range, hits_from_rows, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ObjectRef, ParamValue, QueryOutcome};

/// The value of a field: the document key for `_id` (the column the
/// explorer and `browse_query` give `META(d).id`), else the top-level field
/// (the sampled fields are top-level keys, dots included).
fn field(name: &str) -> String {
    if name == "_id" {
        "META(d).id".into()
    } else {
        format!("d.{}", q(name))
    }
}

/// `v` for N1QL's `LIKE`, whose escape character is `\`.
fn like_escaped(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 4);
    for c in v.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn pattern(v: &str, mode: ValueMatch) -> String {
    let e = like_escaped(v);
    match mode {
        ValueMatch::Exact => e,
        ValueMatch::StartsWith => format!("{e}%"),
        _ => format!("%{e}%"),
    }
}

fn lit(s: &str) -> String {
    sql_string("n1ql", s)
}

/// The value as an N1QL number: an integer, else its `f64`.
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

/// The predicate on one field; `None` when it can't hold the value.
fn predicate(c: &ValueColumn, search: &ValueSearch) -> Option<String> {
    let v = search.value.as_str();
    let mode = search.mode.effective();
    let ci = !search.case_sensitive;
    let x = field(&c.name);
    let text = |x: String, p: String| {
        if ci {
            format!("LOWER({x}) LIKE {}", lit(&p.to_lowercase()))
        } else {
            format!("{x} LIKE {}", lit(&p))
        }
    };
    Some(match c.kind {
        ValueKind::Number => match mode {
            ValueMatch::Exact => format!("{x} = {}", number(v)?),
            m => {
                ParamValue::number(v.trim())?;
                format!("TOSTRING({x}) LIKE {}", lit(&pattern(v.trim(), m)))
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
        ValueKind::Json => text(
            format!("ENCODE_JSON({x})"),
            pattern(v, ValueMatch::Contains),
        ),
        _ => text(x, pattern(v, mode)),
    })
}

/// The statement, in the form of `browse_query`; `None` when no field can
/// hold the value.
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
        "SELECT META(d).id AS _id, d.*\nFROM {} AS d\nWHERE {}\nLIMIT {}",
        path(table.schema(), &table.name),
        preds.join("\n   OR "),
        search.row_limit()
    ))
}

/// The hits in the rows, keyed by `_id` when the search has no key.
/// `truncated` also when as many documents as asked for came back.
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    if s.key_columns.is_empty() && result.columns.iter().any(|c| c.name == "_id") {
        s.key_columns = vec!["_id".into()];
    }
    let mut r = hits_from_rows(&s, result);
    r.truncated |= result.rows.len() >= search.row_limit() as usize;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::sql::split_script;

    fn col(name: &str, data_type: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: data_type.into(),
            kind,
        }
    }

    fn table() -> ObjectRef {
        ObjectRef {
            kind: "collection".into(),
            schema: Some("shop._default".into()),
            name: "people".into(),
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
            request(&table(), &s).unwrap(),
            "SELECT META(d).id AS _id, d.*\nFROM `shop`.`_default`.`people` AS d\nWHERE LOWER(d.`name`) LIKE '%2024-01-05%'\n   OR (d.`born` >= '2024-01-05' AND d.`born` < '2024-01-06')\nLIMIT 100"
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
            request(&table(), &s).unwrap(),
            "SELECT META(d).id AS _id, d.*\nFROM `shop`.`_default`.`people` AS d\nWHERE LOWER(d.`name`) LIKE '42'\n   OR d.`qty` = 42\nLIMIT 100"
        );
    }

    #[test]
    fn modes_kinds_and_case() {
        let mut s = search(
            "Ac_1",
            ValueMatch::StartsWith,
            vec![
                col("_id", "string", ValueKind::Text),
                col("doc", "object", ValueKind::Json),
                col("qty", "integer", ValueKind::Number),
            ],
        );
        s.case_sensitive = true;
        let text = request(&table(), &s).unwrap();
        assert!(text.contains("WHERE META(d).id LIKE 'Ac\\\\_1%'"), "{text}");
        assert!(
            text.contains("OR ENCODE_JSON(d.`doc`) LIKE '%Ac\\\\_1%'"),
            "{text}"
        );
        // Not a number: no predicate on qty.
        assert!(!text.contains("qty"), "{text}");
        let s = search(
            "42",
            ValueMatch::Contains,
            vec![col("qty", "number", ValueKind::Number)],
        );
        assert!(request(&table(), &s)
            .unwrap()
            .contains("WHERE TOSTRING(d.`qty`) LIKE '%42%'"));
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
        let text = request(&table(), &s).unwrap();
        let expected = sql_string("n1ql", "%x'\"\\\\;--.*(%");
        assert_eq!(expected, "'%x\\'\"\\\\\\\\;--.*(%'");
        // Inside backticks `\` is an escape: doubled.
        assert!(
            text.contains(&format!("LOWER(d.`a\"b\\\\`) LIKE {expected}")),
            "{text}"
        );
        assert_eq!(split_script(&text, &crate::dialect()).len(), 1);
        // LIKE wildcards in the value match only themselves.
        let s = search(
            "50%_off",
            ValueMatch::Exact,
            vec![col("name", "string", ValueKind::Text)],
        );
        assert!(request(&table(), &s)
            .unwrap()
            .contains("LIKE '50\\\\%\\\\_off'"));
        // A hostile collection name stays quoted.
        let t = ObjectRef {
            kind: "collection".into(),
            schema: None,
            name: "c`; DELETE FROM x".into(),
        };
        let text = request(&t, &s).unwrap();
        assert!(text.contains("FROM `c``; DELETE FROM x` AS d"), "{text}");
        assert_eq!(split_script(&text, &crate::dialect()).len(), 1);
    }
}
