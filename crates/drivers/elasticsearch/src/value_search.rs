//! "Buscar en la base" › Datos on Elasticsearch, OpenSearch and Open Distro
//! (docs/search.md): one `_search` per index whose `bool.should` ORs a
//! clause per candidate field, by the field's mapping type. The documents it
//! returns are checked in DBine ([`hits_from_rows`]), so an analyzer match
//! that isn't the value (a phrase among other words for "exact") drops out,
//! and case-sensitive mode holds on analyzed text.

use crate::ddl::path_segment;
use dbine_driver::value_search::{
    date_range, hits_from_rows_by, value_matches, ValueColumn, ValueKind, ValueMatch, ValueSearch,
    ValueSearchReport,
};
use dbine_driver::{Error, ParamValue, QueryOutcome, Result};
use serde_json::{json, Map, Value};

/// Mapping types analyzed into words: searched with one `multi_match`.
const ANALYZED: [&str; 3] = ["text", "match_only_text", "search_as_you_type"];

/// The fields searched and checked. JSON-kind fields (`object`,
/// `flattened`) are left out: an object's leaves are fields of their own
/// in the mapping.
fn fields(search: &ValueSearch) -> impl Iterator<Item = &ValueColumn> {
    search.columns.iter().filter(|c| c.kind != ValueKind::Json)
}

fn analyzed(c: &ValueColumn) -> bool {
    ANALYZED.contains(&c.data_type.trim().to_lowercase().as_str())
}

/// The value as a JSON number: an integer as `i64`, else `f64`.
fn number(v: &str) -> Option<Value> {
    let v = v.trim();
    if let Ok(i) = v.parse::<i64>() {
        return Some(json!(i));
    }
    let f = v.parse::<f64>().ok().filter(|f| f.is_finite())?;
    ParamValue::number(v).and(serde_json::Number::from_f64(f).map(Value::Number))
}

/// A `wildcard` pattern's literal text: `\`, `*` and `?` escaped.
fn wildcard_literal(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 4);
    for c in v.chars() {
        if matches!(c, '\\' | '*' | '?') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn bound(v: &ParamValue) -> String {
    match v {
        ParamValue::Date(d) | ParamValue::DateTime(d) => d.clone(),
        _ => String::new(),
    }
}

/// A `term`/`wildcard`/`prefix` clause's options: the value, plus
/// `case_insensitive` where the server takes it (`case_param`: 7.10+).
fn keyword_opts(value: String, ci: bool, case_param: bool) -> Value {
    let mut o = Map::new();
    o.insert("value".into(), Value::String(value));
    if case_param {
        o.insert("case_insensitive".into(), Value::Bool(ci));
    }
    Value::Object(o)
}

/// The `bool.should` clauses: one `multi_match` over the analyzed text
/// fields, then a clause per other field. `case_param`: the server takes
/// `case_insensitive` on `term`, `wildcard` and `prefix` (Elasticsearch
/// 7.10+, OpenSearch); before that keyword fields compare with case.
fn clauses(search: &ValueSearch, case_param: bool) -> Vec<Value> {
    let v = search.value.as_str();
    let mode = search.mode.effective();
    let ci = !search.case_sensitive;
    let mut should = Vec::new();
    let text: Vec<&str> = fields(search)
        .filter(|c| c.kind != ValueKind::Number && c.kind != ValueKind::Date && analyzed(c))
        .map(|c| c.name.as_str())
        .collect();
    if !text.is_empty() {
        let kind = if mode == ValueMatch::StartsWith {
            "phrase_prefix"
        } else {
            "phrase"
        };
        should.push(json!({"multi_match": {
            "query": v, "fields": text, "type": kind, "lenient": true
        }}));
    }
    for c in fields(search) {
        let f = c.name.as_str();
        match c.kind {
            ValueKind::Number => {
                if mode == ValueMatch::Exact {
                    if let Some(n) = number(v) {
                        should.push(json!({"term": {f: n}}));
                    }
                }
            }
            ValueKind::Date => {
                if let Some((lo, hi)) = date_range(v) {
                    should.push(json!({"range": {f: {
                        "gte": bound(&lo),
                        "lt": bound(&hi),
                        "format": "strict_date_optional_time"
                    }}}));
                }
            }
            ValueKind::Json => {}
            _ if analyzed(c) => {}
            _ => should.push(match mode {
                ValueMatch::Exact => json!({"term": {f: keyword_opts(v.into(), ci, case_param)}}),
                ValueMatch::StartsWith => {
                    json!({"prefix": {f: keyword_opts(v.into(), ci, case_param)}})
                }
                _ => json!({"wildcard": {f: keyword_opts(
                    format!("*{}*", wildcard_literal(v)),
                    ci,
                    case_param
                )}}),
            }),
        }
    }
    should
}

/// The `_search` body; `None` when no field can hold the value this way
/// (numbers only match exactly). `_source` keeps only the searched fields.
pub(crate) fn body_with(search: &ValueSearch, case_param: bool) -> Option<Value> {
    let should = clauses(search, case_param);
    if should.is_empty() {
        return None;
    }
    let includes: Vec<&str> = fields(search).map(|c| c.name.as_str()).collect();
    Some(json!({
        "size": search.row_limit(),
        "_source": {"includes": includes},
        "query": {"bool": {"should": should, "minimum_should_match": 1}}
    }))
}

/// [`body_with`] for a server that takes `case_insensitive`; `Null` when
/// there's nothing to search.
#[cfg(test)]
pub(crate) fn body(search: &ValueSearch) -> Value {
    body_with(search, true).unwrap_or(Value::Null)
}

/// `index` when it names one index: the server decodes the path, so a
/// character it reads as syntax (`,` several indices, `*` a pattern, `/` a
/// path…), `.` or `..`, or a leading `_` (`_all`), `-` or `+` would widen
/// the search. Those are refused; Elasticsearch and OpenSearch forbid them
/// in index names anyway.
fn index_name(index: &str) -> Result<&str> {
    const FORBIDDEN: &[char] = &[',', '*', '\\', '/', '?', '"', '<', '>', '|', ' ', '#'];
    let bad = index.is_empty()
        || matches!(index, "." | "..")
        || index.starts_with(['_', '-', '+'])
        || index.contains(FORBIDDEN);
    if bad {
        return Err(Error::Query(format!("«{index}» no es un nombre de índice")));
    }
    Ok(index)
}

/// The console request: `GET /<index>/_search` (the name percent-encoded)
/// and the body as pretty JSON; `None` when no field can hold the value.
pub(crate) fn request_with(
    index: &str,
    search: &ValueSearch,
    case_param: bool,
) -> Result<Option<String>> {
    let index = index_name(index)?;
    let Some(body) = body_with(search, case_param) else {
        return Ok(None);
    };
    let pretty = serde_json::to_string_pretty(&body).map_err(|e| Error::Query(e.to_string()))?;
    Ok(Some(format!(
        "GET /{}/_search\n{pretty}",
        path_segment(index)
    )))
}

#[cfg(test)]
pub(crate) fn request(index: &str, search: &ValueSearch) -> String {
    request_with(index, search, true)
        .unwrap()
        .unwrap_or_default()
}

/// The hits in a `_search`'s answer, keyed by `_id`. `truncated` also when
/// as many documents as asked for came back (there may be more).
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    s.columns.retain(|c| c.kind != ValueKind::Json);
    if result.columns.iter().any(|c| c.name == "_id") {
        s.key_columns = vec!["_id".into()];
    }
    let mut r = hits_from_rows_by(&s, result, &|column, cell| {
        if column.kind == ValueKind::Date {
            date_matches(cell, &s)
        } else {
            value_matches(cell, column.kind, &s)
        }
    });
    r.truncated |= result.rows.len() >= search.row_limit() as usize;
    r
}

/// Epoch milliseconds (a `date` field's `epoch_millis` format) as ISO
/// 8601 UTC text, `YYYY-MM-DDTHH:MM:SS.mmmZ`; `None` past year 9999.
pub(crate) fn epoch_millis_text(ms: i64) -> Option<String> {
    let days = ms.div_euclid(86_400_000);
    let rest = ms.rem_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    if !(0..=9999).contains(&y) {
        return None;
    }
    let (h, mi, sec, milli) = (
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000,
    );
    Some(format!(
        "{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{sec:02}.{milli:03}Z"
    ))
}

/// A `date` field's cell holds the searched date: ISO text as the other
/// engines check it; epoch milliseconds (a number, or its text) read as
/// such; any other text is a custom `format` DBine can't read, so the
/// server's `range`, which found the document, decides.
fn date_matches(cell: &Value, search: &ValueSearch) -> bool {
    let millis = match cell {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(t) => t.trim().parse::<i64>().ok(),
        _ => None,
    };
    if let Some(text) = millis.and_then(epoch_millis_text) {
        return value_matches(&Value::String(text), ValueKind::Date, search);
    }
    match cell {
        Value::String(t) if !iso_date(t) => true,
        _ => value_matches(cell, ValueKind::Date, search),
    }
}

/// Text that starts with an ISO date, `YYYY-MM-DD`.
fn iso_date(t: &str) -> bool {
    let b = t.trim().as_bytes();
    b.len() >= 10
        && b[..10].iter().enumerate().all(|(i, c)| {
            if matches!(i, 4 | 7) {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::{parse, Command};
    use dbine_driver::value_search::KeyPart;
    use dbine_driver::{ResultColumn, StatementResult};

    fn col(name: &str, data_type: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: data_type.into(),
            kind,
        }
    }

    fn search(value: &str, mode: ValueMatch, columns: Vec<ValueColumn>) -> ValueSearch {
        ValueSearch {
            table: None,
            columns,
            value: value.into(),
            mode,
            ..Default::default()
        }
    }

    #[test]
    fn body_ors_the_fields_by_type() {
        let s = search(
            "42",
            ValueMatch::Exact,
            vec![
                col("title", "text", ValueKind::Text),
                col("sku", "keyword", ValueKind::Text),
                col("qty", "long", ValueKind::Number),
            ],
        );
        let b = body(&s);
        assert_eq!(
            b["query"]["bool"]["should"],
            json!([
                {"multi_match": {"query": "42", "fields": ["title"], "type": "phrase", "lenient": true}},
                {"term": {"sku": {"value": "42", "case_insensitive": true}}},
                {"term": {"qty": 42}}
            ])
        );
        assert_eq!(b["query"]["bool"]["minimum_should_match"], json!(1));
        assert_eq!(b["size"], json!(100));

        let s = search(
            "2024-01-05",
            ValueMatch::Contains,
            vec![
                col("title", "text", ValueKind::Text),
                col("born", "date", ValueKind::Date),
            ],
        );
        let should = body(&s)["query"]["bool"]["should"].clone();
        assert!(
            should
                .as_array()
                .unwrap()
                .contains(&json!({"range": {"born": {
                    "gte": "2024-01-05", "lt": "2024-01-06", "format": "strict_date_optional_time"
                }}})),
            "{should}"
        );
    }

    #[test]
    fn modes_pick_the_keyword_query() {
        let cols = || vec![col("sku", "keyword", ValueKind::Text)];
        let starts = body(&search("AC", ValueMatch::StartsWith, cols()));
        assert_eq!(
            starts["query"]["bool"]["should"][0],
            json!({"prefix": {"sku": {"value": "AC", "case_insensitive": true}}})
        );
        let mut cs = search("AC", ValueMatch::Contains, cols());
        cs.case_sensitive = true;
        assert_eq!(
            body(&cs)["query"]["bool"]["should"][0],
            json!({"wildcard": {"sku": {"value": "*AC*", "case_insensitive": false}}})
        );
        // A server before 7.10 doesn't take `case_insensitive`.
        let old = body_with(&search("AC", ValueMatch::Exact, cols()), false).unwrap();
        assert_eq!(
            old["query"]["bool"]["should"][0],
            json!({"term": {"sku": {"value": "AC"}}})
        );
        let text = vec![col("title", "match_only_text", ValueKind::Text)];
        assert_eq!(
            body(&search("acm", ValueMatch::StartsWith, text))["query"]["bool"]["should"][0]
                ["multi_match"]["type"],
            json!("phrase_prefix")
        );
    }

    #[test]
    fn wildcards_in_the_value_are_literal() {
        let s = search(
            "a*b?c\\",
            ValueMatch::Contains,
            vec![col("sku", "keyword", ValueKind::Text)],
        );
        assert_eq!(
            body(&s)["query"]["bool"]["should"][0]["wildcard"]["sku"]["value"],
            json!("*a\\*b\\?c\\\\*")
        );
    }

    #[test]
    fn json_fields_and_inexact_numbers_are_left_out() {
        let s = search(
            "42",
            ValueMatch::Contains,
            vec![
                col("meta", "object", ValueKind::Json),
                col("meta.city", "keyword", ValueKind::Text),
                col("qty", "long", ValueKind::Number),
            ],
        );
        let b = body(&s);
        assert_eq!(
            b["query"]["bool"]["should"],
            json!([{"wildcard": {"meta.city": {"value": "*42*", "case_insensitive": true}}}])
        );
        assert_eq!(b["_source"], json!({"includes": ["meta.city", "qty"]}));
        // Nothing to search: no request.
        let none = search(
            "42",
            ValueMatch::Contains,
            vec![col("qty", "long", ValueKind::Number)],
        );
        assert!(request_with("i", &none, true).unwrap().is_none());
    }

    #[test]
    fn index_names_the_server_would_widen_are_refused() {
        // ES decodes `%2C` and `%2A` back: one name would read several
        // indices, or all of them.
        let s = search(
            "x",
            ValueMatch::Exact,
            vec![col("t", "keyword", ValueKind::Text)],
        );
        for bad in [
            "a,b", "*", "a*", "a\\b", "a/b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a b", "a#b", ".",
            "..", "_all", "-a", "+a", "",
        ] {
            assert!(
                matches!(
                    request_with(bad, &s, true),
                    Err(dbine_driver::Error::Query(_))
                ),
                "{bad}"
            );
        }
        for good in ["logs-2024.01", ".kibana", "idx;x", "ñandú"] {
            assert!(request_with(good, &s, true).unwrap().is_some(), "{good}");
        }
    }

    #[test]
    fn values_stay_json() {
        let value = "x\"}'\\;--";
        let s = search(
            value,
            ValueMatch::Exact,
            vec![
                col("title", "text", ValueKind::Text),
                col("sku", "keyword", ValueKind::Text),
            ],
        );
        let text = request("idx;x", &s);
        let (first, rest) = text.split_once('\n').unwrap();
        assert_eq!(first, "GET /idx%3Bx/_search");
        let parsed: Value = serde_json::from_str(rest).unwrap();
        assert_eq!(parsed, body(&s));
        assert_eq!(
            parsed["query"]["bool"]["should"][1]["term"]["sku"]["value"],
            json!(value)
        );
        // The console reads it back as one request with that body.
        let cmds = parse(&text).unwrap();
        assert_eq!(cmds.len(), 1);
        let Command::Http(r) = &cmds[0] else {
            panic!("not a request")
        };
        assert_eq!(r.path, "/idx%3Bx/_search");
        let b: Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        assert_eq!(b, body(&s));
    }

    #[test]
    fn report_keys_hits_by_id() {
        let mut s = search(
            "acme",
            ValueMatch::Contains,
            vec![
                col("title", "text", ValueKind::Text),
                col("meta", "object", ValueKind::Json),
            ],
        );
        s.limit = 2;
        let mut out = QueryOutcome::default();
        out.results.push(StatementResult {
            columns: ["_index", "_id", "_score", "title", "meta"]
                .iter()
                .map(|n| ResultColumn::new(*n, ""))
                .collect(),
            rows: vec![
                vec![
                    json!("i"),
                    json!("1"),
                    json!(1.0),
                    json!("Acme Corp"),
                    json!({"n": "acme"}),
                ],
                vec![
                    json!("i"),
                    json!("2"),
                    json!(0.5),
                    json!("other"),
                    json!({"n": "acme"}),
                ],
            ],
            ..Default::default()
        });
        let r = report(&s, &out);
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].column, "title");
        assert_eq!(
            r.hits[0].key,
            vec![KeyPart {
                column: "_id".into(),
                value: json!("1")
            }]
        );
        // As many documents as asked for: there may be more.
        assert!(r.truncated);
        assert_eq!(r.scanned, 2);
    }

    #[test]
    fn dates_in_epoch_millis_or_a_custom_format_are_hits() {
        // The server's `range` matched them; DBine can read epoch millis,
        // and trusts the server for a format it can't read.
        let s = search(
            "2024-01-05",
            ValueMatch::Contains,
            vec![col("born", "date", ValueKind::Date)],
        );
        let mut out = QueryOutcome::default();
        out.results.push(StatementResult {
            columns: ["_id", "born"]
                .iter()
                .map(|n| ResultColumn::new(*n, ""))
                .collect(),
            rows: vec![
                vec![json!("1"), json!(1_704_448_800_000_i64)],
                vec![json!("2"), json!("05/01/2024")],
                vec![json!("3"), json!("1704499199999")],
                vec![json!("4"), json!(1_704_499_200_000_i64)],
                vec![json!("5"), json!("2024-01-06T00:00:00Z")],
            ],
            ..Default::default()
        });
        let ids: Vec<String> = report(&s, &out)
            .hits
            .iter()
            .map(|h| h.key[0].value.as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["1", "2", "3"]);
        assert_eq!(
            epoch_millis_text(1_704_448_800_000).as_deref(),
            Some("2024-01-05T10:00:00.000Z")
        );
        assert_eq!(
            epoch_millis_text(-1).as_deref(),
            Some("1969-12-31T23:59:59.999Z")
        );
    }
}
