//! Value search through each engine's own grid filters
//! ([`crate::Driver::filtered_browse`]), one filtered browse per candidate
//! column: the path for engines whose language isn't plain SQL but whose
//! grid filters on the server (CQL…). The driver writes each filter with
//! its own quoting and literals, and refuses what it can't filter.

use super::{cell_text, date_range, hit, key_of, locate_keys, uuid_text, value_matches};
use super::{CellAt, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport};
use crate::filter::{ColumnFilter, FilterOp};
use crate::params::ParamValue;
use crate::{Driver, Error, QueryOutcome, Result, Session};
use serde_json::Value;

/// The grid filters that find `search.value` in `column`; `None`: this
/// path can't search that column this way (numbers by contains/starts).
pub fn filters_for(column: &ValueColumn, search: &ValueSearch) -> Option<Vec<ColumnFilter>> {
    let mode = search.mode.effective();
    let filter = |op: FilterOp, v: Value| ColumnFilter {
        column: column.name.clone(),
        op,
        values: vec![v],
        sql: None,
    };
    let by_mode = match mode {
        ValueMatch::Exact => FilterOp::Eq,
        ValueMatch::StartsWith => FilterOp::StartsWith,
        _ => FilterOp::Contains,
    };
    Some(match column.kind {
        ValueKind::Text | ValueKind::Other => {
            vec![filter(by_mode, Value::String(search.value.clone()))]
        }
        ValueKind::Uuid => vec![filter(
            by_mode,
            Value::String(uuid_text(&search.value).into_owned()),
        )],
        ValueKind::Json => vec![filter(
            FilterOp::Contains,
            Value::String(search.value.clone()),
        )],
        ValueKind::Number if mode == ValueMatch::Exact => {
            vec![filter(FilterOp::Eq, number(&search.value)?)]
        }
        ValueKind::Number => return None,
        ValueKind::Date => {
            let (lo, hi) = date_range(&search.value)?;
            vec![
                filter(FilterOp::Ge, Value::String(bound(&lo))),
                filter(FilterOp::Lt, Value::String(bound(&hi))),
            ]
        }
    })
}

/// A number as JSON: an integer as `i64`, else `f64`.
fn number(value: &str) -> Option<Value> {
    let ParamValue::Number(n) = ParamValue::number(value)? else {
        return None;
    };
    if let Ok(i) = n.parse::<i64>() {
        return Some(Value::from(i));
    }
    serde_json::Number::from_f64(n.parse().ok()?).map(Value::Number)
}

/// A date bound as the grid's filters take it: `YYYY-MM-DD` or
/// `YYYY-MM-DD HH:MM:SS`.
fn bound(v: &ParamValue) -> String {
    match v {
        ParamValue::Date(d) => d.clone(),
        ParamValue::DateTime(dt) => dt.replacen('T', " ", 1),
        _ => String::new(),
    }
}

/// A row's cell for `column` when the result has no such column: the
/// property inside the row's first cell when that is an object (a node of
/// Neo4j, Memgraph or Neptune, with its `~properties`), else that cell's text.
fn cell_in_first(row: &[Value], column: &str) -> Option<Value> {
    let first = row.first()?;
    if let Value::Object(m) = first {
        let inside = m.get(column).or_else(|| {
            ["~properties", "properties"]
                .iter()
                .find_map(|k| m.get(*k)?.get(column))
        });
        if let Some(v) = inside {
            return Some(v.clone());
        }
    }
    Some(Value::String(cell_text(first).into_owned()))
}

/// An error that is the column's (the driver can't filter it, or the server
/// refused its query): the other columns go on. Anything else (a cancel, a
/// lost connection) ends the table at once.
fn column_problem(e: &Error) -> bool {
    matches!(e, Error::Unsupported(_)) || e.is_query()
}

/// One filtered browse per candidate column. A column the driver refuses
/// (`Unsupported`), or whose query the server refuses, is skipped and the
/// others go on (a cancel or a lost connection ends the table at once);
/// when none could run: the first refusal or error. Every text and UUID
/// hit is checked again here, since a server's filter may match more than
/// the value (case, an unescaped character).
pub async fn run(
    session: &mut dyn Session,
    driver: &dyn Driver,
    search: &ValueSearch,
) -> Result<ValueSearchReport> {
    let table = search
        .table
        .as_ref()
        .ok_or_else(|| Error::Query("falta la tabla donde buscar".into()))?;
    let limit = search.row_limit();
    let mut report = ValueSearchReport::default();
    let mut failed: Option<Error> = None;
    let mut ran = false;
    for column in &search.columns {
        let Some(filters) = filters_for(column, search) else {
            continue;
        };
        let remaining = limit.saturating_sub(report.hits.len() as u32);
        if remaining == 0 {
            report.truncated = true;
            break;
        }
        let browse = session.browse_query(table, remaining);
        let query = match driver.filtered_browse(&browse, &filters) {
            Ok(q) => q,
            Err(e) if column_problem(&e) => {
                failed.get_or_insert(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut out = QueryOutcome::default();
        match session.execute(&query, remaining as usize, &mut out).await {
            Err(e) if column_problem(&e) => {
                failed.get_or_insert(e);
                continue;
            }
            r => r?,
        }
        if let Some(e) = out.error.take() {
            failed.get_or_insert(Error::Query(e));
            continue;
        }
        ran = true;
        let Some(result) = out.results.iter().find(|r| !r.columns.is_empty()) else {
            continue;
        };
        report.scanned += result.rows.len() as u64;
        report.truncated |= result.truncated;
        let at = CellAt::locate(&result.columns, &column.name);
        let keys = locate_keys(&result.columns, search);
        for row in &result.rows {
            // A document or graph engine's row may be the document or node alone.
            let cell = match at.as_ref().and_then(|at| at.get(row)) {
                Some(c) => c.into_owned(),
                None => match cell_in_first(row, &column.name) {
                    Some(c) => c,
                    None => continue,
                },
            };
            if cell.is_null() {
                continue;
            }
            let checked = matches!(
                column.kind,
                ValueKind::Text | ValueKind::Uuid | ValueKind::Other
            );
            if checked && !value_matches(&cell, column.kind, search) {
                continue;
            }
            if report.hits.len() >= limit as usize {
                report.truncated = true;
                break;
            }
            report
                .hits
                .push(hit(column, &cell, &search.value, key_of(row, &keys)));
        }
        if report.hits.len() >= limit as usize {
            report.truncated = true;
        }
    }
    match failed {
        Some(e) if !ran => Err(e),
        _ => Ok(report),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::{ColumnFilter, FilterOp};
    use crate::info::{DriverInfo, Family, Language};
    use crate::model::{ColumnInfo, DbObject, ResultColumn, StatementResult};
    use crate::value_search::{ValueColumn, ValueKind, ValueMatch, ValueSearch};
    use crate::{ConnectionConfig, Error, ObjectRef, QueryOutcome, Result, Session};
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn col(name: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: String::new(),
            kind,
        }
    }

    fn search(value: &str, mode: ValueMatch) -> ValueSearch {
        ValueSearch {
            value: value.into(),
            mode,
            ..Default::default()
        }
    }

    fn filter(column: &str, op: FilterOp, v: serde_json::Value) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values: vec![v],
            sql: None,
        }
    }

    #[test]
    fn filters_follow_kind_and_mode() {
        let name = col("name", ValueKind::Text);
        assert_eq!(
            filters_for(&name, &search("Ana", ValueMatch::Contains)),
            Some(vec![filter("name", FilterOp::Contains, json!("Ana"))])
        );
        assert_eq!(
            filters_for(&name, &search("Ana", ValueMatch::Exact)),
            Some(vec![filter("name", FilterOp::Eq, json!("Ana"))])
        );
        assert_eq!(
            filters_for(&name, &search("Ana", ValueMatch::StartsWith)),
            Some(vec![filter("name", FilterOp::StartsWith, json!("Ana"))])
        );
        let qty = col("qty", ValueKind::Number);
        assert_eq!(
            filters_for(&qty, &search("42", ValueMatch::Exact)),
            Some(vec![filter("qty", FilterOp::Eq, json!(42))])
        );
        assert_eq!(
            filters_for(&qty, &search("4.5", ValueMatch::Exact)),
            Some(vec![filter("qty", FilterOp::Eq, json!(4.5))])
        );
        assert_eq!(filters_for(&qty, &search("42", ValueMatch::Contains)), None);
        let born = col("born", ValueKind::Date);
        assert_eq!(
            filters_for(&born, &search("2024-01-05", ValueMatch::Contains)),
            Some(vec![
                filter("born", FilterOp::Ge, json!("2024-01-05")),
                filter("born", FilterOp::Lt, json!("2024-01-06")),
            ])
        );
        assert_eq!(
            filters_for(&born, &search("2024-01-05 10:15", ValueMatch::Exact)),
            Some(vec![
                filter("born", FilterOp::Ge, json!("2024-01-05 10:15:00")),
                filter("born", FilterOp::Lt, json!("2024-01-05 10:16:00")),
            ])
        );
        assert_eq!(
            filters_for(
                &col("doc", ValueKind::Json),
                &search("a", ValueMatch::Exact)
            ),
            Some(vec![filter("doc", FilterOp::Contains, json!("a"))])
        );
        assert_eq!(
            filters_for(
                &col("id", ValueKind::Uuid),
                &search("550E8400E29B41D4A716446655440000", ValueMatch::Exact)
            ),
            Some(vec![filter(
                "id",
                FilterOp::Eq,
                json!("550E8400-E29B-41D4-A716-446655440000")
            )])
        );
    }

    /// `filtered_browse` writes the filters after the browse; refuses the
    /// columns in `refused`.
    struct Fake {
        info: DriverInfo,
        refused: Vec<&'static str>,
    }

    #[async_trait]
    impl Driver for Fake {
        fn info(&self) -> &DriverInfo {
            &self.info
        }
        async fn connect(&self, _: &ConnectionConfig, _: Option<&str>) -> Result<Box<dyn Session>> {
            Err(Error::Unsupported("test".into()))
        }
        fn filtered_browse(&self, browse: &str, filters: &[ColumnFilter]) -> Result<String> {
            if let Some(f) = filters
                .iter()
                .find(|f| self.refused.contains(&f.column.as_str()))
            {
                return Err(Error::Unsupported(format!("no en {}", f.column)));
            }
            Ok(format!(
                "{browse} | {}",
                serde_json::to_string(filters).unwrap()
            ))
        }
    }

    fn fake(refused: Vec<&'static str>) -> Fake {
        Fake {
            info: DriverInfo {
                tls: Default::default(),
                tls_port: None,
                id: "fake",
                name: "Fake",
                family: Family::WideColumn,
                language: Language::Cql,
                dialect: "",
                default_port: 0,
                fields: vec![],
                databases_label: "",
                has_schemas: false,
                object_kinds: vec![],
            },
            refused,
        }
    }

    /// One row per call: `[name, city]`, the filtered column holding "Ana".
    struct Rows(Arc<Mutex<Vec<String>>>);

    #[async_trait]
    impl Session for Rows {
        async fn server_version(&mut self) -> Result<String> {
            Ok(String::new())
        }
        async fn list_databases(&mut self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn columns(&mut self, _: &ObjectRef) -> Result<Vec<ColumnInfo>> {
            Ok(vec![])
        }
        async fn definition(&mut self, _: &ObjectRef) -> Result<Option<String>> {
            Ok(None)
        }
        fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
            format!("browse {} {limit}", obj.name)
        }
        async fn execute(&mut self, text: &str, _: usize, out: &mut QueryOutcome) -> Result<()> {
            self.0.lock().unwrap().push(text.to_string());
            let on = |c: &str| text.contains(&format!("\"column\":\"{c}\""));
            let cell = |c: &str| json!(if on(c) { "Ana" } else { "x" });
            out.results.push(StatementResult {
                columns: vec![ResultColumn::new("name", ""), ResultColumn::new("city", "")],
                rows: vec![vec![cell("name"), cell("city")]],
                ..Default::default()
            });
            Ok(())
        }
    }

    fn ready<T>(f: impl std::future::Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        match f
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        {
            std::task::Poll::Ready(v) => v,
            std::task::Poll::Pending => panic!("the fake session waited"),
        }
    }

    fn two_columns(limit: u32) -> ValueSearch {
        ValueSearch {
            table: Some(ObjectRef {
                kind: "table".into(),
                schema: None,
                name: "t".into(),
            }),
            columns: vec![col("name", ValueKind::Text), col("city", ValueKind::Text)],
            limit,
            ..search("Ana", ValueMatch::Contains)
        }
    }

    #[test]
    fn run_goes_column_by_column() {
        let texts = Arc::new(Mutex::new(Vec::new()));
        let mut s = Rows(texts.clone());
        let r = ready(run(&mut s, &fake(vec![]), &two_columns(3))).unwrap();
        let texts = texts.lock().unwrap();
        assert_eq!(texts.len(), 2);
        assert!(texts[0].starts_with("browse t 3 | "), "{}", texts[0]);
        assert!(texts[1].starts_with("browse t 2 | "), "{}", texts[1]);
        let cols: Vec<&str> = r.hits.iter().map(|h| h.column.as_str()).collect();
        assert_eq!(cols, ["name", "city"]);
        assert!(r.hits.iter().all(|h| h.value == "Ana" && h.whole));
        assert_eq!(r.scanned, 2);
        // At the limit, the next column isn't asked for.
        let texts = Arc::new(Mutex::new(Vec::new()));
        let r = ready(run(
            &mut Rows(texts.clone()),
            &fake(vec![]),
            &two_columns(1),
        ))
        .unwrap();
        assert_eq!(texts.lock().unwrap().len(), 1);
        assert_eq!(r.hits.len(), 1);
        assert!(r.truncated);
    }

    #[test]
    fn refused_columns_are_skipped_and_all_refused_is_unsupported() {
        let texts = Arc::new(Mutex::new(Vec::new()));
        let r = ready(run(
            &mut Rows(texts.clone()),
            &fake(vec!["city"]),
            &two_columns(10),
        ))
        .unwrap();
        assert_eq!(texts.lock().unwrap().len(), 1);
        assert!(texts.lock().unwrap()[0].contains("\"column\":\"name\""));
        assert_eq!(r.hits.len(), 1);
        let e = ready(run(
            &mut Rows(Arc::default()),
            &fake(vec!["name", "city"]),
            &two_columns(10),
        ))
        .unwrap_err();
        assert!(
            matches!(&e, Error::Unsupported(m) if m == "no en name"),
            "{e:?}"
        );
    }

    /// Answers every query with `rows` under `columns`; a query on a column
    /// in `failing` errors as the server would.
    /// An error a fake query ends with.
    type MakeError = fn() -> Error;

    struct Answer {
        columns: Vec<&'static str>,
        rows: Vec<Vec<serde_json::Value>>,
        failing: Vec<&'static str>,
        /// A query on this column ends with this error (a cancel, a lost
        /// connection), and the calls after it are recorded.
        abort: Option<(&'static str, MakeError)>,
        calls: usize,
    }

    #[async_trait]
    impl Session for Answer {
        async fn server_version(&mut self) -> Result<String> {
            Ok(String::new())
        }
        async fn list_databases(&mut self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn columns(&mut self, _: &ObjectRef) -> Result<Vec<ColumnInfo>> {
            Ok(vec![])
        }
        async fn definition(&mut self, _: &ObjectRef) -> Result<Option<String>> {
            Ok(None)
        }
        fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
            format!("browse {} {limit}", obj.name)
        }
        async fn execute(&mut self, text: &str, _: usize, out: &mut QueryOutcome) -> Result<()> {
            self.calls += 1;
            if let Some((c, e)) = self.abort {
                if text.contains(&format!("\"column\":\"{c}\"")) {
                    return Err(e());
                }
            }
            if let Some(c) = self
                .failing
                .iter()
                .find(|c| text.contains(&format!("\"column\":\"{c}\"")))
            {
                if *c == "city" {
                    return Err(Error::Query(format!("type error on {c}")));
                }
                out.error = Some(format!("type error on {c}"));
                return Ok(());
            }
            out.results.push(StatementResult {
                columns: self
                    .columns
                    .iter()
                    .map(|c| ResultColumn::new(*c, ""))
                    .collect(),
                rows: self.rows.clone(),
                ..Default::default()
            });
            Ok(())
        }
    }

    #[test]
    fn an_error_on_one_column_skips_only_that_column() {
        let mut s = Answer {
            columns: vec!["name", "city"],
            rows: vec![vec![json!("Ana"), json!("x")]],
            failing: vec!["city"],
            abort: None,
            calls: 0,
        };
        let r = ready(run(&mut s, &fake(vec![]), &two_columns(10))).unwrap();
        let cols: Vec<&str> = r.hits.iter().map(|h| h.column.as_str()).collect();
        assert_eq!(cols, ["name"]);
        // An error in the outcome, not the call, too.
        s.failing = vec!["name"];
        let r = ready(run(&mut s, &fake(vec![]), &two_columns(10))).unwrap();
        assert!(r.hits.is_empty());
        // Every column failing: the table's error.
        s.failing = vec!["name", "city"];
        let e = ready(run(&mut s, &fake(vec![]), &two_columns(10))).unwrap_err();
        assert!(
            matches!(&e, Error::Query(m) if m == "type error on name"),
            "{e:?}"
        );
    }

    #[test]
    fn a_cancel_or_a_lost_connection_ends_the_table() {
        // Not a column's problem: the next column isn't asked for.
        let aborts: [(MakeError, &str); 3] = [
            (|| Error::Cancelled, "cancelado"),
            (
                || Error::Connect("se perdió la conexión".into()),
                "se perdió la conexión",
            ),
            (
                || Error::State("la sesión se cerró".into()),
                "la sesión se cerró",
            ),
        ];
        for (e, says) in aborts {
            let mut s = Answer {
                columns: vec!["name", "city"],
                rows: vec![vec![json!("Ana"), json!("Ana")]],
                failing: vec![],
                abort: Some(("name", e)),
                calls: 0,
            };
            let got = ready(run(&mut s, &fake(vec![]), &two_columns(10))).unwrap_err();
            assert_eq!(got.to_string(), says);
            assert_eq!(s.calls, 1, "{says}");
        }
    }

    #[test]
    fn hits_are_checked_again_whatever_the_case() {
        // The server's filter over-matched ("Anabel" for exact "Ana", a tab
        // it didn't escape…): only the cells that hold the value are hits.
        let mut s = Answer {
            columns: vec!["name", "city"],
            rows: vec![
                vec![json!("Anabel"), json!("x")],
                vec![json!("ANA"), json!("x")],
            ],
            failing: vec![],
            abort: None,
            calls: 0,
        };
        let exact = ValueSearch {
            mode: ValueMatch::Exact,
            columns: vec![col("name", ValueKind::Text)],
            ..two_columns(10)
        };
        let r = ready(run(&mut s, &fake(vec![]), &exact)).unwrap();
        let values: Vec<&str> = r.hits.iter().map(|h| h.value.as_str()).collect();
        assert_eq!(values, ["ANA"]);
        // UUIDs too.
        s.rows = vec![vec![
            json!("550e8400-e29b-41d4-a716-446655440000"),
            json!("x"),
        ]];
        let uuid = ValueSearch {
            value: "550e8400-e29b-41d4-a716-44665544000f".into(),
            mode: ValueMatch::Exact,
            columns: vec![col("name", ValueKind::Uuid)],
            ..two_columns(10)
        };
        assert!(ready(run(&mut s, &fake(vec![]), &uuid))
            .unwrap()
            .hits
            .is_empty());
    }

    #[test]
    fn a_property_is_read_inside_the_node() {
        // Neo4j, Memgraph and Neptune return the node as one cell.
        let node = json!({
            "~id": "4:x:7",
            "~entityType": "node",
            "~labels": ["Person"],
            "~properties": {"name": "Ana Paula", "city": "Rosario"}
        });
        let mut s = Answer {
            columns: vec!["n"],
            rows: vec![vec![node]],
            failing: vec![],
            abort: None,
            calls: 0,
        };
        for (value, mode) in [
            ("Ana Paula", ValueMatch::Exact),
            ("Ana", ValueMatch::StartsWith),
        ] {
            let search = ValueSearch {
                value: value.into(),
                mode,
                case_sensitive: true,
                columns: vec![col("name", ValueKind::Text)],
                ..two_columns(10)
            };
            let r = ready(run(&mut s, &fake(vec![]), &search)).unwrap();
            assert_eq!(r.hits.len(), 1, "{value} {mode:?}");
            assert_eq!(r.hits[0].value, "Ana Paula");
            assert!(r.hits[0].whole);
        }
    }

    #[test]
    fn case_sensitive_hits_are_checked_again() {
        let s = ValueSearch {
            case_sensitive: true,
            ..two_columns(10)
        };
        let s = ValueSearch {
            value: "ana".into(),
            ..s
        };
        // The fake answers "Ana": the server's filter ignored case.
        let r = ready(run(&mut Rows(Arc::default()), &fake(vec![]), &s)).unwrap();
        assert!(r.hits.is_empty());
    }
}
