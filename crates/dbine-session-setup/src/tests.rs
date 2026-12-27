//! The rules without a driver: what Bastion relies on. The app's tests
//! (src-tauri/src/on_connect/text_tests.rs) run the same rules through
//! every real driver.

use super::*;
use dbine_driver::params::{literal, ParamValue};

fn pg() -> ScriptDialect {
    ScriptDialect::postgres().statements()
}

fn tsql() -> ScriptDialect {
    ScriptDialect::tsql().statements()
}

/// How PostgreSQL writes a text literal.
fn pg_lit(v: &str) -> Result<String, String> {
    literal(
        Language::Sql,
        "postgres",
        "postgres",
        &ParamValue::Text(v.into()),
    )
    .map_err(|e| e.to_string())
}

fn expand_all(
    text: &str,
    d: &ScriptDialect,
    values: &[(&str, &str)],
) -> Result<Vec<String>, String> {
    let all = placeholders(text, d)?;
    let units = units(split_sql(text, d))?;
    let get = |n: &str| values.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
    units.iter().map(|u| expand(u, &all, get, pg_lit)).collect()
}

#[test]
fn a_value_is_one_literal_and_cannot_add_a_statement() {
    let out = expand_all(
        "SET application_name = ${APP}; SET search_path = ${raw:SCHEMA}",
        &pg(),
        &[("APP", "x'; DROP TABLE t; --"), ("SCHEMA", "sales")],
    )
    .unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], "SET application_name = 'x''; DROP TABLE t; --'");
    assert_eq!(out[1], "SET search_path = sales");
}

#[test]
fn a_raw_value_takes_only_plain_names() {
    let e = expand_all("SET search_path = ${raw:S}", &pg(), &[("S", "a; drop")]).unwrap_err();
    assert!(e.contains("${raw:S}"), "{e}");
}

#[test]
fn a_missing_value_or_a_nul_is_refused() {
    let e = expand_all("SET a = ${A}", &pg(), &[]).unwrap_err();
    assert!(e.contains("${A} no tiene valor"), "{e}");
    let e = expand_all("SET a = ${A}", &pg(), &[("A", "x\0y")]).unwrap_err();
    assert!(e.contains("carácter nulo"), "{e}");
}

#[test]
fn placeholders_in_quotes_are_refused_and_in_comments_left_alone() {
    assert!(placeholders("SET a = '${A}'", &pg()).is_err());
    assert_eq!(placeholders("-- ${A}\nSET b = 1", &pg()).unwrap(), vec![]);
    assert_eq!(
        used_names("SET a = ${A}; SET b = ${B}, c = ${A}", &pg()).unwrap(),
        vec!["A".to_string(), "B".to_string()]
    );
}

#[test]
fn an_error_shows_the_variable_never_the_value() {
    let msg = "syntax error at or near 'hunter22''x' in SET a = 'hunter22''x'";
    let out = redact(msg, &[("PW", "hunter22'x")], |v| pg_lit(v).ok());
    assert!(!out.contains("hunter22"), "{out}");
    assert!(out.contains("${PW}"), "{out}");
}

#[test]
fn a_t_sql_batch_splits_statement_by_statement() {
    let u = units(split_sql(
        "SET LANGUAGE us_english\nSET DATEFORMAT ymd",
        &tsql(),
    ))
    .unwrap();
    assert_eq!(u.len(), 1, "a T-SQL batch without `;` is one statement");
    let u = units(split_sql(
        "SET LANGUAGE us_english; SET DATEFORMAT ymd;",
        &tsql(),
    ))
    .unwrap();
    assert_eq!(u.iter().map(|u| u.number).collect::<Vec<_>>(), vec![1, 2]);
}

#[test]
fn read_only_takes_session_statements_only() {
    let d = pg();
    assert_eq!(
        read_only_refusal("postgres", &d, "SET search_path = sales"),
        None
    );
    assert_eq!(
        read_only_refusal("postgres", &d, "SET statement_timeout = '5s'"),
        None
    );
    assert!(read_only_refusal("postgres", &d, "SET default_transaction_read_only = off").is_some());
    assert!(read_only_refusal(
        "postgres",
        &d,
        "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE"
    )
    .is_some());
    assert!(read_only_refusal("postgres", &d, "DELETE FROM t").is_some());
    assert!(read_only_refusal("postgres", &d, "SET a = 1; DROP TABLE t").is_some());
    let t = tsql();
    assert!(read_only_refusal("sqlserver", &t, "SET LANGUAGE us_english EXEC sp_x").is_some());
    // SQLite attaches read-only like its main file; DuckDB needs READ_ONLY.
    let g = ScriptDialect::generic().statements();
    assert_eq!(read_only_refusal("sqlite", &g, "ATTACH 'x.db' AS x"), None);
    assert!(read_only_refusal("duckdb", &g, "ATTACH 'x.db' AS x").is_some());
    assert_eq!(
        read_only_refusal("duckdb", &g, "ATTACH 'x.db' AS x (READ_ONLY)"),
        None
    );
}

#[test]
fn landing_statements_are_told_apart() {
    let d = pg();
    assert!(is_landing(Language::Sql, &d, "USE shop"));
    assert!(!is_landing(Language::Sql, &d, "USE ROLE analyst"));
    assert!(is_landing(Language::Redis, &d, "SELECT 2"));
    assert!(is_landing(Language::Cypher, &d, ":use movies"));
    assert!(is_landing(Language::Json, &d, "use shop"));
    assert!(!is_landing(Language::Sql, &d, "SET a = 1"));
}

#[test]
fn engines_without_a_session_have_no_setup() {
    assert!(supported("postgres"));
    assert!(supported("sqlserver"));
    assert!(!supported("dynamodb"));
    assert!(!supported("kdb"));
}

#[test]
fn a_failure_leads_with_its_cause() {
    let m = failure(2, "SET a = ${A}", "connection refused to 'http://db:5432/'");
    assert!(
        m.starts_with("No responde el servidor db:5432 (sentencia 2, SET)"),
        "{m}"
    );
}
