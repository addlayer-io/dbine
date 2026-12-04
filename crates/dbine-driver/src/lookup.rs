//! Rows of a table for the cell editor's foreign-key list
//! ([`crate::Session::lookup_rows`]): each row's key and a text label,
//! ordered by the key, optionally only those whose label contains a search.
//!
//! The SQL engines share [`sql_lookup`]: [`lookup_statement`] writes the
//! `SELECT` in the dialect's quoting, row limit and case-insensitive
//! contains ([`LookupStyle`]), with the search as one bound value (its LIKE
//! wildcards escaped by [`like_pattern`]); [`run_lookup`] binds it where the
//! driver binds, else writes it as the engine's own string literal.

use crate::aggregate::{RowLimit, SqlShape};
use crate::error::{Error, Result};
use crate::model::{ObjectRef, QueryOutcome, StatementResult};
use crate::params::{sql_string, BoundPart, BoundStatement, ParamValue};
use crate::sql::{quote_ident, Quote};
use crate::Session;
use serde::{Deserialize, Serialize};

/// The most rows a lookup returns.
pub const LOOKUP_MAX: u32 = 50;

/// A row a foreign key can point to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LookupRow {
    /// The key's values in `key_columns` order, as grid cells.
    pub key: Vec<serde_json::Value>,
    /// The label column's value as text; `None` without a label column or for a NULL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// How a dialect matches "contains, ignoring case".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contains {
    /// `l ILIKE ? ESCAPE '!'`
    Ilike,
    /// `LOWER(l) LIKE LOWER(?) ESCAPE '!'`
    LowerLike,
    /// `LOWER(l) LIKE LOWER(?)`, wildcards escaped with `\` (BigQuery, Spanner).
    GoogleSql,
    /// `l CONTAINING ?` (Firebird: case-insensitive, no wildcards).
    Containing,
    /// `l LIKE ?`, wildcards in brackets (Access compares text without case).
    AccessLike,
}

/// What the lookup's `SELECT` needs to know about the dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookupStyle {
    pub quote: Quote,
    pub limit: RowLimit,
    pub contains: Contains,
}

impl LookupStyle {
    /// Quote and limit from `SqlShape::for_dialect` (None there → None); contains: Ilike for
    /// postgres, snowflake, databricks, sparksql, vertica; GoogleSql for bigquery, spanner;
    /// AccessLike for access; LowerLike otherwise.
    pub fn for_dialect(dialect: &str) -> Option<LookupStyle> {
        let shape = SqlShape::for_dialect(dialect)?;
        let contains = match dialect {
            "postgres" | "snowflake" | "databricks" | "sparksql" | "vertica" => Contains::Ilike,
            "bigquery" | "spanner" => Contains::GoogleSql,
            "access" => Contains::AccessLike,
            _ => Contains::LowerLike,
        };
        Some(LookupStyle {
            quote: shape.quote,
            limit: shape.limit,
            contains,
        })
    }
}

/// `limit` within 1..=[`LOOKUP_MAX`].
pub fn clamp_limit(limit: u32) -> u32 {
    limit.clamp(1, LOOKUP_MAX)
}

/// The search as a pattern that matches it anywhere, its own wildcards
/// matching themselves: escaped with `!` (and `[` too when `brackets`, for
/// T-SQL), with `\` for GoogleSQL, in brackets for Access; as is for
/// `CONTAINING`, which has none.
pub fn like_pattern(search: &str, contains: Contains, brackets: bool) -> String {
    let mut out = String::with_capacity(search.len() + 4);
    if contains == Contains::Containing {
        out.push_str(search);
        return out;
    }
    out.push('%');
    for c in search.chars() {
        match (contains, c) {
            (Contains::Ilike | Contains::LowerLike, '!' | '%' | '_') => {
                out.push('!');
                out.push(c);
            }
            (Contains::Ilike | Contains::LowerLike, '[') if brackets => out.push_str("!["),
            (Contains::GoogleSql, '\\' | '%' | '_') => {
                out.push('\\');
                out.push(c);
            }
            (Contains::AccessLike, '[' | '%' | '_') => {
                out.push('[');
                out.push(c);
                out.push(']');
            }
            _ => out.push(c),
        }
    }
    out.push('%');
    out
}

/// A name quoted in the lookup's dialect. GoogleSQL (BigQuery, Spanner)
/// and ClickHouse escape inside backticks with a backslash, as their
/// strings do ([`Quote::BacktickBackslash`]): a doubled backtick isn't an
/// escape in GoogleSQL but the end of the name.
pub fn lookup_ident(style: &LookupStyle, name: &str) -> String {
    let quote = match style.contains {
        Contains::GoogleSql => Quote::BacktickBackslash,
        _ => style.quote,
    };
    quote_ident(quote, name)
}

/// `schema.name` (or `name`) quoted with [`lookup_ident`].
pub fn lookup_from(style: &LookupStyle, schema: Option<&str>, name: &str) -> String {
    match schema.filter(|s| !s.is_empty()) {
        Some(s) => format!("{}.{}", lookup_ident(style, s), lookup_ident(style, name)),
        None => lookup_ident(style, name),
    }
}

/// Where the label is among the lookup's columns: its place in the key when
/// it is one of the key's columns (selected once), else right after them.
fn label_at(key_columns: &[String], label_column: Option<&str>) -> Option<usize> {
    let l = label_column?;
    Some(
        key_columns
            .iter()
            .position(|k| k == l)
            .unwrap_or(key_columns.len()),
    )
}

/// `SELECT {keys}, {label} FROM {from} [WHERE {label contains ?}] ORDER BY {keys}`
/// with the dialect's row limit (at most [`LOOKUP_MAX`]). `from` is already
/// quoted. The search applies only with a label column, as one value. A
/// label that is one of the key's columns isn't selected again: SQL Server
/// and Oracle refuse a name twice in the list ([`rows_of`] reads it from
/// the key).
pub fn lookup_statement(
    style: &LookupStyle,
    from: &str,
    key_columns: &[String],
    label_column: Option<&str>,
    search: &str,
    limit: u32,
) -> Result<BoundStatement> {
    if key_columns.is_empty() {
        return Err(Error::Query(
            "la búsqueda de filas necesita las columnas de la clave".into(),
        ));
    }
    let n = clamp_limit(limit);
    let q = |c: &str| lookup_ident(style, c);
    let keys = key_columns
        .iter()
        .map(|c| q(c))
        .collect::<Vec<_>>()
        .join(", ");
    let label = label_column.map(q);
    let head = match style.limit {
        RowLimit::Top => format!("TOP {n} "),
        RowLimit::First => format!("FIRST {n} "),
        RowLimit::Limit | RowLimit::FetchFirst => String::new(),
    };
    let tail = match style.limit {
        RowLimit::Limit => format!(" LIMIT {n}"),
        RowLimit::FetchFirst => format!(" FETCH FIRST {n} ROWS ONLY"),
        RowLimit::Top | RowLimit::First => String::new(),
    };
    let cols = match (&label, label_at(key_columns, label_column)) {
        (Some(l), Some(at)) if at == key_columns.len() => format!("{keys}, {l}"),
        _ => keys.clone(),
    };
    let mut parts = vec![BoundPart::Text(format!("SELECT {head}{cols} FROM {from}"))];
    let mut values = Vec::new();
    if let (Some(l), false) = (&label, search.is_empty()) {
        let (before, after) = match style.contains {
            Contains::Ilike => (format!("{l} ILIKE "), " ESCAPE '!'"),
            Contains::LowerLike => (format!("LOWER({l}) LIKE LOWER("), ") ESCAPE '!'"),
            Contains::GoogleSql => (format!("LOWER({l}) LIKE LOWER("), ")"),
            Contains::Containing => (format!("{l} CONTAINING "), ""),
            Contains::AccessLike => (format!("{l} LIKE "), ""),
        };
        parts.push(BoundPart::Text(format!(" WHERE {before}")));
        parts.push(BoundPart::Param(0));
        parts.push(BoundPart::Text(after.to_string()));
        values.push(ParamValue::Text(like_pattern(
            search,
            style.contains,
            style.quote == Quote::Bracket,
        )));
    }
    parts.push(BoundPart::Text(format!(" ORDER BY {keys}{tail}")));
    parts.retain(|p| !matches!(p, BoundPart::Text(t) if t.is_empty()));
    Ok(BoundStatement { parts, values })
}

/// The rows of a [`lookup_statement`] result: its first columns are the
/// key's, then the label unless it is one of them. A row with a NULL key
/// is dropped.
pub fn rows_of(
    result: &StatementResult,
    key_columns: &[String],
    label_column: Option<&str>,
) -> Vec<LookupRow> {
    let key_at: Vec<usize> = (0..key_columns.len()).collect();
    collect(result, &key_at, label_at(key_columns, label_column))
}

/// [`rows_of`] for a result whose columns come in any order: each is found
/// by its exact name, else ignoring case.
pub fn rows_by_name(
    result: &StatementResult,
    key_columns: &[String],
    label_column: Option<&str>,
) -> Result<Vec<LookupRow>> {
    let find = |name: &str| {
        let cols = &result.columns;
        cols.iter()
            .position(|c| c.name == name)
            .or_else(|| cols.iter().position(|c| c.name.eq_ignore_ascii_case(name)))
            .ok_or_else(|| {
                Error::Query(format!(
                    "la búsqueda de filas no devolvió la columna «{name}»"
                ))
            })
    };
    let key_at = key_columns
        .iter()
        .map(|c| find(c))
        .collect::<Result<Vec<_>>>()?;
    let label_at = label_column.map(find).transpose()?;
    Ok(collect(result, &key_at, label_at))
}

fn collect(result: &StatementResult, key_at: &[usize], label_at: Option<usize>) -> Vec<LookupRow> {
    let null = serde_json::Value::Null;
    result
        .rows
        .iter()
        .filter_map(|row| {
            let key: Vec<serde_json::Value> = key_at
                .iter()
                .map(|&i| row.get(i).unwrap_or(&null).clone())
                .collect();
            if key.iter().any(|v| v.is_null()) {
                return None;
            }
            let label = label_at.and_then(|i| row.get(i)).and_then(|v| match v {
                serde_json::Value::Null => None,
                serde_json::Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            });
            Some(LookupRow { key, label })
        })
        .collect()
}

/// Run a lookup statement: `execute_bound` first; on `Unsupported` (before anything ran)
/// `execute` with each text value as `literal(text)`. Rows of the first result set through
/// [`rows_of`].
pub async fn run_lookup<S: Session + ?Sized>(
    s: &mut S,
    statement: &BoundStatement,
    literal: &(dyn Fn(&str) -> String + Send + Sync),
    key_columns: &[String],
    label_column: Option<&str>,
) -> Result<Vec<LookupRow>> {
    let max_rows = LOOKUP_MAX as usize;
    let mut out = QueryOutcome::default();
    match s.execute_bound(statement, max_rows, &mut out).await {
        Err(Error::Unsupported(_)) => {
            let text = statement.literal_text(&|v| match v {
                ParamValue::Text(t) => Ok(literal(t)),
                _ => Err(Error::Unsupported(
                    "este motor no recibe parámetros aparte del texto".into(),
                )),
            })?;
            out = QueryOutcome::default();
            s.execute(&text, max_rows, &mut out).await?;
        }
        other => other?,
    }
    Ok(out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())
        .map(|r| rows_of(r, key_columns, label_column))
        .unwrap_or_default())
}

/// The lookup for a SQL engine: [`lookup_statement`] with
/// [`LookupStyle::for_dialect`] over the table's qualified name, then
/// [`run_lookup`] with [`sql_string`] for its literal. `Unsupported` for a
/// dialect without a style.
pub async fn sql_lookup<S: Session + ?Sized>(
    s: &mut S,
    dialect: &'static str,
    table: &ObjectRef,
    key_columns: &[String],
    label_column: Option<&str>,
    search: &str,
    limit: u32,
) -> Result<Vec<LookupRow>> {
    let style = LookupStyle::for_dialect(dialect).ok_or_else(|| {
        Error::Unsupported(
            "este motor no lista filas para elegir el valor de una clave foránea".into(),
        )
    })?;
    let from = lookup_from(&style, table.schema(), &table.name);
    let statement = lookup_statement(&style, &from, key_columns, label_column, search, limit)?;
    let literal = move |t: &str| sql_string(dialect, t);
    run_lookup(s, &statement, &literal, key_columns, label_column).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ColumnInfo, DbObject, ResultColumn};
    use async_trait::async_trait;
    use serde_json::json;

    fn row(k: i64, label: Option<&str>) -> LookupRow {
        LookupRow {
            key: vec![json!(k)],
            label: label.map(str::to_string),
        }
    }

    fn result(columns: &[&str], rows: Vec<Vec<serde_json::Value>>) -> StatementResult {
        StatementResult {
            columns: columns
                .iter()
                .map(|c| ResultColumn {
                    name: c.to_string(),
                    ..Default::default()
                })
                .collect(),
            rows,
            ..Default::default()
        }
    }

    #[test]
    fn the_lookup_reads_key_and_label_in_key_order() {
        let pg = LookupStyle::for_dialect("postgres").unwrap();
        let s = lookup_statement(
            &pg,
            "\"public\".\"paises\"",
            &["id".into()],
            Some("nombre"),
            "Ar_g%!",
            50,
        )
        .unwrap();
        assert_eq!(
            s.render(|_| "?".into()),
            "SELECT \"id\", \"nombre\" FROM \"public\".\"paises\" WHERE \"nombre\" ILIKE ? ESCAPE '!' ORDER BY \"id\" LIMIT 50"
        );
        assert_eq!(s.values, vec![ParamValue::Text("%Ar!_g!%!!%".into())]);
        let ms = LookupStyle::for_dialect("mssql").unwrap();
        let s = lookup_statement(
            &ms,
            "[dbo].[sucursales]",
            &["region".into(), "num".into()],
            Some("nom]bre"),
            "a[b",
            500,
        )
        .unwrap();
        assert_eq!(
            s.render(|_| "?".into()),
            "SELECT TOP 50 [region], [num], [nom]]bre] FROM [dbo].[sucursales] WHERE LOWER([nom]]bre]) LIKE LOWER(?) ESCAPE '!' ORDER BY [region], [num]"
        );
        assert_eq!(s.values, vec![ParamValue::Text("%a![b%".into())]);
        let or = LookupStyle::for_dialect("oracle").unwrap();
        assert_eq!(
            lookup_statement(&or, "\"PAISES\"", &["ID".into()], Some("NOMBRE"), "", 0)
                .unwrap()
                .render(|_| "?".into()),
            "SELECT \"ID\", \"NOMBRE\" FROM \"PAISES\" ORDER BY \"ID\" FETCH FIRST 1 ROWS ONLY"
        );
        let ifx = LookupStyle::for_dialect("informix").unwrap();
        let s = lookup_statement(&ifx, "paises", &["id".into()], None, "x", 50).unwrap();
        assert_eq!(
            s.render(|_| "?".into()),
            "SELECT FIRST 50 \"id\" FROM paises ORDER BY \"id\""
        );
        assert!(s.values.is_empty());
        let fb = LookupStyle {
            quote: Quote::Double,
            limit: RowLimit::First,
            contains: Contains::Containing,
        };
        let s = lookup_statement(
            &fb,
            "\"PAISES\"",
            &["ID".into()],
            Some("NOMBRE"),
            "ar'g",
            50,
        )
        .unwrap();
        assert_eq!(
            s.render(|_| "?".into()),
            "SELECT FIRST 50 \"ID\", \"NOMBRE\" FROM \"PAISES\" WHERE \"NOMBRE\" CONTAINING ? ORDER BY \"ID\""
        );
        assert_eq!(s.values, vec![ParamValue::Text("ar'g".into())]);
        assert!(lookup_statement(&pg, "t", &[], Some("n"), "", 50).is_err());
    }

    #[test]
    fn like_wildcards_match_themselves() {
        assert_eq!(
            like_pattern("a%b_c\\", Contains::GoogleSql, false),
            "%a\\%b\\_c\\\\%"
        );
        assert_eq!(
            like_pattern("a[b%c_", Contains::AccessLike, true),
            "%a[[]b[%]c[_]%"
        );
        assert_eq!(like_pattern("50%!", Contains::LowerLike, false), "%50!%!!%");
        assert_eq!(
            LookupStyle::for_dialect("bigquery").unwrap().contains,
            Contains::GoogleSql
        );
        assert_eq!(
            LookupStyle::for_dialect("vertica").unwrap().contains,
            Contains::Ilike
        );
        assert_eq!(
            LookupStyle::for_dialect("teradata").unwrap().limit,
            RowLimit::Top
        );
        assert_eq!(LookupStyle::for_dialect("orientdb"), None);
    }

    #[test]
    fn the_search_is_one_value_in_every_dialect() {
        let nasty = "a'b\"c\\d;e%f_g!h[i";
        for d in [
            "postgres",
            "mysql",
            "mssql",
            "sybase",
            "oracle",
            "db2",
            "informix",
            "teradata",
            "sqlite",
            "bigquery",
            "spanner",
            "databricks",
            "sparksql",
            "snowflake",
            "vertica",
            "access",
            "standard",
        ] {
            let st = LookupStyle::for_dialect(d).unwrap();
            let s = lookup_statement(&st, "t", &["id".into()], Some("n"), nasty, 50).unwrap();
            assert_eq!(s.values.len(), 1, "{d}");
            assert!(
                s.parts
                    .iter()
                    .all(|p| !matches!(p, BoundPart::Text(t) if t.contains("a'b"))),
                "{d}"
            );
            let ParamValue::Text(pat) = &s.values[0] else {
                panic!()
            };
            let lit = s
                .literal_text(&|v| {
                    Ok(match v {
                        ParamValue::Text(t) => sql_string(d, t),
                        _ => unreachable!(),
                    })
                })
                .unwrap();
            assert_eq!(lit.matches(&sql_string(d, pat)).count(), 1, "{d}: {lit}");
        }
        let lit = |d: &str| {
            let st = LookupStyle::for_dialect(d).unwrap();
            lookup_statement(&st, "t", &["id".into()], Some("n"), nasty, 50)
                .unwrap()
                .literal_text(&|v| {
                    Ok(match v {
                        ParamValue::Text(t) => sql_string(d, t),
                        _ => unreachable!(),
                    })
                })
                .unwrap()
        };
        assert!(lit("postgres").contains("ILIKE E'%a''b\"c\\\\d;e!%f!_g!!h[i%' ESCAPE '!'"));
        assert!(lit("mysql").contains("LIKE LOWER('%a''b\"c\\\\d;e!%f!_g!!h[i%') ESCAPE '!'"));
        assert!(lit("mssql").contains("LIKE LOWER(N'%a''b\"c\\d;e!%f!_g!!h![i%') ESCAPE '!'"));
    }

    #[test]
    fn rows_drop_null_keys_and_read_labels() {
        let r = result(
            &["id", "nombre"],
            vec![
                vec![json!(1), json!("Ana")],
                vec![json!(null), json!("x")],
                vec![json!(2), json!(null)],
                vec![json!(3), json!(7)],
            ],
        );
        assert_eq!(
            rows_of(&r, &["id".into()], Some("nombre")),
            vec![row(1, Some("Ana")), row(2, None), row(3, Some("7"))]
        );
        let r2 = result(&["nombre", "ID"], vec![vec![json!("Ana"), json!(1)]]);
        assert_eq!(
            rows_by_name(&r2, &["id".into()], Some("nombre")).unwrap(),
            vec![row(1, Some("Ana"))]
        );
        assert!(rows_by_name(&r2, &["codigo".into()], None).is_err());
    }

    /// Answers every statement with `canned`, recording what it ran.
    struct Fake {
        binds: bool,
        seen: Vec<String>,
        canned: StatementResult,
    }

    #[async_trait]
    impl Session for Fake {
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
        async fn execute(&mut self, text: &str, _: usize, out: &mut QueryOutcome) -> Result<()> {
            self.seen.push(text.to_string());
            out.results.push(self.canned.clone());
            Ok(())
        }
        async fn execute_bound(
            &mut self,
            statement: &BoundStatement,
            _: usize,
            out: &mut QueryOutcome,
        ) -> Result<()> {
            if !self.binds {
                return Err(Error::Unsupported("no".into()));
            }
            self.seen.push(statement.render(|i| format!("${}", i + 1)));
            out.results.push(self.canned.clone());
            Ok(())
        }
    }

    fn fake(binds: bool) -> Fake {
        Fake {
            binds,
            seen: vec![],
            canned: result(&["id", "n"], vec![vec![json!(1), json!("Ana")]]),
        }
    }

    fn ready<T>(f: impl std::future::Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        match f
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        {
            std::task::Poll::Ready(v) => v,
            std::task::Poll::Pending => panic!("pending"),
        }
    }

    #[test]
    fn a_binding_session_gets_the_pattern_apart() {
        let pg = LookupStyle::for_dialect("postgres").unwrap();
        let st = lookup_statement(&pg, "t", &["id".into()], Some("n"), "a'b", 50).unwrap();
        let mut s = fake(true);
        let rows = ready(run_lookup(
            &mut s,
            &st,
            &|t: &str| sql_string("postgres", t),
            &["id".into()],
            Some("n"),
        ))
        .unwrap();
        assert_eq!(
            s.seen,
            ["SELECT \"id\", \"n\" FROM t WHERE \"n\" ILIKE $1 ESCAPE '!' ORDER BY \"id\" LIMIT 50"]
        );
        assert_eq!(rows, vec![row(1, Some("Ana"))]);
    }

    #[test]
    fn a_session_that_cant_bind_gets_one_literal() {
        let pg = LookupStyle::for_dialect("postgres").unwrap();
        let st = lookup_statement(&pg, "t", &["id".into()], Some("n"), "a'b", 50).unwrap();
        let mut s = fake(false);
        let rows = ready(run_lookup(
            &mut s,
            &st,
            &|t: &str| sql_string("postgres", t),
            &["id".into()],
            Some("n"),
        ))
        .unwrap();
        assert_eq!(s.seen.len(), 1);
        assert!(
            s.seen[0].contains("ILIKE '%a''b%' ESCAPE '!'"),
            "{}",
            s.seen[0]
        );
        assert_eq!(rows, vec![row(1, Some("Ana"))]);
    }

    #[test]
    fn sql_lookup_quotes_the_table_for_its_dialect() {
        let mut s = fake(true);
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("dbo".into()),
            name: "pa]ises".into(),
        };
        let rows = ready(sql_lookup(
            &mut s,
            "mssql",
            &t,
            &["id".into()],
            Some("n"),
            "",
            10,
        ))
        .unwrap();
        assert_eq!(
            s.seen,
            ["SELECT TOP 10 [id], [n] FROM [dbo].[pa]]ises] ORDER BY [id]"]
        );
        assert_eq!(rows, vec![row(1, Some("Ana"))]);
        assert!(matches!(
            ready(sql_lookup(
                &mut s,
                "orientdb",
                &t,
                &["id".into()],
                None,
                "",
                10
            )),
            Err(Error::Unsupported(_))
        ));
    }

    /// `currency(code char(3) PRIMARY KEY, rate decimal)`: the key is its own
    /// label, and a column named twice in the select list is ambiguous on
    /// SQL Server (Msg 209) and Oracle (ORA-00960).
    #[test]
    fn a_label_that_is_the_key_is_selected_once() {
        let currency = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "currency".into(),
        };
        for (d, want) in [
            (
                "mssql",
                "SELECT TOP 50 [code] FROM [currency] WHERE LOWER([code]) LIKE LOWER($1) ESCAPE '!' ORDER BY [code]",
            ),
            (
                "oracle",
                "SELECT \"code\" FROM \"currency\" WHERE LOWER(\"code\") LIKE LOWER($1) ESCAPE '!' ORDER BY \"code\" FETCH FIRST 50 ROWS ONLY",
            ),
        ] {
            let mut s = Fake {
                binds: true,
                seen: vec![],
                canned: result(&["code"], vec![vec![json!("ARS")], vec![json!("USD")]]),
            };
            let rows = ready(sql_lookup(
                &mut s,
                d,
                &currency,
                &["code".into()],
                Some("code"),
                "s",
                50,
            ))
            .unwrap();
            assert_eq!(s.seen, [want], "{d}");
            assert_eq!(
                rows,
                vec![
                    LookupRow {
                        key: vec![json!("ARS")],
                        label: Some("ARS".into())
                    },
                    LookupRow {
                        key: vec![json!("USD")],
                        label: Some("USD".into())
                    },
                ],
                "{d}"
            );
        }
        // A composite key's own column as the label: read from the key.
        let pg = LookupStyle::for_dialect("postgres").unwrap();
        let keys = ["region".to_string(), "num".to_string()];
        let st = lookup_statement(&pg, "t", &keys, Some("region"), "", 50).unwrap();
        assert_eq!(
            st.render(|_| "?".into()),
            "SELECT \"region\", \"num\" FROM t ORDER BY \"region\", \"num\" LIMIT 50"
        );
        let mut s = Fake {
            binds: true,
            seen: vec![],
            canned: result(&["region", "num"], vec![vec![json!("sur"), json!(3)]]),
        };
        let rows = ready(run_lookup(
            &mut s,
            &st,
            &|t: &str| sql_string("postgres", t),
            &keys,
            Some("region"),
        ))
        .unwrap();
        assert_eq!(
            rows,
            vec![LookupRow {
                key: vec![json!("sur"), json!(3)],
                label: Some("sur".into())
            }]
        );
    }

    /// GoogleSQL quoted names escape with a backslash; a doubled backtick
    /// ends the name there, and what follows would be SQL of its own.
    #[test]
    fn google_sql_names_escape_with_a_backslash() {
        let label = "n\\` FROM d.t; DELETE FROM d.t WHERE TRUE; -- ";
        let quoted = "`n\\\\\\` FROM d.t; DELETE FROM d.t WHERE TRUE; -- `";
        for d in ["bigquery", "spanner"] {
            let st = LookupStyle::for_dialect(d).unwrap();
            assert_eq!(lookup_ident(&st, label), quoted, "{d}");
            let s = lookup_statement(&st, "`d`.`t`", &["id".into()], Some(label), "", 50).unwrap();
            assert_eq!(
                s.render(|_| "?".into()),
                format!("SELECT `id`, {quoted} FROM `d`.`t` ORDER BY `id` LIMIT 50"),
                "{d}"
            );
            let mut s = fake(true);
            let t = ObjectRef {
                kind: "table".into(),
                schema: Some("d\\`s".into()),
                name: "t`".into(),
            };
            ready(sql_lookup(&mut s, d, &t, &["id".into()], None, "", 10)).unwrap();
            assert_eq!(
                s.seen,
                ["SELECT `id` FROM `d\\\\\\`s`.`t\\`` ORDER BY `id` LIMIT 10"],
                "{d}"
            );
        }
        // Elsewhere a backtick doubles (MySQL, Spark SQL).
        let my = LookupStyle::for_dialect("mysql").unwrap();
        assert_eq!(lookup_ident(&my, "a`b"), "`a``b`");
    }

    /// ClickHouse's quoted names read backslash escapes too: a key, label or
    /// table name ending in `\` can't swallow its closing quote.
    #[test]
    fn clickhouse_names_escape_with_a_backslash() {
        let st = LookupStyle::for_dialect("clickhouse").unwrap();
        assert_eq!(st.quote, Quote::BacktickBackslash);
        assert_eq!(lookup_ident(&st, "a\\"), "`a\\\\`");
        assert_eq!(lookup_ident(&st, "a`b"), "`a\\`b`");
        let mut s = fake(true);
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("d\\".into()),
            name: "t\\` UNION SELECT 1 --".into(),
        };
        ready(sql_lookup(
            &mut s,
            "clickhouse",
            &t,
            &["id\\".into()],
            Some("l`"),
            "",
            10,
        ))
        .unwrap();
        assert_eq!(
            s.seen,
            ["SELECT `id\\\\`, `l\\`` FROM `d\\\\`.`t\\\\\\` UNION SELECT 1 --` ORDER BY `id\\\\` LIMIT 10"]
        );
    }
}
