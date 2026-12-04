//! The syntax check's false-positive guard: the project's own SQL (the
//! drivers' tests, the create templates, the built-in snippets and the
//! sample databases) gives no `syntax` finding on any grammar. A construct
//! that fails here is either left out by the gate ("only when sure") or its
//! engine leaves `ENGINES` (docs/engine-support.md, "Syntax check").

use super::syntax::{sure, Grammar, ENGINES};
use super::{lint_with, Profile};
use crate::samples;
use dbine_driver::sql::split_script;

/// The built-in SQL snippets per editor dialect hint, as plain SQL
/// (web/src/composables/syntaxCorpus.test.mjs keeps it up to date).
const SNIPPETS: &str = include_str!("syntax_corpus/snippets.json");

/// The SQL the drivers' tests send expecting success, per grammar.
fn tests_sql(g: Grammar) -> &'static str {
    match g {
        Grammar::Postgres => include_str!("syntax_corpus/postgres.sql"),
        Grammar::Redshift => include_str!("syntax_corpus/redshift.sql"),
        Grammar::MySql => include_str!("syntax_corpus/mysql.sql"),
        Grammar::MsSql => include_str!("syntax_corpus/mssql.sql"),
        Grammar::Sqlite => include_str!("syntax_corpus/sqlite.sql"),
        Grammar::Snowflake => include_str!("syntax_corpus/snowflake.sql"),
        Grammar::BigQuery => include_str!("syntax_corpus/bigquery.sql"),
        Grammar::ClickHouse => include_str!("syntax_corpus/clickhouse.sql"),
        Grammar::DuckDb => include_str!("syntax_corpus/duckdb.sql"),
        Grammar::Hive => include_str!("syntax_corpus/hive.sql"),
        Grammar::Databricks => include_str!("syntax_corpus/databricks.sql"),
        Grammar::Spark => include_str!("syntax_corpus/spark.sql"),
        Grammar::Oracle => include_str!("syntax_corpus/oracle.sql"),
        Grammar::Teradata => include_str!("syntax_corpus/teradata.sql"),
    }
}

fn engines(g: Grammar) -> Vec<&'static str> {
    ENGINES
        .iter()
        .filter(|(_, x)| *x == g)
        .map(|(id, _)| *id)
        .collect()
}

fn texts() -> samples::Texts {
    serde_json::from_value(serde_json::json!({
        "folder": "Bases de prueba",
        "tienda": "tienda",
        "analitica": "analitica",
        "archivos": "archivos",
        "tour_file": "recorrido",
        "tour": {
            "intro": "", "differences": "", "only_in_analitica": "solo en Analítica", "targets": "",
        },
    }))
    .unwrap()
}

/// The tour's SQL cells whose target is one of `targets` (a connection
/// name, or "results" for DataFrame SQL).
fn tour_cells(targets: &[&str]) -> Vec<(String, String)> {
    let nb = serde_json::to_value(samples::tour(&texts())).unwrap();
    nb["cells"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["kind"] == "sql")
        .filter(|c| {
            let t = &c["target"];
            targets
                .iter()
                .any(|w| t["connection"] == *w || (*w == "results" && t["results"] == true))
        })
        .map(|c| {
            (
                format!("tour {}", c["name"].as_str().unwrap_or("")),
                c["source"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// Every source of `g`: (label, engine id, text).
fn corpus(g: Grammar) -> Vec<(String, &'static str, String)> {
    let engines = engines(g);
    let mut out = vec![(
        format!("syntax_corpus/{}.sql", g.slug()),
        engines[0],
        tests_sql(g).to_string(),
    )];
    let snippets: serde_json::Value = serde_json::from_str(SNIPPETS).unwrap();
    let mut hints = Vec::new();
    for id in &engines {
        let d = dbine_drivers::find(id).unwrap();
        for t in d.create_templates() {
            let text = t
                .template
                .replace("{schema}", "esquema")
                .replace("{name}", &format!("nuevo_{}", t.kind));
            out.push((format!("template {}", t.kind), *id, text));
        }
        let hint = d.info().dialect;
        if !hints.contains(&hint) {
            hints.push(hint);
            for (i, s) in snippets[hint].as_array().into_iter().flatten().enumerate() {
                out.push((
                    format!("snippet {hint} #{i}"),
                    *id,
                    s.as_str().unwrap().to_string(),
                ));
            }
        }
    }
    match g {
        Grammar::Sqlite => {
            for (i, s) in samples::tienda_sql().into_iter().enumerate() {
                out.push((format!("tienda #{i}"), "sqlite", s));
            }
            for (label, s) in tour_cells(&["tienda"]) {
                out.push((label, "sqlite", s));
            }
        }
        Grammar::DuckDb => {
            for (i, s) in samples::analitica_sql().into_iter().enumerate() {
                out.push((format!("analitica #{i}"), "duckdb", s));
            }
            out.push(("eventos".into(), "duckdb", samples::eventos_select()));
            for (label, s) in tour_cells(&["analitica", "archivos", "results"]) {
                out.push((label, "duckdb", s));
            }
        }
        _ => {}
    }
    out
}

/// Lints each source as its engine with `g`: no `syntax` finding, and at
/// least 8 units the parser was trusted with.
fn assert_clean(g: Grammar) {
    let mut bad = Vec::new();
    let mut checked = 0;
    for (label, id, text) in corpus(g) {
        let d = dbine_drivers::find(id).unwrap();
        let dialect = d.script_dialect();
        let p = Profile::of(d.info(), dialect);
        checked += split_script(&text, &dialect.statements())
            .iter()
            .filter(|u| sure(u, &dialect, g))
            .count();
        for f in lint_with(&text, p, Some(g)) {
            if f.rule != "syntax" {
                continue;
            }
            let line = text[..f.start].matches('\n').count() + 1;
            let param = |k| {
                f.params
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map_or("", |(_, v)| v.as_str())
            };
            bad.push(format!(
                "{id} {label} line {line} «{}»: {}",
                param("near"),
                param("detail")
            ));
        }
    }
    assert!(bad.is_empty(), "{:?}:\n{}", g, bad.join("\n"));
    assert!(checked >= 8, "{g:?}: only {checked} statements checked");
}

macro_rules! clean {
    ($($name:ident: $g:ident),* $(,)?) => {
        $(#[test] fn $name() { assert_clean(Grammar::$g); })*
    };
}

clean! {
    postgres_corpus_has_no_syntax_errors: Postgres,
    redshift_corpus_has_no_syntax_errors: Redshift,
    mysql_corpus_has_no_syntax_errors: MySql,
    mssql_corpus_has_no_syntax_errors: MsSql,
    sqlite_corpus_has_no_syntax_errors: Sqlite,
    snowflake_corpus_has_no_syntax_errors: Snowflake,
    bigquery_corpus_has_no_syntax_errors: BigQuery,
    clickhouse_corpus_has_no_syntax_errors: ClickHouse,
    duckdb_corpus_has_no_syntax_errors: DuckDb,
    hive_corpus_has_no_syntax_errors: Hive,
    databricks_corpus_has_no_syntax_errors: Databricks,
    spark_corpus_has_no_syntax_errors: Spark,
    oracle_corpus_has_no_syntax_errors: Oracle,
    teradata_corpus_has_no_syntax_errors: Teradata,
}

#[test]
fn every_mapped_dialect_has_its_snippets() {
    let snippets: serde_json::Value = serde_json::from_str(SNIPPETS).unwrap();
    for (id, _) in ENGINES {
        let hint = dbine_drivers::find(id).unwrap().info().dialect;
        assert!(snippets[hint].is_array(), "{id}: {hint}");
    }
}
