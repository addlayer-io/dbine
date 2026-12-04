//! The generic value search for SQL engines: one statement per table that
//! ORs a predicate per candidate column, with the engine's row limit.
//!
//! ```text
//! SELECT <values>, <key columns>, CASE WHEN <p1> THEN 1 ELSE 0 END AS dbine_m1, …
//! FROM <table>
//! WHERE <p1>
//!    OR <p2> …
//! LIMIT n
//! ```
//!
//! The value is never written as text: the pattern, a number and a date's
//! bounds are parameters, bound by the driver or written as the engine's
//! literals ([`crate::Driver::param_literal`]). LIKE's wildcards in the
//! value are escaped for the dialect, and identifiers are quoted.

use super::{date_range, hit, lower_chars, uuid_text, value_matches};
use super::{KeyPart, ValueColumn, ValueKind, ValueMatch, ValueSearch, ValueSearchReport};
use crate::aggregate::{RowLimit, SqlShape};
use crate::info::{DriverInfo, Language};
use crate::model::StatementResult;
use crate::params::{BoundPart, BoundStatement, ParamValue};
use crate::sql::{quote_ident, Quote};
use crate::{Driver, Error, QueryOutcome, Result, Session};
use serde_json::Value;

/// The engines this statement serves: plain SQL over rows
/// (`SqlShape::for_dialect` is `Some`), but Access and Manticore.
pub fn supports(info: &DriverInfo) -> bool {
    info.language == Language::Sql
        && SqlShape::for_dialect(info.dialect).is_some()
        && info.dialect != "access"
        && info.id != "manticore"
}

/// One table's statement: values, then key columns not already selected,
/// then one `CASE WHEN <p> THEN 1 ELSE 0 END AS dbine_m<i>` per candidate.
pub fn statement(dialect: &str, driver_id: &str, search: &ValueSearch) -> Result<BoundStatement> {
    build(dialect, driver_id, search).map(|(b, _)| b)
}

/// Runs it bound (`execute_bound`), else, on `Unsupported`, as
/// `literal_text(&|v| driver.param_literal(v))` with `execute`.
pub async fn run(
    session: &mut dyn Session,
    driver: &dyn Driver,
    search: &ValueSearch,
) -> Result<ValueSearchReport> {
    let info = driver.info();
    let (bound, layout) = build(info.dialect, info.id, search)?;
    let limit = search.row_limit() as usize;
    let mut out = QueryOutcome::default();
    match session.execute_bound(&bound, limit, &mut out).await {
        Err(Error::Unsupported(_)) => {
            let text = bound.literal_text(&|v| driver.param_literal(v))?;
            out = QueryOutcome::default();
            session.execute(&text, limit, &mut out).await?;
        }
        r => r?,
    }
    if let Some(e) = out.error.take() {
        return Err(Error::Query(e));
    }
    let Some(result) = out.results.iter().find(|r| !r.columns.is_empty()) else {
        return Err(Error::Query("la búsqueda no devolvió filas".into()));
    };
    Ok(read(search, &layout, result))
}

/// Where each part of the statement's rows is.
struct Layout {
    /// Which of the search's columns are searched, in order: their values
    /// are cells `0..used.len()`.
    used: Vec<usize>,
    /// Each key column and its cell.
    keys: Vec<(String, usize)>,
    /// The first match flag (one per used column).
    flags_at: usize,
}

/// How a dialect escapes LIKE's wildcards in the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Escape {
    /// `!` escapes them (` ESCAPE '!'`); T-SQL's `[` too.
    Bang { brackets: bool },
    /// `\`, the dialect's own escape (no ESCAPE clause).
    Backslash,
}

impl Escape {
    fn of(dialect: &str) -> Self {
        match dialect {
            "clickhouse" | "bigquery" | "spanner" | "hive" | "sparksql" | "phoenix" => {
                Escape::Backslash
            }
            "mssql" | "sybase" => Escape::Bang { brackets: true },
            _ => Escape::Bang { brackets: false },
        }
    }

    fn escape(self, v: &str) -> String {
        let mut out = String::with_capacity(v.len() + 4);
        for c in v.chars() {
            match self {
                Escape::Bang { brackets } => {
                    if matches!(c, '!' | '%' | '_') || (brackets && c == '[') {
                        out.push('!');
                    }
                }
                Escape::Backslash => {
                    if matches!(c, '\\' | '%' | '_') {
                        out.push('\\');
                    }
                }
            }
            out.push(c);
        }
        out
    }

    fn suffix(self) -> &'static str {
        match self {
            Escape::Bang { .. } => " ESCAPE '!'",
            Escape::Backslash => "",
        }
    }
}

/// `value` as a LIKE pattern of `mode`, lowercased character by
/// character (as `LOWER(x)` folds the column) when `lower`.
fn pattern(esc: Escape, value: &str, mode: ValueMatch, lower: bool) -> String {
    let v = if lower {
        lower_chars(value)
    } else {
        value.to_string()
    };
    let v = esc.escape(&v);
    match mode.effective() {
        ValueMatch::Exact => v,
        ValueMatch::StartsWith => format!("{v}%"),
        _ => format!("%{v}%"),
    }
}

/// The statement's values; one used twice is one parameter.
struct Values(Vec<ParamValue>);

impl Values {
    fn index(&mut self, v: ParamValue) -> usize {
        match self.0.iter().position(|x| *x == v) {
            Some(i) => i,
            None => {
                self.0.push(v);
                self.0.len() - 1
            }
        }
    }
}

/// SQL text with parameters.
#[derive(Default)]
struct Sql(Vec<BoundPart>);

impl Sql {
    fn text(&mut self, t: &str) -> &mut Self {
        match self.0.last_mut() {
            Some(BoundPart::Text(last)) => last.push_str(t),
            _ => self.0.push(BoundPart::Text(t.to_string())),
        }
        self
    }

    fn param(&mut self, i: usize) -> &mut Self {
        self.0.push(BoundPart::Param(i));
        self
    }

    fn append(&mut self, other: &Sql) -> &mut Self {
        for p in &other.0 {
            match p {
                BoundPart::Text(t) => {
                    self.text(t);
                }
                BoundPart::Param(i) => {
                    self.param(*i);
                }
            }
        }
        self
    }
}

/// A name as `dialect` quotes it: `q` is the dialect's
/// (`SqlShape::for_dialect`), [`Quote::BacktickBackslash`] where quoted
/// names read backslash escapes (ClickHouse, BigQuery, Spanner).
fn ident(dialect: &str, q: Quote, name: &str) -> String {
    let q = match q {
        Quote::Backtick => Quote::backtick_for(dialect),
        q => q,
    };
    quote_ident(q, name)
}

/// A type's name, lowercased, without its size (`char(10)` → `char`).
fn base_type(data_type: &str) -> String {
    data_type
        .split('(')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// Blank-padded types: an exact match ignores their padding.
const BLANK_PADDED: &[&str] = &[
    "char",
    "nchar",
    "character",
    "bpchar",
    "national character",
    "national char",
];

/// Columns the engine can't compare as their kind says: SQL Server's and
/// Sybase's `timestamp` is a row version (binary), Oracle's LONG can't be
/// compared or cast. Left out.
fn left_out(dialect: &str, data_type: &str) -> bool {
    let base = base_type(data_type);
    match dialect {
        "mssql" | "sybase" => base == "timestamp",
        "oracle" => base == "long",
        _ => false,
    }
}

/// A non-text column as text, to match a pattern against.
fn text_of(dialect: &str, c: &str, json: bool) -> String {
    match dialect {
        "postgres" => format!("CAST({c} AS text)"),
        "mysql" => format!("CAST({c} AS CHAR)"),
        "mssql" => format!("CAST({c} AS nvarchar(max))"),
        "sybase" => format!("CAST({c} AS varchar(255))"),
        "oracle" if json => format!("JSON_SERIALIZE({c})"),
        "oracle" => format!("TO_CHAR({c})"),
        "clickhouse" => format!("toString({c})"),
        "bigquery" | "spanner" if json => format!("TO_JSON_STRING({c})"),
        "bigquery" | "spanner" => format!("CAST({c} AS STRING)"),
        "snowflake" if json => format!("TO_JSON({c})"),
        "snowflake" => format!("CAST({c} AS VARCHAR)"),
        "trino" if json => format!("json_format({c})"),
        "trino" => format!("CAST({c} AS varchar)"),
        "databricks" | "sparksql" | "hive" if json => format!("to_json({c})"),
        "databricks" | "sparksql" | "hive" => format!("CAST({c} AS STRING)"),
        "sqlite" => format!("CAST({c} AS TEXT)"),
        "informix" => format!("CAST({c} AS LVARCHAR)"),
        _ => format!("CAST({c} AS VARCHAR(4000))"),
    }
}

/// The dialect has `ILIKE`, which folds both sides itself.
fn has_ilike(dialect: &str) -> bool {
    matches!(dialect, "postgres" | "clickhouse" | "snowflake")
}

/// `x LIKE`, or case-insensitive: `x ILIKE` where the dialect has it,
/// else `LOWER(x) LIKE` (the pattern is lowercased then).
fn like(dialect: &str, x: &str, ci: bool) -> String {
    if !ci {
        format!("{x} LIKE ")
    } else if has_ilike(dialect) {
        format!("{x} ILIKE ")
    } else {
        format!("LOWER({x}) LIKE ")
    }
}

/// A column as the predicates compare it: PostgreSQL's `money` has no
/// operators with a number, so it goes as `numeric`.
fn compared(dialect: &str, col: &str, data_type: &str) -> String {
    if dialect == "postgres" && base_type(data_type) == "money" {
        format!("CAST({col} AS numeric)")
    } else {
        col.to_string()
    }
}

/// The predicate that finds the value in column `c`; `None`: the value
/// can't be in it (a number column for a value that isn't one…).
fn predicate(
    dialect: &str,
    q: Quote,
    c: &ValueColumn,
    search: &ValueSearch,
    values: &mut Values,
) -> Option<Sql> {
    let esc = Escape::of(dialect);
    let mode = search.mode.effective();
    let ci = !search.case_sensitive;
    let col = ident(dialect, q, &c.name);
    // The pattern of `value` in `mode`, matched against `x`: lowercased
    // only where `LOWER(x)` folds the column.
    let like_pattern =
        |x: &str, ci_here: bool, value: &str, mode: ValueMatch, values: &mut Values| {
            let pat = pattern(esc, value, mode, ci_here && !has_ilike(dialect));
            let i = values.index(ParamValue::Text(pat));
            let mut p = Sql::default();
            p.text(&like(dialect, x, ci_here))
                .param(i)
                .text(esc.suffix());
            p
        };
    Some(match c.kind {
        ValueKind::Text | ValueKind::Other => {
            let base = base_type(&c.data_type);
            let x = if mode == ValueMatch::Exact && BLANK_PADDED.contains(&base.as_str()) {
                format!("RTRIM({col})")
            } else if dialect == "mssql" && matches!(base.as_str(), "text" | "ntext") {
                format!("CAST({col} AS nvarchar(max))")
            } else {
                col
            };
            // Sybase refuses LOWER on text and unitext.
            let ci_here =
                ci && !(dialect == "sybase" && matches!(base.as_str(), "text" | "unitext"));
            like_pattern(&x, ci_here, &search.value, mode, values)
        }
        // A UUID's hex digits mean the same in either case.
        ValueKind::Uuid => like_pattern(
            &text_of(dialect, &col, false),
            true,
            &uuid_text(&search.value),
            mode,
            values,
        ),
        ValueKind::Json => like_pattern(
            &text_of(dialect, &col, true),
            ci,
            &search.value,
            ValueMatch::Contains,
            values,
        ),
        ValueKind::Number if mode == ValueMatch::Exact => {
            let i = values.index(ParamValue::number(&search.value)?);
            let mut p = Sql::default();
            p.text(&format!("{} = ", compared(dialect, &col, &c.data_type)))
                .param(i);
            p
        }
        ValueKind::Number => like_pattern(
            &text_of(dialect, &compared(dialect, &col, &c.data_type), false),
            false,
            &search.value,
            mode,
            values,
        ),
        ValueKind::Date => {
            let (lo, hi) = date_range(&search.value)?;
            let (lo, hi) = (values.index(lo), values.index(hi));
            let mut p = Sql::default();
            p.text(&format!("({col} >= "))
                .param(lo)
                .text(&format!(" AND {col} < "))
                .param(hi)
                .text(")");
            p
        }
    })
}

/// The statement and where its parts land in the rows.
fn build(dialect: &str, driver_id: &str, search: &ValueSearch) -> Result<(BoundStatement, Layout)> {
    let shape = SqlShape::for_dialect(dialect)
        .filter(|_| dialect != "access")
        .ok_or_else(|| {
            Error::Unsupported(format!(
                "la búsqueda de valores no tiene SQL para el dialecto «{dialect}»"
            ))
        })?;
    let table = search
        .table
        .as_ref()
        .ok_or_else(|| Error::Query("falta la tabla donde buscar".into()))?;
    let q = shape.quote;
    let limit = if driver_id == "firebird" {
        RowLimit::First
    } else {
        shape.limit
    };
    let n = search.row_limit();
    let mut values = Values(Vec::new());
    let mut used = Vec::new();
    let mut preds = Vec::new();
    for (i, c) in search.columns.iter().enumerate() {
        if left_out(dialect, &c.data_type) {
            continue;
        }
        if let Some(p) = predicate(dialect, q, c, search, &mut values) {
            used.push(i);
            preds.push(p);
        }
    }
    if preds.is_empty() {
        return Err(Error::Query(
            "no hay columnas donde buscar este valor".into(),
        ));
    }

    let mut select: Vec<String> = used
        .iter()
        .map(|&i| ident(dialect, q, &search.columns[i].name))
        .collect();
    let mut keys = Vec::new();
    for k in &search.key_columns {
        match used.iter().position(|&i| search.columns[i].name == *k) {
            Some(at) => keys.push((k.clone(), at)),
            None => {
                keys.push((k.clone(), select.len()));
                select.push(ident(dialect, q, k));
            }
        }
    }
    let flags_at = select.len();

    let mut sql = Sql::default();
    sql.text("SELECT ");
    match limit {
        RowLimit::Top => {
            sql.text(&format!("TOP {n} "));
        }
        RowLimit::First => {
            sql.text(&format!("FIRST {n} "));
        }
        RowLimit::Limit | RowLimit::FetchFirst => {}
    }
    sql.text(&select.join(", "));
    for (j, p) in preds.iter().enumerate() {
        sql.text(", CASE WHEN ").append(p).text(&format!(
            " THEN 1 ELSE 0 END AS {}",
            ident(dialect, q, &format!("dbine_m{}", j + 1))
        ));
    }
    sql.text(&format!(
        "\nFROM {}\nWHERE ",
        match table.schema() {
            Some(schema) => format!(
                "{}.{}",
                ident(dialect, q, schema),
                ident(dialect, q, &table.name)
            ),
            None => ident(dialect, q, &table.name),
        }
    ));
    for (j, p) in preds.iter().enumerate() {
        if j > 0 {
            sql.text("\n   OR ");
        }
        sql.append(p);
    }
    match limit {
        RowLimit::Limit => {
            sql.text(&format!("\nLIMIT {n}"));
        }
        RowLimit::FetchFirst => {
            sql.text(&format!("\nFETCH FIRST {n} ROWS ONLY"));
        }
        RowLimit::Top | RowLimit::First => {}
    }
    Ok((
        BoundStatement {
            parts: sql.0,
            values: values.0,
        },
        Layout {
            used,
            keys,
            flags_at,
        },
    ))
}

/// A match flag: `1`, `"1"` or `true`.
fn flagged(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(Value::String(s)) => s.trim() == "1",
        Some(Value::Bool(b)) => *b,
        _ => false,
    }
}

/// The hits in the statement's rows.
fn read(search: &ValueSearch, layout: &Layout, result: &StatementResult) -> ValueSearchReport {
    let limit = search.row_limit() as usize;
    let mut report = ValueSearchReport {
        scanned: result.rows.len() as u64,
        truncated: result.truncated || result.rows.len() >= limit,
        ..Default::default()
    };
    'rows: for row in &result.rows {
        for (j, &i) in layout.used.iter().enumerate() {
            let column = &search.columns[i];
            if !flagged(row.get(layout.flags_at + j)) {
                continue;
            }
            let Some(cell) = row.get(j).filter(|c| !c.is_null()) else {
                continue;
            };
            // The server's collation may have ignored case.
            if search.case_sensitive
                && column.kind == ValueKind::Text
                && !value_matches(cell, ValueKind::Text, search)
            {
                continue;
            }
            if report.hits.len() >= limit {
                report.truncated = true;
                break 'rows;
            }
            let key = layout
                .keys
                .iter()
                .filter_map(|(name, at)| {
                    Some(KeyPart {
                        column: name.clone(),
                        value: row.get(*at)?.clone(),
                    })
                })
                .collect();
            report.hits.push(hit(column, cell, &search.value, key));
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::info::{Family, Language};
    use crate::model::{ColumnInfo, DbObject, ResultColumn, StatementResult};
    use crate::params::{self, ParamValue};
    use crate::read_only::first_write_in;
    use crate::sql::{split_script, ScriptDialect};
    use crate::value_search::{KeyPart, ValueColumn, ValueKind, ValueMatch};
    use crate::{ConnectionConfig, ObjectRef, QueryOutcome};
    use async_trait::async_trait;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    struct Fake(DriverInfo);

    #[async_trait]
    impl Driver for Fake {
        fn info(&self) -> &DriverInfo {
            &self.0
        }
        async fn connect(&self, _: &ConnectionConfig, _: Option<&str>) -> Result<Box<dyn Session>> {
            Err(Error::Unsupported("test".into()))
        }
    }

    fn info(id: &'static str, language: Language, dialect: &'static str) -> DriverInfo {
        DriverInfo {
            tls: Default::default(),
            tls_port: None,
            id,
            name: "Fake",
            family: Family::Relational,
            language,
            dialect,
            default_port: 0,
            fields: vec![],
            databases_label: "",
            has_schemas: true,
            object_kinds: vec![],
        }
    }

    #[test]
    fn supports_plain_sql_only() {
        for d in [
            "postgres",
            "mysql",
            "mssql",
            "oracle",
            "clickhouse",
            "bigquery",
            "standard",
        ] {
            assert!(supports(&info("x", Language::Sql, d)), "{d}");
        }
        for d in [
            "cosmos", "n1ql", "partiql", "ksql", "influxql", "iotdb", "orientdb", "tdengine",
            "access",
        ] {
            assert!(!supports(&info("x", Language::Sql, d)), "{d}");
        }
        assert!(!supports(&info("cassandra", Language::Cql, "")));
        assert!(!supports(&info("mongodb", Language::Json, "")));
        assert!(!supports(&info("manticore", Language::Sql, "mysql")));
    }

    fn col(name: &str, data_type: &str, kind: ValueKind) -> ValueColumn {
        ValueColumn {
            name: name.into(),
            data_type: data_type.into(),
            kind,
        }
    }

    fn table(schema: &str, name: &str) -> Option<ObjectRef> {
        Some(ObjectRef {
            kind: "table".into(),
            schema: Some(schema.into()),
            name: name.into(),
        })
    }

    fn dollars(b: &BoundStatement) -> String {
        b.render(|i| format!("${}", i + 1))
    }

    #[test]
    fn postgres_contains_statement() {
        let s = ValueSearch {
            table: table("public", "clients"),
            columns: vec![
                col("name", "varchar(80)", ValueKind::Text),
                col("qty", "integer", ValueKind::Number),
                col("doc", "jsonb", ValueKind::Json),
            ],
            key_columns: vec!["id".into()],
            value: "42".into(),
            mode: ValueMatch::Contains,
            limit: 50,
            ..Default::default()
        };
        let b = statement("postgres", "postgres", &s).unwrap();
        assert_eq!(
            dollars(&b),
            "SELECT \"name\", \"qty\", \"doc\", \"id\", CASE WHEN \"name\" ILIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS \"dbine_m1\", CASE WHEN CAST(\"qty\" AS text) LIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS \"dbine_m2\", CASE WHEN CAST(\"doc\" AS text) ILIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS \"dbine_m3\"\n\
             FROM \"public\".\"clients\"\n\
             WHERE \"name\" ILIKE $1 ESCAPE '!'\n   \
             OR CAST(\"qty\" AS text) LIKE $1 ESCAPE '!'\n   \
             OR CAST(\"doc\" AS text) ILIKE $1 ESCAPE '!'\n\
             LIMIT 50"
        );
        assert_eq!(b.values, [ParamValue::Text("%42%".into())]);
    }

    #[test]
    fn sqlserver_exact_statement() {
        let s = ValueSearch {
            table: table("dbo", "notes"),
            columns: vec![
                col("title", "nvarchar(100)", ValueKind::Text),
                col("body", "ntext", ValueKind::Text),
                col("code", "char(10)", ValueKind::Text),
                col("qty", "int", ValueKind::Number),
            ],
            value: "42".into(),
            mode: ValueMatch::Exact,
            limit: 100,
            ..Default::default()
        };
        let b = statement("mssql", "sqlserver", &s).unwrap();
        assert_eq!(
            dollars(&b),
            "SELECT TOP 100 [title], [body], [code], [qty], CASE WHEN LOWER([title]) LIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS [dbine_m1], CASE WHEN LOWER(CAST([body] AS nvarchar(max))) LIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS [dbine_m2], CASE WHEN LOWER(RTRIM([code])) LIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS [dbine_m3], CASE WHEN [qty] = $2 THEN 1 ELSE 0 END AS [dbine_m4]\n\
             FROM [dbo].[notes]\n\
             WHERE LOWER([title]) LIKE $1 ESCAPE '!'\n   \
             OR LOWER(CAST([body] AS nvarchar(max))) LIKE $1 ESCAPE '!'\n   \
             OR LOWER(RTRIM([code])) LIKE $1 ESCAPE '!'\n   \
             OR [qty] = $2"
        );
        assert_eq!(
            b.values,
            [
                ParamValue::Text("42".into()),
                ParamValue::Number("42".into())
            ]
        );
    }

    #[test]
    fn oracle_starts_with_statement() {
        let s = ValueSearch {
            table: table("HR", "EMP"),
            columns: vec![
                col("NAME", "VARCHAR2(50)", ValueKind::Text),
                col("NOTES", "CLOB", ValueKind::Text),
                col("SAL", "NUMBER(10,2)", ValueKind::Number),
            ],
            key_columns: vec!["ID".into()],
            value: "42".into(),
            mode: ValueMatch::StartsWith,
            ..Default::default()
        };
        let b = statement("oracle", "oracle", &s).unwrap();
        assert_eq!(
            dollars(&b),
            "SELECT \"NAME\", \"NOTES\", \"SAL\", \"ID\", CASE WHEN LOWER(\"NAME\") LIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS \"dbine_m1\", CASE WHEN LOWER(\"NOTES\") LIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS \"dbine_m2\", CASE WHEN TO_CHAR(\"SAL\") LIKE $1 ESCAPE '!' THEN 1 ELSE 0 END AS \"dbine_m3\"\n\
             FROM \"HR\".\"EMP\"\n\
             WHERE LOWER(\"NAME\") LIKE $1 ESCAPE '!'\n   \
             OR LOWER(\"NOTES\") LIKE $1 ESCAPE '!'\n   \
             OR TO_CHAR(\"SAL\") LIKE $1 ESCAPE '!'\n\
             FETCH FIRST 100 ROWS ONLY"
        );
        assert_eq!(b.values, [ParamValue::Text("42%".into())]);
    }

    #[test]
    fn firebird_and_informix_limit_with_first() {
        let s = ValueSearch {
            table: table("", "T"),
            columns: vec![col("A", "VARCHAR(10)", ValueKind::Text)],
            value: "x".into(),
            limit: 7,
            ..Default::default()
        };
        assert!(dollars(&statement("standard", "firebird", &s).unwrap())
            .starts_with("SELECT FIRST 7 \"A\", CASE"));
        assert!(dollars(&statement("informix", "informix", &s).unwrap())
            .starts_with("SELECT FIRST 7 \"A\", CASE"));
        assert!(dollars(&statement("standard", "duckdb", &s).unwrap()).ends_with("\nLIMIT 7"));
    }

    #[test]
    fn dates_compare_a_range() {
        let s = ValueSearch {
            table: table("dbo", "people"),
            columns: vec![col("born", "date", ValueKind::Date)],
            value: "2024-01-05".into(),
            ..Default::default()
        };
        let b = statement("mssql", "sqlserver", &s).unwrap();
        assert!(
            dollars(&b).contains("WHERE ([born] >= $1 AND [born] < $2)"),
            "{}",
            dollars(&b)
        );
        assert_eq!(
            b.values,
            [
                ParamValue::Date("2024-01-05".into()),
                ParamValue::Date("2024-01-06".into())
            ]
        );
        let text = b
            .literal_text(&|v| params::literal(Language::Sql, "mssql", "sqlserver", v))
            .unwrap();
        assert!(
            text.contains(
                "[born] >= CAST('2024-01-05' AS date) AND [born] < CAST('2024-01-06' AS date)"
            ),
            "{text}"
        );
    }

    #[test]
    fn engine_specific_columns_are_left_out() {
        // SQL Server's `timestamp` is a row version, Oracle's LONG can't be
        // compared: neither is searched.
        let s = ValueSearch {
            table: table("dbo", "t"),
            columns: vec![
                col("ts", "timestamp", ValueKind::Date),
                col("d", "datetime2", ValueKind::Date),
            ],
            value: "2024-01-05".into(),
            ..Default::default()
        };
        let text = dollars(&statement("mssql", "sqlserver", &s).unwrap());
        assert!(!text.contains("[ts]") && text.contains("[d]"), "{text}");
        let s = ValueSearch {
            columns: vec![col("L", "LONG", ValueKind::Number)],
            value: "42".into(),
            ..s
        };
        assert!(matches!(
            statement("oracle", "oracle", &s),
            Err(Error::Query(_))
        ));
        assert!(matches!(
            statement("cosmos", "cosmosdb", &s),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn uuids_ignore_case_and_dashes_absence() {
        let s = ValueSearch {
            table: table("public", "t"),
            columns: vec![
                col("name", "text", ValueKind::Text),
                col("id", "uuid", ValueKind::Uuid),
            ],
            value: "550E8400E29B41D4A716446655440000".into(),
            mode: ValueMatch::Exact,
            case_sensitive: true,
            ..Default::default()
        };
        let b = statement("postgres", "postgres", &s).unwrap();
        let text = dollars(&b);
        assert!(
            text.contains(
                "WHERE \"name\" LIKE $1 ESCAPE '!'\n   OR CAST(\"id\" AS text) ILIKE $2 ESCAPE '!'"
            ),
            "{text}"
        );
        assert_eq!(
            b.values,
            [
                ParamValue::Text("550E8400E29B41D4A716446655440000".into()),
                // ILIKE folds the case itself.
                ParamValue::Text("550E8400-E29B-41D4-A716-446655440000".into())
            ]
        );
        // Elsewhere `LOWER(x)` folds the column, so the pattern is lowercased.
        let b = statement("mysql", "mysql", &s).unwrap();
        assert_eq!(
            b.values[1],
            ParamValue::Text("550e8400-e29b-41d4-a716-446655440000".into())
        );
    }

    fn contains(dialect: &str, value: &str) -> BoundStatement {
        let s = ValueSearch {
            table: table("s", "t"),
            columns: vec![col("name", "varchar(20)", ValueKind::Text)],
            value: value.into(),
            ..Default::default()
        };
        statement(dialect, "", &s).unwrap()
    }

    #[test]
    fn case_folds_as_the_server_does() {
        // ILIKE folds both sides itself: the pattern goes as typed. A
        // pattern lowercased in DBine would end `Σ` as `ς` (Rust's final
        // sigma), which ILIKE never matches against the server's `σ`.
        assert_eq!(
            contains("postgres", "ΟΔΟΣ").values,
            [ParamValue::Text("%ΟΔΟΣ%".into())]
        );
        // LOWER(x) folds the column character by character: so does the
        // pattern.
        assert_eq!(
            contains("mysql", "ΟΔΟΣ").values,
            [ParamValue::Text("%οδοσ%".into())]
        );
        // Sybase's text columns go without LOWER: the pattern as typed, so
        // their case is the collation's.
        let s = ValueSearch {
            table: table("dbo", "t"),
            columns: vec![col("t", "text", ValueKind::Text)],
            value: "Acme".into(),
            ..Default::default()
        };
        let b = statement("sybase", "sybase", &s).unwrap();
        assert_eq!(b.values, [ParamValue::Text("%Acme%".into())]);
        assert!(dollars(&b).contains("WHERE [t] LIKE $1"), "{}", dollars(&b));
    }

    #[test]
    fn postgres_money_compares_as_numeric() {
        // `money = 42` has no operator in PostgreSQL.
        let s = |mode: ValueMatch| ValueSearch {
            table: table("public", "t"),
            columns: vec![col("m", "money", ValueKind::Number)],
            value: "42".into(),
            mode,
            ..Default::default()
        };
        let text = dollars(&statement("postgres", "postgres", &s(ValueMatch::Exact)).unwrap());
        assert!(text.contains("WHERE CAST(\"m\" AS numeric) = $1"), "{text}");
        let text = dollars(&statement("postgres", "postgres", &s(ValueMatch::Contains)).unwrap());
        assert!(
            text.contains("WHERE CAST(CAST(\"m\" AS numeric) AS text) LIKE $1"),
            "{text}"
        );
        // SQL Server compares money with a number as it is.
        let text = dollars(&statement("mssql", "sqlserver", &s(ValueMatch::Exact)).unwrap());
        assert!(text.contains("WHERE [m] = $1"), "{text}");
    }

    #[test]
    fn like_wildcards_in_the_value_are_literal() {
        assert_eq!(
            contains("postgres", "50%_Off!").values,
            [ParamValue::Text("%50!%!_Off!!%".into())]
        );
        assert_eq!(
            contains("mssql", "a[b]_").values,
            [ParamValue::Text("%a![b]!_%".into())]
        );
        assert_eq!(
            contains("sybase", "a[b]_").values,
            [ParamValue::Text("%a![b]!_%".into())]
        );
        // Only T-SQL reads `[` in a pattern.
        assert_eq!(
            contains("mysql", "a[b]").values,
            [ParamValue::Text("%a[b]%".into())]
        );
        for d in ["clickhouse", "bigquery"] {
            let b = contains(d, "50%_off\\");
            assert_eq!(
                b.values,
                [ParamValue::Text("%50\\%\\_off\\\\%".into())],
                "{d}"
            );
            assert!(!dollars(&b).contains("ESCAPE"), "{d}");
        }
    }

    /// The guard's dialect as these engines' drivers set it
    /// (`Driver::script_dialect`): strings with backslash escapes where the
    /// engine's literals use them.
    fn guard_dialect(d: &str) -> ScriptDialect {
        let base = ScriptDialect::for_hint(d);
        match d {
            // ClickHouse reads them in quoted names too.
            "clickhouse" => ScriptDialect {
                backslash_escapes: true,
                backtick_backslash: true,
                ..base
            },
            "bigquery" | "snowflake" | "databricks" | "hive" => ScriptDialect {
                backslash_escapes: true,
                ..base
            },
            _ => base,
        }
    }

    #[test]
    fn values_reach_the_sql_as_literals_of_the_engine() {
        let hostile = "x'; DROP TABLE t; --\\";
        for d in [
            "postgres",
            "mysql",
            "mssql",
            "oracle",
            "sqlite",
            "clickhouse",
            "bigquery",
            "snowflake",
            "databricks",
            "hive",
        ] {
            for mode in [
                ValueMatch::Exact,
                ValueMatch::Contains,
                ValueMatch::StartsWith,
            ] {
                let s = ValueSearch {
                    table: table("s", "t"),
                    columns: vec![
                        col("name", "varchar(20)", ValueKind::Text),
                        col("doc", "json", ValueKind::Json),
                    ],
                    value: hostile.into(),
                    mode,
                    ..Default::default()
                };
                let sql = statement(d, "", &s)
                    .unwrap()
                    .literal_text(&|v| params::literal(Language::Sql, d, "", v))
                    .unwrap();
                let dialect = guard_dialect(d);
                assert!(first_write_in(&sql, &dialect).is_none(), "{d}: {sql}");
                assert_eq!(
                    split_script(&sql, &dialect.statements()).len(),
                    1,
                    "{d}: {sql}"
                );
            }
        }
    }

    #[test]
    fn hostile_names_are_quoted_and_pass_the_guard() {
        let s = ValueSearch {
            table: table("s\"x", "t]1"),
            columns: vec![
                col("a\"b", "text", ValueKind::Text),
                col("c`d", "text", ValueKind::Text),
                col("delete", "text", ValueKind::Text),
                col("e;f", "text", ValueKind::Text),
            ],
            key_columns: vec!["k'; drop".into()],
            value: "v".into(),
            ..Default::default()
        };
        let render = |d: &str| {
            statement(d, "", &s)
                .unwrap()
                .literal_text(&|v| params::literal(Language::Sql, d, "", v))
                .unwrap()
        };
        let pg = render("postgres");
        assert!(
            pg.contains("\"s\"\"x\".\"t]1\"") && pg.contains("\"a\"\"b\""),
            "{pg}"
        );
        assert!(render("mysql").contains("`c``d`"));
        assert!(render("mssql").contains("[t]]1]"));
        for d in [
            "postgres",
            "mysql",
            "mssql",
            "oracle",
            "sqlite",
            "clickhouse",
        ] {
            let sql = render(d);
            let dialect = guard_dialect(d);
            assert!(first_write_in(&sql, &dialect).is_none(), "{d}: {sql}");
            assert_eq!(split_script(&sql, &dialect.statements()).len(), 1, "{d}");
        }
    }

    #[test]
    fn backslashes_in_names_are_escaped_where_quoted_names_read_them() {
        let s = ValueSearch {
            table: table("d\\b", "t"),
            columns: vec![col("a`b;\\", "String", ValueKind::Text)],
            value: "v".into(),
            ..Default::default()
        };
        let ch = statement("clickhouse", "clickhouse", &s)
            .unwrap()
            .literal_text(&|v| params::literal(Language::Sql, "clickhouse", "", v))
            .unwrap();
        assert!(
            ch.contains("`a\\`b;\\\\`") && ch.contains("FROM `d\\\\b`.`t`"),
            "{ch}"
        );
        // GoogleSQL: a doubled backtick isn't an escape there.
        for d in ["bigquery", "spanner"] {
            let g = dollars(&statement(d, d, &s).unwrap());
            assert!(
                g.contains("`a\\`b;\\\\`") && g.contains("FROM `d\\\\b`.`t`"),
                "{d}: {g}"
            );
        }
        assert!(
            first_write_in(&ch, &guard_dialect("clickhouse")).is_none(),
            "{ch}"
        );
        // MySQL's backticks read no escapes.
        let my = dollars(&statement("mysql", "mysql", &s).unwrap());
        assert!(my.contains("`a``b;\\`"), "{my}");
    }

    /// Answers `execute` with fixed rows and records its text.
    struct Rows {
        columns: Vec<&'static str>,
        rows: Vec<Vec<Value>>,
        texts: Arc<Mutex<Vec<String>>>,
    }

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
        fn browse_query(&self, _: &ObjectRef, _: u32) -> String {
            String::new()
        }
        async fn execute(&mut self, text: &str, max: usize, out: &mut QueryOutcome) -> Result<()> {
            self.texts.lock().unwrap().push(text.to_string());
            out.results.push(StatementResult {
                columns: self
                    .columns
                    .iter()
                    .map(|c| ResultColumn::new(*c, ""))
                    .collect(),
                rows: self.rows.iter().take(max).cloned().collect(),
                truncated: self.rows.len() > max,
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

    #[test]
    fn run_reads_hits_and_flags() {
        let driver = Fake(info("postgres", Language::Sql, "postgres"));
        let texts = Arc::new(Mutex::new(Vec::new()));
        let mut session = Rows {
            columns: vec!["name", "id", "dbine_m1"],
            rows: vec![
                vec![json!("Acme"), json!(7), json!(1)],
                vec![json!("ACME"), json!(8), json!("1")],
                vec![json!("other"), json!(9), json!(0)],
            ],
            texts: texts.clone(),
        };
        let search = |value: &str, case_sensitive: bool, limit: u32| ValueSearch {
            table: table("public", "clients"),
            columns: vec![col("name", "text", ValueKind::Text)],
            key_columns: vec!["id".into()],
            value: value.into(),
            case_sensitive,
            limit,
            ..Default::default()
        };
        // (a) Case-insensitive: both, with their keys.
        let r = ready(run(&mut session, &driver, &search("acme", false, 0))).unwrap();
        assert_eq!(r.hits.len(), 2);
        assert!(r.hits.iter().all(|h| h.column == "name"));
        assert_eq!(
            r.hits[0].key,
            [KeyPart {
                column: "id".into(),
                value: json!(7)
            }]
        );
        assert_eq!(r.hits[1].key[0].value, json!(8));
        assert_eq!(r.hits[0].value, "Acme");
        assert!(r.hits[0].whole);
        assert_eq!(r.scanned, 3);
        assert!(!r.truncated);
        assert!(texts.lock().unwrap()[0].contains("'%acme%'"));
        // (b) Case-sensitive: what the collation let through is checked again.
        let r = ready(run(&mut session, &driver, &search("ACME", true, 0))).unwrap();
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].value, "ACME");
        assert!(texts.lock().unwrap()[1].contains("\"name\" LIKE '%ACME%'"));
        // (c) The limit.
        let r = ready(run(&mut session, &driver, &search("acme", false, 1))).unwrap();
        assert_eq!(r.hits.len(), 1);
        assert!(r.truncated);
    }

    #[test]
    fn a_failed_statement_is_the_tables_error() {
        struct Failing;
        #[async_trait]
        impl Session for Failing {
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
            fn browse_query(&self, _: &ObjectRef, _: u32) -> String {
                String::new()
            }
            async fn execute(&mut self, _: &str, _: usize, out: &mut QueryOutcome) -> Result<()> {
                out.error = Some("permission denied".into());
                Ok(())
            }
        }
        let driver = Fake(info("postgres", Language::Sql, "postgres"));
        let s = ValueSearch {
            table: table("public", "t"),
            columns: vec![col("name", "text", ValueKind::Text)],
            value: "x".into(),
            ..Default::default()
        };
        let e = ready(run(&mut Failing, &driver, &s)).unwrap_err();
        assert!(e.to_string().contains("permission denied"), "{e}");
    }
}
