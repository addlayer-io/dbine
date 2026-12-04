//! The function catalog for the editor's completion (#97): `SHOW
//! FUNCTIONS`, one statement, which lists the built-ins and the user's
//! functions in the current schema (`catalog.schema.name`) by name only.
//! Kinds and arguments come from the static catalog of Databricks'
//! documentation; `DESCRIBE FUNCTION` would cost one statement per
//! function. A name the static catalog lacks is offered as a scalar
//! function. If `SHOW FUNCTIONS` fails, the static catalog alone. The
//! current schema's procedures come from the catalog's
//! `information_schema.routines`, one more statement.
//!
//! A routine's parameters: the catalog's `information_schema.parameters`
//! with the routine's result type from `routines`, one statement.

use crate::DatabricksSession;
use dbine_driver::functions::{
    parse_catalog, signatures_from_rows, FunctionInfo, FunctionKind, ParamMode, ParamRow,
    RoutineSignature,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{ObjectRef, Result};
use serde_json::Value as Json;
use std::collections::{HashMap, HashSet};

/// Databricks SQL's built-ins, from its documentation (signatures and
/// categories).
const DATABRICKS: &str = include_str!("functions/databricks.txt");

/// Operators `SHOW FUNCTIONS` lists by keyword: not called as `name(…)`.
const KEYWORDS: &[&str] = &[
    "and", "or", "not", "case", "when", "between", "in", "is", "like", "ilike", "rlike", "regexp",
];

impl DatabricksSession {
    pub(crate) async fn function_list(&mut self) -> Result<Vec<FunctionInfo>> {
        let fixed = parse_catalog(DATABRICKS, None);
        let mut list = match self.run("SHOW FUNCTIONS", 100_000, None).await {
            Ok(st) => {
                let names: Vec<String> = st
                    .rows
                    .iter()
                    .filter_map(|r| r.first())
                    .map(|v| match v {
                        Json::String(s) => s.clone(),
                        v => v.to_string(),
                    })
                    .collect();
                from_names(&names, &fixed)
            }
            Err(e) => {
                tracing::debug!("databricks: SHOW FUNCTIONS failed: {e}");
                Vec::new()
            }
        };
        if list.is_empty() {
            list = fixed;
        }
        if let Some(catalog) = self.catalog.clone() {
            let schema = self.schema.clone().unwrap_or_else(|| "default".into());
            match self
                .text_rows(&procedures_query(&catalog), &[&schema])
                .await
            {
                Ok(rows) => list.extend(procedures(&catalog, &rows)),
                Err(e) => tracing::debug!("databricks: procedures not read: {e}"),
            }
        }
        Ok(list)
    }

    /// The parameters of `routine`, as its catalog entry names it (`schema`
    /// `catalog.schema`, or a schema of the current catalog).
    pub(crate) async fn routine_parameters_impl(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<RoutineSignature>> {
        let (catalog, schema) = match routine.schema().map(|s| s.split_once('.')) {
            Some(Some((c, s))) => (c.to_string(), s.to_string()),
            Some(None) => (
                self.catalog()?.to_string(),
                routine.schema().unwrap_or_default().to_string(),
            ),
            None => (
                self.catalog()?.to_string(),
                self.schema.clone().unwrap_or_else(|| "default".into()),
            ),
        };
        let rows = self
            .text_rows(&parameters_query(&catalog), &[&schema, &routine.name])
            .await?;
        Ok(parameters_from_rows(&rows))
    }
}

/// The procedures of schema `:p0` in `catalog`: schema and name.
fn procedures_query(catalog: &str) -> String {
    format!(
        "SELECT routine_schema, routine_name FROM {}.information_schema.routines \
         WHERE routine_type = 'PROCEDURE' AND routine_schema = :p0",
        quote_ident(Quote::Backtick, catalog)
    )
}

/// [`procedures_query`]'s rows as entries, with `catalog.schema` as their
/// schema (as `SHOW FUNCTIONS` names the user's functions).
fn procedures(catalog: &str, rows: &[Vec<Option<String>>]) -> Vec<FunctionInfo> {
    rows.iter()
        .filter_map(|r| {
            let schema = r.first().cloned().flatten()?;
            let name = r.get(1).cloned().flatten().filter(|n| !n.is_empty())?;
            Some(
                FunctionInfo::new(name, FunctionKind::Procedure)
                    .schema(format!("{catalog}.{schema}")),
            )
        })
        .collect()
}

/// One routine's parameters (schema `:p0`, name `:p1`) in `catalog`: the
/// specific name, the ordinal, name, type, mode and default of each, and
/// the routine's result type; a routine without parameters gives one row
/// with none.
fn parameters_query(catalog: &str) -> String {
    let cat = quote_ident(Quote::Backtick, catalog);
    format!(
        "SELECT r.specific_name, p.ordinal_position, p.parameter_name, p.data_type, \
                p.parameter_mode, p.parameter_default, r.data_type \
         FROM {cat}.information_schema.routines r \
         LEFT JOIN {cat}.information_schema.parameters p \
           ON p.specific_schema = r.specific_schema AND p.specific_name = r.specific_name \
         WHERE r.routine_schema = :p0 AND r.routine_name = :p1 \
         ORDER BY r.specific_name, p.ordinal_position"
    )
}

/// [`parameters_query`]'s rows as one signature per routine: parameters in
/// ordinal order (numbered from 1 whatever base the view counts from), a
/// default makes one optional, the routine's type is the result.
pub(crate) fn parameters_from_rows(rows: &[Vec<Option<String>>]) -> Vec<RoutineSignature> {
    let cell = |r: &Vec<Option<String>>, i: usize| r.get(i).cloned().flatten();
    let mut out: Vec<ParamRow> = Vec::new();
    let texts: Vec<[String; 6]> = rows
        .iter()
        .map(|r| [0, 2, 3, 4, 5, 6].map(|i| cell(r, i).unwrap_or_default()))
        .collect();
    let mut seen: Vec<&str> = Vec::new();
    let mut next = 0;
    for (r, t) in rows.iter().zip(&texts) {
        if !seen.contains(&t[0].as_str()) {
            seen.push(&t[0]);
            next = 0;
            out.push(ParamRow {
                overload: &t[0],
                position: Some(0),
                name: "",
                data_type: &t[5],
                mode: ParamMode::In,
                has_default: false,
            });
        }
        let position = cell(r, 1).map(|_| {
            next += 1;
            next
        });
        out.push(ParamRow {
            overload: &t[0],
            position,
            name: &t[1],
            data_type: &t[2],
            mode: ParamMode::from_sql(&t[3]),
            has_default: cell(r, 5).is_some(),
        });
    }
    signatures_from_rows(out)
}

/// `SHOW FUNCTIONS`' names as catalog entries: a built-in takes its
/// overloads from `fixed`; a qualified name is the user's, with its
/// `catalog.schema` (`system.builtin` is the built-ins' own).
pub(crate) fn from_names(names: &[String], fixed: &[FunctionInfo]) -> Vec<FunctionInfo> {
    let mut by_name: HashMap<String, Vec<&FunctionInfo>> = HashMap::new();
    for f in fixed {
        by_name
            .entry(f.name.to_ascii_lowercase())
            .or_default()
            .push(f);
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for full in names {
        let (schema, name) = match full.rsplit_once('.') {
            Some((s, n)) if !s.eq_ignore_ascii_case("system.builtin") => (s, n),
            Some((_, n)) => ("", n),
            None => ("", full.as_str()),
        };
        let identifier = name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let low = name.to_ascii_lowercase();
        if !identifier || KEYWORDS.contains(&low.as_str()) {
            continue;
        }
        if !seen.insert((schema.to_string(), low.clone())) {
            continue;
        }
        match by_name.get(&low).filter(|_| schema.is_empty()) {
            Some(known) => out.extend(known.iter().map(|f| (*f).clone())),
            None => out.push(FunctionInfo::new(name, FunctionKind::Scalar).schema(schema)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_static_catalog_parses() {
        let mut n = 0;
        for line in DATABRICKS.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            n += 1;
            assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
        }
        assert!(n > 400, "{n}");
        let list = parse_catalog(DATABRICKS, None);
        let kind = |name: &str| list.iter().find(|f| f.name == name).map(|f| f.kind);
        assert_eq!(kind("approx_count_distinct"), Some(FunctionKind::Aggregate));
        assert_eq!(kind("row_number"), Some(FunctionKind::Window));
        assert_eq!(kind("read_files"), Some(FunctionKind::Table));
        assert_eq!(kind("abs"), Some(FunctionKind::Scalar));
        assert_eq!(kind("approx_distinct"), None);
        let kinds = |name: &str| {
            list.iter()
                .filter(|f| f.name == name)
                .map(|f| f.kind)
                .collect::<Vec<_>>()
        };
        // Generators go in the select list and in FROM.
        for g in [
            "explode",
            "posexplode_outer",
            "inline",
            "json_tuple",
            "stack",
        ] {
            assert_eq!(kinds(g), [FunctionKind::Scalar, FunctionKind::Table], "{g}");
        }
        // Table-valued only.
        for t in ["variant_explode", "table_changes", "range", "vector_search"] {
            assert!(kinds(t).iter().all(|k| *k == FunctionKind::Table), "{t}");
        }
        assert_eq!(kinds("vector_search").len(), 2);
    }

    #[test]
    fn server_names_map_into_entries() {
        let fixed = parse_catalog(DATABRICKS, None);
        let names: Vec<String> = [
            "!",
            "%",
            "abs",
            "approx_count_distinct",
            "and",
            "range",
            "h3_newfuture",
            "system.builtin.lower",
            "main.sales.twice",
            "main.sales.twice",
            "my_temp_fn",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let list = from_names(&names, &fixed);
        let find = |n: &str| list.iter().filter(|f| f.name == n).collect::<Vec<_>>();
        assert_eq!(find("abs")[0].args, "(expr)");
        assert_eq!(
            find("approx_count_distinct")[0].kind,
            FunctionKind::Aggregate
        );
        assert_eq!(find("range").len(), 2);
        assert!(find("range").iter().all(|f| f.kind == FunctionKind::Table));
        assert_eq!(find("h3_newfuture")[0].kind, FunctionKind::Scalar);
        assert!(find("lower")[0].schema.is_empty());
        assert_eq!(find("twice").len(), 1);
        assert_eq!(find("twice")[0].schema, "main.sales");
        assert!(find("my_temp_fn")[0].schema.is_empty());
        assert!(find("and").is_empty() && find("!").is_empty() && find("%").is_empty());
    }

    #[test]
    fn databricks_parameters_map() {
        let row = |cells: [Option<&str>; 7]| cells.map(|c| c.map(str::to_string)).to_vec();
        let rows = vec![
            row([
                Some("f"),
                Some("0"),
                Some("a"),
                Some("INT"),
                Some("IN"),
                None,
                Some("INT"),
            ]),
            row([
                Some("f"),
                Some("1"),
                Some("b"),
                Some("STRING"),
                Some("IN"),
                Some("'x'"),
                Some("INT"),
            ]),
            row([Some("g"), None, None, None, None, None, Some("STRING")]),
        ];
        let s = parameters_from_rows(&rows);
        assert_eq!(s.len(), 2);
        assert_eq!(
            s[0].params
                .iter()
                .map(|p| (p.name.as_str(), p.data_type.as_str(), p.mode, p.has_default))
                .collect::<Vec<_>>(),
            [
                ("a", "INT", ParamMode::In, false),
                ("b", "STRING", ParamMode::In, true)
            ]
        );
        assert_eq!(s[0].returns, "INT");
        assert_eq!(
            s[1],
            RoutineSignature {
                params: vec![],
                returns: "STRING".into()
            }
        );
        let q = parameters_query("main");
        assert!(
            q.contains("`main`.information_schema.parameters") && q.contains(":p1"),
            "{q}"
        );
    }

    #[test]
    fn databricks_procedures_are_procedure() {
        let rows = vec![vec![Some("ventas".to_string()), Some("cerrar".to_string())]];
        let p = procedures("main", &rows);
        assert_eq!(p[0].kind, FunctionKind::Procedure);
        assert_eq!(p[0].schema, "main.ventas");
        assert!(procedures_query("main").contains("routine_type = 'PROCEDURE'"));
    }
}
