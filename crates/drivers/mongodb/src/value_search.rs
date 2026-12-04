//! "Buscar en la base" › Datos on MongoDB and the engines that speak its
//! protocol (FerretDB, DocumentDB, Cosmos DB for MongoDB): one `find` per
//! collection whose `$or` holds a condition per candidate field
//! (docs/search.md). The documents it returns are checked in DBine
//! ([`hits_from_rows`]).

use dbine_driver::value_search::{
    date_range, hits_from_rows, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{ObjectRef, ParamValue, QueryOutcome};
use serde_json::{json, Map, Value};

/// The fields searched and checked. Objects (JSON kind) are left out: a
/// condition on an object field compares the whole object. Names starting
/// with `$` too: in a filter they'd read as operators.
fn fields(search: &ValueSearch) -> impl Iterator<Item = &ValueColumn> {
    search
        .columns
        .iter()
        .filter(|c| c.kind != ValueKind::Json && !c.name.is_empty() && !c.name.starts_with('$'))
}

/// `v` as a regular expression that matches only itself: every character
/// but letters, digits, `_` and space gets a `\` before it.
pub(crate) fn regex_literal(v: &str) -> String {
    let mut out = String::with_capacity(v.len() * 2);
    for c in v.chars() {
        if !(c.is_alphanumeric() || c == '_' || c == ' ') {
            out.push('\\');
        }
        out.push(c);
    }
    out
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

/// A bound of [`date_range`] as an extended-JSON date (UTC).
fn date(v: &ParamValue) -> Value {
    let iso = match v {
        ParamValue::Date(d) => format!("{d}T00:00:00Z"),
        ParamValue::DateTime(dt) => format!("{dt}Z"),
        _ => String::new(),
    };
    json!({ "$date": iso })
}

/// The `find` filter: `{"$or": [...]}`, one condition per field; `None`
/// when no field can hold the value this way (numbers match only exactly).
pub(crate) fn filter(search: &ValueSearch) -> Option<Value> {
    let v = search.value.as_str();
    let mode = search.mode.effective();
    let mut or = Vec::new();
    for c in fields(search) {
        let cond = match c.kind {
            ValueKind::Number => match (mode, number(v)) {
                (ValueMatch::Exact, Some(n)) => n,
                _ => continue,
            },
            ValueKind::Date => match date_range(v) {
                Some((lo, hi)) => json!({ "$gte": date(&lo), "$lt": date(&hi) }),
                None => continue,
            },
            ValueKind::Json => continue,
            _ => {
                let re = regex_literal(v);
                let re = match mode {
                    ValueMatch::Exact => format!("^{re}$"),
                    ValueMatch::StartsWith => format!("^{re}"),
                    _ => re,
                };
                let mut m = Map::new();
                m.insert("$regex".into(), Value::String(re));
                if !search.case_sensitive {
                    m.insert("$options".into(), Value::String("i".into()));
                }
                Value::Object(m)
            }
        };
        let mut one = Map::new();
        one.insert(c.name.clone(), cond);
        or.push(Value::Object(one));
    }
    (!or.is_empty()).then(|| json!({ "$or": or }))
}

/// The projection: the searched fields and the key (`_id` comes anyway).
fn projection(search: &ValueSearch) -> Value {
    let mut p = Map::new();
    for name in fields(search)
        .map(|c| &c.name)
        .chain(search.key_columns.iter().filter(|k| !k.starts_with('$')))
    {
        p.insert(name.clone(), json!(1));
    }
    Value::Object(p)
}

/// The shell text, in the form `browse_query` writes:
/// `db.getCollection(<name>).find(<filter>, <projection>).limit(n)`;
/// `None` when there's nothing to search.
pub(crate) fn request(table: &ObjectRef, search: &ValueSearch) -> Option<String> {
    let filter = filter(search)?;
    Some(format!(
        "db.getCollection({}).find({}, {}).limit({})",
        Value::String(table.name.clone()),
        filter,
        projection(search),
        search.row_limit()
    ))
}

/// The hits in the `find`'s documents, keyed by `_id` when the search has
/// no key. `truncated` also when as many documents as asked for came back.
pub(crate) fn report(search: &ValueSearch, out: &QueryOutcome) -> ValueSearchReport {
    let Some(result) = out.results.first() else {
        return ValueSearchReport::default();
    };
    let mut s = search.clone();
    s.columns
        .retain(|c| fields(search).any(|f| f.name == c.name));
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
    use crate::shell::parse_script;
    use dbine_driver::{ResultColumn, StatementResult};
    use mongodb::bson::Bson;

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
            key_columns: vec!["_id".into()],
            value: value.into(),
            mode,
            ..Default::default()
        }
    }

    fn cols() -> Vec<ValueColumn> {
        vec![
            col("name", "string", ValueKind::Text),
            col("qty", "int", ValueKind::Number),
            col("born", "date", ValueKind::Date),
        ]
    }

    #[test]
    fn request_ors_the_fields() {
        // A date: the text field and the date field (qty can't hold it).
        let s = search(
            "2024-01-05",
            ValueMatch::Contains,
            vec![
                col("name", "string", ValueKind::Text),
                col("born", "date", ValueKind::Date),
            ],
        );
        // (Built with `json!` in the code's order: serde_json may keep
        // insertion order, by feature unification.)
        let want_filter = json!({"$or": [
            {"name": {"$regex": "2024\\-01\\-05", "$options": "i"}},
            {"born": {"$gte": {"$date": "2024-01-05T00:00:00Z"}, "$lt": {"$date": "2024-01-06T00:00:00Z"}}}
        ]});
        let want_projection = json!({"name": 1, "born": 1, "_id": 1});
        assert_eq!(
            request(&table("people"), &s).unwrap(),
            format!(
                "db.getCollection(\"people\").find({want_filter}, {want_projection}).limit(100)"
            )
        );
        // A number, exact: the text field and the number field.
        let s = search(
            "42",
            ValueMatch::Exact,
            vec![
                col("name", "string", ValueKind::Text),
                col("qty", "int", ValueKind::Number),
            ],
        );
        assert_eq!(
            filter(&s).unwrap(),
            json!({"$or": [{"name": {"$regex": "^42$", "$options": "i"}}, {"qty": 42}]})
        );
        // Contains leaves numbers out; case-sensitive drops `$options`.
        let mut s = search("42", ValueMatch::StartsWith, cols());
        s.case_sensitive = true;
        assert_eq!(
            filter(&s).unwrap(),
            json!({"$or": [{"name": {"$regex": "^42"}}]})
        );
        let only_numbers = search(
            "42",
            ValueMatch::Contains,
            vec![col("qty", "int", ValueKind::Number)],
        );
        assert!(request(&table("t"), &only_numbers).is_none());
    }

    #[test]
    fn the_shell_reads_the_request_back() {
        let s = search("2024-01-05", ValueMatch::Contains, cols());
        let st = parse_script(&request(&table("my-coll"), &s).unwrap()).unwrap();
        let cmd = &st[0].cmd;
        assert_eq!(cmd.get_str("find"), Ok("my-coll"));
        assert_eq!(
            cmd.get_i64("limit").or(cmd.get_i32("limit").map(i64::from)),
            Ok(100)
        );
        let or = cmd
            .get_document("filter")
            .unwrap()
            .get_array("$or")
            .unwrap();
        assert_eq!(or.len(), 2);
        let born = or[1].as_document().unwrap().get_document("born").unwrap();
        assert!(
            matches!(born.get("$gte"), Some(Bson::DateTime(_))),
            "{born}"
        );
        assert!(cmd.get_document("projection").unwrap().contains_key("born"));
    }

    #[test]
    fn values_are_literals() {
        let value = "x'\"\\;--.*(";
        let s = search(
            value,
            ValueMatch::Contains,
            vec![col("a\"b\\", "string", ValueKind::Text)],
        );
        let f = filter(&s).unwrap();
        assert_eq!(
            f["$or"][0]["a\"b\\"]["$regex"],
            json!("x\\'\\\"\\\\\\;\\-\\-\\.\\*\\(")
        );
        // The hostile name and value reach the server as they are.
        let st = parse_script(&request(&table("c\"x"), &s).unwrap()).unwrap();
        let cmd = &st[0].cmd;
        assert_eq!(cmd.get_str("find"), Ok("c\"x"));
        let or = cmd
            .get_document("filter")
            .unwrap()
            .get_array("$or")
            .unwrap();
        let cond = or[0].as_document().unwrap().get_document("a\"b\\").unwrap();
        assert_eq!(cond.get_str("$regex"), Ok("x\\'\\\"\\\\\\;\\-\\-\\.\\*\\("));
        // Letters (any script), digits, `_` and spaces stay as they are.
        assert_eq!(regex_literal("Año 2_x y"), "Año 2_x y");
    }

    #[test]
    fn operator_names_and_objects_are_never_searched() {
        let s = search(
            "x",
            ValueMatch::Exact,
            vec![
                col("$where", "string", ValueKind::Text),
                col("doc", "object", ValueKind::Json),
                col("name", "string", ValueKind::Text),
            ],
        );
        assert_eq!(
            filter(&s).unwrap(),
            json!({"$or": [{"name": {"$regex": "^x$", "$options": "i"}}]})
        );
    }

    #[test]
    fn report_keys_hits_by_id() {
        let mut s = search(
            "acme",
            ValueMatch::Contains,
            vec![
                col("name", "string", ValueKind::Text),
                col("doc", "object", ValueKind::Json),
            ],
        );
        s.key_columns.clear();
        let mut out = QueryOutcome::default();
        out.results.push(StatementResult {
            columns: ["_id", "name", "doc"]
                .iter()
                .map(|n| ResultColumn::new(*n, ""))
                .collect(),
            rows: vec![
                vec![json!("65a1"), json!("Acme Corp"), json!({"x": "acme"})],
                vec![json!("65a2"), json!("other"), json!({"x": "acme"})],
            ],
            ..Default::default()
        });
        let r = report(&s, &out);
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].column, "name");
        assert_eq!(r.hits[0].key[0].column, "_id");
        assert_eq!(r.hits[0].key[0].value, json!("65a1"));
        assert!(!r.truncated);
    }
}
