//! The function catalog for the editor's completion (#97). BigQuery doesn't
//! list its built-ins, so they come from a static catalog of Google's
//! GoogleSQL documentation; the user's functions (SQL, JavaScript, table and
//! aggregate UDFs) come from the region's `INFORMATION_SCHEMA.ROUTINES`, one
//! query for every dataset of the project, with their dataset as the
//! schema; so do its procedures. Without access to the region's view, or
//! when it reads empty and no `location` was set (the `US` view of a project
//! in another region), the session's dataset's.
//!
//! A routine's parameters come from its dataset's
//! `INFORMATION_SCHEMA.PARAMETERS`, the routine bound as a query parameter.

use crate::{ddl, monitor, BigQuerySession};
use dbine_driver::functions::{
    parse_catalog, signatures_from_rows, FunctionInfo, FunctionKind, ParamMode, ParamRow,
    RoutineSignature,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{ObjectRef, Result};
use serde_json::json;

/// BigQuery's GoogleSQL built-ins, from Google's documentation (the "All
/// functions" list and each function's syntax).
const BIGQUERY: &str = include_str!("functions/bigquery.txt");

impl BigQuerySession {
    pub(crate) async fn function_list(&mut self) -> Result<Vec<FunctionInfo>> {
        let mut list = built_ins();
        let project = quote_ident(Quote::BacktickBackslash, &self.api.project);
        let region = monitor::region_qualifier(self.api.location.as_deref());
        let mut scopes = vec![format!("{project}.{region}")];
        if let Some(d) = &self.dataset {
            scopes.push(format!(
                "{project}.{}",
                quote_ident(Quote::BacktickBackslash, d)
            ));
        }
        let explicit_region = self.api.location.is_some();
        for (i, scope) in scopes.iter().enumerate() {
            let sql = format!(
                "SELECT routine_schema, routine_name, routine_type, data_type, ddl \
                 FROM {scope}.INFORMATION_SCHEMA.ROUTINES"
            );
            match self.named_rows(&sql).await {
                Ok(rows) => {
                    let found = rows.iter().filter_map(from_routine).collect::<Vec<_>>();
                    if settled(i, found.len(), explicit_region) {
                        list.extend(found);
                        break;
                    }
                }
                Err(e) => tracing::debug!("bigquery: {scope} routines unreadable: {e}"),
            }
        }
        Ok(list)
    }

    /// The parameters of `routine` from its dataset's (the session's when
    /// the entry has none) `INFORMATION_SCHEMA.PARAMETERS`; nothing without
    /// a dataset.
    pub(crate) async fn routine_parameters_impl(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<RoutineSignature>> {
        let Some(dataset) = routine
            .schema()
            .map(str::to_string)
            .or_else(|| self.dataset.clone())
        else {
            return Ok(Vec::new());
        };
        let sql = parameters_query(
            &quote_ident(Quote::BacktickBackslash, &self.api.project),
            &quote_ident(Quote::BacktickBackslash, &dataset),
        );
        let params = json!([{ "name": "name", "parameterType": { "type": "STRING" }, "parameterValue": { "value": routine.name } }]);
        Ok(from_parameters(
            &self.named_rows_with(&sql, Some(params)).await?,
        ))
    }
}

/// The parameters of the routine `@name` in `project.dataset` (both
/// quoted), the result (`is_result`) included.
fn parameters_query(project: &str, dataset: &str) -> String {
    format!(
        "SELECT specific_name, ordinal_position, parameter_name, data_type, parameter_mode, \
                is_result, parameter_default \
         FROM {project}.{dataset}.INFORMATION_SCHEMA.PARAMETERS \
         WHERE specific_name = @name ORDER BY ordinal_position"
    )
}

/// `INFORMATION_SCHEMA.PARAMETERS` rows (lowercase column names, NULLs
/// left out) as one signature per routine: the `is_result` row is the
/// result, the others the parameters by position.
pub(crate) fn from_parameters(rows: &[ddl::Row]) -> Vec<RoutineSignature> {
    fn get<'a>(r: &'a ddl::Row, k: &str) -> &'a str {
        r.get(k).map(String::as_str).unwrap_or_default()
    }
    signatures_from_rows(rows.iter().map(|r| ParamRow {
        overload: get(r, "specific_name"),
        position: if get(r, "is_result") == "YES" {
            Some(0)
        } else {
            get(r, "ordinal_position").parse().ok().filter(|p| *p > 0)
        },
        name: get(r, "parameter_name"),
        data_type: get(r, "data_type"),
        mode: ParamMode::from_sql(get(r, "parameter_mode")),
        has_default: r.contains_key("parameter_default"),
    }))
}

/// Whether the routines read from scope `i` (0: the region's view, 1: the
/// session's dataset's) are the answer. The region's view with no `location`
/// set is the `US` one: on a project whose datasets live elsewhere it reads
/// empty without failing, so an empty answer there goes on to the dataset's
/// view, whose location BigQuery infers.
pub(crate) fn settled(i: usize, found: usize, explicit_region: bool) -> bool {
    i > 0 || found > 0 || explicit_region
}

/// The static catalog, with namespaced names (`NET.HOST`, `AEAD.ENCRYPT`)
/// split into their namespace and name.
pub(crate) fn built_ins() -> Vec<FunctionInfo> {
    parse_catalog(BIGQUERY, None)
        .into_iter()
        .map(|f| match f.name.rsplit_once('.') {
            Some((ns, name)) => {
                let (ns, name) = (ns.to_string(), name.to_string());
                FunctionInfo { name, ..f }.schema(ns)
            }
            None => f,
        })
        .collect()
}

/// A row of `INFORMATION_SCHEMA.ROUTINES` (lowercase column names). The
/// arguments come from its DDL.
pub(crate) fn from_routine(r: &ddl::Row) -> Option<FunctionInfo> {
    let get = |k: &str| r.get(k).cloned().unwrap_or_default();
    let name = get("routine_name");
    let kind = match get("routine_type").as_str() {
        "FUNCTION" => FunctionKind::Scalar,
        "AGGREGATE FUNCTION" => FunctionKind::Aggregate,
        "TABLE FUNCTION" => FunctionKind::Table,
        "PROCEDURE" => FunctionKind::Procedure,
        _ => return None,
    };
    if name.is_empty() {
        return None;
    }
    let (args, returns) = if kind == FunctionKind::Procedure {
        (ddl_args_after(&get("ddl"), "PROCEDURE"), String::new())
    } else {
        (ddl_args(&get("ddl")), get("data_type"))
    };
    Some(
        FunctionInfo::new(name, kind)
            .args(args)
            .returns(returns)
            .schema(get("routine_schema")),
    )
}

/// The parameter list of `CREATE … FUNCTION <name>(<params>) …`: the first
/// balanced parentheses after the name.
pub(crate) fn ddl_args(ddl: &str) -> String {
    ddl_args_after(ddl, "FUNCTION")
}

/// The first balanced parentheses after the first `keyword` (upper case)
/// of `ddl`: a function's or a procedure's parameter list.
fn ddl_args_after(ddl: &str, keyword: &str) -> String {
    let upper = ddl.to_ascii_uppercase();
    let Some(at) = upper.find(keyword) else {
        return String::new();
    };
    let rest = &ddl[at + keyword.len()..];
    let mut in_quote = false;
    let mut start = None;
    for (i, c) in rest.char_indices() {
        match c {
            '`' => in_quote = !in_quote,
            '(' if !in_quote => {
                start = Some(i);
                break;
            }
            _ => {}
        }
    }
    let Some(start) = start else {
        return String::new();
    };
    let mut depth = 0;
    let mut quote: Option<char> = None;
    for (i, c) in rest[start..].char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '`' | '\'' | '"') => quote = Some(c),
            (None, '(' | '<') => depth += 1,
            (None, ')' | '>') => {
                depth -= 1;
                if depth == 0 {
                    return rest[start..start + i + 1].to_string();
                }
            }
            _ => {}
        }
    }
    String::new()
}

#[cfg(test)]
mod examples;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_static_catalog_parses() {
        let mut n = 0;
        for line in BIGQUERY.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            n += 1;
            let parsed = parse_catalog(line, None);
            assert_eq!(parsed.len(), 1, "unreadable: {line}");
            assert!(!parsed[0].args.is_empty(), "no arguments: {line}");
            assert!(
                !examples::is_example(&parsed[0].args),
                "an example, not a syntax form: {line}"
            );
        }
        assert!(n > 300, "{n}");
        let list = built_ins();
        let find = |name: &str| list.iter().find(|f| f.name == name);
        // Bare names only: `AI.IF` isn't `IF`.
        let kinds = |name: &str| {
            list.iter()
                .filter(|f| f.name == name && f.schema.is_empty())
                .map(|f| f.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            find("APPROX_COUNT_DISTINCT").unwrap().kind,
            FunctionKind::Aggregate
        );
        assert_eq!(find("ROW_NUMBER").unwrap().kind, FunctionKind::Window);
        assert_eq!(find("APPENDS").unwrap().kind, FunctionKind::Table);
        assert_eq!(find("HOST").unwrap().schema, "NET");
        // The vector functions.
        for name in ["COSINE_DISTANCE", "EUCLIDEAN_DISTANCE", "VECTOR_SEARCH"] {
            assert!(find(name).is_some(), "{name}");
        }
        assert_eq!(find("DISTANCE").unwrap().schema, "ML");
        assert_eq!(find("LP_NORM").unwrap().schema, "ML");
        assert!(list.iter().all(|f| !f.name.contains('.')));
        // Spanner's, not BigQuery's.
        assert!(find("PENDING_COMMIT_TIMESTAMP").is_none());
        for agg in ["ST_CENTROID_AGG", "ST_EXTENT", "ST_UNION_AGG"] {
            assert_eq!(kinds(agg), [FunctionKind::Aggregate], "{agg}");
        }
        assert_eq!(kinds("ST_CLUSTERDBSCAN"), [FunctionKind::Window]);
        assert_eq!(kinds("RANGE_BUCKET").len(), 1);
        assert_eq!(kinds("FORMAT").len(), 1);
        for name in [
            "COALESCE",
            "IF",
            "IFNULL",
            "NULLIF",
            "FLOAT64",
            "LAX_FLOAT64",
            "PATH_LENGTH",
        ] {
            assert_eq!(kinds(name), [FunctionKind::Scalar], "{name}");
        }
        assert_eq!(
            find("DATETIME").unwrap().args,
            "(year, month, day, hour, minute, second)"
        );
    }

    #[test]
    fn an_empty_default_region_falls_through_to_the_dataset() {
        // No location: the `US` view read empty goes on to the dataset.
        assert!(!settled(0, 0, false));
        assert!(settled(0, 3, false));
        // An explicit location is trusted even when empty.
        assert!(settled(0, 0, true));
        // The dataset's view is the last word.
        assert!(settled(1, 0, false));
    }

    #[test]
    fn routine_rows_map_into_entries() {
        let row = |t: &str, ddl: &str| -> ddl::Row {
            [
                ("routine_schema", "sales"),
                ("routine_name", "twice"),
                ("routine_type", t),
                ("data_type", "INT64"),
                ("ddl", ddl),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
        };
        let f = from_routine(&row(
            "FUNCTION",
            "CREATE FUNCTION `p.sales.twice`(x INT64, s STRUCT<a INT64, b STRING>)\nRETURNS INT64 AS (x * 2);",
        ))
        .unwrap();
        assert_eq!(f.kind, FunctionKind::Scalar);
        assert_eq!(f.args, "(x INT64, s STRUCT<a INT64, b STRING>)");
        assert_eq!(f.returns, "INT64");
        assert_eq!(f.schema, "sales");
        let t = from_routine(&row(
            "TABLE FUNCTION",
            "CREATE TABLE FUNCTION sales.top(n INT64) AS SELECT 1",
        ))
        .unwrap();
        assert_eq!(t.kind, FunctionKind::Table);
        assert_eq!(t.args, "(n INT64)");
        let p = from_routine(&row(
            "PROCEDURE",
            "CREATE PROCEDURE sales.p(a INT64, OUT b INT64) BEGIN SELECT 'FUNCTION(x)'; END",
        ))
        .unwrap();
        assert_eq!(p.kind, FunctionKind::Procedure);
        assert_eq!(p.args, "(a INT64, OUT b INT64)");
        assert_eq!(p.returns, "");
        assert_eq!(ddl_args("CREATE FUNCTION `a(b`.f() AS (1)"), "()");
    }

    #[test]
    fn parameters_rows_map() {
        let row = |cells: &[(&str, &str)]| -> ddl::Row {
            cells
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let rows = vec![
            row(&[
                ("specific_name", "f"),
                ("ordinal_position", "0"),
                ("is_result", "YES"),
                ("data_type", "INT64"),
            ]),
            row(&[
                ("specific_name", "f"),
                ("ordinal_position", "1"),
                ("is_result", "NO"),
                ("parameter_name", "a"),
                ("data_type", "INT64"),
                ("parameter_mode", "IN"),
            ]),
            row(&[
                ("specific_name", "p"),
                ("ordinal_position", "1"),
                ("is_result", "NO"),
                ("parameter_name", "b"),
                ("data_type", "STRING"),
                ("parameter_mode", "INOUT"),
            ]),
        ];
        let s = from_parameters(&rows);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].returns, "INT64");
        assert_eq!(s[0].params[0].name, "a");
        assert_eq!(s[0].params[0].mode, ParamMode::In);
        assert_eq!(s[1].params[0].mode, ParamMode::InOut);
        assert_eq!(s[1].returns, "");
    }

    #[test]
    fn procedure_routines_are_procedure() {
        let row: ddl::Row = [
            ("routine_schema", "ds"),
            ("routine_name", "cerrar"),
            ("routine_type", "PROCEDURE"),
            ("ddl", "CREATE PROCEDURE `p.ds.cerrar`(mes DATE)\nBEGIN END"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let p = from_routine(&row).unwrap();
        assert_eq!(
            (p.kind, p.args.as_str(), p.schema.as_str()),
            (FunctionKind::Procedure, "(mes DATE)", "ds")
        );
        let sql = parameters_query("`p`", "`ds`");
        assert!(
            sql.contains("`p`.`ds`.INFORMATION_SCHEMA.PARAMETERS"),
            "{sql}"
        );
        assert!(sql.contains("specific_name = @name"), "{sql}");
    }
}
