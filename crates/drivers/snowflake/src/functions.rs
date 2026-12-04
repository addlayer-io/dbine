//! The function catalog for the editor's completion (#97): `SHOW
//! FUNCTIONS`, which lists the built-ins and the user's functions in scope
//! (the current database's, or the account's), one row per overload with
//! its signature (`ABS(NUMBER) RETURN NUMBER`), whether it is an aggregate
//! or a table function, and the server's description. If it fails, the
//! static catalog from Snowflake's documentation (names and kinds only).
//! The current database's procedures come from `SHOW USER PROCEDURES`.
//!
//! A routine's parameters: `ARGUMENT_SIGNATURE` and `DATA_TYPE` of
//! `INFORMATION_SCHEMA.FUNCTIONS` or `PROCEDURES`, one row per overload.
//! The view doesn't mark the arguments that have a default.

use crate::{monitor, SnowflakeSession};
use dbine_driver::functions::{
    parse_catalog, FunctionInfo, FunctionKind, ParamMode, RoutineParameter, RoutineSignature,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{ObjectRef, Result};
use std::collections::HashSet;

/// Snowflake's built-ins, from its documentation's list of all functions.
const SNOWFLAKE: &str = include_str!("functions/snowflake.txt");

/// The tag on DBine's own `SHOW FUNCTIONS` (QUERY_TAG), as the monitor and
/// profiler tag theirs.
const TAG: &str = "dbine-functions";

/// Window functions, which `SHOW FUNCTIONS` doesn't mark.
const WINDOW: &[&str] = &[
    "ROW_NUMBER",
    "RANK",
    "DENSE_RANK",
    "PERCENT_RANK",
    "CUME_DIST",
    "NTILE",
    "LAG",
    "LEAD",
    "FIRST_VALUE",
    "LAST_VALUE",
    "NTH_VALUE",
    "RATIO_TO_REPORT",
    "CONDITIONAL_CHANGE_EVENT",
    "CONDITIONAL_TRUE_EVENT",
];

impl SnowflakeSession {
    pub(crate) async fn function_list(&mut self) -> Result<Vec<FunctionInfo>> {
        let mut list = match self.tagged_rows("SHOW FUNCTIONS", TAG).await {
            Ok(set) => from_show_functions(&set),
            Err(e) => {
                tracing::debug!("snowflake: SHOW FUNCTIONS failed: {e}");
                Vec::new()
            }
        };
        if list.is_empty() {
            list = built_ins();
        }
        // Without a current database it fails, and adds nothing.
        match self
            .tagged_rows("SHOW USER PROCEDURES IN DATABASE", TAG)
            .await
        {
            Ok(set) => list.extend(from_show_procedures(&set)),
            Err(e) => tracing::debug!("snowflake: SHOW USER PROCEDURES failed: {e}"),
        }
        Ok(list)
    }

    /// The parameters of `routine`, as its catalog entry names it (`schema`
    /// `DATABASE.SCHEMA`), one signature per overload.
    pub(crate) async fn routine_parameters_impl(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<RoutineSignature>> {
        let (sql, args) = routine_query(&routine.kind, routine.schema(), &routine.name);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let rows = self.text_rows(&sql, &args).await?;
        Ok(rows
            .iter()
            .map(|r| RoutineSignature {
                params: parse_argument_signature(
                    r.first().cloned().flatten().as_deref().unwrap_or(""),
                ),
                returns: r.get(1).cloned().flatten().unwrap_or_default(),
            })
            .collect())
    }
}

/// The `INFORMATION_SCHEMA` read of one routine (`kind` `procedure`: the
/// procedures', else the functions') and its `?` values. `schema` is the
/// catalog's `DATABASE.SCHEMA` (a bare schema is the current database's;
/// none, the current schema).
fn routine_query(kind: &str, schema: Option<&str>, name: &str) -> (String, Vec<String>) {
    let (view, prefix) = if kind == dbine_driver::kinds::PROCEDURE {
        ("PROCEDURES", "PROCEDURE")
    } else {
        ("FUNCTIONS", "FUNCTION")
    };
    let (database, schema) = match schema {
        Some(s) => match s.split_once('.') {
            Some((db, sc)) => (Some(db), Some(sc)),
            None => (None, Some(s)),
        },
        None => (None, None),
    };
    let from = match database {
        Some(db) => format!(
            "{}.INFORMATION_SCHEMA.{view}",
            quote_ident(Quote::Double, db)
        ),
        None => format!("INFORMATION_SCHEMA.{view}"),
    };
    let mut args = Vec::new();
    let schema_test = match schema {
        Some(sc) => {
            args.push(sc.to_string());
            "?"
        }
        None => "CURRENT_SCHEMA()",
    };
    args.push(name.to_string());
    (
        format!(
            "SELECT ARGUMENT_SIGNATURE, DATA_TYPE FROM {from} \
             WHERE {prefix}_SCHEMA = {schema_test} AND {prefix}_NAME = ? ORDER BY ARGUMENT_SIGNATURE"
        ),
        args,
    )
}

/// `INFORMATION_SCHEMA`'s `ARGUMENT_SIGNATURE` (`(A NUMBER, B VARCHAR)`)
/// as parameters: each name and the type after it, split at the commas
/// outside parentheses.
pub(crate) fn parse_argument_signature(sig: &str) -> Vec<RoutineParameter> {
    let inner = sig
        .trim()
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or("");
    let mut parts = Vec::new();
    let (mut depth, mut quoted, mut start) = (0, false, 0);
    for (i, c) in inner.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            // A quoted name may hold spaces.
            let split = match p.strip_prefix('"') {
                Some(rest) => rest.find('"').map(|e| e + 2),
                None => p.find(char::is_whitespace),
            };
            let (name, ty) = match split {
                Some(at) => (p[..at].trim(), p[at..].trim()),
                None => (p, ""),
            };
            RoutineParameter {
                name: name.to_string(),
                data_type: ty.to_string(),
                mode: ParamMode::In,
                has_default: false,
            }
        })
        .collect()
}

/// `SHOW USER PROCEDURES`' rows (lowercase column names): the current
/// database's procedures, with `database.schema` as their schema.
pub(crate) fn from_show_procedures(set: &monitor::Set) -> Vec<FunctionInfo> {
    let idx = |name: &str| set.cols.iter().position(|c| c == name);
    let cols = [
        "name",
        "schema_name",
        "catalog_name",
        "arguments",
        "description",
    ]
    .map(idx);
    let mut out = Vec::new();
    for row in &set.rows {
        let get = |i: usize| {
            cols[i]
                .and_then(|c| row.get(c))
                .cloned()
                .flatten()
                .unwrap_or_default()
        };
        let name = get(0);
        if name.is_empty() {
            continue;
        }
        let (args, returns) = signature(&name, &get(3));
        let schema = [get(2), get(1)]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(".");
        out.push(
            FunctionInfo::new(name, FunctionKind::Procedure)
                .args(args)
                .returns(returns)
                .description(get(4))
                .schema(schema),
        );
    }
    out
}

/// The static catalog, with namespaced names split into schema and name.
pub(crate) fn built_ins() -> Vec<FunctionInfo> {
    parse_catalog(SNOWFLAKE, None)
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

/// `SHOW FUNCTIONS`' rows (lowercase column names). A user's function
/// (`is_builtin` = N) gets `database.schema` as its schema.
pub(crate) fn from_show_functions(set: &monitor::Set) -> Vec<FunctionInfo> {
    let idx = |name: &str| set.cols.iter().position(|c| c == name);
    let cols = [
        "name",
        "schema_name",
        "is_builtin",
        "is_aggregate",
        "arguments",
        "description",
        "catalog_name",
        "is_table_function",
    ]
    .map(idx);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in &set.rows {
        let get = |i: usize| {
            cols[i]
                .and_then(|c| row.get(c))
                .cloned()
                .flatten()
                .unwrap_or_default()
        };
        let name = get(0);
        if name.is_empty() {
            continue;
        }
        let kind = if get(7) == "Y" {
            FunctionKind::Table
        } else if WINDOW.contains(&name.to_ascii_uppercase().as_str()) {
            FunctionKind::Window
        } else if get(3) == "Y" {
            FunctionKind::Aggregate
        } else {
            FunctionKind::Scalar
        };
        let (args, returns) = signature(&name, &get(4));
        let schema = if get(2) == "N" {
            [get(6), get(1)]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(".")
        } else {
            String::new()
        };
        if !seen.insert((name.clone(), args.clone(), schema.clone())) {
            continue;
        }
        out.push(
            FunctionInfo::new(name, kind)
                .args(args)
                .returns(returns)
                .description(get(5))
                .schema(schema),
        );
    }
    out
}

/// `ABS(NUMBER) RETURN NUMBER` → (`(NUMBER)`, `NUMBER`); `MY_TF(NUMBER)
/// RETURN TABLE (A NUMBER)` keeps `TABLE (A NUMBER)` as the result.
pub(crate) fn signature(name: &str, arguments: &str) -> (String, String) {
    let text = arguments.trim();
    let rest = text
        .get(..name.len())
        .filter(|head| head.eq_ignore_ascii_case(name))
        .map(|_| &text[name.len()..])
        .unwrap_or(text);
    let Some(open) = rest.find('(') else {
        return (String::new(), String::new());
    };
    let mut depth = 0;
    let mut close = None;
    for (i, c) in rest[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return (rest[open..].to_string(), String::new());
    };
    let args = rest[open..=close].to_string();
    let after = rest[close + 1..].trim();
    let returns = after
        .strip_prefix("RETURN ")
        .or_else(|| after.strip_prefix("RETURNS "))
        .unwrap_or("")
        .trim()
        .to_string();
    (args, returns)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(rows: Vec<[&str; 8]>) -> monitor::Set {
        monitor::Set {
            cols: [
                "created_on",
                "name",
                "schema_name",
                "is_builtin",
                "is_aggregate",
                "arguments",
                "description",
                "catalog_name",
                "is_table_function",
            ]
            .iter()
            .map(|c| c.to_string())
            .collect(),
            rows: rows
                .into_iter()
                .map(|r| {
                    std::iter::once(None)
                        .chain(r.iter().map(|c| Some(c.to_string())))
                        .collect()
                })
                .collect(),
        }
    }

    #[test]
    fn the_static_catalog_parses() {
        let mut n = 0;
        for line in SNOWFLAKE.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            n += 1;
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        assert!(n > 500, "{n}");
        let list = built_ins();
        let find = |name: &str| list.iter().find(|f| f.name == name);
        assert_eq!(
            find("APPROX_COUNT_DISTINCT").unwrap().kind,
            FunctionKind::Aggregate
        );
        assert_eq!(find("ROW_NUMBER").unwrap().kind, FunctionKind::Window);
        assert_eq!(find("FLATTEN").unwrap().kind, FunctionKind::Table);
        assert!(find("approx_distinct").is_none());
        // Rows naming several functions, and families, give each one.
        for name in [
            "SUBSTR",
            "SUBSTRING",
            "LENGTH",
            "LEN",
            "CAST",
            "TO_DATE",
            "TO_TIMESTAMP_NTZ",
            "TRY_TO_NUMBER",
            "HOUR",
            "DAYOFWEEKISO",
            "SEQ8",
            "IS_TIMESTAMP_TZ",
            "MD5",
        ] {
            assert_eq!(
                find(name).map(|f| f.kind),
                Some(FunctionKind::Scalar),
                "{name}"
            );
        }
        for name in ["STDDEV", "STDDEV_SAMP", "VARIANCE_SAMP", "ST_UNION_AGG"] {
            assert_eq!(find(name).unwrap().kind, FunctionKind::Aggregate, "{name}");
        }
        // Readers of an aggregate's state are scalar.
        for name in ["HLL_ESTIMATE", "BITMAP_COUNT", "APPROX_TOP_K_ESTIMATE"] {
            assert_eq!(find(name).unwrap().kind, FunctionKind::Scalar, "{name}");
        }
        // Namespaced: Cortex's and the data metric functions.
        let complete = find("COMPLETE").unwrap();
        assert_eq!(complete.schema, "SNOWFLAKE.CORTEX");
        assert!(list
            .iter()
            .any(|f| f.name == "NULL_COUNT" && f.schema == "SNOWFLAKE.CORE"));
        // No leftovers of the list's labels.
        assert!(list.iter().all(|f| f
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')));
    }

    #[test]
    fn server_rows_map_into_entries() {
        let list = from_show_functions(&set(vec![
            [
                "ABS",
                "",
                "Y",
                "N",
                "ABS(NUMBER) RETURN NUMBER",
                "Returns the absolute value of a numeric expression.",
                "",
                "N",
            ],
            [
                "APPROX_COUNT_DISTINCT",
                "",
                "Y",
                "Y",
                "APPROX_COUNT_DISTINCT(ANY) RETURN NUMBER",
                "",
                "",
                "N",
            ],
            [
                "ROW_NUMBER",
                "",
                "Y",
                "N",
                "ROW_NUMBER() RETURN NUMBER",
                "",
                "",
                "N",
            ],
            [
                "FLATTEN",
                "",
                "Y",
                "N",
                "FLATTEN(VARIANT) RETURN TABLE (SEQ NUMBER, VALUE VARIANT)",
                "",
                "",
                "Y",
            ],
            [
                "TWICE",
                "PUBLIC",
                "N",
                "N",
                "TWICE(NUMBER, VARCHAR DEFAULT 'x') RETURN NUMBER",
                "user-defined function",
                "SALES",
                "N",
            ],
            [
                "TWICE",
                "PUBLIC",
                "N",
                "N",
                "TWICE(NUMBER, VARCHAR DEFAULT 'x') RETURN NUMBER",
                "user-defined function",
                "SALES",
                "N",
            ],
        ]));
        assert_eq!(list.len(), 5);
        assert_eq!(list[0].args, "(NUMBER)");
        assert_eq!(list[0].returns, "NUMBER");
        assert_eq!(
            list[0].description,
            "Returns the absolute value of a numeric expression."
        );
        assert!(list[0].schema.is_empty());
        assert_eq!(list[1].kind, FunctionKind::Aggregate);
        assert_eq!(list[2].kind, FunctionKind::Window);
        assert_eq!(list[2].args, "()");
        assert_eq!(list[3].kind, FunctionKind::Table);
        assert_eq!(list[3].returns, "TABLE (SEQ NUMBER, VALUE VARIANT)");
        assert_eq!(list[4].schema, "SALES.PUBLIC");
        assert_eq!(list[4].args, "(NUMBER, VARCHAR DEFAULT 'x')");
        assert_eq!(signature("X", "nonsense"), (String::new(), String::new()));
    }

    #[test]
    fn argument_signature_parses() {
        let pairs = |sig: &str| -> Vec<(String, String)> {
            parse_argument_signature(sig)
                .into_iter()
                .map(|p| (p.name, p.data_type))
                .collect()
        };
        let t = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            pairs("(A NUMBER, B VARCHAR)"),
            [t("A", "NUMBER"), t("B", "VARCHAR")]
        );
        assert!(pairs("()").is_empty() && pairs("").is_empty());
        assert_eq!(
            pairs("(X ARRAY, Y OBJECT)"),
            [t("X", "ARRAY"), t("Y", "OBJECT")]
        );
        assert_eq!(
            pairs("(P NUMBER(38,0), \"Q r\" TIMESTAMP_NTZ(9))"),
            [t("P", "NUMBER(38,0)"), t("\"Q r\"", "TIMESTAMP_NTZ(9)")]
        );
        assert!(parse_argument_signature("(A NUMBER)")
            .iter()
            .all(|p| p.mode == ParamMode::In && !p.has_default));
    }

    #[test]
    fn user_procedures_are_procedure() {
        let mut procs = set(vec![[
            "CERRAR_MES",
            "PUBLIC",
            "N",
            "N",
            "CERRAR_MES(DATE) RETURN VARCHAR",
            "user-defined procedure",
            "SALES",
            "N",
        ]]);
        // SHOW USER PROCEDURES has no is_table_function.
        procs.cols.pop();
        for r in &mut procs.rows {
            r.pop();
        }
        let list = from_show_procedures(&procs);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].kind, FunctionKind::Procedure);
        assert_eq!(list[0].args, "(DATE)");
        assert_eq!(list[0].returns, "VARCHAR");
        assert_eq!(list[0].schema, "SALES.PUBLIC");
    }

    #[test]
    fn routine_queries_follow_the_catalog_schema() {
        let (sql, args) = routine_query("procedure", Some("SALES.PUBLIC"), "P");
        assert!(
            sql.contains("FROM \"SALES\".INFORMATION_SCHEMA.PROCEDURES")
                && sql.contains("PROCEDURE_SCHEMA = ?")
                && sql.contains("PROCEDURE_NAME = ?"),
            "{sql}"
        );
        assert_eq!(args, ["PUBLIC", "P"]);
        let (sql, args) = routine_query("function", None, "F");
        assert!(
            sql.contains("FROM INFORMATION_SCHEMA.FUNCTIONS")
                && sql.contains("FUNCTION_SCHEMA = CURRENT_SCHEMA()"),
            "{sql}"
        );
        assert_eq!(args, ["F"]);
    }
}
